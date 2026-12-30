use super::*;
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    sync::Barrier,
    thread,
};

const PROJECT: &str = "[project]\nallowed_paths=['src/**']\n[checks.verify]\nargv=['true']\n";

fn apply(root: &Path, state: &Path, command: &str) -> Result<Value> {
    let (edit, _) = ConfigEdit::preview(root, state, command)?;
    edit.save(root, state)?;
    Ok(Settings::load(root, state)?.agents())
}

#[test]
fn zero_and_negative_limits_describe_their_effect() {
    assert_eq!(display_limit("web_research_limit", 0), "0（关闭联网研究）");
    assert_eq!(display_limit("web_research_limit", -1), "-1（不限）");
    for key in [
        "task_token_limit",
        "task_session_limit",
        "web_request_limit",
        "max_tool_calls",
    ] {
        assert_eq!(display_limit(key, 0), "0（不限）");
        assert_eq!(display_limit(key, 10), "10");
    }
}

#[test]
fn preview_preserves_literal_ids_and_the_field_not_being_edited() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let path = root.join(".loop.toml");
    let source =
        "[pi.agents.review]\nmodel='fixture/review:high' # model\nthinking='low' # level\n";
    for (command, model, level) in [
        ("thinking review high", "fixture/review:high", "high"),
        ("model review fixture/fast", "fixture/fast", "low"),
    ] {
        fs::write(&path, source)?;
        let (edit, summary) = ConfigEdit::preview(root, root, command)?;
        assert!(summary.contains("当前：fixture/review:high · low"));
        assert!(summary.ends_with(&format!("保存后：{model} · {level}")));
        assert_eq!(fs::read_to_string(&path)?, source);
        edit.save(root, root)?;
        let edited = fs::read_to_string(&path)?;
        assert!(edited.contains("# model") && edited.contains("# level"));
        assert_eq!(
            Settings::load(root, root)?.agents()["review"],
            json!({"model":model,"thinking":level})
        );
    }
    Ok(())
}

#[test]
fn editing_independent_fields_preserves_comments_mode_and_private_binding() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let state = root.join("state");
    fs::create_dir(&state)?;
    let binding = "[telegram]\nchat_id=99\n";
    fs::write(state.join("telegram.toml"), binding)?;
    let source = format!(
        "\u{feff}{PROJECT}\n[telegram]\nchat_id=42 # project binding\n[pi] # pi configuration\nmodel = 'base:high'  # default selector\nthinking='low'\nprofile  =  '/config/pi'\n[pi.agents.task_planner]\n# local hint\nmodel  =  'custom:medium' # planning model\nthinking='medium'"
    ).replace('\n', "\r\n");
    let path = root.join(".loop.toml");
    fs::write(&path, &source)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640))?;
    #[cfg(target_os = "macos")]
    assert!(
        std::process::Command::new("/bin/chmod")
            .args(["+a", "everyone allow readattr"])
            .arg(&path)
            .status()?
            .success()
    );
    let original = fs::File::open(&path)?;
    let policy = Settings::load(&root, &state)?.policy;
    let agents = apply(&root, &state, "thinking default inherit")?;
    assert_eq!(
        agents["default"],
        json!({"model":"base:high", "thinking":null})
    );
    let agents = apply(&root, &state, "model task_planner inherit")?;
    assert_eq!(
        agents["task_planner"],
        json!({"model":"base:high", "thinking":"medium"})
    );
    let agents = apply(&root, &state, "thinking task_planner inherit")?;
    assert_eq!(agents["task_planner"], agents["default"]);
    let changed = Settings::load(&root, &state)?;
    assert_eq!(agents, changed.agents());
    assert_ne!(policy, changed.policy);
    assert_eq!(changed.telegram.unwrap().chat_id, 99);
    assert_eq!(fs::read_to_string(state.join("telegram.toml"))?, binding);
    let text = fs::read_to_string(&path)?;
    for comment in [
        "# project binding",
        "# pi configuration",
        "# default selector",
        "# local hint",
        "# planning model",
    ] {
        assert!(text.contains(comment), "{text}");
    }
    assert!(text.contains("profile  =  '/config/pi'"));
    assert!(text.starts_with(&format!("\u{feff}{PROJECT}").replace('\n', "\r\n")));
    assert!(!text.replace("\r\n", "").contains('\n'));
    assert_eq!(std::io::read_to_string(original)?, source);
    let meta = fs::metadata(&path)?;
    assert_eq!(meta.permissions().mode() & 0o777, 0o640);
    #[cfg(target_os = "macos")]
    assert!(
        String::from_utf8(
            std::process::Command::new("/bin/ls")
                .arg("-le")
                .arg(&path)
                .output()?
                .stdout
        )?
        .contains("everyone allow readattr")
    );
    apply(&root, &state, "thinking task_planner inherit")?;
    assert_eq!(fs::metadata(&path)?.ino(), meta.ino());
    Ok(())
}

#[test]
fn concurrent_edits_to_inline_agent_tables_keep_all_fields() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let path = root.join(".loop.toml");
    fs::write(
        &path,
        format!(
            "pi = {{ binary = 'my-pi', agents = {{ task_planner = {{ thinking = 'off' }} }} }} # inline settings\n{PROJECT}"
        ),
    )?;
    let updates = [
        "model task_planner plan-id",
        "thinking task_planner high",
        "model scout scout-id",
        "thinking scout minimal",
        "model implement platform/a:free:xhigh",
        "model default base-id",
    ];
    let barrier = Barrier::new(updates.len());
    let previews = updates.map(|cmd| ConfigEdit::preview(root, root, cmd).unwrap().0);
    thread::scope(|scope| -> Result<()> {
        let mut workers = Vec::new();
        for edit in previews {
            let barrier = &barrier;
            workers.push(scope.spawn(move || {
                barrier.wait();
                edit.save(root, root)
            }));
        }
        let mut saved = 0;
        for (cmd, worker) in updates.into_iter().zip(workers) {
            match worker.join().unwrap() {
                Ok(()) => saved += 1,
                Err(error) => {
                    assert!(error.to_string().contains("项目配置已更改"), "{error}");
                    apply(root, root, cmd)?;
                }
            }
        }
        assert_eq!(saved, 1);
        Ok(())
    })?;
    let settings = Settings::load(root, root)?;
    assert_eq!(settings.pi_bin, "my-pi");
    assert_eq!(
        settings.agents(),
        json!({
            "default":{"model":"base-id", "thinking":null}, "review":{"model":"base-id", "thinking":null},
            "research_review":{"model":"base-id", "thinking":null},

            "web_researcher":{"model":"base-id", "thinking":null},
            "github_editor":{"model":"base-id", "thinking":null},
            "research_lead":{"model":"plan-id", "thinking":"high"},
            "researcher":{"model":"plan-id", "thinking":"high"},
            "research_designer":{"model":"plan-id", "thinking":"high"},
            "task_planner":{"model":"plan-id", "thinking":"high"}, "scout":{"model":"scout-id", "thinking":"minimal"},
            "implement":{"model":"platform/a:free:xhigh", "thinking":null}
        })
    );
    apply(root, root, "model task_planner inherit")?;
    let removed = apply(root, root, "thinking task_planner inherit")?;
    assert_eq!(removed["task_planner"], removed["default"]);
    assert!(fs::read_to_string(&path)?.contains("# inline settings"));
    Ok(())
}

#[test]
fn set_adds_roles_to_implicit_dotted_and_missing_tables() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let path = root.join(".loop.toml");
    for source in [
        format!("{PROJECT}[pi.agents.task_planner]\nmodel='other'\n"),
        format!("pi.model='base'\n{PROJECT}"),
        format!("pi.agents.task_planner.model='other'\n{PROJECT}"),
        PROJECT.to_owned(),
    ] {
        fs::write(&path, source)?;
        apply(root, root, "model default base")?;
        apply(root, root, "thinking default medium")?;
        let updated = apply(root, root, "model review review-only")?;
        assert_eq!(
            updated["review"],
            json!({"model":"review-only", "thinking":"medium"})
        );
        let updated = apply(root, root, "model review inherit")?;
        assert_eq!(updated["review"], updated["default"]);
    }
    fs::write(&path, format!("{PROJECT}[pi]\nmodel='base:high'\n"))?;
    apply(root, root, "model default inherit")?;
    assert!(!fs::read_to_string(&path)?.contains("model="));
    Ok(())
}

#[test]
fn research_designer_and_review_inherit_edit_and_preserve_literal_ids() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let path = root.join(".loop.toml");

    // Inheritance chains: designer -> researcher -> task_planner -> default,
    // research_review -> review -> default.
    fs::write(
        &path,
        format!(
            "{PROJECT}[pi]\nmodel='fixture/default'\nthinking='minimal'\n[pi.agents.task_planner]\nmodel='fixture/plan'\nthinking='low'\n[pi.agents.researcher]\nmodel='fixture/base'\nthinking='medium'\n[pi.agents.research_designer]\nmodel='fixture/design:high'\nthinking='low'\n[pi.agents.review]\nmodel='fixture/review'\nthinking='medium'\n[pi.agents.research_review]\nmodel='fixture/verify'\nthinking='high'\n"
        ),
    )?;
    for (role, parent, model, thinking) in [
        (
            "research_designer",
            "researcher",
            "fixture/design:high",
            "low",
        ),
        ("researcher", "task_planner", "fixture/base", "medium"),
        ("task_planner", "default", "fixture/plan", "low"),
        ("research_review", "review", "fixture/verify", "high"),
        ("review", "default", "fixture/review", "medium"),
    ] {
        let agents = Settings::load(root, root)?.agents();
        assert_eq!(agents[role], json!({"model":model,"thinking":thinking}));
        apply(root, root, &format!("model {role} inherit"))?;
        let updated = apply(root, root, &format!("thinking {role} inherit"))?;
        let leaf = if role.contains("review") {
            "research_review"
        } else {
            "research_designer"
        };
        assert_eq!(updated[leaf], agents[parent]);
    }
    Ok(())
}

#[test]
fn profile_named_like_a_budget_previews_the_model_change() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::write(
        root.join(".loop.toml"),
        "[pi.agents.task_token_limit]\nextends='implement'\ndescription='Budget checks.'\nmodel='fixture/before'",
    )?;
    let (_, summary) = ConfigEdit::preview(root, root, "model task_token_limit fixture/after")?;
    assert!(
        summary.contains("当前：fixture/before") && summary.contains("保存后：fixture/after"),
        "{summary}"
    );
    Ok(())
}

#[test]
fn invalid_or_removed_edits_never_change_the_file() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let path = root.join(".loop.toml");
    fs::write(&path, PROJECT)?;
    for command in [
        "run web_research_mode direct",
        "run max_steps 1",
        "model unknown x",
        "model default",
        "thinking review medium..high",
        "thinking review high..low",
        "thinking researcher low..high",
        "thinking review HIGH",
    ] {
        assert!(
            ConfigEdit::preview(root, root, command).is_err(),
            "{command}"
        );
        assert_eq!(fs::read_to_string(&path)?, PROJECT);
    }
    let target = root.join("other.toml");
    fs::rename(&path, &target)?;
    symlink(&target, &path)?;
    assert!(ConfigEdit::preview(root, root, "model default x").is_err());
    assert_eq!(fs::read_to_string(&target)?, PROJECT);
    Ok(())
}
