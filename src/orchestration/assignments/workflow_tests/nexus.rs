use super::{dispatch, register};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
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

    entry: String,
}

impl Nexus {
    fn role(&self, id: &str) -> Result<&NexusRole> {
        self.by_id
            .get(id)
            .map(|index| &self.roles[*index])
            .with_context(|| format!("Unknown Nexus test role {id:?}."))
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
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("app/assets/nexus/organization.yaml");
    let mut source = config::organization::load(&path)?;
    assert_eq!(source.entry, "general_manager");
    assert_eq!(source.roles.len(), 18);

    // Exercise delegation alone, without running delivery or tool Hooks.
    source.hooks.clear();
    let mut definition = source.definition();
    let mut roles = Vec::with_capacity(source.roles.len());
    for row in &source.roles {
        let id = crate::string(row, "id")?.to_owned();
        let name = crate::string(row, "name")?.to_owned();
        ensure!(
            !roles.iter().any(|role: &NexusRole| role.name == name),
            "Duplicate Nexus fixture role {name:?}."
        );
        let department = crate::string(row, "department")?.to_owned();
        let delegates: Vec<String> = serde_json::from_value(row["delegates"].clone())?;
        ensure!(delegates.contains(&id), "{} must list itself.", name);
        assert_eq!(row["self_call_limit"], 1, "{id}");

        let role = &mut definition["roles"][&id];
        role.as_object_mut().unwrap().remove("web_search");
        role["tools"]
            .as_object_mut()
            .unwrap()
            .retain(|tool, _| tool == "delegate_task");
        roles.push(NexusRole {
            id,
            name,
            department,
            delegates,
        });
    }
    let snapshot = config::load_text(Path::new("/delegation.json"), &definition.to_string())?;
    let by_id = roles
        .iter()
        .enumerate()
        .map(|(index, role)| (role.id.clone(), index))
        .collect();
    Ok((
        Nexus {
            roles,
            by_id,
            entry: source.entry,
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
    let ops_id = "ops".to_owned();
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

    // Registration persisted the manager's batch. Dispatch each other caller
    // once, then read the reserved nodes back from the committed DAG.
    let mut edges = 0;
    for (index, role) in run.nexus.roles.iter().enumerate() {
        let node = &run.role_nodes[index];
        let ancestors = actual_role_path(&run, node)?;
        assert_eq!(ancestors, [manager_id.as_str(), role.id.as_str()]);
        let registered = &run.task.data["research_frame"]["analysts"][index];
        assert_eq!(registered["delegation"]["thread_id"], node.node_id);
        edges += 1;
        if role.id == manager_id {
            continue;
        }
        let (node, context) = activate_node(&run, node, Some(index))?;
        let frame = dispatch_authorized(
            &run.nexus,
            &run.task,
            &ancestors,
            &role.delegates,
            &context,
            "research_analyze",
            "declared Nexus edge",
        )?;
        run.rt.store.write(|db| {
            super::super::branch::dispatch(db, &run.task, &run.run, &context, &frame)?;
            Ok(())
        })?;
        edges += run.rt.store.read(|db| {
            let children = dag::research_children(db, &node.node_id)?;
            assert_eq!(children.len(), role.delegates.len(), "{}", role.name);
            for job in crate::array_items(&frame["analysts"]) {
                let id = crate::string(&job["delegation"], "thread_id")?;
                let child = children
                    .iter()
                    .find(|child| child.node_id == id)
                    .with_context(|| format!("Missing child {id} for {}.", role.name))?;
                let target = crate::workflow::threads::workflow_role(db, &run.task, child)?;
                assert_eq!(target.as_deref(), Some(crate::string(job, "role")?));
            }
            Ok(children.len())
        })?;
    }
    assert_eq!(edges, 74);

    // The Hook matcher and runner are covered by their own tests. Here the
    // already-matched Hook target is supplied only as test ancestry, and the
    // normal downstream delegate must not return to the original caller.
    for (origin, hook_target) in [("product", "strategy"), ("analyst", "critic")] {
        let returned = origin.to_owned();
        let origin = origin.to_owned();
        let hook_target = hook_target.to_owned();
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
    let architect_id = "architect".to_owned();
    let performance_id = "performance".to_owned();
    let senior_id = "senior".to_owned();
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
    let architect_node = &run.role_nodes[architect_index];
    let architect_input = assignment_context(&run, architect_node)?;
    let architect_path = actual_role_path(&run, architect_node)?;
    child_for_role(&run, architect_node, &performance_id)?;

    let before_unauthorized = work_node_count(&run)?;
    let unauthorized_id = "ops".to_owned();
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

    let senior_node = child_for_role(&run, architect_node, &senior_id)?;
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
