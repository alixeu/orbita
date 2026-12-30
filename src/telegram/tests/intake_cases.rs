use super::*;
use std::fs;

const TASK: &str = "[workflows]\ntelegram_task='intake.json'\n";
const BRAINSTORM: &str = "[workflows]\ntelegram_brainstorm='intake.json'\n";

fn write_binding(root: &Path, mode: TaskMode) -> Result<()> {
    let mut definition = crate::workflow::builtin(mode)?["definition"].clone();
    definition["name"] = json!(if mode.is_development() {
        "Repair"
    } else {
        "Recovery"
    });
    fs::write(root.join("intake.json"), definition.to_string())?;
    Ok(())
}

pub(super) fn bound_fixture(mode: TaskMode) -> Result<(TempDir, Runtime)> {
    let dir = tempdir()?;
    write_binding(dir.path(), mode)?;
    let binding = if mode.is_development() {
        TASK
    } else {
        BRAINSTORM
    };
    let rt = runtime(dir.path(), &format!("{binding}{GROUP}"))?;
    Ok((dir, rt))
}

pub(super) fn registered(
    home: &Path,
    name: &str,
    config: &str,
    binding: Option<&str>,
) -> Result<Runtime> {
    let root = home.parent().unwrap().join(name);
    fs::create_dir(&root)?;
    crate::test_support::init_repo(&root)?;
    if config.contains(TASK) {
        write_binding(&root, TaskMode::Development)?;
    } else if config.contains(BRAINSTORM) {
        write_binding(&root, TaskMode::Brainstorming)?;
    }
    let mut config = format!("{config}\n");
    if let Some(binding) = binding {
        let token_file = home.parent().unwrap().join(format!("{name}.token"));
        fs::write(&token_file, binding)?;
        config.push_str(&format!("token_file={}\n", json!(token_file)));
    }
    fs::write(root.join(".loop.toml"), config)?;
    Runtime::open_in(&root, home.into())
}

fn sync(fake: &Fake, rt: &Runtime) -> Result<Value> {
    Bot {
        rt,
        transport: &|method, fields| fake.call(method, fields),
    }
    .sync("30:fixture")
}

const TOPICS: &str = "[project]\nbrainstorming_only=true\n[github_editor]\nenabled=true\nrepository='owner/topics'\nideas_category_id='DIC_test'\n";
const DEVELOPMENT: &str = "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n";

#[test]
fn shared_bot_rejects_a_damaged_inbox_before_polling() -> Result<()> {
    let dir = tempdir()?;
    let home = dir.path().canonicalize()?.join("loop-home");
    let rt = registered(
        &home,
        "alpha",
        &format!("{DEVELOPMENT}{TASK}{GROUP}"),
        Some("30:fixture"),
    )?;
    let store = Store::at(&home.join("telegram/30"));
    crate::store::private_directory(&store.directory)?;
    fs::write(&store.path, [])?;
    sync(&Fake::default(), &rt)?;
    store.write(|db| Ok(db.execute_batch("DROP TABLE events")?))?;
    let bot = Bot {
        rt: &rt,
        transport: &|_, _| panic!("polled with an incomplete inbox"),
    };
    let err = bot.sync("30:fixture").unwrap_err();
    assert!(
        err.to_string().contains("unknown or incomplete schema"),
        "{err:#}"
    );
    Ok(())
}

#[test]
fn one_bot_selects_authorized_projects_and_routes_intake_and_existing_approvals() -> Result<()> {
    let dir = tempdir()?;
    let home = dir.path().canonicalize()?.join("loop-home");
    let alpha = registered(
        &home,
        "alpha",
        &format!("{DEVELOPMENT}{TASK}{GROUP}"),
        Some("30:fixture"),
    )?;
    let topics = registered(
        &home,
        "topics",
        &format!("{TOPICS}{BRAINSTORM}{GROUP}"),
        Some("30:fixture"),
    )?;
    registered(
        &home,
        "different-bot",
        &format!("{DEVELOPMENT}{GROUP}"),
        Some("31:fixture"),
    )?;
    registered(
        &home,
        "others-only",
        &format!("{DEVELOPMENT}\n[telegram]\nchat_id=-123\noperator_ids=[98]"),
        Some("30:fixture"),
    )?;
    let fake = Fake::default();

    let raw_request = "  如何恢复？\r\n比较两个方案。\n  ";
    fake.message(-123, 84, &format!("/brainstorm {raw_request}"), None);
    sync(&fake, &alpha)?;
    let picker = fake.last_message();
    let choices = picker["reply_markup"]["inline_keyboard"]
        .as_array()
        .unwrap();
    assert_eq!(choices.len(), 2);
    assert_eq!(choices[0][0]["text"], "alpha");
    assert_eq!(choices[1][0]["text"], "topics");
    fake.click(&picker, 85, 1);
    sync(&fake, &topics)?;
    assert_eq!(fake.last_message(), picker);
    fake.click(&picker, 84, 1);
    sync(&fake, &topics)?;
    let draft = fake.last_message();
    assert!(string(&draft, "text")?.contains("topics · Recovery\n\n如何恢复？\n比较两个方案。"));
    assert!(topics.store.read(|db| db.all(false))?.is_empty());
    fake.click(&draft, 84, 0);
    fake.click(&draft, 84, 0);
    sync(&fake, &alpha)?;
    let published = topics.store.read(|db| db.all(false))?;
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].mode, TaskMode::Brainstorming);
    assert_eq!(
        published[0].data["agent_workflow"],
        crate::workflow::config::load(&topics.root.join("intake.json"))?
    );
    assert_eq!(published[0].workflow_definition()?["name"], "Recovery");
    assert_eq!(published[0].phase, "brainstorm_plan");
    assert_eq!(published[0].spec["objective"], "如何恢复？\n比较两个方案。");
    assert_eq!(published[0].spec["original_request"], raw_request);
    assert!(string(&fake.last_message(), "text")?.contains(&published[0].id));
    assert!(alpha.store.read(|db| db.all(false))?.is_empty());

    fake.message(-123, 84, "/task 提交到只读项目", None);
    sync(&fake, &alpha)?;
    assert!(string(&fake.last_message(), "text")?.contains("telegram_task"));
    assert_eq!(topics.store.read(|db| db.all(false))?.len(), 1);
    fake.message(-123, 84, "/cancel", None);
    sync(&fake, &alpha)?;
    let menu = fake.last_message();
    assert_eq!(menu["text"], "topics");
    assert_eq!(
        menu["reply_markup"]["inline_keyboard"][0][0]["text"],
        "新建 Recovery · /brainstorm"
    );
    assert!(!menu["reply_markup"].to_string().contains("/task"));

    let approval = blocked(&alpha, "Which branch?", json!({"A":"Main"}))?;
    assert_eq!(sync(&fake, &topics)?["questions_sent"], 1);
    let question = fake.last_message();
    fake.click(&question, 84, 0);
    sync(&fake, &topics)?;
    assert_eq!(
        alpha.store.get(&approval.id)?.data["decision"]["choice"],
        "A"
    );

    fake.message(-123, 84, "/project", None);
    sync(&fake, &topics)?;
    fake.click(&fake.last_message(), 84, 0);
    sync(&fake, &topics)?;
    let menu = fake.last_message();
    assert_eq!(menu["text"], "alpha");
    assert_eq!(
        menu["reply_markup"]["inline_keyboard"][0][0]["text"],
        "新建 Repair · /task"
    );
    assert!(!menu["reply_markup"].to_string().contains("/brainstorm"));
    fake.click(&menu, 84, 0);
    sync(&fake, &alpha)?;
    let input = fake.last_message();
    assert_eq!(input["reply_markup"]["force_reply"], true);
    fake.message(-123, 85, "其他操作者的回复", Some(&input));
    fake.message(-123, 84, "/task 是描述的一部分\n保留接口", Some(&input));
    sync(&fake, &topics)?;
    let single = fake.last_message();
    assert!(string(&single, "text")?.contains("Repair"));
    fake.message(-123, 84, "/project", None);
    sync(&fake, &topics)?;
    fake.click(&fake.last_message(), 84, 1);
    fake.click(&single, 84, 0);
    sync(&fake, &alpha)?;
    assert_eq!(alpha.store.read(|db| db.all(false))?.len(), 1);
    assert_eq!(topics.store.read(|db| db.all(false))?.len(), 1);
    fake.message(-123, 84, "/project", None);
    sync(&fake, &alpha)?;
    fake.click(&fake.last_message(), 84, 0);
    sync(&fake, &alpha)?;
    fake.message(-123, 84, "/task 修复导入", None);
    sync(&fake, &alpha)?;
    fake.click(&fake.last_message(), 84, 0);
    sync(&fake, &topics)?;
    let single = alpha.store.read(|db| db.all(false))?.pop().unwrap();
    assert_eq!(single.mode, TaskMode::Development);
    assert_eq!(
        single.data["agent_workflow"],
        crate::workflow::config::load(&alpha.root.join("intake.json"))?
    );
    assert_eq!(single.workflow_definition()?["name"], "Repair");
    assert_eq!(single.spec["objective"], "修复导入");
    Ok(())
}

#[test]
fn unbound_commands_never_import_a_workflow_from_the_message() -> Result<()> {
    let (_dir, rt) = fixture()?;
    write_binding(&rt.root, TaskMode::Development)?;
    let file = rt.root.join("intake.json");
    select_project(&rt, None)?;
    let fake = Fake::default();
    for (command, key) in [
        ("/task", "telegram_task"),
        ("/brainstorm", "telegram_brainstorm"),
    ] {
        fake.message(-123, 84, &format!("{command} {}", file.display()), None);
        fake.sync(&rt)?;
        let reply = fake.last_message();
        let text = string(&reply, "text")?;
        assert!(
            text.contains("未绑定工作流") && text.contains(key),
            "{text}"
        );
        assert!(!text.contains("intake.json"));
        assert!(reply["reply_markup"].is_null());
    }
    assert!(rt.store.read(|db| db.all(false))?.is_empty());
    Ok(())
}

#[test]
fn configured_snapshot_determines_delivery_even_for_the_task_command() -> Result<()> {
    let dir = tempdir()?;
    write_binding(dir.path(), TaskMode::Brainstorming)?;
    let rt = runtime(dir.path(), &format!("{TASK}{GROUP}"))?;
    select_project(&rt, None)?;
    let fake = Fake::default();
    fake.message(-123, 84, "/task Compare storage options", None);
    fake.sync(&rt)?;
    let preview = fake.last_message();
    assert!(string(&preview, "text")?.contains("Recovery"));
    fake.click(&preview, 84, 0);
    fake.sync(&rt)?;
    let tasks = rt.store.read(|db| db.all(false))?;
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].mode, TaskMode::Brainstorming);
    assert_eq!(tasks[0].workflow_definition()?["name"], "Recovery");
    Ok(())
}

#[test]
fn preview_never_publishes_a_replaced_broken_or_removed_workflow() -> Result<()> {
    let (_dir, rt) = bound_fixture(TaskMode::Development)?;
    select_project(&rt, None)?;
    let fake = Fake::default();
    fake.message(-123, 84, "/task Check the import", None);
    fake.sync(&rt)?;
    let preview = fake.last_message();
    assert!(string(&preview, "text")?.contains("Repair"));
    let file = rt.root.join("intake.json");
    let mut changed: Value = serde_json::from_slice(&fs::read(&file)?)?;
    changed["roles"]["developer"]["prompt"] = json!("Use another implementation plan.");
    let expect_refusal = |expected: &str| -> Result<()> {
        fake.click(&preview, 84, 0);
        fake.sync(&rt)?;
        let calls = fake.calls.borrow();
        let (_, response) = calls
            .iter()
            .rev()
            .find(|(method, _)| method == "answerCallbackQuery")
            .unwrap();
        let text = string(response, "text")?;
        assert!(
            text.contains(expected) && !text.contains("intake.json"),
            "{text}"
        );
        assert!(rt.store.read(|db| db.all(false))?.is_empty());
        Ok(())
    };
    fs::write(&file, changed.to_string())?;
    expect_refusal("工作流已变更")?;
    fs::write(&file, "invalid workflow")?;
    expect_refusal("工作流校验失败")?;
    fs::write(rt.root.join(".loop.toml"), format!("{DEVELOPMENT}{GROUP}"))?;
    expect_refusal("未绑定工作流")?;
    Ok(())
}

#[test]
fn publish_validates_the_selected_workflow_before_inserting_a_task() -> Result<()> {
    let (_dir, mut rt) = bound_fixture(TaskMode::Development)?;
    select_project(&rt, None)?;
    let fake = Fake::default();
    fake.message(-123, 84, "/task 修复导入", None);
    fake.sync(&rt)?;
    let preview = fake.last_message();
    rt.settings.checks.clear();
    fake.click(&preview, 84, 0);
    fake.sync(&rt)?;
    assert!(rt.store.read(|db| db.all(false))?.is_empty());
    assert!(fake.calls.borrow().iter().any(|(method, fields)| {
        method == "answerCallbackQuery"
            && fields["text"]
                .as_str()
                .is_some_and(|text| text.contains("工作流校验失败"))
    }));
    Ok(())
}

#[test]
fn brainstorm_publish_leaves_context_to_parent() -> Result<()> {
    let dir = tempdir()?;
    let home = dir.path().canonicalize()?.join("loop-home");
    let rt = registered(
        &home,
        "alpha",
        &format!("{DEVELOPMENT}{BRAINSTORM}{GROUP}"),
        Some("30:fixture"),
    )?;
    let fake = Fake::default();
    fake.message(-123, 84, "/brainstorm Compare storage options", None);
    sync(&fake, &rt)?;
    fake.click(&fake.last_message(), 84, 0);
    sync(&fake, &rt)?;
    let preview = fake.last_message();
    let rows = &preview["reply_markup"]["inline_keyboard"];
    assert_eq!(rows.as_array().unwrap().len(), 3);
    assert_eq!(rows[0][0]["text"], "发布");
    assert_eq!(rows[1][0]["text"], "修改描述");
    fake.click(&preview, 84, 0);
    sync(&fake, &rt)?;
    let tasks = rt.store.read(|db| db.all(false))?;
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].mode, TaskMode::Brainstorming);
    assert_eq!(tasks[0].spec["objective"], "Compare storage options");
    assert!(tasks[0].data.get("pass_context").is_none());

    Ok(())
}

#[test]
fn a_running_project_delivers_its_own_config_receipt_after_reload() -> Result<()> {
    let dir = tempdir()?;
    let home = dir.path().canonicalize()?.join("loop-home");
    let rt = registered(
        &home,
        "alpha",
        &format!("{DEVELOPMENT}{GROUP}"),
        Some("30:fixture"),
    )?;
    let fake = Fake::default();
    fake.message(-123, 84, "/config model review test/model", None);
    sync(&fake, &rt)?;
    fake.click(&fake.last_message(), 84, 0);
    sync(&fake, &rt)?;
    fake.click(&fake.last_message(), 84, 0);
    assert!(sync(&fake, &rt).is_err());
    let reloaded = Runtime::open_in(&rt.root, home)?;
    assert_eq!(reloaded.settings.agents()["review"]["model"], "test/model");
    sync(&fake, &reloaded)?;
    assert!(string(&fake.last_message(), "text")?.contains("已保存"));
    Ok(())
}

#[test]
fn config_preview_targets_the_selected_project_and_rejects_stale_writes() -> Result<()> {
    let dir = tempdir()?;
    let home = dir.path().canonicalize()?.join("loop-home");
    let config = format!("{DEVELOPMENT}{GROUP}");
    let alpha = registered(&home, "alpha", &config, Some("30:fixture"))?;
    let beta = registered(&home, "beta", &config, Some("30:fixture"))?;
    let file = beta.root.join(".loop.toml");
    let original = fs::read_to_string(&file)?;
    let fake = Fake::default();
    fake.message(-123, 84, "/config", None);
    sync(&fake, &alpha)?;
    fake.click(&fake.last_message(), 84, 1);
    sync(&fake, &alpha)?;
    let input = fake.last_message();
    assert!(string(&input, "text")?.contains("beta · 项目配置"));
    fake.message(-123, 84, "thinking review high", Some(&input));
    sync(&fake, &alpha)?;
    let preview = fake.last_message();
    assert!(string(&preview, "text")?.contains("保存后"));
    assert_eq!(fs::read_to_string(&file)?, original);
    fake.click(&preview, 85, 0);
    sync(&fake, &alpha)?;
    assert_eq!(fs::read_to_string(&file)?, original);
    fake.click(&preview, 84, 0);
    sync(&fake, &alpha)?;
    let settings = crate::settings::Settings::load(&beta.root, &beta.store.directory)?;
    assert_eq!(settings.agents()["review"]["thinking"], "high");
    assert_ne!(alpha.settings.agents()["review"]["thinking"], "high");
    fake.message(-123, 84, "/config run poll_interval 4", None);
    sync(&fake, &alpha)?;
    let preview = fake.last_message();
    let concurrent = format!("{}\n# local edit\n", fs::read_to_string(&file)?);
    fs::write(&file, &concurrent)?;
    fake.click(&preview, 84, 0);
    sync(&fake, &alpha)?;
    assert_eq!(fs::read_to_string(&file)?, concurrent);
    assert!(string(&fake.last_message(), "text")?.contains("保存失败"));
    fake.message(-123, 84, "/config run poll_interval 4", None);
    sync(&fake, &alpha)?;
    fake.click(&fake.last_message(), 84, 0);
    sync(&fake, &alpha)?;
    assert_eq!(
        crate::settings::Settings::load(&beta.root, &beta.store.directory)?.poll_interval,
        4
    );
    assert!(string(&input, "text")?.contains("compare_baseline_checks = false"));
    fake.message(-123, 84, "/config run compare_baseline_checks true", None);
    sync(&fake, &alpha)?;
    let preview = fake.last_message();
    assert!(string(&preview, "text")?.contains("保存后：true"));
    assert!(string(&preview, "text")?.contains("旧计划失效"));
    assert!(
        !crate::settings::Settings::load(&beta.root, &beta.store.directory)?
            .compare_baseline_checks
    );
    fake.click(&preview, 84, 0);
    sync(&fake, &alpha)?;
    assert!(
        crate::settings::Settings::load(&beta.root, &beta.store.directory)?.compare_baseline_checks
    );
    assert!(!alpha.settings.compare_baseline_checks);
    assert!(string(&input, "text")?.contains("pending_review_limit = 0"));
    let before = crate::settings::Settings::load(&beta.root, &beta.store.directory)?.policy;
    for key in [
        "pending_review_limit",
        "host_work_limit",
        "max_load_percent",
        "min_memory_mb",
        "min_disk_mb",
    ] {
        fake.message(-123, 84, &format!("/config run {key} 3"), None);
        sync(&fake, &alpha)?;
        let preview = fake.last_message();
        assert!(string(&preview, "text")?.contains("保存后：3"));
        fake.click(&preview, 84, 0);
        sync(&fake, &alpha)?;
    }
    let settings = crate::settings::Settings::load(&beta.root, &beta.store.directory)?;
    assert_eq!(settings.policy, before);
    assert!(settings.scheduling.values().iter().all(|(_, v)| *v == 3));
    assert_eq!(alpha.settings.scheduling, Default::default());
    Ok(())
}

#[test]
fn start_lists_registered_projects_using_the_machine_binding() -> Result<()> {
    let dir = tempdir()?;
    let home = dir.path().canonicalize()?.join("loop-home");
    fs::create_dir(&home)?;
    let token_file = home.join("token");
    fs::write(&token_file, "30:fixture")?;
    fs::write(
        home.join("telegram.toml"),
        format!("{GROUP}token_file={}\n", json!(token_file)),
    )?;
    let runner = registered(&home, "alpha", DEVELOPMENT, None)?;
    registered(&home, "beta", DEVELOPMENT, None)?;
    registered(
        &home,
        "other-bot",
        &format!("{DEVELOPMENT}{GROUP}"),
        Some("31:fixture"),
    )?;
    let fake = Fake::default();
    fake.message(-123, 84, "/start", None);
    sync(&fake, &runner)?;
    let menu = fake.last_message();
    let rows = menu["reply_markup"]["inline_keyboard"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][0]["text"], "alpha");
    assert_eq!(rows[1][0]["text"], "beta");
    Ok(())
}

#[test]
fn a_project_using_the_environment_joins_after_verifying_its_own_bot() -> Result<()> {
    let dir = tempdir()?;
    let home = dir.path().canonicalize()?.join("loop-home");
    let config = format!("{DEVELOPMENT}{GROUP}");
    let alpha = registered(&home, "alpha", &config, Some("30:fixture"))?;
    let peer = registered(&home, "beta", &config, None)?;
    let fake = Fake::default();
    fake.message(-123, 84, "/start", None);
    sync(&fake, &alpha)?;
    let picker = fake.last_message();
    assert_eq!(
        picker["reply_markup"]["inline_keyboard"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    sync(&fake, &peer)?;
    fake.message(-123, 84, "/project", None);
    sync(&fake, &alpha)?;
    let picker = fake.last_message();
    let choices = picker["reply_markup"]["inline_keyboard"]
        .as_array()
        .unwrap();
    assert_eq!(choices.len(), 2);
    assert_eq!(choices[1][0]["text"], "beta");
    Ok(())
}

#[test]
fn bot_lock_and_rate_limit_are_shared_by_project_runners() -> Result<()> {
    let dir = tempdir()?;
    let home = dir.path().canonicalize()?.join("loop-home");
    let rt = registered(
        &home,
        "alpha",
        &format!("{DEVELOPMENT}{GROUP}"),
        Some("30:fixture"),
    )?;
    let directory = home.join("telegram/30");
    crate::store::private_directory(&directory)?;
    let lock = crate::state::try_runtime_lock(&directory)?.unwrap();
    let fake = Fake::default();
    assert_eq!(sync(&fake, &rt)?["polling"], false);
    assert!(fake.calls.borrow().is_empty());
    lock.unlock()?;
    drop(lock);
    assert_eq!(sync(&fake, &rt)?["updates"], 0);

    let peer = registered(
        &home,
        "beta",
        &format!("{DEVELOPMENT}{GROUP}"),
        Some("30:fixture"),
    )?;
    let error = Bot {
        rt: &rt,
        transport: &|method, fields| {
            if method == "getUpdates" {
                return api_result(
                    method,
                    "fixture",
                    br#"{"ok":false,"error_code":429,"parameters":{"retry_after":20}}"#,
                );
            }
            fake.call(method, fields)
        },
    }
    .sync("30:fixture")
    .unwrap_err();
    assert_eq!(retry_after(&error), Some(20));
    let calls = fake.calls.borrow().len();
    assert_eq!(sync(&fake, &peer)?["polling"], false);
    assert_eq!(fake.calls.borrow().len(), calls);
    Ok(())
}
