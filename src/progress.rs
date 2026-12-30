//! Progress through the scheduler's gates for the current task revision.

use serde::Serialize;
use serde_json::{Map, Value};

use crate::engine::{check_passed, current_receipt, review_matches};
use crate::settings::{Settings, commit_sha};
use crate::store::{Task, TaskMode};
use crate::{nonempty_text, positive_id};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Gate {
    pub id: &'static str,
    pub completed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Stage {
    pub id: &'static str,
    pub completed: usize,
    pub total: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Progress {
    pub completed: usize,
    pub total: usize,
    /// Fraction of currently known work units. New assignments can change the denominator.
    pub percent: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<&'static str>,

    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<Stage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_stage: Option<&'static str>,
    pub gates: Vec<Gate>,
    /// The phase to resume for a blocked task, or its current phase otherwise.
    pub effective_phase: String,
    pub checks_passed: usize,
    /// Registered checks, or the current receipt's checks when its configuration
    /// is unavailable. Zero means neither source supplies a count.
    pub checks_total: usize,
    /// Implementation steps in the scheduler's current budget.
    pub steps: Option<usize>,
    /// Consecutive repairs for the current failure signature.
    pub repairs: Option<usize>,
}

impl Progress {
    pub fn snapshot(&self) -> Value {
        serde_json::json!(self)
    }
}

pub(crate) fn assignment_counts(team: &Value, frame: &str, ideas: &str) -> (usize, usize) {
    let mut done = 0;
    let mut total = 0;
    for (index, job) in crate::array_items(&team[frame]["analysts"]).enumerate() {
        if job["cancelled"] != true {
            total += 1;
            done += usize::from(team[ideas][index].is_object());
        }
    }
    (done, total)
}

fn brainstorming_progress(task: &Task, phase: &str) -> Progress {
    let data = &task.data;
    let delivered =
        task.has_brainstorm_documents() && (task.phase == "done" || current_approval(data));
    let step = data["work_state"]["step"].as_str();
    let (done, total) = if let Some(nodes) = data["work_tree"].as_array().filter(|a| !a.is_empty())
    {
        let mut completed = 0usize;
        let mut active = 0usize;
        for row in nodes {
            let node = &row["node"];
            if node["parent_id"].is_null() || node["work_state"] == "cancelled" {
                continue;
            }
            active += 1;
            if node["work_state"] == "completed" {
                completed += 1;
            }
        }
        (completed, active)
    } else {
        assignment_counts(data, "research_frame", "research_ideas")
    };
    let mut stages = Vec::new();
    let mut add = |id, completed, total| {
        if total > 0 {
            stages.push(Stage {
                id,
                completed,
                total,
            });
        }
    };
    let candidate = &data["brainstorm_candidate"]["contribution"]["result"];
    let draft = candidate.is_object() || delivered;
    let planned = draft || data["research_outline"].is_object() || total > 0;
    add("plan", usize::from(planned), 1);
    add("research", done, total);
    add("draft", usize::from(draft), 1);

    // When a replacement is queued, the previous revision request is retained for
    // context. Its checks do not belong to the new submission.
    let review = &data["brainstorm_review"];
    let reviewed =
        review["status"] == "verified" || (review["status"] == "revise" && step != Some("verify"));
    let documents = candidate["documents"].as_array().map_or_else(
        || task.brainstorm_documents().map_or(0, |files| files.len()),
        Vec::len,
    );
    if candidate.is_object() || review.is_object() {
        let paths = crate::array_items(&review["checks"])
            .filter_map(|c| c["path"].as_str())
            .collect::<std::collections::HashSet<_>>();
        add(
            "verify",
            if reviewed {
                paths.len().min(documents)
            } else {
                0
            },
            documents,
        );
    }
    add("delivery", usize::from(delivered), 1);
    let current_stage = if delivered {
        "delivery"
    } else if data["research_probe"].is_object() {
        "research"
    } else if step == Some("verify") {
        "verify"
    } else if review["status"] == "revise" {
        "revise"
    } else if step == Some("synthesize") {
        "draft"
    } else if planned {
        "research"
    } else {
        "plan"
    };

    let completed: usize = stages.iter().map(|s| s.completed).sum();
    let total: usize = stages.iter().map(|s| s.total).sum();
    Progress {
        completed,
        total,
        percent: Some(if delivered {
            100
        } else {
            completed * 100 / total
        }),
        source: Some(if delivered { "delivery" } else { "work_units" }),

        stages,
        current_stage: Some(current_stage),
        gates: Vec::new(),
        effective_phase: phase.to_owned(),
        checks_passed: 0,
        checks_total: 0,
        steps: None,
        repairs: None,
    }
}

fn check_counts(
    results: Option<&Map<String, Value>>,
    settings: Option<&Settings>,
) -> (usize, usize) {
    if let Some(settings) = settings {
        let passed = settings
            .checks
            .iter()
            .filter(|check| {
                results
                    .and_then(|r| r.get(&check.name))
                    .is_some_and(check_passed)
            })
            .count();
        (passed, settings.checks.len())
    } else if let Some(results) = results {
        (
            results
                .values()
                .filter(|result| check_passed(result))
                .count(),
            results.len(),
        )
    } else {
        (0, 0)
    }
}

impl crate::store::Db<'_> {
    pub(crate) fn document_risks(&self, task: &Task) -> anyhow::Result<Option<String>> {
        let Some(report) = self.delivered_inspection(task)? else {
            return Ok(None);
        };
        let mut risks = Vec::new();
        for (key, label) in [
            ("broken_inbound_count", "外部失效入链"),
            ("broken_link_count", "文档失效链接"),
        ] {
            if let Some(n) = report[key].as_u64().filter(|n| *n > 0) {
                risks.push(format!("{label} {n} 处"));
            }
        }
        if report["inbound_incomplete"].as_str().is_some() || report["inbound_incomplete"] == true {
            risks.push("入链核对不完整".into());
        }
        Ok((!risks.is_empty()).then(|| {
            format!(
                "交付检查  {}。请确认如何处理引用及迁移范围。",
                risks.join("，")
            )
        }))
    }
}

pub(crate) fn confirmed_publication(task: &Task) -> Option<&str> {
    let data = &task.data;
    let grant = &data["brainstorm_decision"]["publication"];
    let publication = &data["brainstorm_publication"];
    let sha = commit_sha(&publication["commit"])?;
    if !current_approval(data)
        || grant["version"] != data["work_version"]
        || grant["digest"] != data["brainstorm_digest"]
        || nonempty_text(&grant["directory"]).is_none()
        || nonempty_text(&grant["branch"]).is_none()
    {
        return None;
    }
    let mut request = publication.clone();
    request.as_object_mut()?.remove("commit");
    (request == *grant).then_some(sha)
}

/// A delivered draft can be read without granting permission to publish it.
pub(crate) fn document_delivery(task: &Task) -> Option<String> {
    let data = &task.data;
    let version = data["work_version"].as_u64()?;
    if task.mode != TaskMode::Brainstorming || !task.has_brainstorm_documents() {
        return None;
    }
    let review = match data["brainstorm_review"]["status"].as_str() {
        Some("verified") => "复核通过",
        Some("revise") => "复核退回",
        _ => "无复核通过记录",
    };
    let approved = current_approval(data);
    let approval = if approved {
        "已批准定稿"
    } else {
        "未批准定稿"
    };
    let mut state = format!("文档已生成 · {review} · {approval}");
    let grant = &data["brainstorm_decision"]["publication"];
    if !approved
        || !grant.is_object()
        || grant["version"] != version
        || grant["digest"] != data["brainstorm_digest"]
    {
        state.push_str(" · 未授权发布");
    } else {
        let branch = nonempty_text(&grant["branch"]).unwrap_or("未记录分支");
        let directory = nonempty_text(&grant["directory"]).unwrap_or("未记录目录");
        if let Some(sha) = confirmed_publication(task) {
            state.push_str(&format!(" · 已推送到任务分支（{}）", &sha[..8]));
        } else {
            state.push_str(" · 已授权，未确认推送");
        }
        state.push_str(&format!("\n授权范围  origin/{branch} · {directory}"));
        if let Some(files) = grant["materials"]
            .as_array()
            .filter(|files| !files.is_empty())
        {
            state.push_str(&format!(" · 附加文件 {} 项", files.len()));
        }
    }
    // Archive approval and branch publication do not mean the project files were
    // written or that the target branch contains the delivery.
    if crate::workspace::current_root_rejection(task) {
        state.push_str(" · 根任务已终止");
    } else if crate::brainstorming::files_applied(task) {
        state.push_str(" · 项目文件已落地");
        if let Some(commit) = data["files_applied"]["commit"].as_str() {
            state.push_str(&format!("（{}）", &commit[..8]));
        }
    } else if data["apply_authorization"]["digest"].is_string()
        && data["apply_authorization"]["digest"] == data["apply_preview"]["digest"]
        && data["apply_authorization"]["version"] == version
        && data["apply_authorization"]["candidate_id"] == data["work_state"]["candidate_id"]
    {
        state.push_str(" · 已授权，待写入任务工作树");
    } else if data["deliverable_intent"]["kind"] == "staged_apply"
        && data["observation"]["apply_preview"]["ready"] == true
        && data["brainstorm_decision"]["action"] != "reject"
    {
        state.push_str(" · 写入预览待确认");
    } else {
        state.push_str(" · 项目文件未落地");
    }
    if crate::brainstorming::merged_delivery(task) {
        state.push_str(" · 已合并");
    } else {
        state.push_str(" · 未合并");
    }
    Some(state)
}

pub(crate) fn current_approval(data: &Value) -> bool {
    let decision = &data["brainstorm_decision"];
    decision["action"] == "approve"
        && decision.get("kind").is_none_or(|kind| kind == "final")
        && data["work_version"].is_u64()
        && decision["version"] == data["work_version"]
        && nonempty_text(&data["brainstorm_digest"]).is_some()
        && decision["digest"] == data["brainstorm_digest"]
        && decision["candidate_id"] == data["work_state"]["candidate_id"]
}

pub fn task_progress(task: &Task, settings: Option<&Settings>) -> Progress {
    let data = &task.data;
    let resume = nonempty_text(&data["block"]["resume"]);
    let phase = task.phase.as_str();
    // External Issue closure preserves any previous block, including its resume phase.
    let stage = match phase {
        "blocked" | "cancelled" => resume.unwrap_or(phase),
        _ => phase,
    };
    if task.mode == TaskMode::Brainstorming {
        return brainstorming_progress(task, if phase == "blocked" { stage } else { phase });
    }

    let pr = positive_id(&data["pr"]);
    let github = matches!(stage, "publish" | "ci")
        || task.source == "github"
        || pr.is_some()
        || nonempty_text(&data["published"]).is_some()
        || nonempty_text(&data["merge_commit"]).is_some()
        || (!task.terminal()
            && task.parent_id.is_none()
            && settings.is_some_and(|s| s.github.is_some()));

    // An archived task keeps the check suite and policy that governed its completion.
    let frozen_policy = nonempty_text(&data["policy"]);
    let check_settings =
        settings.filter(|s| !task.terminal() || frozen_policy == Some(s.policy.as_str()));
    let policy = check_settings.map(|s| s.policy.as_str()).or(frozen_policy);
    let policy_changed = frozen_policy.is_some() && frozen_policy != policy;
    let head = nonempty_text(&data["candidate"]);
    let validation = &data["validation"];
    let current_validation = policy.is_some_and(|p| current_receipt(task, validation, p));

    let plan = !policy_changed
        && match stage {
            "plan" => false,
            "implement" | "experiment" | "check" | "review" | "publish" | "ci" | "done" => true,
            _ => {
                nonempty_text(&data["plan"]).is_some()
                    || (nonempty_text(&data["base"]).is_some() && head.is_some())
            }
        };
    // Repair keeps the rejected SHA (or restores known_good on exhaustion). An
    // unblocked cancellation loses its former phase, so a retained failure alone
    // cannot distinguish that SHA from a newly submitted candidate awaiting checks.
    let prior_repair = matches!(
        data["last_failure"]["kind"].as_str(),
        Some("check" | "review" | "ci")
    );
    let candidate = plan
        && match stage {
            "implement" | "experiment" => false,
            "cancelled" | "blocked" if prior_repair => current_validation,
            _ => head.is_some(),
        };
    let results = validation["checks"]
        .as_object()
        .filter(|_| candidate && stage != "check" && current_validation);
    let (checks_passed, checks_total) = check_counts(results, check_settings);
    let checks = candidate
        && checks_passed > 0
        && checks_passed == checks_total
        && results.is_some_and(|r| r.len() == checks_total);
    let reviewed = checks && stage != "review" && policy.is_some_and(|p| review_matches(task, p));

    let gate = |id, completed| Gate { id, completed };
    let mut gates = vec![
        gate("plan", plan),
        gate("candidate", candidate),
        gate("checks", checks),
        gate("review", reviewed),
    ];
    if github {
        // Only a checked PR head advances publish to ci. A branch publication and
        // a linked PR can both already exist while the PR still shows an older head.
        let observation = &data["observed_merge"];
        let observed_head = pr.is_some_and(|n| observation["pr"] == n)
            && head.is_some_and(|h| observation["head"] == h)
            && commit_sha(&observation["merge"]).is_some();
        let merge = commit_sha(&data["merge_commit"]);
        let delivered = phase == "done"
            && merge.is_some_and(|sha| {
                observation.is_null() || (observed_head && observation["merge"] == sha)
            });
        let pushed = nonempty_text(&data["published"]);
        let published = reviewed
            && head.is_some()
            && head == pushed
            && pr.is_some()
            && (matches!(stage, "ci" | "done") || observed_head);
        gates.extend([
            gate("publish", published),
            gate("merge", published && delivered),
        ]);
    }
    let completed = gates.iter().filter(|g| g.completed).count();
    let total = gates.len();
    let count = |v: &Value| v.as_i64().and_then(|n| usize::try_from(n).ok());
    Progress {
        completed,
        total,
        percent: Some(completed * 100 / total),
        source: None,

        current_stage: None,
        stages: Vec::new(),
        gates,
        effective_phase: if phase == "blocked" { stage } else { phase }.to_owned(),
        checks_passed,
        checks_total,
        steps: count(&data["steps"]),
        repairs: count(&data["repairs"]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{engine::repair, patch, settings::spec_from_text};
    use anyhow::Result;
    use serde_json::json;

    const HEAD: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const MERGE: &str = "cccccccccccccccccccccccccccccccccccccccc";

    fn task(phase: &str, data: Value) -> Task {
        Task {
            id: "task".into(),
            branch: "test/main".into(),
            mode: crate::store::TaskMode::Development,
            parent_id: None,
            spec: json!({}),
            source: "local".into(),
            issue: None,
            issue_digest: None,
            fingerprint: None,
            revision: 1,
            generation: 1,
            phase: phase.into(),
            ready_at: 0,
            data,
            created_at: 0,
        }
    }

    #[test]
    fn delivery_counts_assignments_and_review_receipts() {
        let mut task = task(
            "brainstorm_plan",
            json!({
                "work_state":{"step":"analyze","epoch":1,"stalled":0},"work_version":1,

                "research_frame":{"analysts":[{},{"cancelled":true},{}]},
                "research_ideas":[{"result":{"summary":"已提交"}},null,null]
            }),
        );
        task.mode = TaskMode::Brainstorming;
        let progress = task_progress(&task, None);
        assert_eq!(progress.current_stage, Some("research"));
        assert_eq!((progress.completed, progress.total), (2, 5));
        assert_eq!(progress.percent, Some(40));

        task.data["work_state"]["step"] = json!("synthesize");
        let progress = task_progress(&task, None);
        assert_eq!(progress.current_stage, Some("draft"));
        task.data["work_state"]["step"] = json!("verify");
        task.data["brainstorm_candidate"] = json!({"contribution":{"result":{
            "documents":[{"path":"a.md"},{"path":"b.md"}]}}});
        task.data["brainstorm_review"] = json!({"status":"revise","checks":[{"path":"a.md"}]});
        let progress = task_progress(&task, None);
        assert_eq!(progress.current_stage, Some("verify"));
        assert!(progress.stages.contains(&Stage {
            id: "verify",
            completed: 0,
            total: 2
        }));
        task.data["work_state"]["step"] = json!("overall");
        let progress = task_progress(&task, None);
        assert_eq!(progress.current_stage, Some("revise"));
        assert!(progress.stages.contains(&Stage {
            id: "verify",
            completed: 1,
            total: 2
        }));
    }

    #[test]
    fn document_risks_follow_the_delivered_version_and_digest() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let mut task = db.add_fixture(
                &spec_from_text("Links")?,
                json!({}),
                TaskMode::Brainstorming,
            )?;
            task.data["brainstorm_digest"] = json!("current");
            task.data["work_version"] = json!(2);
            for (version, digest, n) in [(2, "current", 3), (1, "current", 7), (2, "obsolete", 8)] {
                db.event(
                    "work_step",
                    json!({"version":version,"digest":digest,
                    "results":[{"result":{"inspection":{"broken_inbound_count":n}}}]}),
                    Some(&task),
                    None,
                )?;
            }
            assert!(
                db.document_risks(&task)?
                    .unwrap()
                    .contains("外部失效入链 3 处")
            );
            Ok(())
        })
    }

    #[test]
    fn verified_documents_need_matching_approval_grant_and_push() {
        let mut task = task(
            "done",
            json!({
                "work_version":2,"brainstorm_digest":"current",
                "brainstorm_documents":{
                    "proposal.md":"proposal",
                    "loop-manifest.json":json!({"format":1,"base":"base","summary":"s","paths":["proposal.md"],"citations":[]}).to_string()
                },
                "brainstorm_review":{"status":"verified"}
            }),
        );
        task.mode = TaskMode::Brainstorming;
        let grant = json!({"branch":"docs","directory":"guide","version":2,"digest":"current"});
        task.data["brainstorm_publication"] = patch(&grant, json!({"commit":HEAD}));
        let ledger = document_delivery(&task).unwrap();
        assert!(
            ledger.contains("复核通过 · 未批准定稿 · 未授权发布"),
            "{ledger}"
        );
        assert!(
            ledger.contains("项目文件未落地") && ledger.contains("未合并"),
            "{ledger}"
        );
        task.data["brainstorm_decision"] = json!({"kind":"final","action":"approve","version":2,"digest":"current","publication":grant});
        assert!(
            document_delivery(&task)
                .unwrap()
                .contains("已推送到任务分支")
        );
        task.data["brainstorm_publication"]["directory"] = json!("other");
        assert!(document_delivery(&task).unwrap().contains("未确认推送"));
        task.data["work_state"]["candidate_id"] = json!("new-candidate");
        assert!(confirmed_publication(&task).is_none());
        assert!(!current_approval(&task.data));
        task.data["brainstorm_decision"]["candidate_id"] = json!("new-candidate");
        task.data["brainstorm_decision"]["digest"] = json!("stale");
        assert!(document_delivery(&task).unwrap().contains("未批准定稿"));
    }

    fn approval() -> Value {
        let identity = json!({"head":HEAD, "base":BASE, "policy":"frozen", "revision":1});
        let snapshot = crate::workflow::builtin(TaskMode::Development).unwrap();
        let mut ready = task(
            "review",
            json!({
                "agent_workflow": snapshot, "agent_workflow_digest":snapshot["digest"],
                "workspace_lifecycle":2, "base":BASE, "plan":"Update the parser", "policy":"frozen", "candidate":HEAD,
                "checkpoint":HEAD, "steps":3, "repairs":0,
                "validation":patch(&identity, json!({"checks":{"unit":{"exit":0}, "lint":{"exit":0}}}))
            }),
        );
        let (_dir, store) = crate::test_support::store().unwrap();
        ready.data["review"] = store
            .read(|db| {
                crate::engine::review::test_approval(
                    db,
                    &ready,
                    &patch(&identity, json!({"verdict":"approve"})),
                )
            })
            .unwrap();
        ready.data
    }

    fn settings() -> Result<Settings> {
        let dir = tempfile::tempdir()?;
        let mut settings = Settings::from_text(
            "[project]\nallowed_paths=['src/**']\n\
            [checks.unit]\nargv=['true']\n[checks.lint]\nargv=['true']\n\
            [github]\nrepository='test/project'\nbranch='main'\n\
            workflow='.github/workflows/ci.yml'\nrequired_job='unit'\n",
            dir.path(),
        )?;
        settings.policy = "frozen".into();
        Ok(settings)
    }

    fn assert_gates(
        task: &Task,
        settings: Option<&Settings>,
        completed: usize,
        total: usize,
    ) -> Progress {
        let progress = task_progress(task, settings);
        assert_eq!(
            (progress.completed, progress.total, progress.percent),
            (completed, total, Some(completed * 100 / total)),
            "{progress:?}"
        );
        assert_eq!(progress.gates.len(), total);
        for (i, (gate, id)) in progress
            .gates
            .iter()
            .zip(["plan", "candidate", "checks", "review", "publish", "merge"])
            .enumerate()
        {
            assert_eq!((gate.id, gate.completed), (id, i < completed));
        }
        progress
    }

    #[test]
    fn check_review_and_ci_repairs_revoke_the_candidate_even_if_its_sha_survives() -> Result<()> {
        let (_directory, store) = crate::test_support::store()?;
        let mut settings = settings()?;
        settings.github = None;
        settings.retries = 1;
        let spec = spec_from_text("Update the parser")?;
        for (phase, kind, total) in [
            ("check", "check", 4),
            ("review", "review", 4),
            ("ci", "ci", 6),
        ] {
            let (repaired, blocked) = store.write(|db| {
                let queued = db.add_local(&spec, json!({}))?;
                let mut data = patch(&approval(), json!({"known_good":BASE}));
                if phase == "ci" {
                    data = patch(&data, json!({"pr":17, "published":HEAD}));
                }
                let ready = db.test_transition(&queued, phase, "fixture", data, json!({}))?;
                let fail = |t: &Task| {
                    repair(
                        db,
                        t,
                        &settings,
                        json!({"kind":kind}),
                        "failure",
                        None,
                        json!({}),
                    )
                };
                let repaired = fail(&ready)?;
                let blocked = fail(&repaired)?;
                Ok((repaired, blocked))
            })?;
            assert_eq!(
                (repaired.phase.as_str(), &repaired.data["candidate"]),
                ("implement", &json!(HEAD))
            );
            let progress = assert_gates(&repaired, Some(&settings), 1, total);
            assert_eq!(
                (
                    progress.repairs,
                    progress.checks_passed,
                    progress.checks_total
                ),
                (Some(1), 0, 2)
            );
            assert_eq!(
                (blocked.phase.as_str(), &blocked.data["candidate"]),
                ("blocked", &json!(BASE))
            );
            let progress = assert_gates(&blocked, Some(&settings), 1, total);
            assert_eq!(progress.effective_phase, "implement");
            assert_eq!(progress.repairs, Some(2));
            let cancelled = Task {
                phase: "cancelled".into(),
                ..repaired
            };
            assert_eq!(
                assert_gates(&cancelled, None, 1, total).effective_phase,
                "cancelled"
            );
        }
        Ok(())
    }

    #[test]
    fn counts_require_the_current_revision_head_base_policy_and_registered_checks() -> Result<()> {
        let mut settings = settings()?;
        settings.github = None;
        let task = task("publish", approval());
        for (key, old) in [
            ("revision", json!(0)),
            ("head", json!(BASE)),
            ("base", json!(HEAD)),
            ("policy", json!("old")),
        ] {
            let mut stale = task.clone();
            stale.data["validation"][key] = old.clone();
            let progress = assert_gates(&stale, Some(&settings), 2, 6);
            assert_eq!((progress.checks_passed, progress.checks_total), (0, 2));
            let mut stale = task.clone();
            stale.data["review"][key] = old;
            assert_gates(&stale, Some(&settings), 3, 6);
        }
        let mut partial = task.clone();
        for checks in [
            json!({"unit":{"exit":0}}),
            json!({"unit":{"exit":0}, "lint":{"exit":1}}),
            json!({"unit":{"exit":0}, "old":{"exit":0}}),
        ] {
            partial.data["validation"]["checks"] = checks;
            let progress = assert_gates(&partial, Some(&settings), 2, 6);
            assert_eq!((progress.checks_passed, progress.checks_total), (1, 2));
        }
        settings.policy = "reconfigured".into();
        assert_gates(&task, Some(&settings), 0, 6);
        Ok(())
    }

    #[test]
    fn blocking_uses_resume_and_replanning_drops_the_prior_delivery_evidence() {
        let mut paused = task(
            "blocked",
            patch(
                &approval(),
                json!({"pr":17, "published":HEAD, "review":null,
            "block":{"reason":"review_too_large", "resume":"check"}}),
            ),
        );
        let rechecking = assert_gates(&paused, None, 2, 6);
        assert_eq!(rechecking.checks_passed, 0);
        paused.data["block"]["resume"] = json!("review");
        paused.data["review"] = approval()["review"].clone();
        assert_eq!(assert_gates(&paused, None, 3, 6).effective_phase, "review");
        paused.phase = "cancelled".into();
        assert_eq!(
            assert_gates(&paused, None, 3, 6).effective_phase,
            "cancelled"
        );
        let mut revised = task("plan", paused.replan_data(true));
        revised.revision += 1;
        assert_eq!(revised.data["pr"], 17);
        assert_eq!(revised.data["previous_checkpoint"], HEAD);
        let progress = assert_gates(&revised, None, 0, 6);
        assert_eq!((progress.steps, progress.repairs), (None, None));
        revised.phase = "blocked".into();
        revised.data["block"] = json!({"reason":"decision", "resume":"plan"});
        assert_eq!(assert_gates(&revised, None, 0, 6).effective_phase, "plan");
    }

    #[test]
    fn github_requires_a_current_published_pr_and_verified_delivery() {
        let mut task = task(
            "publish",
            patch(&approval(), json!({"pr":17, "published":HEAD})),
        );
        assert_gates(&task, None, 4, 6);
        task.phase = "ci".into();
        task.data["published"] = json!(BASE);
        assert_gates(&task, None, 4, 6);
        task.data["published"] = json!(HEAD);
        assert_gates(&task, None, 5, 6);
        task.phase = "blocked".into();
        task.data["block"] = json!({"reason":"merge_unverified", "resume":"ci"});
        task.data["observed_merge"] = json!({"pr":17, "head":HEAD, "merge":MERGE});
        assert_eq!(assert_gates(&task, None, 5, 6).effective_phase, "ci");
        task.phase = "done".into();
        assert_gates(&task, None, 5, 6);
        task.data["merge_commit"] = json!(BASE);
        assert_gates(&task, None, 5, 6);
        task.data["merge_commit"] = json!(MERGE);
        assert_gates(&task, None, 6, 6);
        task.data["published"] = Value::Null;
        assert_gates(&task, None, 4, 6);
        task.data["published"] = json!(BASE);
        assert_gates(&task, None, 4, 6);
    }

    #[test]
    fn terminal_snapshots_keep_their_delivery_path_and_original_check_suite() -> Result<()> {
        let mut settings = settings()?;
        settings.policy = "new github configuration".into();
        settings.checks.pop();
        assert_gates(&task("plan", json!({})), Some(&settings), 0, 6);
        let archived = task(
            "done",
            patch(
                &approval(),
                json!({"publish_attempt":1, "waiting_since":10}),
            ),
        );
        let historical = assert_gates(&archived, Some(&settings), 4, 4);
        assert_eq!((historical.checks_passed, historical.checks_total), (2, 2));
        let missing = patch(&archived.data, json!({"review":null,"validation":null}));
        assert_gates(&task("done", missing), Some(&settings), 2, 4);
        assert_gates(&task("done", json!({})), None, 1, 4);
        Ok(())
    }
}
