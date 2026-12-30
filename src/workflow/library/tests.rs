use super::*;

pub(super) fn shelf() -> Shelf {
    let role = Role {
        id: new_id(),
        name: "分析".into(),
        prompt: "Keep the original quotes.".into(),
        model: "local/model".into(),
        thinking: "high".into(),
        tools: vec!["source".into()],
        hooks: vec!["check".into(), "offer".into()],
        ..Role::default()
    };
    let other = Role {
        id: "peer".into(),
        name: "核对".into(),
        prompt: "Check the quotes.".into(),
        hooks: vec!["offer".into()],
        ..Role::default()
    };
    Shelf {
        teams: vec![Team {
            id: "pair".into(),
            name: "搭档".into(),
            members: vec![role.id.clone(), other.id.clone()],
            ..Team::default()
        }],
        roles: vec![other, role],
        tools: vec![Tool {
            id: "source".into(),
            name: "查看原文".into(),
            tool: "read".into(),
            guidance: "Read primary sources.".into(),
        }],
        hooks: vec![
            Hook {
                id: "check".into(),
                name: "原文检查".into(),
                action: HookAction::Workflow {
                    event: "after_agent".into(),
                    rule: json!({"handler":"agent:peer"}),
                },
            },
            Hook {
                id: "offer".into(),
                name: "接续".into(),
                action: HookAction::Workflow {
                    event: "after_workflow".into(),
                    rule: json!({"handler":"offer_handoff"}),
                },
            },
        ],
    }
}

#[test]
fn selection_freezes_preferences_and_scopes_workflow_dependencies() -> Result<()> {
    let mut shelf = shelf();
    let members = &shelf.teams[0].members;
    let entry = &members[0];
    let draft = shelf.definition("讨论", members)?;
    assert_eq!(draft["entry"], *entry);
    assert_eq!(
        draft["roles"][entry]["hooks"]["after_agent"],
        json!([{"name":"原文检查","handler":"agent:peer"}])
    );
    assert_eq!(
        draft["hooks"]["after_workflow"].as_array().unwrap().len(),
        1
    );
    assert_eq!(draft["roles"]["peer"]["tools"], json!({}));
    assert!(
        shelf
            .definition("讨论", &members[..1])
            .unwrap_err()
            .to_string()
            .contains("peer")
    );
    let chat = shelf.chat_snapshot("会话", &members[..1])?;
    shelf.tools[0].guidance.clear();
    shelf.roles[1].prompt.clear();
    let frozen = config::definition(&chat)?;
    assert_eq!(frozen["hooks"], json!({}));
    assert_eq!(
        frozen["roles"],
        json!({(entry.clone()):{"name":"分析","prompt":"Keep the original quotes.","tools":{"read":"Read primary sources."},"model":"local/model","thinking":"high"}})
    );
    Ok(())
}

#[test]
fn studio_fragment_resolves_by_id_after_insertion() -> Result<()> {
    let mut shelf = shelf();
    shelf.roles[1].prompt = "Verify with @peer.".into();
    let ids = &shelf.teams[0].members;
    let mut draft = shelf.definition("Existing", &ids[1..])?;
    let fragment = shelf.fragment("Addition", &ids[..1])?;
    assert!(freeze(fragment.clone()).is_err());
    assert!(shelf.definition("Addition", &ids[..1]).is_err());
    assert!(shelf.chat_snapshot("Addition", &ids[..1]).is_err());
    draft["roles"][&ids[0]] = fragment["roles"][&ids[0]].clone();
    freeze(draft.clone())?;
    let roles = draft["roles"].as_object_mut().unwrap();
    let same_name = roles.remove("peer").unwrap();
    roles.insert("different_id".into(), same_name);
    assert!(freeze(draft).is_err());
    Ok(())
}

#[test]
fn broken_references_and_conflicting_bindings_cannot_be_saved() {
    for change in [
        (|s: &mut Shelf| s.tools.clear()) as fn(&mut Shelf),
        |s| s.hooks.clear(),
        |s| s.roles.clear(),
        |s| s.teams[0].members.push("peer".into()),
        |s| s.roles[1].hooks.push("check".into()),
        |s| s.roles[1].model = "--flag".into(),
        |s| s.roles[1].prompt = "./private.md".into(),
        |s| s.tools[0].tool = "unavailable".into(),
        |s| s.tools.push(s.tools[0].clone()),
        |s| {
            s.tools.push(Tool {
                id: "another".into(),
                ..s.tools[0].clone()
            });
            s.roles[1].tools.push("another".into());
        },
        |s| {
            s.teams.clear();
            s.roles.remove(0);
        },
    ] {
        let mut shelf = shelf();
        change(&mut shelf);
        assert!(shelf.validate().is_err(), "{shelf:?}");
    }
}

#[test]
fn reusable_rules_validate_the_tool_of_each_attached_role() -> Result<()> {
    let mut shelf = Shelf::default();
    let hook = Hook {
        id: "ask".into(),
        name: "检查".into(),
        action: HookAction::Workflow {
            event: "before_tool".into(),
            rule: json!({"handler":"sample","tool":"delegate_task","prompt":"Check the request."}),
        },
    };
    shelf.hooks.push(hook.clone());
    shelf.validate()?;
    shelf.tools.push(Tool {
        id: "delegate".into(),
        name: "委派".into(),
        tool: "delegate_task".into(),
        ..Tool::default()
    });
    let role = Role {
        id: new_id(),
        name: "甲".into(),
        prompt: "Ask for help.".into(),
        tools: vec!["delegate".into()],
        hooks: vec![hook.id.clone()],
        ..Role::default()
    };
    shelf.roles.push(role.clone());
    shelf.validate()?;
    shelf.roles.push(Role {
        id: new_id(),
        name: "乙".into(),
        tools: vec![],
        ..role
    });
    assert!(
        shelf
            .validate()
            .unwrap_err()
            .to_string()
            .contains("delegate_task")
    );
    shelf.roles[1].hooks.clear();
    shelf.hooks.push(Hook {
        id: "second".into(),
        action: HookAction::Workflow {
            event: "after_agent".into(),
            rule: json!({"handler":"run_checks"}),
        },
        ..hook
    });
    shelf.roles[0].hooks.push("second".into());
    let draft = shelf.definition("检查", &[shelf.roles[0].id.clone()])?;
    assert_eq!(
        draft["roles"][&shelf.roles[0].id]["hooks"]["after_agent"][0]["handler"],
        "run_checks"
    );
    Ok(())
}

#[test]
fn composer_checks_role_even_when_disabled_and_only_active_keys_collide() -> Result<()> {
    let mut shelf = shelf();
    let composer = |id: &str, shortcut: &str, enabled: bool| Hook {
        id: id.into(),
        name: id.into(),
        action: HookAction::Composer {
            role: "peer".into(),
            prompt: "Polish.".into(),
            shortcut: shortcut.into(),
            enabled,
            note: true,
        },
    };
    shelf.hooks.push(composer("first", "j", true));
    shelf.hooks.push(composer("second", "j", false));
    shelf.validate()?;
    for key in ["j", "s", "t", "J", "ab", "1", "好"] {
        shelf.hooks[3] = composer("second", key, true);
        assert!(shelf.validate().is_err());
    }
    shelf.hooks[3] = composer("second", "", true);
    shelf.validate()?;
    shelf.roles[0].model = "project-alias".into();
    assert!(shelf.validate().is_err());
    shelf.roles[0].model = "provider/family/model".into();
    shelf.validate()?;
    shelf.hooks.truncate(2);
    shelf.hooks.push(composer("draft", "j", false));
    shelf.roles[0].model = "project-alias".into();
    shelf.validate()?;
    let mut only = Shelf::default();
    only.hooks.push(composer("disabled", "", false));
    assert!(only.validate().is_err());
    Ok(())
}
