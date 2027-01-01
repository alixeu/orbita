use anyhow::{Context, Result, ensure};
use orbita::settings::Settings;
use std::{
    collections::BTreeMap,
    env,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::Duration,
};

pub type Catalog = BTreeMap<String, Vec<String>>;

pub fn bundle_bin(exe: &Path) -> Result<Option<PathBuf>> {
    let Some(contents) = exe
        .parent()
        .filter(|dir| dir.ends_with("Contents/MacOS"))
        .and_then(Path::parent)
    else {
        return Ok(None);
    };
    let bin = contents.join("Resources/runtime/bin");
    anyhow::ensure!(
        bin.join("pi").is_file() && bin.join("node").is_file(),
        "Orbita runtime is incomplete. Reinstall Orbita from the disk image."
    );
    Ok(Some(bin))
}

pub fn bundled_pi() -> Option<PathBuf> {
    Some(bundle_bin(&env::current_exe().ok()?).ok()??.join("pi"))
}

// Keep credentials and model metadata other than identifiers and capabilities in Pi.
const QUERY: &str = r#"
import { ModelRuntime } from '@earendil-works/pi-coding-agent';
import { getSupportedThinkingLevels } from '@earendil-works/pi-ai';
const runtime = await ModelRuntime.create({allowModelNetwork:false});
try {
    if (runtime.getError()) process.exitCode = 1;
    else process.stdout.write(JSON.stringify(Object.fromEntries(runtime.getAvailableSnapshot().map(
        model => [`${model.provider}/${model.id}`, getSupportedThinkingLevels(model)]))));
} finally { runtime.dispose(); }
"#;

pub fn chat_catalog(dir: &Path) -> Result<Catalog> {
    discover(
        orbita::workflow::chat::ChatStream::settings(dir)?.as_ref(),
        None,
    )
}

pub struct ProjectCatalog {
    pub profiles: serde_json::Value,
    pub discovered: Result<Catalog>,
    pub revision: Option<String>,
}

pub fn bind_project_model(repo: &Path, revision: &str, selector: &str) -> Result<ProjectCatalog> {
    let runtime = orbita::Runtime::open(repo)?;
    ensure!(
        discover(Some(&runtime.settings), None)?.contains_key(selector),
        "Pi 已无法提供此模型，请重新读取项目模型。"
    );
    runtime.bind_workflow_model(revision, selector)?;
    project_catalog(repo)
}

pub fn project_catalog(repo: &Path) -> Result<ProjectCatalog> {
    let runtime = repo
        .join(".loop.toml")
        .is_file()
        .then(|| orbita::Runtime::open(repo))
        .transpose()?;
    let settings = runtime.as_ref().map(|r| &r.settings);
    let profiles = settings.map_or_else(|| serde_json::json!({}), |s| s.agents());
    let revision = runtime
        .as_ref()
        .map(|r| r.model_binding_revision())
        .transpose()?;
    Ok(ProjectCatalog {
        profiles,
        discovered: discover(settings, None),
        revision,
    })
}

pub fn catalog() -> Result<Catalog> {
    discover(None, None)
}

pub fn prediction_catalog(stop: &AtomicBool) -> Result<Catalog> {
    discover(None, Some(stop))
}

fn discover(settings: Option<&Settings>, stop: Option<&AtomicBool>) -> Result<Catalog> {
    ensure!(
        settings.is_none_or(|cfg| cfg.pi_bin == "pi"),
        "项目指定了其他 Pi 程序，请使用该程序的 /login 和 /model 检查配置。"
    );
    let (node, root) = if let Some(pi) = bundled_pi() {
        let bin = pi.parent().unwrap();
        (bin.join("node"), bin.parent().unwrap().to_owned())
    } else {
        (
            PathBuf::from("node"),
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/offline"),
        )
    };
    let mut cmd = Command::new(node);
    cmd.env_clear();
    for key in [
        "HOME",
        "PATH",
        "TMPDIR",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "PI_CODING_AGENT_DIR",
    ]
    .into_iter()
    .chain(
        settings
            .into_iter()
            .flat_map(|cfg| cfg.provider_env.iter().map(String::as_str)),
    ) {
        if !matches!(key, "ORBITA_TELEGRAM_TOKEN" | "PI_LOOP_TELEGRAM_TOKEN")
            && let Some(value) = env::var_os(key)
        {
            cmd.env(key, value);
        }
    }
    if let Some(profile) = settings
        .map(|s| s.pi_profile.as_str())
        .filter(|s| !s.is_empty())
    {
        let path = Path::new(profile);
        let path = match path.strip_prefix("~") {
            Ok(rest) => env::home_dir().context("找不到用户目录")?.join(rest),
            Err(_) => path.to_owned(),
        };
        cmd.env("PI_CODING_AGENT_DIR", std::path::absolute(path)?);
    }
    query(&mut cmd, &root, stop)
}

fn query(cmd: &mut Command, root: &Path, stop: Option<&AtomicBool>) -> Result<Catalog> {
    let message = "无法读取 Pi 模型，请检查 Pi 安装、auth.json 和 models.json 后重试。";
    cmd.current_dir(root)
        .env("PI_OFFLINE", "1")
        .args(["--input-type=module", "-e", QUERY]);
    let result = orbita::process::run(cmd, None, Duration::from_secs(12), 2_000_000, stop)
        .map_err(|_| anyhow::anyhow!(message))?;
    ensure!(result.status.success(), "{message}");
    serde_json::from_slice(&result.stdout).map_err(|_| anyhow::anyhow!(message))
}
