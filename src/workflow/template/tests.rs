use super::*;
use crate::workflow::{
    delivery_mode,
    library::{HookAction, Shelf, Tool},
    validate_for_task,
};

#[test]
fn drafts_assign_ids_and_mix_existing_and_missing_members() -> Result<()> {
    let new =
        json!({"name":"原话核对员","description":"找出遗漏","prompt":"比对逐字稿。","tools":[]});
    let mut shelf = Shelf::default();
    let Proposal::Role(single) = proposal(Kind::Role, &new.to_string(), &shelf)? else {
        panic!()
    };
    assert_eq!(single.name, "原话核对员");
    assert!(single.tools.is_empty() && single.hooks.is_empty());
    let team = |members: Value| {
        json!({"name":"访谈小组","description":"独立核对","members":members}).to_string()
    };
    let Proposal::Team(first, created) = proposal(Kind::Team, &team(json!([new])), &shelf)? else {
        panic!()
    };
    assert_eq!(first.members, [created[0].id.clone()]);
    assert!(shelf.roles.is_empty());
    shelf.roles = created;
    let id = &first.members[0];
    let Proposal::Team(second, added) = proposal(
        Kind::Team,
        &team(json!([id,{"name":"整理","description":"分组","prompt":"整理材料。","tools":[]}])),
        &shelf,
    )?
    else {
        panic!()
    };
    assert_eq!(added.len(), 1);
    assert_eq!(second.members, [id.clone(), added[0].id.clone()]);
    for invalid in [json!([]), json!([id, id]), json!(["unknown"])] {
        assert!(proposal(Kind::Team, &team(invalid), &shelf).is_err());
    }
    for (field, value) in [
        ("model", json!("other")),
        ("id", json!(id)),
        ("tools", json!(["bash"])),
        ("hooks", json!(["notify"])),
    ] {
        let mut invalid = new.clone();
        invalid[field] = value;
        assert!(proposal(Kind::Role, &invalid.to_string(), &shelf).is_err());
    }
    Ok(())
}

#[test]
fn hooks_require_real_references_and_cannot_activate_shortcuts() -> Result<()> {
    let mut shelf = Shelf::default();
    let sample = r#"{"name":"核对","action":{"kind":"workflow","event":"after_agent","rule":{"handler":"sample","prompt":"核对原话。"}}}"#;
    proposal(Kind::Hook, sample, &shelf)?;
    let mut notify = json!({"name":"通知","action":{"kind":"workflow","event":"after_tool","rule":{"handler":"tool:notify_local","tool":"bash","async":true,"recipient":"local"}}});
    proposal(Kind::Hook, &notify.to_string(), &shelf)?;
    notify["action"]["rule"]["message"] = json!("unexpected");
    assert!(proposal(Kind::Hook, &notify.to_string(), &shelf).is_err());
    for invalid in [
        sample.replace("after_agent", "before_workflow"),
        sample.replace("\"handler\"", "\"handler\":\"other\",\"handler\""),
        sample.replace("核对原话。", "../private.md"),
    ] {
        assert!(proposal(Kind::Hook, &invalid, &shelf).is_err());
    }
    let mut hook = json!({"name":"建议","action":{"kind":"composer","role":"peer","note":true,"prompt":"列出问题。"}});
    assert!(proposal(Kind::Hook, &hook.to_string(), &shelf).is_err());
    shelf.roles.push(Role {
        id: "peer".into(),
        name: "同伴".into(),
        prompt: "提问。".into(),
        ..Role::default()
    });
    let prompt = design_prompt(Kind::Hook, "Ask the peer after writing a file.", &shelf)?;
    let data: Value = serde_json::from_str(prompt.lines().last().unwrap())?;
    for event in ["before_tool", "after_tool"] {
        let tools = data["triggers"][event].as_array().unwrap();
        assert!(tools.contains(&json!("write")));
        assert!(!tools.contains(&json!("update_plan")));
    }
    let mut automation = json!({"name":"Ask peer", "action":{"kind":"workflow","event":"after_tool","rule":{
        "tool":"write", "async":true,"handler":"agent:peer", "prompt":"Check the file.",
        "matcher":{"mode":"all","conditions":[{"field":"input.path","op":"equals","value":"report.md"}]}
    }}});
    let Proposal::Hook(question) = proposal(Kind::Hook, &automation.to_string(), &shelf)? else {
        panic!()
    };
    assert!(
        matches!(question.action, HookAction::Workflow {event,rule} if event=="after_tool" && rule==automation["action"]["rule"])
    );
    automation["action"]["rule"] = json!({"tool":"write","async":true,"handler":"tool:thread_send","recipient":"peer","message":"Review the report."});
    proposal(Kind::Hook, &automation.to_string(), &shelf)?;
    automation["action"]["rule"]["recipient"] = json!("missing");
    assert!(proposal(Kind::Hook, &automation.to_string(), &shelf).is_err());
    let Proposal::Hook(result) = proposal(Kind::Hook, &hook.to_string(), &shelf)? else {
        panic!()
    };
    assert!(
        matches!(result.action, HookAction::Composer { enabled: false, note: true, shortcut, .. } if shortcut.is_empty())
    );
    hook["action"]["enabled"] = json!(true);
    assert!(proposal(Kind::Hook, &hook.to_string(), &shelf).is_err());
    Ok(())
}

#[test]
fn generated_hook_routes_require_manual_selection_but_saved_routes_survive() -> Result<()> {
    let mut shelf = Shelf::default();
    let question = json!({"handler":"agent:peer","async":true,"prompt":"Check the claim."});
    shelf.roles.push(Role {
        id: "peer".into(),
        name: "核对".into(),
        prompt: "核对原话。".into(),
        ..Role::default()
    });
    let draft = json!({
        "name":"核对", "entry":"lead",
        "roles":{
            "lead":{"prompt":"整理原话。", "tools":{"read":""}, "hooks":{
                "after_tool":[{"handler":"agent:peer","async":true,"prompt":"Check the claim.","tool":"read"}],
                "after_agent":[{"handler":"agent:peer"}]
            }},
            "peer":{"prompt":"@library"}
        },
        "hooks":{"after_workflow":[question]}
    });
    let mut hook = json!({"name":"核验","action":{"kind":"workflow","event":"after_workflow","rule":question}});
    proposal(Kind::Workflow, &draft.to_string(), &shelf)?;
    proposal(Kind::Hook, &hook.to_string(), &shelf)?;
    for (field, value) in [
        ("model", json!("other/provider")),
        ("thinking", json!("high")),
    ] {
        for path in ["/hooks/after_workflow/0", "/roles/lead/hooks/after_tool/0"] {
            let mut changed = draft.clone();
            changed.pointer_mut(path).unwrap()[field] = value.clone();
            let mut expanded = changed.clone();
            expanded["roles"]["peer"]["prompt"] = json!(shelf.roles[0].prompt);
            parse(&expanded.to_string())?;
            assert!(proposal(Kind::Workflow, &changed.to_string(), &shelf).is_err());
        }
        hook["action"]["rule"][field] = value;
        assert!(proposal(Kind::Hook, &hook.to_string(), &shelf).is_err());
    }
    let saved = hook["action"]["rule"].clone();
    shelf.hooks.push(Hook {
        id: "saved".into(),
        name: "核验".into(),
        action: HookAction::Workflow {
            event: "after_workflow".into(),
            rule: saved,
        },
    });
    shelf.roles[0].hooks.push("saved".into());
    let Proposal::Workflow(result) = proposal(Kind::Workflow, &draft.to_string(), &shelf)? else {
        panic!()
    };
    assert_eq!(
        result["hooks"]["after_workflow"][0]["model"],
        "other/provider"
    );
    assert_eq!(result["hooks"]["after_workflow"][0]["thinking"], "high");
    Ok(())
}

#[test]
fn two_library_members_expand_to_a_native_deliverable_definition() -> Result<()> {
    let mut shelf = Shelf::default();
    for prompt in ["撰写报告。", "独立核对报告。"] {
        let input = json!({"name":"同名成员","description":"核对资料","prompt":prompt,"tools":[]});
        let Proposal::Role(role) = proposal(Kind::Role, &input.to_string(), &shelf)? else {
            panic!()
        };
        shelf.roles.push(role);
    }
    let lead = &shelf.roles[0].id;
    let reviewer = &shelf.roles[1].id;
    let draft = json!({
        "name":"双人核对", "entry":lead,
        "roles":{
            (lead):{"prompt":"@library", "hooks":{"after_agent":[{"handler":format!("agent:{reviewer}")}]}},
            (reviewer):{"prompt":"@library"}
        }
    });
    let Proposal::Workflow(definition) = proposal(Kind::Workflow, &draft.to_string(), &shelf)?
    else {
        panic!()
    };
    assert_eq!(definition["roles"][lead]["prompt"], "撰写报告。");
    assert_eq!(definition["roles"][reviewer]["prompt"], "独立核对报告。");
    assert_eq!(definition["roles"][reviewer]["tools"], json!({}));
    let snapshot = parse(&definition.to_string())?;
    let settings =
        crate::settings::Settings::from_text("[pi]\nmodel='fixture/basic'", Path::new("."))?;
    validate_for_task(&snapshot, delivery_mode(&definition)?, &settings)
}

#[test]
fn workflow_binds_private_instructions_locally_and_requires_independent_review() -> Result<()> {
    let shelf = Shelf {
        roles: vec![Role {
            id: "lead".into(),
            name: "主笔".into(),
            prompt: "private method".into(),
            tools: vec!["inspect".into()],
            hooks: vec!["check".into()],
            ..Role::default()
        }],
        tools: vec![Tool {
            id: "inspect".into(),
            name: "查阅".into(),
            tool: "read".into(),
            guidance: "private guide".into(),
        }],
        hooks: vec![Hook {
            id: "check".into(),
            name: "自检".into(),
            action: HookAction::Workflow {
                event: "after_agent".into(),
                rule: json!({"handler":"sample","prompt":"private check"}),
            },
        }],
        ..Shelf::default()
    };
    for kind in [Kind::Role, Kind::Team, Kind::Hook, Kind::Workflow] {
        let text = design_prompt(kind, "起草", &shelf)?;
        let data: Value = serde_json::from_str(text.lines().last().unwrap())?;
        assert!(!data.to_string().contains("private"));
        assert_eq!(data.get("roles").is_some(), kind != Kind::Role);
        assert_eq!(
            data.get("tools").is_some(),
            matches!(kind, Kind::Role | Kind::Team)
        );
    }
    let mut draft = json!({"name":"核对","entry":"lead","roles":{"lead":{"prompt":"@library","hooks":{"after_agent":[{"handler":"agent:peer"}]}},"peer":{"prompt":"核对原话。","tools":{}}}});
    let run = |value: &Value| proposal(Kind::Workflow, &value.to_string(), &shelf);
    let Proposal::Workflow(result) = run(&draft)? else {
        panic!()
    };
    let lead = &result["roles"]["lead"];
    assert_eq!(lead["prompt"], "private method");
    assert_eq!(lead["tools"], json!({"read":"private guide"}));
    assert_eq!(lead["hooks"]["after_agent"][0]["prompt"], "private check");
    assert_eq!(lead["hooks"]["after_agent"][1]["handler"], "agent:peer");
    for (key, val) in [
        ("tools", json!({"bash":""})),
        ("model", json!("alternate")),
        ("prompt", json!("replacement")),
    ] {
        let mut changed = draft.clone();
        changed["roles"]["lead"][key] = val;
        assert!(run(&changed).is_err());
    }
    for rules in [
        json!([]),
        json!([{"handler":"agent:lead"}]),
        json!([{"handler":"agent:peer","async":true}]),
        json!([{"handler":"run_checks"},{"handler":"sample","prompt":"check"},{"handler":"agent:peer"}]),
    ] {
        draft["roles"]["lead"]["hooks"]["after_agent"] = rules;
        assert!(run(&draft).is_err());
    }
    Ok(())
}

const DRAFT: &str = r#"name: 证据核验
entry: gather
roles:
  gather:
    prompt: 用 /thread_read 取证，交给 @audit 独立审核。
    hooks:
      after_agent:
        - handler: agent:audit
  audit:
    prompt: |
      Compare the sources to the report.
      Explain each gap.
"#;

#[test]
fn new_formal_roles_require_explicit_tools_and_replies_cannot_drop_bindings() -> Result<()> {
    let legacy = parse(DRAFT)?["definition"].take();
    assert!(proposal(Kind::Workflow, &legacy.to_string(), &Shelf::default()).is_err());
    let mut explicit = legacy;
    explicit["roles"]["gather"]["tools"] = json!({"read":""});
    explicit["roles"]["audit"]["tools"] = json!({});
    proposal(Kind::Workflow, &explicit.to_string(), &Shelf::default())?;
    let mut shelf = Shelf {
        roles: vec![Role {
            id: "solo".into(),
            name: "记录员".into(),
            prompt: "整理简报。".into(),
            ..Role::default()
        }],
        ..Shelf::default()
    };
    let reply = r#"{"name":"摘要","entry":"solo","outcome":"reply","roles":{"solo":{"prompt":"@library"}}}"#;
    for (catalog, prompt) in [(&shelf, "@library"), (&Shelf::default(), "整理简报。")] {
        let mut input: Value = serde_json::from_str(reply)?;
        input["roles"]["solo"]["prompt"] = json!(prompt);
        for tools in [None, Some(json!({}))] {
            if let Some(tools) = tools {
                input["roles"]["solo"]["tools"] = tools;
            }
            let Proposal::Workflow(result) = proposal(Kind::Workflow, &input.to_string(), catalog)?
            else {
                panic!()
            };
            assert_eq!(result["outcome"], "reply");
            assert_eq!(result["roles"]["solo"]["tools"], json!({}));
        }
        for tools in [json!({"bash":""}), Value::Null, json!([])] {
            input["roles"]["solo"]["tools"] = tools;
            assert!(proposal(Kind::Workflow, &input.to_string(), catalog).is_err());
        }
    }
    shelf.tools.push(Tool {
        id: "inspect".into(),
        name: "阅读".into(),
        tool: "read".into(),
        guidance: String::new(),
    });
    shelf.roles[0].tools.push("inspect".into());
    assert!(proposal(Kind::Workflow, reply, &shelf).is_err());
    shelf.roles[0].tools.clear();
    shelf.hooks.push(Hook {
        id: "check".into(),
        name: "自检".into(),
        action: HookAction::Workflow {
            event: "after_agent".into(),
            rule: json!({"handler":"sample","prompt":"Check wording."}),
        },
    });
    shelf.roles[0].hooks.push("check".into());
    assert!(proposal(Kind::Workflow, reply, &shelf).is_err());
    Ok(())
}

#[test]
fn editor_and_assistant_freeze_the_same_definition_as_the_loader() -> Result<()> {
    let expected = config::load_text(Path::new("example.yaml"), DRAFT)?;
    let definition = config::definition(&expected)?;
    let json = serde_json::to_string_pretty(definition)?;
    assert_eq!(definition["hooks"], json!({}));
    for reply in [
        DRAFT.to_owned(),
        json.clone(),
        format!("```json\n{json}\n```"),
        format!("```\n{json}\n```"),
        format!("~~~YML\n{DRAFT}~~~"),
        format!("  ```yaml\r\n{DRAFT}```\r\n"),
    ] {
        assert_eq!(parse(&reply)?, expected, "{reply}");
    }
    let flow = "{name: note, entry: pen, roles: {pen: {prompt: Write}}}";
    assert_eq!(
        parse(flow)?,
        config::load_text(Path::new("draft.yml"), flow)?
    );
    assert_eq!(
        parse(&json)?,
        config::load_text(Path::new("draft.json"), &json)?
    );
    Ok(())
}

#[test]
fn rejects_ambiguous_replies_and_duplicate_keys_at_every_depth() {
    for reply in [
        " ".to_owned(),
        format!("{DRAFT}---\n{DRAFT}"),
        format!("```yaml\n{DRAFT}```\n```yaml\n{DRAFT}```"),
        format!("Here is one\n```yaml\n{DRAFT}```"),
        format!("```yaml\n{DRAFT}```\nExplanation"),
        format!("```yaml\n{DRAFT}"),
        format!("```json\n{DRAFT}```"),
        format!("```toml\n{DRAFT}```"),
        format!("name: Earlier\n{DRAFT}"),
        DRAFT.replace(
            "- handler: agent:audit",
            "- handler: agent:audit\n          handler: run_checks",
        ),
        r#"{"name":"A","entry":"x","roles":{"x":{"prompt":"Do","pr\u006fmpt":"Other"}}}"#.into(),
        r#"{"name":"A","entry":"x","roles":{"x":{"prompt":"Do"}}} {}"#.into(),
        DRAFT.replace("@audit", "@unknown"),
        DRAFT.replace("/thread_read", "/imaginary_tool"),
        DRAFT.replace("agent:audit", "agent:missing"),
        "name: A\nentry: x\nroles: {x: {prompt: !include Cargo.toml}}".into(),
    ] {
        assert!(parse(&reply).is_err(), "{reply}");
    }
}

#[test]
fn editor_and_assistant_reject_role_and_sample_files_before_lookup() -> Result<()> {
    let mut value = parse(DRAFT)?["definition"].take();
    let sample = json!({"handler":"sample","prompt":"Check the evidence"});
    value["hooks"]["after_workflow"] = json!([sample]);
    value["roles"]["audit"]["hooks"] =
        json!({"before_tool":[{"handler":"sample","tool":"read","prompt":"Check"}]});
    for (pointer, field) in [
        ("/roles/gather/prompt", "roles.gather.prompt"),
        (
            "/roles/audit/hooks/before_tool/0/prompt",
            "roles.audit.hooks.before_tool[0].prompt",
        ),
        (
            "/hooks/after_workflow/0/prompt",
            "hooks.after_workflow[0].prompt",
        ),
    ] {
        for path in [
            "README.md",
            " ../outside ",
            "./file with spaces",
            "nested/file.MARKDOWN",
            "a.txt",
            "b.prompt",
            "/outside.md",
            "/etc/passwd",
            "file:///tmp/sample.txt",
            "~/.ssh/config",
            r"C:\prompts\private",
        ] {
            let mut invalid = value.clone();
            *invalid.pointer_mut(pointer).unwrap() = json!(path);
            let error = parse(&invalid.to_string()).unwrap_err().to_string();
            assert!(error.contains(field), "{error}");
            assert!(!error.contains("missing prompt file"), "{error}");
        }
    }
    for literal in [
        "/thread_read",
        "https://example.org/a.md",
        "user@example.md",
        "Explain README.md",
    ] {
        value["roles"]["gather"]["prompt"] = json!(literal);
        assert_eq!(parse(&value.to_string())?["definition"], value);
    }
    Ok(())
}

#[test]
fn prompt_embeds_only_supplied_design_data_and_real_collaboration_tools() -> Result<()> {
    let draft = parse(DRAFT)?;
    let request = "修改验收条件\n\"current\": null";
    for current in [None, Some(&draft["definition"])] {
        let message = prompt(request, current)?;
        let (rules, data) = message.rsplit_once('\n').unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(data)?,
            json!({"request":request,"current":current})
        );
        for name in config::local_tool_names() {
            assert!(rules.contains(name));
        }
    }
    assert!(prompt("  ", None).is_err());
    assert!(prompt("revise", Some(&draft)).is_err());
    assert!(parse(&draft.to_string()).is_err());
    Ok(())
}

#[test]
fn drafts_require_separate_project_approval_and_delivery_checks() -> Result<()> {
    let settings = crate::settings::Settings::from_text(
        "[pi]\nmodel='fixture/basic'\n[checks.unit]\nargv=['/usr/bin/true']",
        Path::new("."),
    )?;
    let check = |snapshot: &Value| {
        validate_for_task(snapshot, delivery_mode(&snapshot["definition"])?, &settings)
    };
    check(&parse(DRAFT)?)?;
    let code = DRAFT.replace(
        "- handler: agent:audit",
        "- handler: run_checks\n        - handler: agent:audit",
    );
    check(&parse(&code)?)?;
    assert!(check(&parse(&DRAFT.replace("agent:audit", "agent:gather"))?).is_err());
    assert!(check(&parse(&DRAFT.replace("agent:audit", "run_checks"))?).is_err());
    Ok(())
}

#[test]
fn bound_files_expand_once_with_no_symlink_or_git_access() -> Result<()> {
    use std::{fs, os::unix::fs::symlink};

    let project = tempfile::tempdir()?;
    let root = project.path();
    let path = root.join("work.json");
    fs::create_dir(root.join("texts"))?;
    fs::create_dir(root.join(".git"))?;
    fs::write(root.join("texts/body.md"), "./no-second-read")?;
    fs::write(root.join(".git/config"), "Hidden")?;
    symlink("texts", root.join("shortcut"))?;
    symlink("texts/body.md", root.join("link.md"))?;
    let sample = json!({"handler":"sample","prompt":"./texts/body.md"});
    let mut definition = parse(DRAFT)?["definition"].take();
    definition["roles"]["gather"]["prompt"] = json!("./texts/body.md");
    definition["roles"]["audit"]["hooks"] = json!({"after_agent":[sample]});
    definition["hooks"] = json!({"after_workflow":[sample]});
    fs::write(&path, definition.to_string())?;
    let snapshot = config::load_bound(&path, root)?;
    assert_eq!(snapshot, config::load(&path)?);
    for pointer in [
        "/roles/gather/prompt",
        "/roles/audit/hooks/after_agent/0/prompt",
        "/hooks/after_workflow/0/prompt",
    ] {
        assert_eq!(
            snapshot["definition"].pointer(pointer),
            Some(&json!("./no-second-read"))
        );
        for file in [
            "./.git/config",
            "./shortcut/body.md",
            "./link.md",
            "./texts/../texts/body.md",
        ] {
            let mut changed = definition.clone();
            *changed.pointer_mut(pointer).unwrap() = json!(file);
            fs::write(&path, changed.to_string())?;
            assert!(config::load_bound(&path, root).is_err(), "{pointer} {file}");
            config::load(&path)?;
        }
    }
    Ok(())
}
