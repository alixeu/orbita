use std::{fs, os::unix::fs::symlink};

use anyhow::Result;
use orbita::settings::{Settings, digest, file_scope, spec_from_text, task_spec};
use serde_json::json;

const PROJECT: &str = "[project]\nallowed_paths=['src/**']\n[checks.verify]\nargv=['true']\n";

#[test]
fn task_specs_require_fields_and_have_stable_fingerprints() -> Result<()> {
    let spec = spec_from_text("迁移配置\r\n保留 \"a, b\" 与 😀。")?;
    assert_eq!(
        digest(&spec),
        "d439f470ea4e8d0fafd4539252ac149aaf3056925021432e0b4d58285d90e977"
    );
    let pasted = spec_from_text("\u{1f}段落标题\u{2028}第二段\u{1e}第三段\u{1c}")?;
    assert_eq!(pasted["title"], "段落标题");
    assert_eq!(
        digest(&pasted),
        "57e2dbec847c9b1ddac62cce7f4e3069eda2d6aa0a7f7445c2255f46d9d3dec6"
    );
    assert!(task_spec(&json!({"title":"missing fields"})).is_err());
    Ok(())
}

#[test]
fn file_scope_and_private_bindings_survive_the_layout_change() -> Result<()> {
    let allowed = file_scope(&["src/**".to_owned()])?;
    for path in [
        "src/deep/文.rs",
        "src/.hidden",
        "src/lib.rs",
        "src/.loopllm/projects/db",
        "src/name.key",
        "src/.ENV.local",
    ] {
        assert!(allowed(path), "{path}");
    }
    for path in [
        "src/.git/config",
        "src/../src/lib.rs",
        "src//file",
        "src/file\\name",
    ] {
        assert!(!allowed(path), "{path}");
    }
    assert!(file_scope(&["src/dir[a".into()])?("src/dir[a"));
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let config = "[project]\nallowed_paths=['src/**']\n[checks.verify]\nargv=['true']\n[telegram]\nchat_id=44\n";
    fs::write(root.join(".loop.toml"), config)?;
    let state_dir = root.join(".loopllm/projects/fixture");
    let original = Settings::load(&root, &state_dir)?;
    assert_eq!(original.telegram.unwrap().operators, [44]);
    fs::create_dir_all(&state_dir)?;
    let private = state_dir.join("telegram.toml");
    fs::write(&private, "[telegram]\nchat_id=-801\noperator_ids=[4,5]")?;
    let replaced = Settings::load(&root, &state_dir)?;
    assert_ne!(replaced.policy, original.policy);
    let telegram = replaced.telegram.unwrap();
    assert_eq!((telegram.chat_id, telegram.operators), (-801, vec![4, 5]));
    fs::remove_file(&private)?;
    symlink(root.join(".loop.toml"), private)?;
    assert!(Settings::load(&root, &state_dir).is_err());
    Ok(())
}

#[test]
fn workflow_bindings_are_opt_in_and_do_not_invalidate_existing_tasks() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let config = root.join(".loop.toml");
    fs::write(&config, PROJECT)?;
    let original = Settings::load(root, root)?;
    let bindings = "[workflows]\ngithub_run='流程/run.yaml'\ngithub_plan='plan.yml'\ntelegram_task='task.json'\ntelegram_brainstorm='plan.yml'\nscout='checks/manual'\n";
    for source in [
        "[workflows]\n",
        bindings,
        "[workflows]\nscout='other.yaml'\n",
    ] {
        fs::write(&config, format!("{PROJECT}{source}"))?;
        let settings = Settings::load(root, root)?;
        assert_eq!(settings.policy, original.policy);
    }
    assert_eq!(fs::read_dir(root)?.count(), 1);
    Ok(())
}

#[test]
fn workflow_bindings_reject_unknown_keys_wrong_types_and_unsafe_paths() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    for binding in [
        "workflows=[]",
        "workflows='file.yaml'",
        "[workflow]\nscout='x'",
        "[workflows]\ngithub_runs='x'",
        "[workflows]\ntelegram_brainstrom='x'",
        "[workflows]\nscout=1",
        "[workflows]\nscout=['a']",
        "[workflows.scout]\npath='a'",
    ] {
        fs::write(root.join(".loop.toml"), format!("{binding}\n{PROJECT}"))?;
        assert!(Settings::load(root, root).is_err(), "{binding}");
    }
    for path in [
        "",
        " ",
        " name.yml",
        "/tmp/a",
        "../a",
        "sub/../a",
        "sub//a",
        "sub/./a",
        "sub/",
        "~/a",
        "C:/file",
        r"sub\file",
        "a/.GIT/config",
        ".loop.toml",
        "a/.loopllm/a",
        ".EnV.local",
        "keys/id_rsa",
        "a/credentials.json",
        "a/secret.yml",
        "a/.aws/a",
        "a/.ssh/b",
        "key.PEM",
        "a.key",
    ] {
        fs::write(
            root.join(".loop.toml"),
            format!("{PROJECT}[workflows]\nscout='{path}'\n"),
        )?;
        let error = Settings::load(root, root).unwrap_err();
        assert!(
            error.to_string().contains("workflows.scout"),
            "{path:?}: {error}"
        );
    }
    Ok(())
}

#[test]
fn retired_controls_and_unknown_budgets_fail_closed() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    for entry in [
        "[run]\nweb_research_mode='direct'",
        "[run]\nweb_research_mode='delegate'",
        "[run]\nmax_steps=2",
        "[run]\nweb_research_mode='unknown'",
        "[run]\nweb_research_mode=1",
        "[run]\nweb_research_mode=false",
        "[pi]\nmodel_id='retired'",
        "[pi.agents.review]\nmodel_id='retired'",
        "[telegram]\nchat_id=44\noperators=[99]",
        "[github]\nrepository='a/b'\nbranch='main'\nworkflow='.github/workflows/a.yml'\nrequired_job='ci'\nrequire_app_write=true",
        "[runs]\nweb_research_limit=0",
        "[run]\nweb_reseach_limit=0",
        "[pi.agents.task_planner]\ndelegate_roles=[]",
        "[pi.agents.research_lead]\ndelegate_roles=['researcher']",
    ] {
        fs::write(root.join(".loop.toml"), format!("{PROJECT}{entry}\n"))?;
        assert!(Settings::load(root, root).is_err(), "accepted {entry}");
    }
    Ok(())
}

#[test]
fn web_access_defaults_to_unlimited_and_respects_explicit_limits() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let path = root.join(".loop.toml");
    fs::write(&path, PROJECT)?;
    assert_eq!(Settings::load(root, root)?.web_research_limit, -1);
    assert_eq!(Settings::load(root, root)?.web_request_limit, 0);
    for limit in [0, 1, 5, 128, 129, 1000] {
        fs::write(
            root.join(".loop.toml"),
            format!("{PROJECT}[run]\nweb_request_limit={limit}\n"),
        )?;
        assert_eq!(Settings::load(root, root)?.web_request_limit, limit);
    }
    fs::write(&path, format!("{PROJECT}[run]\nweb_request_limit=-1\n"))?;
    assert!(Settings::load(root, root).is_err());
    for limit in [-1, 0, 1, 12, 32, 300] {
        fs::write(
            &path,
            format!("{PROJECT}[run]\nweb_research_limit={limit}\n"),
        )?;
        assert_eq!(Settings::load(root, root)?.web_research_limit, limit);
    }
    for invalid in ["-2", "1.5", "'4'", "true"] {
        fs::write(
            &path,
            format!("{PROJECT}[run]\nweb_research_limit={invalid}\n"),
        )?;
        let error = Settings::load(root, root).unwrap_err();
        assert!(
            error.to_string().contains("run.web_research_limit"),
            "{invalid}: {error}"
        );
    }
    Ok(())
}

#[test]
fn task_budgets_change_dispatch_without_invalidating_the_plan() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let path = root.join(".loop.toml");
    fs::write(&path, PROJECT)?;
    let defaults = Settings::load(root, root)?;
    assert_eq!(defaults.task_token_limit, 0);
    assert_eq!(defaults.task_session_limit, 0);
    fs::write(
        &path,
        format!("{PROJECT}[run]\ntask_token_limit=123456\ntask_session_limit=42\n"),
    )?;
    let settings = Settings::load(root, root)?;
    assert_eq!(settings.task_token_limit, 123456);
    assert_eq!(settings.task_session_limit, 42);
    assert_eq!(settings.policy, defaults.policy);
    for key in ["task_session_limit", "task_token_limit"] {
        for invalid in ["-1", "1.5", "'4'", "true"] {
            fs::write(&path, format!("{PROJECT}[run]\n{key}={invalid}\n"))?;
            let error = Settings::load(root, root).unwrap_err();
            assert!(error.to_string().contains(key));
        }
    }
    Ok(())
}

#[test]
fn session_tool_budget_defaults_to_unlimited_and_requires_an_integer() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let path = root.join(".loop.toml");
    fs::write(&path, PROJECT)?;
    assert_eq!(Settings::load(root, root)?.max_tool_calls, 0);
    for limit in [0, 1, 10_000, 10_001] {
        fs::write(&path, format!("{PROJECT}[run]\nmax_tool_calls={limit}\n"))?;
        assert_eq!(Settings::load(root, root)?.max_tool_calls, limit);
    }
    for invalid in ["-1", "9007199254740992", "1.5", "'4'"] {
        fs::write(&path, format!("{PROJECT}[run]\nmax_tool_calls={invalid}\n"))?;
        let error = Settings::load(root, root).unwrap_err();
        assert!(error.to_string().contains("run.max_tool_calls"));
    }
    Ok(())
}

#[test]
fn roles_inherit_thinking_independently_of_literal_model_ids() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let path = root.join(".loop.toml");
    fs::write(
        &path,
        format!(
            "{PROJECT}\n[pi]\nmodel='custom/family:free:high'\nthinking='high'\n[pi.agents.scout]\nthinking='off'\n[pi.agents.task_planner]\nmodel='My custom model'\n[pi.agents.implement]\nmodel='other/id:max'\n"
        ),
    )?;
    let settings = Settings::load(root, root)?;
    let default = json!({"model":"custom/family:free:high", "thinking":"high"});
    assert_eq!(
        settings.agents(),
        json!({
            "default":default, "review":default, "research_review":default, "web_researcher":default, "github_editor":default,
            "scout":{"model":"custom/family:free:high","thinking":"off"},
            "task_planner":{"model":"My custom model","thinking":"high"},
            "research_lead":{"model":"My custom model","thinking":"high"},
            "researcher":{"model":"My custom model","thinking":"high"},
            "research_designer":{"model":"My custom model","thinking":"high"},
            "implement":{"model":"other/id:max","thinking":"high"}
        })
    );
    assert_eq!(json!(settings.agent("default")), default);
    for level in ["off", "minimal", "low", "medium", "high", "xhigh", "max"] {
        fs::write(&path, format!("{PROJECT}[pi]\nthinking='{level}'\n"))?;
        assert_eq!(
            json!(Settings::load(root, root)?.agent("scout")),
            json!({"model":null, "thinking":level})
        );
    }
    fs::write(&path, PROJECT)?;
    assert!(
        Settings::load(root, root)?
            .agents()
            .as_object()
            .unwrap()
            .values()
            .all(|role| role == &json!({"model":null,"thinking":null}))
    );
    Ok(())
}

#[test]
fn retired_thinking_ranges_never_silently_select_a_lower_effort() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let path = root.join(".loop.toml");
    let range = "thinking_min='low'\nthinking_max='xhigh'";
    for invalid in [
        format!("[pi]\nmodel='x'\n{range}"),
        format!("[pi.agents.implement]\nmodel='x'\n{range}"),
        format!("[pi.agents.researcher]\nmodel='x'\n{range}"),
        format!("[pi.agents.research_designer]\nmodel='x'\n{range}"),
        format!("[pi.agents.review]\nmodel='x'\n{range}"),
        format!("[pi.agents.task_planner]\nmodel='x'\n{range}"),
        format!("[pi]\nmodel='x'\n[pi.agents.implement]\n{range}"),
        format!("[pi.agents.implement]\nmodel='x'\nthinking='low'\n{range}"),
        "[pi.agents.review]\nmodel='x'\nthinking_min='low'".into(),
        "[pi.agents.review]\nmodel='x'\nthinking_max='high'".into(),
        "[pi.agents.review]\nmodel='x'\nthinking_min='high'\nthinking_max='medium'".into(),
        "[pi.agents.review]\nmodel='x'\nthinking_min='auto'\nthinking_max='high'".into(),
        "[pi.agents.review]\nmodel='x'\nthinking_min='off'\nthinking_max='auto'".into(),
    ] {
        fs::write(&path, format!("{PROJECT}{invalid}\n"))?;
        assert!(Settings::load(root, root).is_err(), "{invalid}");
    }
    Ok(())
}

#[test]
fn old_role_names_are_rejected() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let path = root.join(".loop.toml");
    for role in ["plan", "boss", "big_boss", "analyst", "topic_lead"] {
        fs::write(
            &path,
            format!("{PROJECT}\n[pi.agents.{role}]\nmodel='old'\n"),
        )?;
        assert!(Settings::load(root, root).is_err(), "{role}");
    }
    Ok(())
}

#[test]
fn invalid_agent_configuration_cannot_fall_back_silently() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let path = root.join(".loop.toml");
    for invalid in [
        "[pi.agents.reveiw]\nmodel='x'",
        "[pi.agents.default]",
        "[pi.agents.doctor]",
        "[pi.agents]\nreview=[]",
        "[pi.agents]\nreview=['alias','high']",
        "[pi]\nagents=[]",
        "[pi]\nthinkng='high'",
        "[pi.agents.review]\nmodle='x'",
        "[pi.agents.task_planner]\nthinking='highest'",
        "[pi]\nmodel='   '",
        "[pi.agents.task_planner]\nmodel=''",
        "[pi]\nmodel=''",
        "[pi]\nmodel=3",
        "[pi]\nmodel='--unsafe'",
        "[pi.agents.review]\nmodel=' -x'",
        "[pi]\nthinking=false",
        "[pi]\nmodel=\"a\\nb\"",
        "[pi]\nthinking='low'\nthinking='high'",
    ] {
        let source = format!("{PROJECT}{invalid}\n");
        fs::write(&path, &source)?;
        assert!(Settings::load(root, root).is_err(), "{invalid}");
        assert_eq!(fs::read_to_string(&path)?, source);
    }
    for root_array in ["pi=[]", "pi=['binary']"] {
        fs::write(&path, format!("{root_array}\n{PROJECT}"))?;
        assert!(Settings::load(root, root).is_err(), "{root_array}");
    }
    fs::write(&path, PROJECT)?;
    let target = root.join("other.toml");
    fs::rename(&path, &target)?;
    symlink(&target, &path)?;
    assert!(Settings::load(root, root).is_err());
    assert_eq!(fs::read_to_string(&target)?, PROJECT);
    Ok(())
}

#[test]
fn native_access_preserves_explicit_paths_and_rejects_execution_modes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let path = root.join(".loop.toml");
    fs::write(
        &path,
        "[project]\nallowed_paths=['src/**']\nreadable_paths=['src/**','README.md']\nauto_paths=['src/**']\n[checks.verify]\nargv=['true']\n",
    )?;
    let settings = Settings::load(root, root)?;
    assert_eq!(settings.allowed_paths, ["src/**"]);
    assert_eq!(settings.readable_paths, ["src/**", "README.md"]);
    for path in ["src/lib.rs", "README.md", ".env"] {
        assert!(settings.paths(&json!([path]), false).is_ok());
        assert_eq!(
            settings.paths(&json!([path]), true).is_ok(),
            path == "src/lib.rs"
        );
    }
    for mode in ["native", "restricted", "unknown"] {
        fs::write(
            &path,
            format!("[project]\nexecution='{mode}'\n[checks.verify]\nargv=['true']\n"),
        )?;
        let error = Settings::load(root, root).unwrap_err().to_string();
        assert!(
            error.contains("unknown field `execution`") && error.contains("in `project`"),
            "execution={mode}: {error}"
        );
    }
    Ok(())
}
