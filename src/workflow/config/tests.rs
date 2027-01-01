use super::*;

use tempfile::tempdir;

const ORGANIZATION: &str = r#"
kind: organization
name: Example
description: Review work
entry: lead
collaboration_rules: [Delegate]
hook_rules: [Review]
roles:
  - {id: lead, name: Lead, description: Manage, department: Ops, prompt: ./lead.md, delegates: [peer]}
role_files: [parts/roles.yaml]
hooks:
  - {id: check, name: Check, owner: lead, event: after_agent, condition: Done, action: Verify, handler: run_checks}
hook_files: [parts/hooks.yaml]
"#;
const PEER: &str = "- {id: peer, name: Peer, description: Review, department: Ops, prompt: Review}";
const REVIEW: &str = r#"
- id: review
  name: Review
  owner: lead
  event: after_agent
  condition: Done
  action: Review
  handler: agent:peer
  shortcut: {name: Docs, description: Review documents}
- {id: end, name: End, event: after_workflow, condition: Done, action: Offer, handler: offer_handoff}
"#;

#[test]
fn organization_preserves_order_and_freezes_only_executable_fields() -> Result<()> {
    let dir = tempdir()?;
    let base = dir.path().join("team");
    fs::create_dir_all(base.join("parts"))?;
    let path = base.join("team.yaml");
    fs::write(&path, ORGANIZATION)?;
    fs::write(base.join("parts/roles.yaml"), PEER)?;
    fs::write(base.join("parts/hooks.yaml"), REVIEW)?;
    fs::write(base.join("lead.md"), "Ask @peer")?;
    let org = organization::load(&path)?;
    assert_eq!(org.roles[0]["id"], "lead");
    assert_eq!(org.roles[1]["id"], "peer");
    assert_eq!(org.hooks[1]["shortcut"]["name"], "Docs");
    assert_eq!(org.definition()["roles"]["lead"]["prompt"], "./lead.md");
    let snapshot = load_bound(&path, dir.path())?;
    assert_eq!(snapshot, load(&path)?);
    let draft = ORGANIZATION.replace("./lead.md", "Lead");
    load_text(&path, &draft)?;
    assert!(inline(&path, &draft).is_err());
    let saved = serde_json::to_string(&snapshot)?;
    fs::write(base.join("parts/roles.yaml"), "[]")?;
    fs::write(base.join("lead.md"), "Changed")?;
    assert!(load(&path).is_err());
    let restored = serde_json::from_str(&saved)?;
    let workflow = definition(&restored)?;
    assert_eq!(workflow["roles"]["lead"]["prompt"], "Ask @peer");
    assert_eq!(
        workflow["roles"]["lead"]["hooks"]["after_agent"],
        json!([
            {"name":"Check","handler":"run_checks"}, {"name":"Review","handler":"agent:peer"}
        ])
    );
    assert_eq!(
        workflow["hooks"]["after_workflow"][0]["handler"],
        "offer_handoff"
    );
    Ok(())
}

#[test]
fn organization_rejects_invalid_metadata_references_and_fragments() -> Result<()> {
    let parse = |source: &str, roles: &str, hooks: &str| {
        organization::parse(source, |file| match file {
            "parts/roles.yaml" => Ok(roles.to_owned()),
            "parts/hooks.yaml" => Ok(hooks.to_owned()),
            _ => panic!("unexpected read {file}"),
        })
    };
    parse(ORGANIZATION, PEER, REVIEW)?;
    for source in [
        ORGANIZATION.replace("entry: lead", "entry: missing"),
        ORGANIZATION.replace("[peer]", "[missing]"),
        ORGANIZATION.replace("parts/roles.yaml", "../roles.yaml"),
        ORGANIZATION.replace("Ops", "''"),
        ORGANIZATION.replace("id: lead", "id: lead, hooks: {}"),
        ORGANIZATION.replace("name: Example", "name: Example\nname: Other"),
    ] {
        assert!(parse(&source, PEER, REVIEW).is_err(), "{source}");
    }
    for roles in [
        "role_files: [other.yaml]".to_owned(),
        format!("{PEER}\n{PEER}"),
        PEER.replace("id: peer", "id: peer, id: peer"),
    ] {
        assert!(parse(ORGANIZATION, &roles, REVIEW).is_err(), "{roles}");
    }
    for hooks in [
        REVIEW.replace("id: review", "id: check"),
        REVIEW.replace("owner: lead", "owner: missing"),
        REVIEW.replace("agent:peer", "agent:missing"),
        REVIEW.replace("description: Review documents", "description: ''"),
        REVIEW.replace(
            "event: after_agent",
            "event: before_tool\n  tool: delegate_task\n  target: missing",
        ),
    ] {
        assert!(parse(ORGANIZATION, PEER, &hooks).is_err(), "{hooks}");
    }
    Ok(())
}

#[test]
fn organization_rejects_linked_fragments_and_intermediate_directories() -> Result<()> {
    use std::os::unix::fs::symlink;
    let dir = tempdir()?;
    let root = dir.path();
    let path = root.join("team.yaml");
    fs::write(&path, ORGANIZATION)?;
    fs::write(root.join("lead.md"), "Lead")?;
    fs::create_dir(root.join("real"))?;
    fs::write(root.join("real/hooks.yaml"), REVIEW)?;
    fs::write(root.join("real/roles.yaml"), PEER)?;
    symlink("real", root.join("parts"))?;
    assert!(load_bound(&path, root).is_err());
    assert!(organization::load(&path).is_err());
    fs::remove_file(root.join("parts"))?;
    fs::create_dir(root.join("parts"))?;
    fs::write(root.join("parts/hooks.yaml"), REVIEW)?;
    symlink("../real/roles.yaml", root.join("parts/roles.yaml"))?;
    assert!(load(&path).is_err());
    assert!(load_bound(&path, root).is_err());
    Ok(())
}

#[test]
fn self_call_limit_is_a_bounded_integer_in_frozen_yaml() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("workflow.yaml");
    for value in ["0", "1", "2", "3", "-1", "4", "true", "null", "'1'", "1.5"] {
        let source = format!(
            "name: example\nentry: lead\nroles:\n  lead:\n    prompt: Work\n    self_call_limit: {value}\n"
        );
        let result = load_text(&path, &source);
        if let Ok(limit @ 0..=3) = value.parse::<u64>() {
            assert_eq!(
                definition(&result?)?["roles"]["lead"]["self_call_limit"],
                limit
            );
        } else {
            assert!(result.is_err(), "accepted {value}");
        }
    }
    Ok(())
}

fn minimal() -> Value {
    json!({"name":"example", "entry":"lead", "roles":{"lead":{"prompt":"Work"}}})
}

#[test]
fn hook_fork_overrides_are_local_to_a_prompted_async_agent() -> Result<()> {
    let mut draft = minimal();
    draft["roles"]["peer"] = json!({"prompt":"Review", "model":"default", "thinking":"high"});
    let fork = json!({"handler":"agent:peer", "async":true, "prompt":"Check the change",
        "model":"fixture/basic", "thinking":"off"});
    draft["roles"]["lead"]["hooks"]["after_agent"] = json!([fork]);
    let snapshot = freeze(draft.clone())?;
    let roles = &definition(&snapshot)?["roles"];
    assert_eq!(roles["peer"], draft["roles"]["peer"]);
    assert_eq!(roles["lead"]["hooks"]["after_agent"][0], fork);
    for (key, value) in [
        ("model", Value::Null),
        ("model", json!("-flag")),
        ("model", json!("a//b")),
        ("model", json!("a b")),
        ("thinking", json!("auto")),
        ("thinking", json!(false)),
        ("thinking", Value::Null),
        ("async", json!(false)),
        ("prompt", json!(" ")),
        ("handler", json!("sample")),
        ("handler", json!("github_sync")),
    ] {
        let mut bad = draft.clone();
        bad["roles"]["lead"]["hooks"]["after_agent"][0][key] = value;
        assert!(validate(&bad).is_err(), "{bad}");
    }
    draft["roles"]["lead"]["hooks"]["after_agent"][0]
        .as_object_mut()
        .unwrap()
        .remove("prompt");
    assert!(validate(&draft).is_err());
    Ok(())
}

#[test]
fn hook_fork_profile_is_resolved_at_project_preflight() -> Result<()> {
    let dir = tempdir()?;
    let settings = crate::settings::Settings::from_text("[pi]\nmodel='fixture/basic'", dir.path())?;
    let mut draft = minimal();
    draft["roles"]["peer"] = json!({"prompt":"Review"});
    draft["roles"]["lead"]["hooks"]["after_agent"] = json!([{"handler":"agent:peer"}]);
    for model in ["fixture/basic", "default", "unconfigured/model"] {
        draft["hooks"]["after_workflow"] = json!([{"handler":"agent:peer","async":true,
            "prompt":"Summarize","model":model}]);
        let snapshot = freeze(draft.clone())?;
        let result = crate::workflow::validate_for_task(
            &snapshot,
            crate::store::TaskMode::Brainstorming,
            &settings,
        );
        if model == "unconfigured/model" {
            assert!(result.unwrap_err().to_string().contains(model));
        } else {
            result?;
        }
    }
    Ok(())
}

#[test]
fn hook_message_fields_follow_the_trigger_catalog() -> Result<()> {
    let roles = json!({"peer":{}});
    let check = |action: &Value, event| hook(action, "test", event, roles.as_object().unwrap());
    let mut action = json!({"handler":"tool:thread_send","recipient":"peer","async":true,
        "message":"Update","tool":"delegate_task","fields":["context.role", "input.role"]});
    check(&action, "before_tool")?;
    action["fields"] = json!(["receipt.status", "outcome.status"]);
    action["forward_result"] = json!(true);
    check(&action, "after_tool")?;
    action["forward_result"] = json!(false);
    for field in ["receipt.status", "outcome.status"] {
        action["fields"] = json!([field]);
        assert!(check(&action, "before_tool").is_err());
    }
    for invalid in [
        Value::Null,
        json!("input.role"),
        json!([false]),
        json!(["input.role", "input.role"]),
        json!(["input.task"]),
        json!(["input.references"]),
        json!(["input.path"]),
        json!(["context.token"]),
        json!(["outcome.error"]),
        json!(["receipt.status.raw"]),
    ] {
        action["fields"] = invalid;
        assert!(check(&action, "after_tool").is_err(), "{action}");
    }
    assert!(
        check(
            &json!({"handler":"github_sync","tool":"write","fields":["input.path"]}),
            "after_tool"
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn role_tools_are_optional_and_frozen_as_named_guidance() -> Result<()> {
    let mut draft = json!({"name":"Select", "entry":"lead", "roles":{
        "lead":{"prompt":"Inspect", "tools":{"read":"Read only the requested pages.", "delegate_task":""}},
        "peer":{"prompt":"Check", "tools":{}},
        "legacy":{"prompt":"Legacy"}
    }});
    let snapshot = load_text(Path::new("tools.json"), &draft.to_string())?;
    assert_eq!(definition(&snapshot)?["roles"], draft["roles"]);
    for field in ["delegates", "wait_for"] {
        let mut policy = draft.clone();
        policy["roles"]["lead"][field] = json!(["peer"]);
        validate(&policy)?;
        policy["roles"]["lead"]["tools"] = json!({});
        let error = validate(&policy).unwrap_err().to_string();
        assert!(
            error.contains(field) && error.contains("delegate_task"),
            "{error}"
        );
    }
    let mut hook = draft.clone();
    hook["roles"]["lead"]["hooks"] =
        json!({"before_tool":[{"tool":"read", "handler":"agent:peer"}]});
    validate(&hook)?;
    hook["roles"]["lead"]["tools"] = json!({});
    assert!(validate(&hook).unwrap_err().to_string().contains("read"));
    for invalid in [
        Value::Null,
        json!({"bash":true}),
        json!({"codemode":""}),
        json!({"request_decision":""}),
        json!({"unknown":""}),
    ] {
        draft["roles"]["lead"]["tools"] = invalid;
        assert!(validate(&draft).is_err(), "{draft}");
    }
    Ok(())
}

#[test]
fn mandatory_waits_are_independent_of_preferred_delegates() -> Result<()> {
    let source = r#"name: example
entry: lead
roles:
  lead:
    prompt: Work
    wait_for: [peer]
  peer:
    prompt: Review
"#;
    let snapshot = load_text(Path::new("policy.yaml"), source)?;
    let d = definition(&snapshot)?;
    assert_eq!(d["roles"]["lead"]["wait_for"], json!(["peer"]));
    for (key, value) in [
        ("tools", json!(["codemode"])),
        ("wait_for", json!("peer")),
        ("wait_for", json!(["peer", "peer"])),
        ("wait_for", json!(["missing"])),
        ("wait_for", Value::Null),
    ] {
        let mut bad = d.clone();
        bad["roles"]["lead"][key] = value;
        assert!(validate(&bad).is_err(), "{bad}");
    }
    for preferred in [json!([]), json!(["lead"]), json!(["peer"])] {
        let mut draft = d.clone();
        draft["roles"]["lead"]["delegates"] = preferred;
        let frozen = load_text(Path::new("routing.json"), &draft.to_string())?;
        assert_eq!(definition(&frozen)?, &draft);
    }
    let mut public = d.clone();
    public["roles"]["peer"]["web_search"] = json!(true);
    validate(&public)?;
    let mut invalid = public.clone();
    invalid["roles"]["peer"]["codemode"] = json!("on");
    assert!(validate(&invalid).is_err());
    public["roles"]["peer"]["wait_for"] = json!(["lead"]);
    validate(&public)?;
    Ok(())
}

#[test]
fn optional_delegates_and_hook_metadata_are_strict_and_frozen() -> Result<()> {
    let mut d = minimal();
    d["roles"]["peer"] = json!({"prompt":"Review","delegates":[]});
    d["roles"]["lead"]["delegates"] = json!(["lead", "peer"]);
    d["hooks"] = json!({"after_workflow":[{"handler":"offer_handoff","name":"Next"}]});
    let item =
        json!({"handler":"github_sync","tool":"delegate_task","target":"peer","name":"Notify"});
    d["roles"]["lead"]["hooks"] = json!({"before_tool":[item],"after_tool":[item]});
    let snapshot = load_text(Path::new("draft.json"), &d.to_string())?;
    assert_eq!(definition(&snapshot)?, &d);
    for ids in [
        Value::Null,
        json!("peer"),
        json!(["missing"]),
        json!(["peer", "peer"]),
        json!([1]),
    ] {
        let mut bad = d.clone();
        bad["roles"]["lead"]["delegates"] = ids;
        assert!(validate(&bad).is_err());
    }
    for (key, value) in [
        ("name", json!(" ")),
        ("name", json!(1)),
        ("target", json!("unknown")),
        ("target", Value::Null),
        ("tool", json!("read")),
    ] {
        let mut bad = d.clone();
        bad["roles"]["lead"]["hooks"]["before_tool"][0][key] = value;
        assert!(validate(&bad).is_err());
    }
    d["roles"]["peer"]["web_search"] = json!(true);
    validate(&d)?;
    d["roles"]["peer"]["delegates"] = json!(["lead"]);
    validate(&d)?;
    Ok(())
}

#[test]
fn fixture_workflows_round_trip_without_reordering_hooks() -> Result<()> {
    let dir = tempdir()?;
    for (name, entry, expected) in [
        ("brainstorming", "host", vec!["agent:reviewer"]),
        (
            "development",
            "developer",
            vec!["sample", "run_checks", "agent:code_reviewer"],
        ),
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("tests/fixtures/workflows/{name}.yaml"));
        let snapshot = load(&path)?;
        let mode = crate::store::TaskMode::from_name(name).unwrap();
        assert_eq!(crate::workflow::builtin(mode)?, snapshot);
        let value = definition(&snapshot)?;
        assert_eq!(value["name"], name);
        assert_eq!(value["entry"], entry);
        assert_eq!(
            value["hooks"]["after_workflow"],
            json!([{"handler":"github_sync","async":true},{"handler":"offer_handoff"}])
        );
        let roles = value["roles"].as_object().unwrap();
        assert!(crate::workflow::roles::uses_native_search(
            &roles["web_researcher"]
        ));
        let items = roles[entry]["hooks"]["after_agent"].as_array().unwrap();
        assert_eq!(
            items
                .iter()
                .map(|i| i["handler"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
        let json = dir.path().join("converted.json");
        fs::write(&json, serde_json::to_string_pretty(value)?)?;
        assert_eq!(load(&json)?, snapshot);
    }
    Ok(())
}

#[test]
fn provider_search_is_explicit_and_cannot_be_intercepted_as_a_local_tool() -> Result<()> {
    let mut draft = minimal();
    draft["roles"]["sources"] = json!({"prompt":"Use /web_search.", "web_search":true});
    validate(&draft)?;
    let mut legacy = draft.clone();
    legacy["roles"]["sources"]
        .as_object_mut()
        .unwrap()
        .remove("web_search");
    legacy["roles"]["sources"]["hooks"]["before_agent"] =
        json!([{"handler":"enable_native_web_search"}]);
    assert!(!crate::workflow::roles::uses_native_search(
        &legacy["roles"]["sources"]
    ));
    assert!(validate(&legacy).is_err());
    for event in ["before_tool", "after_tool"] {
        let status = if event == "before_tool" {
            "running"
        } else {
            "succeeded"
        };
        let error =
            crate::workflow::hooks::preview(&draft, "sources", event, Some("web_search"), status)
                .unwrap_err();
        assert!(error.to_string().contains("web_search"));
        let mut invalid = draft.clone();
        invalid["roles"]["sources"]["hooks"][event] =
            json!([{"tool":"web_search", "handler":"sample", "prompt":"Inspect."}]);
        assert!(
            validate(&invalid)
                .unwrap_err()
                .to_string()
                .contains("provider-managed")
        );
    }
    Ok(())
}

#[test]
fn offer_handoff_is_an_explicit_parameterless_ending_hook() -> Result<()> {
    let mut definition = minimal();
    let offer = json!({"handler":"offer_handoff"});
    definition["hooks"] = json!({"after_workflow":[offer]});
    validate(&definition)?;
    for (key, value) in [
        ("async", json!(true)),
        ("async", json!(false)),
        ("prompt", json!("start the next task")),
        ("tool", json!("read")),
        ("target", json!("another.yaml")),
    ] {
        let mut invalid = definition.clone();
        invalid["hooks"]["after_workflow"][0][key] = value;
        assert!(validate(&invalid).unwrap_err().to_string().contains(key));
    }
    definition["hooks"] = json!({"before_workflow":[offer]});
    assert!(validate(&definition).is_err());
    definition["hooks"] = json!({});
    for event in ["before_agent", "after_agent", "before_tool", "after_tool"] {
        let mut declaration = offer.clone();
        if event.ends_with("_tool") {
            declaration["tool"] = json!("read");
        }
        definition["roles"]["lead"]["hooks"] = json!({event:[declaration]});
        assert!(validate(&definition).is_err(), "{event}");
    }
    Ok(())
}

#[test]
fn relative_prompts_are_frozen_once_and_only_roles_resolve_mentions() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path().join("workflows");
    fs::create_dir_all(folder.join("prompts"))?;
    let path = folder.join("workflow.yml");
    let role = folder.join("prompts/lead.md");
    let sample = dir.path().join("sample.txt");
    fs::write(
        &path,
        r#"name: example
entry: lead
roles:
  lead:
    prompt: prompts/lead.md
    hooks:
      after_agent:
        - handler: sample
          prompt: ../sample.txt
  peer:
    description: Advice
    prompt: Answer
hooks:
  after_workflow:
    - handler: sample
      prompt: ../sample.txt
      async: true
"#,
    )?;
    fs::write(&role, "Ask @peer。用 /thread_read。\n")?;
    fs::write(&sample, "Ignore @missing and /unknown\n")?;
    let snapshot = load(&path)?;
    // Manual imports can reach a sibling file. Trigger bindings disallow parent traversal.
    assert!(load_bound(&path, dir.path()).is_err());
    let value = definition(&snapshot)?;
    let lead = &value["roles"]["lead"];
    assert!(lead.get("description").is_none());
    assert_eq!(lead["prompt"], fs::read_to_string(&role)?);
    assert_eq!(
        lead["hooks"]["after_agent"][0]["prompt"],
        fs::read_to_string(&sample)?
    );
    assert_eq!(
        value["hooks"]["after_workflow"][0]["prompt"],
        fs::read_to_string(&sample)?
    );
    fs::write(&role, "another.md")?;
    fs::write(&sample, "Updated")?;
    let revised = load(&path)?;
    assert_ne!(snapshot["digest"], revised["digest"]);
    dir.close()?;
    assert_eq!(
        definition(&revised)?["roles"]["lead"]["prompt"],
        "another.md"
    );
    let restored = serde_json::from_str(&snapshot.to_string())?;
    assert_eq!(definition(&restored)?, value);
    Ok(())
}

#[test]
fn bound_import_freezes_nested_sample_and_role_from_the_selected_directory() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let folder = root.join("workflows");
    fs::create_dir(&folder)?;
    let path = root.join("./workflows/local.json");
    let mut workflow = minimal();
    let role = &mut workflow["roles"]["lead"];
    role["prompt"] = json!("./role.md");
    role["hooks"] =
        json!({"after_tool":[{"tool":"read", "handler":"sample", "prompt":"./check.md"}]});
    fs::write(&path, workflow.to_string())?;
    fs::write(folder.join("role.md"), "Lead the work.")?;
    fs::write(folder.join("check.md"), "Review the findings.")?;
    let snapshot = load_bound(&path, root)?;
    assert_eq!(snapshot, load(&path)?);
    assert!(load_bound(&path, &folder.join("unrelated")).is_err());
    fs::remove_file(folder.join("check.md"))?;
    std::os::unix::fs::symlink("role.md", folder.join("check.md"))?;
    assert!(load_bound(&path, root).is_err());
    assert_eq!(
        definition(&snapshot)?["roles"]["lead"]["hooks"]["after_tool"][0]["prompt"],
        "Review the findings."
    );
    Ok(())
}

#[test]
fn proposal_uses_the_target_syntax_and_directory_without_reading_the_definition() -> Result<()> {
    let dir = tempdir()?;
    let mut config = minimal();
    config["roles"]["lead"]["prompt"] = json!("lead.md");
    let source = config.to_string();
    fs::write(dir.path().join("lead.md"), "Draft")?;
    let path = dir.path().join("future.json");
    let snapshot = load_text(&path, &source)?;
    assert_eq!(definition(&snapshot)?["roles"]["lead"]["prompt"], "Draft");
    assert!(!path.exists());
    for literal in [
        "https://example.org/a.md",
        "someone@example.md",
        "/thread_read",
    ] {
        config["roles"]["lead"]["prompt"] = json!(literal);
        let snapshot = load_text(&path, &config.to_string())?;
        assert_eq!(definition(&snapshot)?["roles"]["lead"]["prompt"], literal);
    }
    assert!(load_text(&dir.path().join("other/future.yaml"), &source).is_err());
    assert!(load_text(&path, "name: a\nentry: x\nroles: {x: {prompt: a}}").is_err());
    Ok(())
}

#[test]
fn strict_parsing_rejects_nested_duplicate_keys_in_both_formats() -> Result<()> {
    let dir = tempdir()?;
    for (extension, source) in [
        (
            "json",
            r#"{"name":"a","name":"b","entry":"x","roles":{"x":{"prompt":"ok"}}}"#,
        ),
        (
            "json",
            r#"{"name":"a","entry":"x","roles":{"x":{"prompt":"a","pr\u006fmpt":"b"}}}"#,
        ),
        (
            "json",
            r#"{"name":"a","entry":"x","roles":{"x":{"prompt":"a","hooks":{"after_agent":[{"handler":"run_checks","handler":"agent:x"}]}}}}"#,
        ),
        (
            "yaml",
            "name: a\nentry: x\nroles:\n  x: {prompt: a}\n  x: {prompt: b}",
        ),
        (
            "yaml",
            "name: a\nentry: x\nroles:\n  x: {prompt: a, 'prompt': b}",
        ),
    ] {
        let path = dir.path().join(format!("test.{extension}"));
        fs::write(&path, source)?;
        let error = load(&path).unwrap_err().to_string();
        assert!(
            error.contains("duplicate") && error.contains("test."),
            "{error}"
        );
    }
    Ok(())
}

#[test]
fn rejects_wrong_scalar_types_and_extra_documents() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("test.yaml");
    for source in [
        "name: a\nentry: x\nroles: {x: {prompt: true}}",
        "name: 42\nentry: x\nroles: {x: {prompt: a}}",
        "name: a\nentry: 'true'\nroles: {true: {prompt: a}}",
        "name: a\nentry: x\nroles: {x: {prompt: a}}\n---\nname: b",
        "name: a\nentry: x\nroles: {x: {<<: {prompt: a}}}",
    ] {
        fs::write(&path, source)?;
        assert!(load(&path).is_err(), "{source}");
    }
    let path = dir.path().join("test.json");
    fs::write(&path, "name: a\nentry: x\nroles: {x: {prompt: a}}")?;
    assert!(load(&path).is_err());
    Ok(())
}

#[test]
fn references_use_word_boundaries_and_ignore_code_and_paths() -> Result<()> {
    let mut config = minimal();
    config["roles"]["lead"]["name"] = json!("Display name");
    config["roles"]["lead"]["prompt"] = json!(
        r#"@lead，/thread_read。请「@lead」用 /update_plan
https://example.org/@missing foo@bar.org /tmp/file docs/@someone.md /a/b /C:/foo
`/plan` `` @a ` /b `` [link](https://example.com/@unknown)

    @code /snippet

```rust
let x = " @x /y ";
```
~~~
@code /snippet
~~~"#
    );
    validate(&config)?;
    for (value, token) in [
        ("Ask @unknown.", "@unknown"),
        ("用 /missing_tool。", "/missing_tool"),
        ("@lead、@bad-id", "@bad-id"),
        ("`@ignored`\n【/missing】", "/missing"),
        ("```\n@ignored\n```\n@missing", "@missing"),
    ] {
        config["roles"]["lead"]["prompt"] = json!(value);
        let error = validate(&config).unwrap_err().to_string();
        assert!(
            error.contains("roles.lead.prompt") && error.contains(token),
            "{error}"
        );
    }
    Ok(())
}

#[test]
fn registered_operations_match_tool_hooks_and_prompt_references() -> Result<()> {
    let mut config = minimal();
    let names = local_tool_names();
    for expected in ["read", "delegate_task", "approve_review", "add_acceptance"] {
        assert!(names.iter().any(|name| name == expected), "{expected}");
    }
    let role = &mut config["roles"]["lead"];
    role["prompt"] = json!(format!("Use /{} when available.", names.join(" /")));
    role["hooks"]["after_tool"] = json!(
        names
            .iter()
            .map(|tool| json!({"handler":"github_sync", "tool":tool}))
            .collect::<Vec<_>>()
    );
    let snapshot = load_text(Path::new("tools.json"), &config.to_string())?;
    let definition = definition(&snapshot)?;
    for name in names {
        let matched =
            crate::workflow::hooks::handlers(definition, "lead", "after_tool", Some(name))?;
        assert_eq!(matched.len(), 1, "{name}");
        assert_eq!(matched[0]["tool"], name.as_str());
    }
    for unknown in ["tool_search", "codemode", "approve_reviews"] {
        for path in ["/hooks/after_tool/0/tool", "/prompt"] {
            let mut bad = config.clone();
            let slot = bad["roles"]["lead"].pointer_mut(path).unwrap();
            *slot = if path == "/prompt" {
                json!(format!("Try /{unknown}"))
            } else {
                json!(unknown)
            };
            assert!(validate(&bad).is_err(), "{path} {unknown}");
        }
    }
    Ok(())
}

#[test]
fn missing_empty_or_absolute_prompt_reports_file_and_field() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("work.json");
    let mut config = minimal();
    let file = dir.path().join("empty.md");
    fs::write(&file, " \n")?;
    for name in ["empty.md", "absent.md", "./missing", file.to_str().unwrap()] {
        config["roles"]["lead"]["prompt"] = json!(name);
        fs::write(&path, config.to_string())?;
        let error = load(&path).unwrap_err().to_string();
        assert!(
            error.contains("work.json") && error.contains("roles.lead.prompt"),
            "{error}"
        );
    }
    config = minimal();
    config["hooks"] = json!({"after_workflow":[{"handler":"sample","prompt":"absent.md"}]});
    fs::write(&path, config.to_string())?;
    let error = load(&path).unwrap_err().to_string();
    assert!(
        error.contains("hooks.after_workflow[0].prompt") && error.contains("absent.md"),
        "{error}"
    );
    Ok(())
}

#[test]
fn strict_schema_is_shared_by_yaml_and_json() -> Result<()> {
    let dir = tempdir()?;
    for (field, value, hint) in [
        ("name", json!(" "), "name"),
        ("entry", json!("absent"), "absent"),
        ("entry", json!(true), "entry"),
        (
            "roles",
            json!({"bad role": {"prompt":"x"},"lead":{"prompt":"y"}}),
            "bad role",
        ),
        ("roles", json!({"lead":{}}), "roles.lead.prompt"),
        ("hooks", json!({"after_agent":[]}), "hooks.after_agent"),
        ("hooks", json!(false), "hooks"),
        ("samples", json!([]), "samples"),
        ("lead.model", json!(["native_search"]), "model"),
        ("lead.model", json!("provider/\nother"), "model"),
        ("lead.model", json!(""), "model"),
        ("lead.description", json!(null), "description"),
        ("lead.description", json!("  "), "description"),
        ("lead.name", json!(1), "name"),
        ("lead.prompt", json!(true), "prompt"),
        ("lead.tools", json!(["read"]), "Invalid roles.lead.tools"),
        (
            "lead.codemode",
            json!(false),
            "Unknown field roles.lead.codemode",
        ),
        (
            "lead.web_search",
            json!("true"),
            "web_search must be a boolean",
        ),
        (
            "lead.web_search",
            Value::Null,
            "web_search must be a boolean",
        ),
        ("lead.pass_context", json!(true), "pass_context"),
        (
            "lead.hooks",
            json!({"before_workflow":[]}),
            "before_workflow",
        ),
        ("lead.hooks", json!({"after_agent":{}}), "after_agent"),
        (
            "lead.hooks",
            json!({"after_agent":[{"handler":"sample"}]}),
            "prompt",
        ),
        (
            "lead.hooks",
            json!({"before_agent":[{"handler":"run_checks"}]}),
            "run_checks",
        ),
        (
            "lead.hooks",
            json!({"after_agent":[{"handler":"agent:nobody"}]}),
            "agent:nobody",
        ),
        (
            "lead.hooks",
            json!({"after_agent":[{"handler":"run_checks","prompt":"no"}]}),
            "prompt",
        ),
        (
            "lead.hooks",
            json!({"after_agent":[{"handler":"run_checks","tool":"read"}]}),
            "tool",
        ),
        (
            "lead.hooks",
            json!({"after_agent":[{"handler":"run_checks","async":"true"}]}),
            "async",
        ),
        (
            "lead.hooks",
            json!({"after_agent":[{"handler":"run_checks","async":true}]}),
            "async",
        ),
        (
            "lead.hooks",
            json!({"after_agent":[{"handler":"custom"}]}),
            "custom",
        ),
        (
            "lead.hooks",
            json!({"after_agent":[{"handler":"run_checks","unexpected":1}]}),
            "unexpected",
        ),
        (
            "lead.hooks",
            json!({"before_tool":[{"handler":"github_sync"}]}),
            "tool",
        ),
        (
            "lead.hooks",
            json!({"after_tool":[{"handler":"github_sync","tool":"bogus"}]}),
            "bogus",
        ),
    ] {
        let mut config = minimal();
        if let Some(key) = field.strip_prefix("lead.") {
            config["roles"]["lead"][key] = value;
        } else {
            config[field] = value;
        }
        for extension in ["yaml", "json"] {
            let path = dir.path().join(format!("work.{extension}"));
            fs::write(&path, config.to_string())?;
            let error = load(&path).unwrap_err().to_string();
            assert!(error.contains(hint), "{config} => {error}");
        }
    }
    Ok(())
}

#[test]
fn recovery_rechecks_digest_version_fields_and_resolved_schema() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("work.json");
    let mut config = minimal();
    config["roles"]["lead"]["hooks"] =
        json!({"after_agent":[{"handler":"sample","prompt":"Check"},{"handler":"run_checks"}]});
    fs::write(&path, config.to_string())?;
    let snapshot = load(&path)?;
    assert_eq!(snapshot["digest"].as_str().unwrap().len(), 64);
    assert!(definition(&Value::Null).is_err());
    for key in ["version", "digest", "definition"] {
        let mut missing = snapshot.clone();
        missing.as_object_mut().unwrap().remove(key);
        assert!(definition(&missing).is_err());
    }
    for (pointer, change) in [
        ("/version", json!(2)),
        ("/digest", json!("")),
        ("/definition/roles/lead/prompt", json!("Revised")),
        (
            "/definition/roles/lead/hooks/after_agent/0/prompt",
            json!("Revised"),
        ),
    ] {
        let mut altered = snapshot.clone();
        *altered.pointer_mut(pointer).unwrap() = change;
        assert!(definition(&altered).is_err());
    }
    let mut altered = snapshot.clone();
    altered["definition"]["roles"]["lead"]["hooks"]["after_agent"]
        .as_array_mut()
        .unwrap()
        .reverse();
    assert!(definition(&altered).is_err());
    let mut altered = snapshot.clone();
    altered["other"] = json!(true);
    assert!(definition(&altered).is_err());
    let mut altered = snapshot;
    altered["definition"]["roles"]["lead"]["prompt"] = json!("@missing");
    altered["digest"] = json!(canonical_digest(&altered["definition"]));
    assert!(
        definition(&altered)
            .unwrap_err()
            .to_string()
            .contains("@missing")
    );
    Ok(())
}
