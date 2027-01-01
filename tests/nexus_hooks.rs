use std::fs;

use anyhow::Result;
use orbita::{
    store::TaskMode,
    workflow::{self, config, hooks},
};
use serde_json::{Map, Value, json};

const NEXUS: &str = include_str!("../app/assets/nexus.json");

fn nexus() -> Value {
    serde_json::from_str(NEXUS).expect("shared Nexus data must be valid JSON")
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

fn role_id(nexus: &Value, name: &str) -> String {
    let roles = nexus["roles"].as_array().expect("roles array");
    let index = roles
        .iter()
        .position(|role| role["name"] == name)
        .unwrap_or_else(|| panic!("missing Nexus role {name}"));
    format!("nexus_role_{index}")
}

fn handler(nexus: &Value, hook: &Value) -> String {
    match hook["name"].as_str().expect("Hook name") {
        "资料溯源" => "collect_citations".into(),
        "自动化检查" => "run_checks".into(),
        "后续任务建议" => "offer_handoff".into(),
        _ => format!(
            "agent:{}",
            role_id(nexus, hook["target"].as_str().expect("agent Hook target"))
        ),
    }
}

fn native_declaration(nexus: &Value, hook: &Value) -> Value {
    let name = hook["name"].as_str().expect("Hook name");
    let event = hook["event"].as_str().expect("Hook event");
    let mut declaration = json!({
        "name": name,
        "handler": handler(nexus, hook)
    });
    if hook["mode"] == "async" {
        declaration["async"] = json!(true);
    }

    match name {
        "疑难任务预审" => {
            declaration["tool"] = json!("delegate_task");
            // Nexus.target names the Hook action role. The core target field
            // instead filters the delegate_task call described by condition.
            declaration["target"] = json!(role_id(nexus, "高级工程师"));
        }
        "工具异常调查" | "性能异常调查" => {
            declaration["tool"] = json!("bash");
            declaration["prompt"] =
                json!("Investigate the failed bash invocation and report its cause.");
            declaration["matcher"] = json!({
                "mode":"all",
                "conditions":[{"field":"outcome.status","op":"equals","value":"failed"}]
            });
        }
        _ => assert!(!matches!(event, "before_tool" | "after_tool")),
    }
    declaration
}

fn native_definition(nexus: &Value, code_delivery: bool) -> Value {
    // Test-only projection into the real workflow schema; this does not start a Runtime or model.
    let mut roles = Map::new();
    for role in nexus["roles"].as_array().expect("roles array") {
        let name = role["name"].as_str().expect("role name");
        let mut native = json!({
            "name": name,
            "description": role["description"],
            "prompt":"Perform the assigned task and return evidence for the result.",
            "hooks":{}
        });
        if name == "研究员" {
            native["web_search"] = json!(true);
        }
        let mut tools = Map::new();
        if name == "总经理" {
            tools.insert("delegate_task".into(), json!(""));
        }
        if matches!(name, "运维工程师" | "测试工程师") {
            tools.insert("bash".into(), json!(""));
        }
        if !tools.is_empty() {
            native["tools"] = Value::Object(tools);
        }
        roles.insert(role_id(nexus, name), native);
    }

    let entry = role_id(nexus, "总经理");
    let mut definition = json!({
        "name":"Nexus Hook contract",
        "entry":entry,
        "roles":roles,
        "hooks":{}
    });
    for hook in nexus["hooks"].as_array().expect("hooks array") {
        if hook["name"] == "自动化检查" && !code_delivery {
            continue;
        }
        let owner = hook["owner"].as_str().expect("Hook owner");
        let event = hook["event"].as_str().expect("Hook event");
        let scope = if owner == "全局" {
            &mut definition["hooks"]
        } else {
            let owner_id = role_id(nexus, owner);
            &mut definition["roles"][&owner_id]["hooks"]
        };
        if scope.get(event).is_none() {
            scope[event] = json!([]);
        }
        scope[event]
            .as_array_mut()
            .expect("Hook event array")
            .push(native_declaration(nexus, hook));
    }
    definition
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
fn shared_asset_contains_the_exact_twelve_hook_contracts() {
    let nexus = nexus();
    assert_eq!(nexus["name"], "Nexus · 通用智能组织");
    assert_eq!(nexus["roles"].as_array().map(Vec::len), Some(18));
    assert_eq!(nexus["hooks"], expected_hooks());
    assert_eq!(
        nexus["hook_rules"],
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
    for hook in nexus["hooks"].as_array().expect("Hook array") {
        let owner = hook["owner"].as_str().expect("Hook owner");
        assert!(
            owner == "全局"
                || nexus["roles"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|role| role["name"] == owner)
        );
        if let Some(target) = hook["target"].as_str() {
            assert!(
                nexus["roles"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|role| role["name"] == target)
            );
        }
    }
}

#[test]
fn native_after_agent_dispatch_keeps_sync_order_and_document_delivery_omits_checks() -> Result<()> {
    let nexus = nexus();
    let code = load_native(&native_definition(&nexus, true))?;
    let document = load_native(&native_definition(&nexus, false))?;
    assert_eq!(workflow::delivery_mode(&code)?, TaskMode::Development);
    assert_eq!(workflow::delivery_mode(&document)?, TaskMode::Brainstorming);

    let manager = role_id(&nexus, "总经理");
    let reviewer = format!("agent:{}", role_id(&nexus, "独立审查员"));
    let code_preview = hooks::preview(&code, &manager, "after_agent", None, "candidate")?;
    let code_steps = code_preview["steps"].as_array().expect("code Hook steps");
    assert_eq!(code_steps.len(), 2);
    assert_eq!(code_steps[0]["handler"], "run_checks");
    assert_eq!(code_steps[1]["handler"], reviewer);
    assert!(
        code_steps.iter().all(|step| {
            step["matched"] == true && step["async"] == false && step["wait"] == true
        })
    );

    let document_preview = hooks::preview(&document, &manager, "after_agent", None, "candidate")?;
    let document_steps = document_preview["steps"]
        .as_array()
        .expect("document Hook steps");
    assert_eq!(document_steps.len(), 1);
    assert_eq!(document_steps[0]["handler"], reviewer);
    assert_eq!(document_steps[0]["wait"], true);

    for hook in nexus["hooks"]
        .as_array()
        .expect("Hook array")
        .iter()
        .filter(|hook| hook["event"] == "after_agent" && hook["owner"] != "总经理")
    {
        let owner = role_id(&nexus, hook["owner"].as_str().expect("Hook owner"));
        let expected_handler = handler(&nexus, hook);
        let preview = hooks::preview(&code, &owner, "after_agent", None, "candidate")?;
        assert_eq!(preview["steps"].as_array().map(Vec::len), Some(1));
        assert_eq!(preview["steps"][0]["handler"], expected_handler);
        assert_eq!(preview["steps"][0]["async"], false);
        assert_eq!(preview["steps"][0]["wait"], true);

        let boundary = event(&owner, "after_agent", None, "candidate", &[]);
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

    let boundary = event(&manager, "after_agent", None, "candidate", &[]);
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
    let nexus = nexus();
    let native = native_definition(&nexus, true);
    let definition = load_native(&native)?;

    let manager = role_id(&nexus, "总经理");
    let senior = role_id(&nexus, "高级工程师");
    let engineer = role_id(&nexus, "系统架构师");
    let target_view = hooks::preview_with_context(
        &definition,
        &manager,
        "before_tool",
        Some("delegate_task"),
        Some(&senior),
        "running",
        &json!({"tool_args":{"role":senior}}),
    )?;
    assert_eq!(target_view["matched"], true);
    assert_eq!(
        target_view["steps"][0]["handler"],
        format!("agent:{engineer}")
    );
    assert_eq!(target_view["steps"][0]["async"], false);
    assert_eq!(target_view["steps"][0]["wait"], true);

    let wrong_target = role_id(&nexus, "测试工程师");
    let wrong_target_view = hooks::preview_with_context(
        &definition,
        &manager,
        "before_tool",
        Some("delegate_task"),
        Some(&wrong_target),
        "running",
        &json!({"tool_args":{"role":wrong_target}}),
    )?;
    assert_eq!(wrong_target_view["matched"], false);
    assert_eq!(wrong_target_view["steps"][0]["matched"], false);

    let no_target_evidence = event(
        &manager,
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

    // This boundary checks native event matching and async scheduling only.
    // Dispatching the matcher requires lifecycle host evidence; no agent job is started here.
    for (name, expected_handler) in [
        (
            "运维工程师",
            format!("agent:{}", role_id(&nexus, "运维工程师")),
        ),
        (
            "测试工程师",
            format!("agent:{}", role_id(&nexus, "性能专家")),
        ),
    ] {
        let owner = role_id(&nexus, name);
        let failed = hooks::preview_with_context(
            &definition,
            &owner,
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
                &owner,
                "after_tool",
                tool,
                None,
                status,
                &json!({}),
            )?;
            assert_eq!(miss["matched"], false, "{name}: {tool:?} {status}");
        }
    }

    let mut unavailable_tool = native.clone();
    assert!(
        unavailable_tool["roles"][&manager]["tools"]
            .as_object_mut()
            .expect("manager tool map")
            .remove("delegate_task")
            .is_some()
    );
    assert!(load_native(&unavailable_tool).is_err());
    let mut unavailable_bash = native;
    let ops = role_id(&nexus, "运维工程师");
    assert!(
        unavailable_bash["roles"][&ops]["tools"]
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
    let nexus = nexus();
    let definition = load_native(&native_definition(&nexus, true))?;
    let manager = role_id(&nexus, "总经理");
    let completed = hooks::preview(&definition, &manager, "after_workflow", None, "completed")?;
    assert_eq!(completed["matched"], true);
    assert_eq!(completed["steps"][0]["handler"], "offer_handoff");
    assert_eq!(completed["steps"][0]["async"], false);
    assert_eq!(completed["steps"][0]["wait"], true);
    for status in ["failed", "cancelled"] {
        assert_eq!(
            hooks::preview(&definition, &manager, "after_workflow", None, status)?["matched"],
            false
        );
    }
    let boundary = event(&manager, "after_workflow", None, "completed", &[]);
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
    let analyst = role_id(&nexus, "数据分析师");
    let boundary = event(&analyst, "after_agent", None, "candidate", &[]);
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
    let nexus = nexus();
    let mut native = native_definition(&nexus, true);
    let manager = role_id(&nexus, "总经理");
    native["roles"][&manager]["hooks"]["before_tool"][0]["tool"] = json!("bash");
    assert!(load_native(&native).is_err());
    Ok(())
}
