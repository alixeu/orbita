pub(crate) mod agents;
pub(crate) mod checks;
mod github_app;
pub(crate) mod project_edit;
mod workflows;

pub use agents::AgentConfig;
pub(crate) use workflows::open_workflow_file;

use std::os::unix::fs::MetadataExt;
use std::{
    collections::{BTreeMap, HashSet},
    env, fs, io,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::SystemTime,
};

use anyhow::{Context, Result, ensure};
use glob::Pattern;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, ser::Formatter};
use sha2::{Digest, Sha256};

pub const SPEC_TEXT_LIMIT: usize = 4000;
pub const UNBORN_BASE: &str = "unborn";
pub(crate) const DEFAULT_CONSTRAINTS: &str =
    "Follow the constraints in the task description and the configured writable scope.";
pub(crate) const DEFAULT_ACCEPTANCE: &str =
    "Implement the expected behavior described in the task and pass the configured checks.";
pub(crate) const TITLE_LIMIT: usize = 180;

// Authorization comments and Telegram fingerprints in existing queues use these JSON separators.
struct DigestFormat;
impl Formatter for DigestFormat {
    fn begin_array_value<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }
    fn begin_object_key<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.begin_array_value(w, first)
    }
    fn begin_object_value<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b": ")
    }
}

pub fn digest(value: &Value) -> String {
    // The desktop enables serde_json/preserve_order. Keep the same sorted
    // object keys and queue-specific separators in every build.
    let sorted = (value.is_object() || value.is_array())
        .then(|| crate::orchestration::records::canonicalize(value));
    let mut hash = Sha256::new();
    sorted
        .as_ref()
        .unwrap_or(value)
        .serialize(&mut serde_json::Serializer::with_formatter(
            &mut hash,
            DigestFormat,
        ))
        .expect("hashing JSON is infallible");
    format!("{:x}", hash.finalize())
}

#[test]
fn digest_preserves_queue_bytes_across_json_map_backends() {
    let data = json!({"z":[3,{"b":false,"a":1}],"a":{"y":"v","b":null}});
    let queue_bytes = br#"{"a": {"b": null, "y": "v"}, "z": [3, {"a": 1, "b": false}]}"#;
    let expected = format!("{:x}", Sha256::digest(queue_bytes));
    assert_eq!(digest(&data), expected);
    assert_eq!(
        digest(&serde_json::from_slice(queue_bytes).unwrap()),
        expected
    );
    assert_ne!(
        digest(&json!({"a":{"b":null,"y":"v"},"z":[{"a":1,"b":false},3]})),
        expected
    );
}

fn binary_digest() -> Result<String> {
    type Identity = (u64, u64, SystemTime);
    static CACHE: Mutex<Option<(Identity, String)>> = Mutex::new(None);
    let mut file = fs::File::open(env::current_exe()?)?;
    let meta = file.metadata()?;
    let identity = (meta.ino(), meta.len(), meta.modified()?);
    let mut cache = CACHE.lock().expect("binary digest cache poisoned");
    if let Some((key, hash)) = &*cache
        && *key == identity
    {
        return Ok(hash.clone());
    }
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash)?;
    let hash = format!("{:x}", hash.finalize());
    *cache = Some((identity, hash.clone()));
    Ok(hash)
}

pub fn valid_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && crate::lower_hex(value)
}

pub(crate) fn commit_sha(value: &Value) -> Option<&str> {
    value.as_str().filter(|sha| valid_sha(sha))
}

pub fn clean_path(path: &str) -> Result<&str> {
    ensure!(
        path.chars().count() <= 500
            && !path.contains('\\')
            && !path.chars().any(|c| c < ' ')
            && path.split('/').all(|s| !matches!(s, "" | "." | "..")),
        "Invalid repository path: {path:?}"
    );
    Ok(path)
}

pub fn reserved_git_path(path: &str) -> bool {
    path.split('/')
        .any(|part| part.eq_ignore_ascii_case(".git"))
}

fn pattern(value: &str) -> Result<Pattern> {
    // Existing .loop.toml uses fnmatch: each star can match a slash, including in `**`.
    let mut glob = value.to_owned();
    while glob.contains("**") {
        glob = glob.replace("**", "*");
    }
    loop {
        match Pattern::new(&glob) {
            Ok(pattern) => return Ok(pattern),
            Err(error) => {
                // fnmatch treats an unmatched opening bracket as a literal filename character.
                let Some((index, '[')) = glob.char_indices().nth(error.pos) else {
                    return Err(error).with_context(|| format!("Invalid path pattern {value:?}"));
                };
                glob.replace_range(index..index + 1, "[[]");
            }
        }
    }
}

pub fn file_scope(patterns: &[String]) -> Result<impl Fn(&str) -> bool + use<>> {
    let compiled = patterns
        .iter()
        .map(|p| pattern(p))
        .collect::<Result<Vec<_>>>()?;
    Ok(move |path: &str| {
        clean_path(path).is_ok()
            && !reserved_git_path(path)
            && compiled.iter().any(|p| p.matches(path))
    })
}

// Persisted specifications use Python's str.strip and str.splitlines conventions.
fn spec_whitespace(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\x1c'..='\x1f')
}

pub fn literal(value: &Value, label: &str, limit: usize) -> Result<String> {
    let text = value.as_str().unwrap_or_default();
    let trimmed = text.trim_matches(spec_whitespace);
    ensure!(
        !trimmed.is_empty() && !text.contains('\0') && text.chars().count() <= limit,
        "{label} must be nonempty text of at most {limit} characters."
    );
    Ok(trimmed.to_owned())
}

// Operator input widgets have separate transport limits. Persist the full
// task and verification text, including delegated work and archived handoffs.
pub(crate) fn task_text(value: &Value, label: &str) -> Result<String> {
    let text = value
        .as_str()
        .unwrap_or_default()
        .trim_matches(spec_whitespace);
    ensure!(
        !text.is_empty() && !text.contains('\0'),
        "{label} must be nonempty text."
    );
    Ok(text.into())
}

pub fn task_spec(raw: &Value) -> Result<Value> {
    let title = literal(&raw["title"], "title", TITLE_LIMIT)?;
    ensure!(
        !title.contains(['\n', '\r']),
        "The task title must fit on one line."
    );
    let mut spec = json!({"title":title});
    for key in ["objective", "constraints", "acceptance_criteria"] {
        spec[key] = task_text(&raw[key], key)?.into();
    }
    if let Some(original) = raw["original_request"].as_str()
        && spec_from_text(original)?["objective"] == spec["objective"]
    {
        spec["original_request"] = json!(original);
    }
    Ok(spec)
}

pub fn spec_from_text(text: &str) -> Result<Value> {
    let objective = task_text(&json!(text), "task description")?
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let title: String = objective
        .split([
            '\n', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
        ])
        .next()
        .unwrap_or_default()
        .chars()
        .take(TITLE_LIMIT)
        .collect();
    Ok(
        json!({"title":title.trim_end_matches(spec_whitespace), "objective":objective,
        "constraints":DEFAULT_CONSTRAINTS, "acceptance_criteria":DEFAULT_ACCEPTANCE}),
    )
}

pub fn normalize_issue_labels<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<Vec<String>> {
    let mut labels = Vec::new();
    let mut seen = HashSet::new();
    for name in names {
        let name = name.trim();
        ensure!(
            (1..=50).contains(&name.chars().count()) && !name.chars().any(char::is_control),
            "Each Issue label must contain 1 to 50 characters and fit on one line."
        );
        if seen.insert(name.to_lowercase()) {
            labels.push(name.to_owned());
        }
    }
    Ok(labels)
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubSettings {
    #[serde(default)]
    pub require_app_writes: bool,
    /// Open issues bearing this label can receive operator-authored dispatch commands.
    pub dispatch_label: Option<String>,
    pub plan_category_id: Option<String>,
    pub project_board: Option<ProjectBoard>,
    pub project_issue_status_label: Option<String>,
    #[serde(default)]
    pub propose_security_fixes: bool,
    pub repository: String,
    pub branch: String,
    #[serde(default, rename = "operator_ids")]
    pub operators: Vec<i64>,
    #[serde(default)]
    pub issue_labels: Vec<String>,
    pub workflow: String,
    pub required_job: String,
    #[serde(default = "actions")]
    pub ci_source: String,
    pub status_actor: Option<i64>,
}
fn actions() -> String {
    "actions".into()
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectBoard {
    pub project_id: String,
    pub status_field_id: String,
    pub queued: String,
    pub active: String,
    pub review: Option<String>,
    pub blocked: String,
    pub done: String,
    pub cancelled: String,
    pub personal: Option<PersonalProjectWriter>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalProjectWriter {
    pub github_user_id: i64,
    pub issue_label: String,
}

impl GitHubSettings {
    fn validate(&mut self) -> Result<()> {
        static REPO: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$").unwrap());
        static BRANCH: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_./-]*$").unwrap());
        static WORKFLOW: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^\.github/workflows/[A-Za-z0-9_.-]+\.ya?ml$").unwrap());
        ensure!(
            REPO.is_match(&self.repository),
            "Set github.repository to OWNER/REPO."
        );
        self.repository.make_ascii_lowercase();
        ensure!(
            BRANCH.is_match(&self.branch) && !self.branch.contains(".."),
            "Invalid GitHub branch."
        );
        ensure!(
            WORKFLOW.is_match(clean_path(&self.workflow)?),
            "Set github.workflow to one GitHub Actions workflow file."
        );
        self.required_job = literal(&json!(self.required_job), "required_job", 100)?;
        ensure!(
            matches!(
                (self.ci_source.as_str(), self.status_actor),
                ("actions", None) | ("status", Some(1..))
            ),
            "Configure actions CI or status CI with a positive status_actor."
        );
        ensure!(
            self.operators.iter().all(|&v| v > 0),
            "GitHub operator_ids must be positive integers."
        );
        if let Some(label) = &mut self.dispatch_label {
            *label = normalize_issue_labels([label.as_str()])?.remove(0);
        }
        if let Some(category) = &self.plan_category_id {
            ensure!(
                !category.trim().is_empty(),
                "Set github.plan_category_id to a Discussion category node ID."
            );
        }
        if self.dispatch_label.is_some() || self.plan_category_id.is_some() {
            ensure!(
                !self.operators.is_empty(),
                "Set github.operator_ids for Issue dispatch."
            );
        }
        if let Some(board) = &mut self.project_board {
            for id in [
                &board.project_id,
                &board.status_field_id,
                &board.queued,
                &board.active,
                &board.blocked,
                &board.done,
                &board.cancelled,
            ]
            .into_iter()
            .chain(board.review.as_ref())
            {
                ensure!(
                    !id.is_empty()
                        && id.len() <= 200
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'=')),
                    "Set Project V2 node and option IDs in github.project_board."
                );
            }
            if let Some(personal) = &mut board.personal {
                ensure!(
                    personal.github_user_id > 0,
                    "Set the personal Projects writer GitHub user ID."
                );
                personal.issue_label =
                    normalize_issue_labels([personal.issue_label.as_str()])?.remove(0);
            }
        }
        if let Some(label) = &mut self.project_issue_status_label {
            *label = normalize_issue_labels([label.as_str()])?.remove(0);
            ensure!(
                self.require_app_writes,
                "github.project_issue_status_label requires GitHub App writes."
            );
            ensure!(
                self.project_board.is_none(),
                "Choose github.project_board or github.project_issue_status_label."
            );
        }
        self.issue_labels = normalize_issue_labels(
            self.issue_labels
                .iter()
                .map(String::as_str)
                .chain(self.project_issue_status_label.as_deref())
                .chain(
                    self.project_board
                        .as_ref()
                        .and_then(|board| board.personal.as_ref())
                        .map(|personal| personal.issue_label.as_str()),
                ),
        )
        .context("Invalid github.issue_labels")?;
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct IssueAppSettings {
    pub app_id: i64,
    pub bot_id: i64,
    pub key_file: PathBuf,
}

#[derive(Clone, Debug)]
pub struct TelegramSettings {
    pub chat_id: i64,
    pub operators: Vec<i64>,
    pub token_file: Option<PathBuf>,
    pub(crate) digest_at: Option<chrono::NaiveTime>,
    pub(crate) machine_default: bool,
}

impl TelegramSettings {
    fn parse(config: &toml::Value) -> Result<Self> {
        let chat_id = config
            .get("chat_id")
            .and_then(toml::Value::as_integer)
            .context("Set telegram.chat_id.")?;
        ensure!(
            chat_id != 0 && chat_id.unsigned_abs() < 1 << 52,
            "Invalid Telegram chat ID."
        );
        let operators: Vec<i64> = match config.get("operator_ids") {
            Some(ids) => ids.clone().try_into()?,
            None if chat_id > 0 => vec![chat_id],
            None => vec![],
        };
        ensure!(
            !operators.is_empty() && operators.iter().all(|&id| (1..1 << 52).contains(&id)),
            "Set telegram.operator_ids to authorized numeric user IDs."
        );
        ensure!(
            config.get("token").is_none() && config.get("bot_token").is_none(),
            "Supply the bot token via ORBITA_TELEGRAM_TOKEN or telegram.token_file."
        );
        for key in config.as_table().context("Expected [telegram].")?.keys() {
            ensure!(
                matches!(
                    key.as_str(),
                    "chat_id" | "operator_ids" | "token_file" | "digest_at"
                ),
                "Unknown setting telegram.{key}."
            );
        }
        let token_file = config
            .get("token_file")
            .map(|v| -> Result<PathBuf> {
                let text = literal(&serde_json::to_value(v)?, "telegram.token_file", 1024)?;
                let path = match text.strip_prefix("~/") {
                    Some(rest) => PathBuf::from(
                        env::var_os("HOME").context("Cannot resolve ~/ without HOME.")?,
                    )
                    .join(rest),
                    None => PathBuf::from(text),
                };
                ensure!(
                    path.is_absolute(),
                    "telegram.token_file must be absolute or start with ~/."
                );
                Ok(path)
            })
            .transpose()?;
        let digest_at = config
            .get("digest_at")
            .map(|value| {
                value
                    .as_str()
                    .filter(|time| time.len() == 5)
                    .and_then(|time| chrono::NaiveTime::parse_from_str(time, "%H:%M").ok())
                    .context("Set telegram.digest_at to a local time in HH:MM format.")
            })
            .transpose()?;
        Ok(Self {
            chat_id,
            operators,
            token_file,
            digest_at,
            machine_default: false,
        })
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    #[serde(skip)]
    pub name: String,
    pub argv: Vec<String>,
    #[serde(default)]
    pub scan_failure: String,
    #[serde(default)]
    pub regression_failure: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Guidance {
    pub paths: Vec<String>,
    pub note: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GithubEditorSettings {
    pub enabled: bool,
    pub repository: Option<String>,
    pub ideas_category_id: Option<String>,
}

impl GithubEditorSettings {
    fn validate(&mut self) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        static REPO: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^[A-Za-z0-9-]+/[A-Za-z0-9_.-]+$").unwrap());
        let repo = self.repository.as_mut().context(
            "Set github_editor.repository to OWNER/REPO when github_editor.enabled = true.",
        )?;
        ensure!(
            REPO.is_match(repo) && clean_path(repo).is_ok(),
            "Set github_editor.repository to OWNER/REPO."
        );
        repo.make_ascii_lowercase();
        let category = self
            .ideas_category_id
            .as_deref()
            .context("Set github_editor.ideas_category_id when github_editor.enabled = true.")?;
        ensure!(
            (1..=256).contains(&category.len())
                && category
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_+/=-".contains(&b)),
            "Set github_editor.ideas_category_id to a GitHub Discussion category node ID."
        );
        Ok(())
    }

    pub fn repository(&self) -> Option<&str> {
        self.repository.as_deref()
    }

    pub fn ideas_category_id(&self) -> Option<&str> {
        self.ideas_category_id.as_deref()
    }
}

#[derive(Clone, Debug)]
pub struct Settings {
    workflows: BTreeMap<String, String>,
    operator_stamp: Option<(u64, u64, i64, i64)>,
    pub github_editor: GithubEditorSettings,
    pub(crate) issue_app: Option<IssueAppSettings>,
    pub github: Option<GitHubSettings>,
    pub brainstorming_only: bool,
    pub telegram: Option<TelegramSettings>,
    pub pi_bin: String,
    pub model: String,
    thinking: Option<String>,
    agent_overrides: BTreeMap<String, agents::Profile>,
    pub pi_profile: String,
    pub provider_env: Vec<String>,
    /// Zero internally means no wall-clock limit. Explicit budgets must be positive.
    pub timeout: i64,
    pub pi_idle_timeout: i64,
    pub check_timeout: i64,
    pub scan_interval: i64,
    pub poll_interval: i64,
    pub repair_history: bool,
    pub(crate) guidance: Vec<Guidance>,
    /// Shared web research reservations per task version or revision. Zero disables research.
    pub web_research_limit: i64,
    pub web_request_limit: usize,
    pub task_session_limit: u64,
    pub task_token_limit: u64,
    pub(crate) scheduling: crate::scheduling::Limits,
    pub retries: i64,
    pub max_tool_calls: usize,
    pub stall_timeout: i64,
    pub review_diff_limit: usize,
    pub compare_baseline_checks: bool,
    pub planning_focus: bool,
    pub allowed_paths: Vec<String>,
    pub readable_paths: Vec<String>,
    pub auto_paths: Vec<String>,
    pub checks: Vec<Check>,
    pub policy: String,
    pub(crate) build_sha256: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PiConfig {
    binary: Option<String>,
    model: Option<String>,
    thinking: Option<String>,
    agents: BTreeMap<String, agents::Profile>,
    profile: String,
    provider_env: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    #[serde(default)]
    allowed_paths: Vec<String>,
    #[serde(default)]
    brainstorming_only: bool,
    readable_paths: Option<Vec<String>>,
    #[serde(default)]
    auto_paths: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    workflows: BTreeMap<String, String>,
    #[serde(default)]
    github_editor: GithubEditorSettings,
    project: Project,
    #[serde(default)]
    guidance: Vec<Guidance>,
    #[serde(default)]
    checks: toml::Table,
    github: Option<GitHubSettings>,
    telegram: Option<toml::Value>,
    #[serde(default)]
    pi: PiConfig,
    #[serde(default)]
    run: toml::Table,
}

pub(crate) fn operator_config(root: &Path) -> Result<fs::File> {
    let path = root.join(".loop.toml");
    let file =
        crate::state::open_nofollow(&path).with_context(|| format!("Open {}", path.display()))?;
    ensure!(
        file.metadata()?.is_file(),
        "The operator configuration must be a regular file."
    );
    Ok(file)
}

#[test]
fn only_an_omitted_step_timeout_is_unlimited() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let load = |run: &str| Settings::from_text(&format!("[pi]\n[run]\n{run}"), dir.path());
    assert_eq!(load("")?.timeout, 0);
    assert_eq!(load("step_timeout = 1")?.timeout, 1);
    assert!(load("step_timeout = 0").is_err());
    assert!(load("step_timeout = 7201").is_err());
    Ok(())
}

impl Settings {
    pub fn load(root: &Path, state_dir: &Path) -> Result<Self> {
        let file = operator_config(root)?;
        let stamp = workflows::operator_stamp(&file.metadata()?);
        let mut settings = Self::from_project_text(root, &io::read_to_string(file)?, state_dir)?;
        settings.operator_stamp = Some(stamp);
        Ok(settings)
    }

    #[cfg(test)]
    pub(crate) fn from_text(source: &str, state_dir: &Path) -> Result<Self> {
        Self::from_project_text(state_dir, source, state_dir)
    }

    pub(crate) fn from_project_text(root: &Path, source: &str, state_dir: &Path) -> Result<Self> {
        let mut doc: toml::Table = toml::from_str(source)?;
        // Serde also accepts positional arrays for defaulted structs. Require named settings.
        if let Some(pi) = doc.get("pi") {
            ensure!(pi.is_table(), "Expected [pi].");
            if let Some(agents) = pi.get("agents") {
                for (name, profile) in agents.as_table().context("Expected [pi.agents].")? {
                    ensure!(profile.is_table(), "Expected [pi.agents.{name}].");
                }
            }
        }
        checks::apply_defaults(root, &mut doc)?;
        let local = state_dir.join("telegram.toml");
        let machine = state_dir
            .parent()
            .filter(|catalog| catalog.ends_with("projects"))
            .and_then(Path::parent)
            .map(|home| home.join("telegram.toml"));
        let use_machine = !doc.contains_key("telegram")
            && crate::state::optional_file(fs::symlink_metadata(&local))?.is_none();
        let binding_path = if use_machine {
            machine.as_deref()
        } else {
            Some(local.as_path())
        };
        if let Some(path) = binding_path
            && let Some(meta) = crate::state::optional_file(fs::symlink_metadata(path))?
        {
            ensure!(
                meta.is_file() && path.canonicalize()? == path,
                "The local Telegram binding cannot traverse a symlink."
            );
            let binding: toml::Table = toml::from_str(&fs::read_to_string(path)?)?;
            ensure!(
                binding.len() == 1 && binding.get("telegram").is_some_and(toml::Value::is_table),
                "The local Telegram binding must contain a [telegram] table."
            );
            doc.extend(binding);
        }
        let mut settings = Self::parse(doc, &binary_digest()?)?;
        if let Some(cfg) = &mut settings.telegram {
            cfg.machine_default = use_machine;
        }
        settings.issue_app = github_app::load(state_dir)?;
        Ok(settings)
    }

    fn parse(doc: toml::Table, runtime: &str) -> Result<Self> {
        // Raising a dispatch limit must not invalidate checkpoints, child plans or research.
        // Runtime::guard still detects a change to either limit in a running worker.
        let mut policy_config = json!(doc);
        if let Some(run) = policy_config.get_mut("run").and_then(Value::as_object_mut) {
            run.remove("task_session_limit");
            run.remove("task_token_limit");
            for key in crate::scheduling::KEYS {
                run.remove(key);
            }
            if run.is_empty() {
                policy_config.as_object_mut().unwrap().remove("run");
            }
        }
        if let Some(obj) = policy_config.as_object_mut() {
            obj.remove("github_editor");
            // Trigger selection applies only to new requests. Existing tasks own a frozen definition.
            obj.remove("workflows");
        }
        let policy = digest(&json!({
            "config": policy_config,
            "runtime": runtime
        }));
        let Config {
            workflows,
            project,
            guidance,
            checks,
            mut github,
            mut github_editor,
            telegram,
            mut pi,
            mut run,
        } = toml::Value::Table(doc).try_into()?;
        workflows::validate(&workflows)?;
        pi.validate_profiles()?;
        if let Some(cfg) = &mut github {
            cfg.validate()?;
            ensure!(
                !cfg.propose_security_fixes || !project.auto_paths.is_empty(),
                "Set project.auto_paths for automatic security proposals."
            );
        }
        github_editor.validate()?;
        let telegram = telegram.as_ref().map(TelegramSettings::parse).transpose()?;
        ensure!(
            project.brainstorming_only || !project.allowed_paths.is_empty(),
            "Set project.allowed_paths."
        );
        ensure!(
            !project.brainstorming_only || github.is_none(),
            "A brainstorming-only project cannot configure GitHub delivery in [github]."
        );
        let readable_paths = project
            .readable_paths
            .unwrap_or_else(|| project.allowed_paths.clone());
        for p in project
            .allowed_paths
            .iter()
            .chain(&readable_paths)
            .chain(&project.auto_paths)
        {
            pattern(clean_path(p)?)?;
        }
        static VAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Z][A-Z0-9_]*$").unwrap());
        for var in &pi.provider_env {
            ensure!(
                VAR.is_match(var)
                    && ![
                        "GH_", "GITHUB_", "GIT_", "NODE_", "LD_", "DYLD_", "ORBITA_", "PI_LOOP_"
                    ]
                    .iter()
                    .any(|p| var.starts_with(p))
                    && !matches!(
                        var.as_str(),
                        "PATH" | "HOME" | "TMPDIR" | "BASH_ENV" | "ENV" | "PYTHONPATH"
                    ),
                "Invalid provider_env name {var:?}."
            );
        }
        let checks = checks
            .into_iter()
            .map(|(name, raw)| -> Result<Check> {
                ensure!(
                    !name.is_empty()
                        && name
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c)),
                    "Invalid check name: {name:?}"
                );
                let mut check: Check = raw.try_into()?;
                ensure!(
                    !check.argv.is_empty()
                        && check
                            .argv
                            .iter()
                            .all(|a| !a.is_empty() && !a.contains('\0')),
                    "Check {name} needs an argument array."
                );
                ensure!(
                    !check.scan_failure.contains('\n') && check.scan_failure.chars().count() <= 200,
                    "Invalid scan_failure for {name}."
                );
                ensure!(
                    !check.regression_failure.contains(['\r', '\n', '\0'])
                        && check.regression_failure.chars().count() <= 200
                        && (check.regression_failure.is_empty()
                            || !check.regression_failure.trim().is_empty()),
                    "Invalid regression_failure for {name}."
                );
                check.name = name;
                Ok(check)
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            project.brainstorming_only || !checks.is_empty(),
            "Register at least one project check."
        );
        // Consume every supported key so a misspelled limit cannot silently become unlimited.
        let mut flag = |key: &str, default: bool| -> Result<bool> {
            run.remove(key)
                .map_or(Some(default), |v| v.as_bool())
                .with_context(|| format!("run.{key} must be a boolean."))
        };
        let repair_history = flag("repair_history", true)?;
        let compare_baseline_checks = flag("compare_baseline_checks", false)?;
        let planning_focus = flag("planning_focus", false)?;
        let mut budget = |key: &str, default: i64, min: i64, max: i64| -> Result<i64> {
            let Some(value) = run.remove(key) else {
                return Ok(default);
            };
            value
                .as_integer()
                .filter(|n| (min..=max).contains(n))
                .with_context(|| format!("run.{key} must be an integer between {min} and {max}."))
        };
        let scheduling = crate::scheduling::Limits::parse(&mut budget)?;
        ensure!(
            serde_json::to_vec(&guidance)?.len() <= 2400,
            "项目约定的 JSON 总长度不能超过 2400 字节。"
        );
        for rule in &guidance {
            ensure!(
                !rule.paths.is_empty() && !rule.note.trim().is_empty() && !rule.note.contains('\0'),
                "每条项目约定都需要非空 paths 和 note。"
            );
            for path in &rule.paths {
                pattern(clean_path(path)?)?;
            }
        }
        let settings = Self {
            workflows,
            operator_stamp: None,
            github_editor,
            issue_app: None,
            github,
            brainstorming_only: project.brainstorming_only,
            telegram,
            pi_bin: pi.binary.unwrap_or_else(|| "pi".into()),
            model: pi.model.unwrap_or_default(),
            thinking: pi.thinking,
            agent_overrides: pi.agents,
            pi_profile: pi.profile,
            provider_env: pi.provider_env,
            timeout: budget("step_timeout", 0, 1, 7200)?,
            pi_idle_timeout: budget("pi_idle_timeout", 900, 1, 86400)?,
            check_timeout: budget("check_timeout", 180, 1, 1800)?,
            scan_interval: budget("scan_interval", 3600, 1, 86400)?,
            poll_interval: budget("poll_interval", 30, 1, 300)?,
            guidance,
            repair_history,
            web_research_limit: budget("web_research_limit", -1, -1, i64::MAX)?,
            web_request_limit: budget("web_request_limit", 0, 0, 9_007_199_254_740_991)? as usize,
            task_session_limit: budget("task_session_limit", 0, 0, i64::MAX)? as u64,
            task_token_limit: budget("task_token_limit", 0, 0, i64::MAX)? as u64,
            scheduling,
            retries: budget("retries", 3, 1, 10)?,
            max_tool_calls: budget("max_tool_calls", 0, 0, 9_007_199_254_740_991)? as usize,
            stall_timeout: budget("stall_timeout", 3600, 1, 86400)?,
            review_diff_limit: budget("review_diff_limit", 120_000, 1, 4_000_000)? as usize,
            compare_baseline_checks,
            planning_focus,
            allowed_paths: project.allowed_paths,
            readable_paths,
            auto_paths: project.auto_paths,
            checks,
            policy,
            build_sha256: runtime.to_owned(),
        };
        if let Some(key) = run.keys().next() {
            anyhow::bail!("Unknown setting run.{key}.");
        }
        Ok(settings)
    }

    pub fn paths(&self, proposed: &Value, autonomous: bool) -> Result<Vec<String>> {
        let mut paths = crate::strings(proposed)?;
        ensure!(!paths.is_empty(), "A plan must name at least one file.");
        self.authorize_paths(&paths, autonomous)?;
        paths.sort();
        paths.dedup();
        Ok(paths)
    }

    pub(crate) fn authorize_paths(&self, paths: &[String], autonomous: bool) -> Result<()> {
        if !autonomous {
            for path in paths {
                clean_path(path)?;
            }
            return Ok(());
        }
        let auto = file_scope(&self.auto_paths)?;
        for path in paths {
            ensure!(
                auto(path),
                "File outside the authorized project scope: {path:?}"
            );
        }
        Ok(())
    }
}
