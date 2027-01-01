use std::{fs, path::Path};

use anyhow::Result;
use orbita::{
    store::TaskMode,
    workflow::{self, config, hooks},
};
use serde_json::{Map, Value, json};

fn nexus_path() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/app/assets/nexus/organization.yaml"
    ))
}

fn expected_hooks() -> Value {
    json!([
        {
            "name":"资料溯源", "owner":"研究员", "event":"after_agent",
            "condition":"研究任务完成", "action":"collect_citations，核验资料出处",
            "target":null, "mode":"sync"
        },
        {
            "name":"数据核验", "owner":"数据分析师", "event":"after_agent",
            "condition":"分析结果完成", "action":"调遣批判性顾问检查假设与结论",
            "target":"批判性顾问", "mode":"sync"
        },
        {
            "name":"需求审查", "owner":"产品经理", "event":"after_agent",
            "condition":"产品方案完成", "action":"调遣战略顾问评估产品价值",
            "target":"战略顾问", "mode":"sync"
        },
        {
            "name":"架构审查", "owner":"系统架构师", "event":"after_agent",
            "condition":"架构方案完成", "action":"调遣安全专家检查系统边界",
            "target":"安全专家", "mode":"sync"
        },
        {
            "name":"开发验收", "owner":"软件工程师", "event":"after_agent",
            "condition":"开发任务完成", "action":"调遣测试工程师验证实现",
            "target":"测试工程师", "mode":"sync"
        },
        {
            "name":"疑难任务预审", "owner":"总经理", "event":"before_tool",
            "condition":"delegate_task，目标为高级工程师",
            "action":"调遣系统架构师检查任务边界",
            "target":"系统架构师", "mode":"sync"
        },
        {
            "name":"工具异常调查", "owner":"运维工程师", "event":"after_tool",
            "condition":"bash 执行失败", "action":"调遣自身的独立实例调查失败原因",
            "target":"运维工程师", "mode":"async"
        },
        {
            "name":"性能异常调查", "owner":"测试工程师", "event":"after_tool",
            "condition":"bash 执行失败", "action":"调遣性能专家检查资源与性能问题",
            "target":"性能专家", "mode":"async"
        },
        {
            "name":"交付一致性检查", "owner":"集成工程师", "event":"after_agent",
            "condition":"集成任务完成", "action":"调遣测试工程师检查模块一致性",
            "target":"测试工程师", "mode":"sync"
        },
        {
            "name":"自动化检查", "owner":"总经理", "event":"after_agent",
            "condition":"正式代码交付", "action":"执行 run_checks", "target":null,
            "mode":"sync"
        },
        {
            "name":"独立终审", "owner":"总经理", "event":"after_agent",
            "condition":"正式成果交付", "action":"调遣独立审查员进行最终验收",
            "target":"独立审查员", "mode":"sync"
        },
        {
            "name":"后续任务建议", "owner":"全局", "event":"after_workflow",
            "condition":"任务成功结束", "action":"offer_handoff，提供后续任务交接入口",
            "target":null, "mode":"sync"
        }
    ])
}

fn load_native(definition: &Value) -> Result<Value> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("nexus-workflow.json");
    fs::write(&path, serde_json::to_vec(definition)?)?;
    let snapshot = config::load(&path)?;
    Ok(config::definition(&snapshot)?.clone())
}

fn event<'a>(
    role: &'a str,
    event: &'a str,
    tool: Option<&'a str>,
    status: &'a str,
    chain: &'a [String],
) -> hooks::Event<'a> {
    hooks::Event {
        role,
        event,
        tool,
        source: "nexus-test-source",
        version: "nexus-test-version",
        status,
        chain,
    }
}

#[test]
fn shared_asset_contains_the_exact_twelve_hook_contracts() -> Result<()> {
    let nexus = config::organization::load(nexus_path())?;
    assert_eq!(nexus.name, "Nexus · 通用智能组织");
    assert_eq!(nexus.entry, "general_manager");
    assert_eq!(nexus.roles.len(), 18);
    assert_eq!(nexus.hooks.len(), 12);
    let role_name = |id: &str| {
        nexus
            .roles
            .iter()
            .find(|role| role["id"] == id)
            .unwrap_or_else(|| panic!("Unknown Nexus role {id}"))["name"]
            .as_str()
            .unwrap()
    };
    let contracts: Vec<_> = nexus
        .hooks
        .iter()
        .map(|hook| {
            // The action role comes from the handler. The tool target filters delegation.
            let handler = hook["handler"].as_str().unwrap();
            let target = handler.strip_prefix("agent:").map(role_name);
            json!({
                "name": hook["name"],
                "owner": hook["owner"].as_str().map_or("全局", role_name),
                "event": hook["event"],
                "condition": hook["condition"],
                "action": hook["action"],
                "target": target,
                "mode": if hook["async"] == true { "async" } else { "sync" }
            })
        })
        .collect();
    assert_eq!(Value::Array(contracts), expected_hooks());
    assert_eq!(
        json!(nexus.hook_rules),
        json!([
            "Hook 基于角色生命周期、工具调用与任务事件触发。",
            "同步 Hook 必须等待执行结果，异步 Hook 不阻塞原任务。",
            "Hook 可根据目标角色、工具名称和执行状态设置匹配条件。",
            "Hook 可以调遣其他角色，也可以调遣当前角色的独立实例。",
            "Hook 不扩大角色权限，也不得无限递归。",
            "正式代码交付中，自动化检查必须位于独立终审之前。",
            "正式文档交付无需配置 run_checks。"
        ])
    );
    Ok(())
}

#[test]
fn native_after_agent_dispatch_keeps_sync_order_and_document_delivery_omits_checks() -> Result<()> {
    let nexus = config::organization::load(nexus_path())?;
    let snapshot = config::load(nexus_path())?;
    let code = config::definition(&snapshot)?.clone();
    let manager = nexus.entry.as_str();
    let mut document = nexus.definition();
    document["roles"][manager]["hooks"]["after_agent"]
        .as_array_mut()
        .unwrap()
        .retain(|hook| hook["handler"] != "run_checks");
    let document = load_native(&document)?;
    assert_eq!(workflow::delivery_mode(&code)?, TaskMode::Development);
    assert_eq!(workflow::delivery_mode(&document)?, TaskMode::Brainstorming);

    let reviewer = "agent:independent_reviewer".to_owned();
    let code_preview = hooks::preview(&code, manager, "after_agent", None, "candidate")?;
    let code_steps = code_preview["steps"].as_array().expect("code Hook steps");
    assert_eq!(code_steps.len(), 2);
    assert_eq!(code_steps[0]["handler"], "run_checks");
    assert_eq!(code_steps[1]["handler"], reviewer);
    assert!(
        code_steps.iter().all(|step| {
            step["matched"] == true && step["async"] == false && step["wait"] == true
        })
    );

    let document_preview = hooks::preview(&document, manager, "after_agent", None, "candidate")?;
    let document_steps = document_preview["steps"]
        .as_array()
        .expect("document Hook steps");
    assert_eq!(document_steps.len(), 1);
    assert_eq!(document_steps[0]["handler"], reviewer);
    assert_eq!(document_steps[0]["wait"], true);

    for hook in nexus
        .hooks
        .iter()
        .filter(|hook| hook["event"] == "after_agent" && hook["owner"] != manager)
    {
        let owner = hook["owner"].as_str().unwrap();
        let expected_handler = hook["handler"].as_str().unwrap();
        if owner == "researcher" {
            assert_eq!(expected_handler, "collect_citations");
        }
        let preview = hooks::preview(&code, owner, "after_agent", None, "candidate")?;
        assert_eq!(preview["steps"].as_array().map(Vec::len), Some(1));
        assert_eq!(preview["steps"][0]["handler"], expected_handler);
        assert_eq!(preview["steps"][0]["async"], false);
        assert_eq!(preview["steps"][0]["wait"], true);

        let boundary = event(owner, "after_agent", None, "candidate", &[]);
        let mut calls = Vec::new();
        assert_eq!(
            hooks::dispatch(&code, &boundary, &mut Map::new(), |call| {
                calls.push(call.handler.to_owned());
                Ok(hooks::Reply::Checked(json!({"passed":true})))
            })?,
            hooks::Outcome::Continue
        );
        assert_eq!(calls, vec![expected_handler]);
    }

    let boundary = event(manager, "after_agent", None, "candidate", &[]);
    let mut calls = Vec::new();
    assert_eq!(
        hooks::dispatch(&code, &boundary, &mut Map::new(), |call| {
            calls.push((call.handler.to_owned(), call.asynchronous));
            Ok(hooks::Reply::Checked(json!({"passed":true})))
        })?,
        hooks::Outcome::Continue
    );
    assert_eq!(
        calls,
        vec![("run_checks".to_owned(), false), (reviewer, false)]
    );

    let mut blocked_calls = Vec::new();
    assert_eq!(
        hooks::dispatch(&code, &boundary, &mut Map::new(), |call| {
            blocked_calls.push(call.handler.to_owned());
            Ok(hooks::Reply::Waiting)
        })?,
        hooks::Outcome::Waiting
    );
    assert_eq!(blocked_calls, vec!["run_checks".to_owned()]);

    Ok(())
}

#[test]
fn tool_hooks_match_exact_tool_target_and_failed_status_without_expanding_tools() -> Result<()> {
    let nexus = config::organization::load(nexus_path())?;
    let native = nexus.definition();
    let definition = load_native(&native)?;

    let manager = nexus.entry.as_str();
    let senior = "senior";
    let target_view = hooks::preview_with_context(
        &definition,
        manager,
        "before_tool",
        Some("delegate_task"),
        Some(senior),
        "running",
        &json!({"tool_args":{"role":senior}}),
    )?;
    assert_eq!(target_view["matched"], true);
    assert_eq!(target_view["steps"][0]["handler"], "agent:architect");
    assert_eq!(target_view["steps"][0]["async"], false);
    assert_eq!(target_view["steps"][0]["wait"], true);

    let wrong_target = "tester";
    let wrong_target_view = hooks::preview_with_context(
        &definition,
        manager,
        "before_tool",
        Some("delegate_task"),
        Some(wrong_target),
        "running",
        &json!({"tool_args":{"role":wrong_target}}),
    )?;
    assert_eq!(wrong_target_view["matched"], false);
    assert_eq!(wrong_target_view["steps"][0]["matched"], false);

    let no_target_evidence = event(
        manager,
        "before_tool",
        Some("delegate_task"),
        "running",
        &[],
    );
    let mut calls = Vec::new();
    assert_eq!(
        hooks::dispatch(&definition, &no_target_evidence, &mut Map::new(), |call| {
            calls.push(call.handler.to_owned());
            Ok(hooks::Reply::Checked(json!({"passed":true})))
        })?,
        hooks::Outcome::Continue
    );
    assert!(calls.is_empty());

    // Preview checks matching and wait policy only. The runner rejects the
    // matched Ops self-hook before starting an agent (see hooks/action_tests.rs).
    for (owner, expected_handler) in [("ops", "agent:ops"), ("tester", "agent:performance")] {
        let failed = hooks::preview_with_context(
            &definition,
            owner,
            "after_tool",
            Some("bash"),
            None,
            "failed",
            &json!({}),
        )?;
        assert_eq!(failed["matched"], true);
        assert_eq!(failed["steps"][0]["handler"], expected_handler);
        assert_eq!(failed["steps"][0]["async"], true);
        assert_eq!(failed["steps"][0]["wait"], false);

        for (tool, status) in [
            (Some("bash"), "succeeded"),
            (Some("bash"), "cancelled"),
            (Some("write"), "failed"),
        ] {
            let miss = hooks::preview_with_context(
                &definition,
                owner,
                "after_tool",
                tool,
                None,
                status,
                &json!({}),
            )?;
            assert_eq!(miss["matched"], false, "{owner}: {tool:?} {status}");
        }
    }

    let mut unavailable_tool = native.clone();
    assert!(
        unavailable_tool["roles"][manager]["tools"]
            .as_object_mut()
            .expect("manager tool map")
            .remove("delegate_task")
            .is_some()
    );
    assert!(load_native(&unavailable_tool).is_err());
    let mut unavailable_bash = native;
    let ops = "ops";
    assert!(
        unavailable_bash["roles"][ops]["tools"]
            .as_object_mut()
            .expect("operator tool map")
            .remove("bash")
            .is_some()
    );
    assert!(load_native(&unavailable_bash).is_err());

    Ok(())
}

#[test]
fn global_handoff_requires_success_and_generic_hook_runner_rejects_reentry() -> Result<()> {
    let nexus = config::organization::load(nexus_path())?;
    let definition = load_native(&nexus.definition())?;
    let manager = nexus.entry.as_str();
    let completed = hooks::preview(&definition, manager, "after_workflow", None, "completed")?;
    assert_eq!(completed["matched"], true);
    assert_eq!(completed["steps"][0]["handler"], "offer_handoff");
    assert_eq!(completed["steps"][0]["async"], false);
    assert_eq!(completed["steps"][0]["wait"], true);
    for status in ["failed", "cancelled"] {
        assert_eq!(
            hooks::preview(&definition, manager, "after_workflow", None, status)?["matched"],
            false
        );
    }
    let boundary = event(manager, "after_workflow", None, "completed", &[]);
    let mut handoffs = Vec::new();
    assert_eq!(
        hooks::dispatch(&definition, &boundary, &mut Map::new(), |call| {
            handoffs.push(call.handler.to_owned());
            Ok(hooks::Reply::Checked(json!({"passed":true})))
        })?,
        hooks::Outcome::Continue
    );
    assert_eq!(handoffs, vec!["offer_handoff".to_owned()]);

    // A separate native Hook event exercises the runner's recursion guard.
    let analyst = "analyst";
    let boundary = event(analyst, "after_agent", None, "candidate", &[]);
    let mut nested_error = None;
    let outcome = hooks::dispatch(&definition, &boundary, &mut Map::new(), |call| {
        let nested_boundary = hooks::Event {
            chain: &call.chain,
            ..boundary
        };
        let nested = hooks::dispatch(&definition, &nested_boundary, &mut Map::new(), |_| {
            panic!("recursive Hook must not reach its external callback")
        });
        nested_error = Some(
            nested
                .expect_err("recursive Hook should be rejected")
                .to_string(),
        );
        Ok(hooks::Reply::Checked(json!({"passed":true})))
    })?;
    assert_eq!(outcome, hooks::Outcome::Continue);
    assert!(
        nested_error
            .as_deref()
            .is_some_and(|error| error.contains("Recursive hook"))
    );
    Ok(())
}

#[test]
fn native_tool_target_validation_rejects_a_non_delegate_hook() -> Result<()> {
    let nexus = config::organization::load(nexus_path())?;
    let mut native = nexus.definition();
    let manager = nexus.entry.as_str();
    native["roles"][manager]["tools"]["bash"] = json!("");
    load_native(&native)?;
    native["roles"][manager]["hooks"]["before_tool"][0]["tool"] = json!("bash");
    assert!(load_native(&native).is_err());
    Ok(())
}
