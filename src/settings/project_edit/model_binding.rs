use super::{Settings, config_table, digest, io, json, operator_config, persist_config};
use crate::{Runtime, settings::workflows::operator_stamp};
use anyhow::{Result, ensure};
use std::fs::File;

impl Runtime {
    fn binding_revision(&self, file: &File, source: &str) -> Result<String> {
        ensure!(
            self.settings.operator_stamp == Some(operator_stamp(&file.metadata()?)),
            "项目配置已更改，请重新读取项目模型。"
        );
        Ok(digest(&json!([self.project_id, self.root, source])))
    }

    pub fn model_binding_revision(&self) -> Result<String> {
        let file = operator_config(&self.root)?;
        self.binding_revision(&file, &io::read_to_string(&file)?)
    }

    /// Add one explicit selector without retargeting existing roles or the default.
    pub fn bind_workflow_model(&self, revision: &str, selector: &str) -> Result<()> {
        ensure!(
            selector
                .split_once('/')
                .is_some_and(|(provider, model)| !provider.is_empty() && !model.is_empty())
                && selector.trim() == selector,
            "请选择提供商和模型。"
        );
        let directory = File::open(&self.root)?;
        directory.lock()?;
        let config = operator_config(&self.root)?;
        let source = io::read_to_string(&config)?;
        ensure!(
            self.binding_revision(&config, &source)? == revision,
            "项目或配置已更改，请重新读取项目模型。"
        );
        let alias = format!("workflow_{}", &digest(&json!(selector))[..12]);
        let mut doc: toml_edit::DocumentMut = source.parse()?;
        let agents = config_table(&mut doc, &["pi", "agents"])?;
        ensure!(
            !agents.contains_key(&alias),
            "此项目模型别名已存在，请重新读取项目模型。"
        );
        let profile = config_table(&mut doc, &["pi", "agents", &alias])?;
        for (key, value) in [
            ("extends", "implement"),
            ("description", "Workflow model"),
            ("model", selector),
        ] {
            profile.insert(key, toml_edit::value(value));
        }
        let text = doc.to_string();
        let next = Settings::from_project_text(&self.root, &text, &self.store.directory)?;
        ensure!(
            next.agent(&alias).model.as_deref() == Some(selector),
            "项目模型保存校验失败。"
        );
        persist_config(&self.root, &directory, &config, &text)
    }
}

#[test]
fn binding_survives_reopen_and_preserves_inheritance() -> Result<()> {
    use crate::{test_support::init_repo, workflow::roles::model_profile};
    let dir = tempfile::tempdir()?;
    init_repo(dir.path())?;
    let original =
        "[pi]\n# keep\n[pi.agents.review]\nmodel='fixture/review' # existing\nthinking='low'\n";
    std::fs::write(dir.path().join(".loop.toml"), original)?;
    let runtime = Runtime::for_test(dir.path())?;
    let revision = runtime.model_binding_revision()?;
    let selector = "fixture/model";
    assert!(model_profile(&runtime.settings, Some(selector)).is_err());
    assert!(
        runtime
            .bind_workflow_model(&revision, "fixture/invalid\nmodel")
            .is_err()
    );
    let other = tempfile::tempdir()?;
    init_repo(other.path())?;
    let other_path = other.path().join(".loop.toml");
    std::fs::write(&other_path, original)?;
    let other_runtime = Runtime::for_test(other.path())?;
    assert!(
        other_runtime
            .bind_workflow_model(&revision, selector)
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(&other_path)?, original);
    runtime.bind_workflow_model(&revision, selector)?;
    let reopened = Runtime::open_in(&runtime.root, runtime.state_home.clone())?;
    assert!(
        reopened
            .bind_workflow_model(&revision, "fixture/other")
            .is_err()
    );
    let settings = &reopened.settings;
    let alias = model_profile(settings, Some(selector))?;
    assert_eq!(settings.agent(&alias).model.as_deref(), Some(selector));
    assert!(settings.agent("default").model.is_none());
    assert!(settings.agent("implement").model.is_none());
    assert!(model_profile(settings, Some("fixture/other")).is_err());
    assert_eq!(
        settings.agents()["review"],
        runtime.settings.agents()["review"]
    );
    let saved = std::fs::read_to_string(runtime.root.join(".loop.toml"))?;
    assert!(saved.contains("# keep") && saved.contains("# existing"));
    Ok(())
}
