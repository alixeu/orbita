use super::{dispatch, register};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};
use std::{collections::HashMap, path::Path};
use tempfile::TempDir;

use crate::{
    Runtime,
    orchestration::{
        dag,
        model::{WorkNode, WorkState},
    },
    store::{Task, TaskMode},
    workflow::{config, roles},
};

#[derive(Clone)]
struct NexusRole {
    id: String,
    name: String,
    department: String,
    delegates: Vec<String>,
}

struct Nexus {
    roles: Vec<NexusRole>,
    by_id: HashMap<String, usize>,
    by_name: HashMap<String, String>,
    entry: String,
}

impl Nexus {
    fn role(&self, id: &str) -> Result<&NexusRole> {
        self.by_id
            .get(id)
            .map(|index| &self.roles[*index])
            .with_context(|| format!("Unknown Nexus test role {id:?}."))
    }

    fn id(&self, name: &str) -> Result<&str> {
        self.by_name
            .get(name)
            .map(String::as_str)
            .with_context(|| format!("Missing Nexus fixture role {name:?}."))
    }

    // This test-only policy narrows the existing all-role schema. Production
    // `delegates` remain preferences; only the isolated Nexus test uses this gate.
    fn authorize(&self, ancestors: &[String], target: &str) -> Result<()> {
        let caller_id = ancestors.last().context("Missing Nexus test caller.")?;
        let caller = self.role(caller_id)?;
        let target_role = self.role(target)?;

        if target == caller_id {
            let previous_self_calls = ancestors
                .windows(2)
                .filter(|edge| edge[0] == target && edge[1] == target)
                .count();
            ensure!(
                previous_self_calls == 0,
                "Nexus test policy: second direct self-call is not allowed."
            );
            ensure!(
                !ancestors[..ancestors.len() - 1]
                    .iter()
                    .any(|ancestor| ancestor == target),
                "Nexus test policy: role returned through an ancestor cycle."
            );
        } else {
            ensure!(
                !ancestors.iter().any(|ancestor| ancestor == target),
                "Nexus test policy: cross-role return to an ancestor is not allowed."
            );
        }
        ensure!(
            caller.delegates.iter().any(|id| id == target),
            "Nexus test policy: {} has no delegation edge to {}.",
            caller.name,
            target_role.name
        );
        Ok(())
    }
}

fn nexus_fixture() -> Result<(Nexus, Value)> {
    let source: Value = serde_json::from_str(include_str!("../../../../app/assets/nexus.json"))?;
    let rows = source["roles"]
        .as_array()
        .context("Nexus fixture roles must be an array.")?;
    ensure!(rows.len() == 18, "Expected all 18 Nexus fixture roles.");

    let mut by_name = HashMap::new();
    for (index, row) in rows.iter().enumerate() {
        let name = crate::string(row, "name")?.to_owned();
        ensure!(
            by_name
                .insert(name.clone(), format!("nexus_role_{index:02}"))
                .is_none(),
            "Duplicate Nexus fixture role {name:?}."
        );
    }

    let mut roles = Vec::with_capacity(rows.len());
    let mut definition_roles = Map::new();
    for (index, row) in rows.iter().enumerate() {
        let name = crate::string(row, "name")?.to_owned();
        let id = format!("nexus_role_{index:02}");
        let department = crate::string(row, "department")?.to_owned();
        let delegates = row["delegates"]
            .as_array()
            .context("Nexus fixture delegates must be an array.")?
            .iter()
            .map(|delegate| {
                let name = delegate.as_str().context("Invalid Nexus delegate name.")?;
                by_name
                    .get(name)
                    .cloned()
                    .with_context(|| format!("Unknown Nexus delegate {name:?}."))
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(delegates.contains(&id), "{} must list itself.", name);

        definition_roles.insert(
            id.clone(),
            json!({
                "name":name,
                "description":row["description"],
                "prompt":format!("Test-only instructions for {name}."),
                "tools":{"delegate_task":""},
                "delegates":delegates,
                "self_call_limit":1
            }),
        );
        roles.push(NexusRole {
            id,
            name,
            department,
            delegates,
        });
    }

    let entry = by_name
        .get("总经理")
        .context("Nexus fixture has no general manager.")?
        .clone();
    let definition = json!({
        "name":"Nexus regression fixture",
        "entry":entry,
        "roles":definition_roles
    });
    let snapshot = config::load_text(Path::new("/nexus.json"), &definition.to_string())?;
    let by_id = roles
        .iter()
        .enumerate()
        .map(|(index, role)| (role.id.clone(), index))
        .collect();
    Ok((
        Nexus {
            roles,
            by_id,
            by_name,
            entry,
        },
        snapshot,
    ))
}

struct NexusRun {
    _root: TempDir,
    rt: Runtime,
    nexus: Nexus,
    task: Task,
    run: String,
    role_nodes: Vec<WorkNode>,
}

fn start_nexus_run() -> Result<NexusRun> {
    let (nexus, snapshot) = nexus_fixture()?;
    let (root, rt, _, _, _) =
        crate::brainstorming::research_tests::research_runtime(1, "standard")?;
    let manager = nexus.role(&nexus.entry)?;
    let (task, run) = rt.store.write(|db| {
        let initial = db.add_local_mode(
            &crate::settings::spec_from_text("Nexus delegation regression")?,
            json!({"agent_workflow":snapshot}),
            TaskMode::Brainstorming,
        )?;
        let mut context = json!({"can_delegate":true});
        crate::orchestration::delegation::configure_workflow(&initial, &mut context)?;
        let frame = dispatch_authorized(
            &nexus,
            &initial,
            std::slice::from_ref(&nexus.entry),
            &manager.delegates,
            &context,
            "brainstorm_overall",
            "manager global dispatch",
        )?;
        let mut data = crate::patch(
            &initial.data,
            json!({
                "work_version":1,
                "work_state":{"step":"overall","epoch":1,"stalled":0},
                "research_base":"base"
            }),
        );
        register(db, &initial, &mut data, frame)?;
        let task = db.test_transition(&initial, &initial.phase, "work_step", data, json!({}))?;
        let run = db.start(&task)?;
        Ok((task, run))
    })?;
    let role_nodes = rt.store.read(|db| {
        nexus
            .roles
            .iter()
            .enumerate()
            .map(|(index, _)| {
                dag::find_research_node(db, &task, &format!("analyst-{index}"))?
                    .with_context(|| format!("Missing registered Nexus role slot {index}."))
            })
            .collect::<Result<Vec<_>>>()
    })?;
    Ok(NexusRun {
        _root: root,
        rt,
        nexus,
        task,
        run,
        role_nodes,
    })
}

fn dispatch_authorized(
    nexus: &Nexus,
    task: &Task,
    ancestors: &[String],
    targets: &[String],
    context: &Value,
    phase: &str,
    label: &str,
) -> Result<Value> {
    let definition = crate::workflow::task_definition(task)?;
    for target in targets {
        ensure!(
            definition["roles"].get(target).is_some(),
            "Nexus target is outside the frozen test role pool."
        );
        nexus.authorize(ancestors, target)?;
    }
    let caller = nexus.role(ancestors.last().context("Missing Nexus test caller.")?)?;
    let args = targets
        .iter()
        .map(|target| {
            let target_role = nexus.role(target)?;
            Ok(json!({
                "role":target,
                "task":format!("{label}: {} -> {}", caller.name, target_role.name)
            }))
        })
        .collect::<Result<Vec<_>>>()?;
    let frame = dispatch(phase, context, &args)
        .with_context(|| format!("Existing dispatcher rejected {label:?}."))?;
    let assigned = frame["analysts"]
        .as_array()
        .context("Existing dispatcher returned no assignments.")?
        .iter()
        .map(|assignment| crate::string(assignment, "role").map(str::to_owned))
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        assigned.as_slice() == targets,
        "Existing dispatcher changed Nexus targets."
    );
    Ok(frame)
}

fn assignment_context(run: &NexusRun, node: &WorkNode) -> Result<Value> {
    let assignment = run.rt.store.read(|db| dag::assignment(db, node))?["assignment"].clone();
    let key = node
        .node_key
        .as_deref()
        .context("Missing Nexus work-node key.")?;
    let mut context = super::assignment_input(
        &run.task,
        &json!({"base":"base","version":1}),
        key,
        &assignment,
        &node.node_id,
    )?;
    context["can_delegate"] = json!(true);
    Ok(context)
}

fn actual_role_path(run: &NexusRun, node: &WorkNode) -> Result<Vec<String>> {
    run.rt.store.read(|db| {
        let mut path = Vec::new();
        let mut cursor = Some(dag::get_node(db, &node.node_id)?);
        while let Some(current) = cursor {
            if let Some(role) = crate::workflow::threads::workflow_role(db, &run.task, &current)? {
                path.push(role);
            }
            cursor = current
                .parent_id
                .as_deref()
                .map(|parent| dag::get_node(db, parent))
                .transpose()?;
        }
        path.reverse();
        if path.first() != Some(&run.nexus.entry) {
            path.insert(0, run.nexus.entry.clone());
        }
        Ok(path)
    })
}

fn activate_node(
    run: &NexusRun,
    node: &WorkNode,
    top_level_index: Option<usize>,
) -> Result<(WorkNode, Value)> {
    let active = run.rt.store.write(|db| {
        dag::transition_state(
            db,
            &run.task,
            Some(&run.run),
            &node.node_id,
            WorkState::Working,
            "scheduled",
        )
    })?;
    let mut input = if let Some(index) = top_level_index {
        super::research_input(
            &run.task,
            &json!({"base":"base","version":1}),
            index,
            &active.node_id,
        )?
    } else {
        let assignment =
            run.rt.store.read(|db| dag::assignment(db, &active))?["assignment"].clone();
        let key = active
            .node_key
            .as_deref()
            .context("Missing nested Nexus work-node key.")?;
        super::assignment_input(
            &run.task,
            &json!({"base":"base","version":1}),
            key,
            &assignment,
            &active.node_id,
        )?
    };
    super::super::branch::prepare(&run.rt, &run.task, &active, false, &mut input)?;
    let invocation =
        super::super::recovery::begin_invocation(&run.rt, &run.task, &run.run, &input)?;
    input["invocation_id"] = json!(invocation.id);
    Ok((active, input))
}

fn child_for_role(run: &NexusRun, parent: &WorkNode, target: &str) -> Result<WorkNode> {
    run.rt.store.read(|db| {
        for child in dag::research_children(db, &parent.node_id)? {
            let role = crate::workflow::threads::workflow_role(db, &run.task, &child)?;
            if role.as_deref() == Some(target) {
                return Ok(child);
            }
        }
        bail!(
            "Missing scheduled Nexus role {target:?} below {}.",
            parent.node_id
        )
    })
}

fn work_node_count(run: &NexusRun) -> Result<i64> {
    run.rt.store.read(|db| {
        Ok(db.scalar(
            "SELECT count(*) FROM work_nodes WHERE root_task_id=?1",
            [run.task.id.as_str()],
        )?)
    })
}

#[test]
fn nexus_ops_self_call_creates_an_independent_instance_and_stops_at_one() -> Result<()> {
    let run = start_nexus_run()?;

    // The Ops instance and its child use the real persisted delegation path.
    let ops_id = run.nexus.id("运维工程师")?.to_owned();
    let ops_index = run
        .nexus
        .roles
        .iter()
        .position(|role| role.id == ops_id)
        .context("Missing Ops role slot.")?;
    let ops_node = run.role_nodes[ops_index].clone();
    let (ops_node, ops_input) = activate_node(&run, &ops_node, Some(ops_index))?;
    let ops_path = actual_role_path(&run, &ops_node)?;
    let before_ops_self = work_node_count(&run)?;
    let self_frame = dispatch_authorized(
        &run.nexus,
        &run.task,
        &ops_path,
        std::slice::from_ref(&ops_id),
        &ops_input,
        "research_analyze",
        "Ops independent self instance",
    )?;
    run.rt.store.write(|db| {
        super::super::branch::dispatch(db, &run.task, &run.run, &ops_input, &self_frame)?;
        Ok(())
    })?;
    ensure!(
        work_node_count(&run)? > before_ops_self,
        "Authorized Ops self delegation did not create a work instance."
    );
    let ops_self = child_for_role(&run, &ops_node, &ops_id)?;
    ensure!(
        ops_self.node_id != ops_node.node_id,
        "Self delegation reused the caller instance."
    );
    ensure!(
        ops_self.parent_id.as_deref() == Some(ops_node.node_id.as_str()),
        "Ops self delegation must persist a child instance."
    );
    let ops_parent_role = run
        .rt
        .store
        .read(|db| crate::workflow::threads::workflow_role(db, &run.task, &ops_node))?
        .context("Missing parent Ops workflow role.")?;
    let ops_child_role = run
        .rt
        .store
        .read(|db| crate::workflow::threads::workflow_role(db, &run.task, &ops_self))?
        .context("Missing child Ops workflow role.")?;
    ensure!(
        ops_parent_role == ops_id && ops_child_role == ops_id,
        "Ops self delegation changed the workflow role."
    );
    ensure!(run.nexus.role(&ops_child_role)?.name == "运维工程师");
    let second_self = run
        .rt
        .store
        .read(|db| roles::check_self_call(db, &run.task, Some(&ops_self), &ops_id))
        .unwrap_err();
    ensure!(
        second_self.to_string().contains("self_call_limit=1"),
        "Expected the existing runtime to deny a second Ops self-call: {second_self:#}"
    );
    Ok(())
}

#[test]
fn nexus_test_preflight_gates_real_dispatch_and_ancestor_returns() -> Result<()> {
    let run = start_nexus_run()?;
    let manager_id = run.nexus.entry.clone();
    let manager = run.nexus.role(&manager_id)?;
    ensure!(
        manager.delegates.len() == run.nexus.roles.len(),
        "Manager must reach all roles."
    );

    // Exercise every listed edge, including each role's self edge, through the
    // existing reservation and plan validation path. The manager's full batch
    // was also registered into the isolated test DAG by start_nexus_run().
    for (index, role) in run.nexus.roles.iter().enumerate() {
        if role.id == manager_id {
            continue;
        }
        let node = &run.role_nodes[index];
        let ancestors = actual_role_path(&run, node)?;
        ensure!(
            ancestors.last() == Some(&role.id),
            "Registered caller and Nexus fixture role do not match."
        );
        let context = assignment_context(&run, node)?;
        dispatch_authorized(
            &run.nexus,
            &run.task,
            &ancestors,
            &role.delegates,
            &context,
            "research_analyze",
            "declared Nexus edge",
        )?;
    }

    // The Hook matcher and runner are covered by their own tests. Here the
    // already-matched Hook target is supplied only as test ancestry, and the
    // normal downstream delegate must not return to the original caller.
    for (origin_name, hook_target_name, returned_name) in [
        ("产品经理", "战略顾问", "产品经理"),
        ("数据分析师", "批判性顾问", "数据分析师"),
    ] {
        let origin = run.nexus.id(origin_name)?.to_owned();
        let hook_target = run.nexus.id(hook_target_name)?.to_owned();
        let returned = run.nexus.id(returned_name)?.to_owned();
        ensure!(
            run.nexus.role(&hook_target)?.delegates.contains(&returned),
            "The returned target must be an ordinary listed delegate."
        );
        let path = vec![origin, hook_target.clone()];
        let hook_index = run
            .nexus
            .roles
            .iter()
            .position(|role| role.id == hook_target)
            .context("Missing matched Hook target role slot.")?;
        let context = assignment_context(&run, &run.role_nodes[hook_index])?;
        let before = work_node_count(&run)?;
        let denied = dispatch_authorized(
            &run.nexus,
            &run.task,
            &path,
            std::slice::from_ref(&returned),
            &context,
            "research_analyze",
            "Hook ancestry return",
        )
        .unwrap_err();
        ensure!(denied.to_string().contains("ancestor"), "{denied:#}");
        ensure!(
            work_node_count(&run)? == before,
            "Rejected Hook ancestry created work."
        );
    }

    // A real, persisted role path also blocks a return to its ancestor before
    // the existing dispatcher can stage any child.
    let architect_id = run.nexus.id("系统架构师")?.to_owned();
    let performance_id = run.nexus.id("性能专家")?.to_owned();
    let senior_id = run.nexus.id("高级工程师")?.to_owned();
    ensure!(
        run.nexus.role(&architect_id)?.department != run.nexus.role(&performance_id)?.department,
        "Expected the authorized sample edge to cross departments."
    );
    let architect_index = run
        .nexus
        .roles
        .iter()
        .position(|role| role.id == architect_id)
        .context("Missing architecture role slot.")?;
    let architect_node = run.role_nodes[architect_index].clone();
    let (architect_node, architect_input) =
        activate_node(&run, &architect_node, Some(architect_index))?;
    let architect_path = actual_role_path(&run, &architect_node)?;
    let cross_department = vec![performance_id.clone(), senior_id.clone()];
    let architecture_frame = dispatch_authorized(
        &run.nexus,
        &run.task,
        &architect_path,
        &cross_department,
        &architect_input,
        "research_analyze",
        "Architecture cross-department delegation",
    )?;
    run.rt.store.write(|db| {
        super::super::branch::dispatch(
            db,
            &run.task,
            &run.run,
            &architect_input,
            &architecture_frame,
        )?;
        Ok(())
    })?;
    let architecture_children = run
        .rt
        .store
        .read(|db| dag::research_children(db, &architect_node.node_id))?;
    ensure!(
        architecture_children.len() == 2,
        "Expected two scheduled architecture children."
    );
    let performance_child = child_for_role(&run, &architect_node, &performance_id)?;
    let performance_role = run
        .rt
        .store
        .read(|db| crate::workflow::threads::workflow_role(db, &run.task, &performance_child))?
        .context("Missing scheduled performance role.")?;
    ensure!(
        performance_role == performance_id,
        "Existing scheduler omitted the authorized performance expert."
    );

    let before_unauthorized = work_node_count(&run)?;
    let unauthorized_id = run.nexus.id("运维工程师")?.to_owned();
    let denied = dispatch_authorized(
        &run.nexus,
        &run.task,
        &architect_path,
        std::slice::from_ref(&unauthorized_id),
        &architect_input,
        "research_analyze",
        "Pool member outside architecture allowlist",
    )
    .unwrap_err();
    ensure!(
        denied.to_string().contains("no delegation edge"),
        "{denied:#}"
    );
    ensure!(
        work_node_count(&run)? == before_unauthorized,
        "Rejected out-of-scope role created work."
    );

    let senior_node = child_for_role(&run, &architect_node, &senior_id)?;
    let (senior_node, senior_input) = activate_node(&run, &senior_node, None)?;
    let senior_path = actual_role_path(&run, &senior_node)?;
    ensure!(
        senior_path.last() == Some(&senior_id),
        "Persisted senior engineer is not the actual caller."
    );
    let before_cycle = work_node_count(&run)?;
    let denied = dispatch_authorized(
        &run.nexus,
        &run.task,
        &senior_path,
        std::slice::from_ref(&architect_id),
        &senior_input,
        "research_analyze",
        "Ancestor return",
    )
    .unwrap_err();
    ensure!(denied.to_string().contains("ancestor"), "{denied:#}");
    ensure!(
        work_node_count(&run)? == before_cycle,
        "Rejected ancestor return created work."
    );

    Ok(())
}
