//! Defaults for model-only projects. Discovery inspects files without running project code.
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

use anyhow::{Result, ensure};
use serde_json::Value;

pub(crate) const DIFF_CHECK: &[&str] = &[
    "show",
    "--check",
    "--format=",
    "--no-ext-diff",
    "--no-textconv",
    "HEAD",
];

fn detect(root: &Path) -> Vec<&'static str> {
    let file = |name: &str| {
        root.join(name)
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
    };
    let executable = |name: &str| {
        root.join(name)
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if executable("scripts/check") {
        return vec!["./scripts/check"];
    }
    let mut checks = Vec::new();
    if file("Cargo.toml") {
        checks.push(if file("Cargo.lock") {
            "cargo test --locked"
        } else {
            "cargo test"
        });
    }
    if file("go.mod") {
        checks.push("go test ./...");
    }
    if file("pom.xml") {
        checks.push(if executable("mvnw") {
            "./mvnw test"
        } else {
            "mvn test"
        });
    }
    if file("build.gradle") || file("build.gradle.kts") {
        checks.push(if executable("gradlew") {
            "./gradlew test"
        } else {
            "gradle test"
        });
    }
    if [
        "pyproject.toml",
        "pytest.ini",
        "setup.py",
        "requirements.txt",
    ]
    .into_iter()
    .any(file)
    {
        checks.push("python3 -m pytest");
    }
    let package = root.join("package.json");
    if package
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() < 1_000_000)
        && let Ok(bytes) = fs::read(package)
        && let Ok(data) = serde_json::from_slice::<Value>(&bytes)
        && data["scripts"]["test"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty() && !s.contains("no test specified"))
    {
        checks.push(if file("pnpm-lock.yaml") {
            "pnpm test"
        } else if file("yarn.lock") {
            "yarn test"
        } else if file("bun.lock") || file("bun.lockb") {
            "bun test"
        } else {
            "npm test"
        });
    }
    checks
}

// Resolve before hashing policy so a different check invalidates old check receipts.
pub(super) fn apply_defaults(root: &Path, doc: &mut toml::Table) -> Result<()> {
    ensure!(
        doc.contains_key("pi") || doc.contains_key("project"),
        "Expected [pi] or [project] configuration."
    );
    let project = doc
        .entry("project")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("Expected [project]."))?;
    let brainstorming_only = project
        .get("brainstorming_only")
        .and_then(toml::Value::as_bool)
        == Some(true);
    if !project.contains_key("allowed_paths") {
        project.insert(
            "allowed_paths".into(),
            toml::Value::Array(vec!["**".into()]),
        );
    }
    if brainstorming_only || doc.contains_key("checks") {
        return Ok(());
    }
    let mut checks = toml::Table::new();
    for (index, command) in detect(root).into_iter().enumerate() {
        let argv = command.split_ascii_whitespace().collect::<Vec<_>>();
        // Preserve the existing primary check name, including for single-stack projects.
        let name = if index == 0 {
            "verify".to_owned()
        } else {
            format!("verify_{}", argv[0].trim_start_matches("./"))
        };
        checks.insert(
            name,
            toml::Value::try_from(serde_json::json!({"argv":argv}))?,
        );
    }
    if checks.is_empty() {
        let argv: Vec<_> = std::iter::once("git")
            .chain(DIFF_CHECK.iter().copied())
            .collect();
        checks.insert(
            "git_diff_check".into(),
            toml::Value::try_from(serde_json::json!({"argv":argv}))?,
        );
    }
    doc.insert("checks".into(), toml::Value::Table(checks));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_scope_applies_without_path_configuration() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for source in [
            "[pi]",
            "[project]\nbrainstorming_only=true",
            "[project]\nauto_paths=['**']",
            "[pi]\n[checks.unit]\nargv=['true']",
        ] {
            let mut config = toml::from_str(source)?;
            apply_defaults(dir.path(), &mut config)?;
            assert_eq!(config["project"]["allowed_paths"][0].as_str(), Some("**"));
        }
        Ok(())
    }

    #[test]
    fn unknown_project_and_run_settings_are_rejected() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for setting in [
            "[project]\nexecution='native'\nallowed_paths=['src/**']",
            "[pi]\n[run]\ndevelopment_parallelism=1",
            "[pi]\n[run]\nbrainstorm_parallelism=2",
        ] {
            assert!(
                super::super::Settings::from_text(setting, dir.path()).is_err(),
                "{setting}"
            );
        }
        Ok(())
    }

    #[test]
    fn explicit_paths_preserve_scope_and_default_checks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut allowed_only = toml::from_str("[project]\nallowed_paths=['src/**']\n")?;
        apply_defaults(dir.path(), &mut allowed_only)?;
        assert_eq!(
            allowed_only["project"]["allowed_paths"][0].as_str(),
            Some("src/**")
        );
        assert!(allowed_only.contains_key("checks"));

        let mut readable_only = toml::from_str("[project]\nreadable_paths=['src/**']\n")?;
        apply_defaults(dir.path(), &mut readable_only)?;
        assert_eq!(
            readable_only["project"]["allowed_paths"][0].as_str(),
            Some("**")
        );
        assert!(readable_only.contains_key("checks"));

        Ok(())
    }

    #[test]
    fn audit_mixed_checks_are_all_registered() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::write(root.join("Cargo.toml"), "")?;
        fs::write(
            root.join("package.json"),
            r#"{"scripts":{"test":"vitest"}}"#,
        )?;
        let mut doc = toml::from_str("[pi]")?;
        apply_defaults(root, &mut doc)?;
        let checks = doc["checks"].as_table().unwrap();
        assert_eq!(checks.len(), 2);
        assert_eq!(checks["verify"]["argv"][0].as_str(), Some("cargo"));
        assert!(
            checks
                .values()
                .any(|check| check["argv"][0].as_str() == Some("npm"))
        );
        let mut explicit = toml::from_str("[pi]\n[checks.all]\nargv=['make','test']")?;
        apply_defaults(root, &mut explicit)?;
        assert_eq!(explicit["checks"].as_table().unwrap().len(), 1);
        assert!(explicit["checks"].get("all").is_some());
        Ok(())
    }

    #[test]
    fn detects_checks_without_running_scripts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::write(
            root.join("package.json"),
            r#"{"scripts":{"test":"echo no test specified"}}"#,
        )?;
        assert!(detect(root).is_empty());
        fs::write(
            root.join("package.json"),
            r#"{"scripts":{"test":"vitest"}}"#,
        )?;
        for (file, expected) in [
            ("pnpm-lock.yaml", "pnpm test"),
            ("pyproject.toml", "python3 -m pytest"),
            ("build.gradle.kts", "gradle test"),
            ("pom.xml", "mvn test"),
            ("go.mod", "go test ./..."),
            ("Cargo.toml", "cargo test"),
            ("Cargo.lock", "cargo test --locked"),
        ] {
            fs::write(root.join(file), "")?;
            assert_eq!(detect(root).first().copied(), Some(expected));
        }
        fs::create_dir(root.join("scripts"))?;
        crate::test_support::write_script(
            &root.join("scripts/check"),
            "#!/bin/sh\ntouch ran\n",
            0o755,
        )?;
        assert_eq!(detect(root), ["./scripts/check"]);
        assert!(!root.join("ran").exists());
        Ok(())
    }
}
