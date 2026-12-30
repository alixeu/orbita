//! Reuse small, attributable check observations. Neither old prompts nor check output
//! become instructions. The current plan and the checked-in files decide relevance.
use super::*;
use crate::settings::{commit_sha, file_scope};
use crate::workspace::{is_ancestor, valid_assertion_id};
use std::collections::{BTreeMap, BTreeSet};

fn check_key(check: &Check) -> String {
    digest(&json!([
        check.name,
        check.argv,
        check.regression_failure,
        check.scan_failure
    ]))
}

fn environment(root: &Path, head: &str, policy: &str) -> Result<String> {
    let manifests = files(
        root,
        head,
        &[
            "Cargo.lock",
            "go.sum",
            "package-lock.json",
            "pnpm-lock.yaml",
            "yarn.lock",
            "uv.lock",
            "poetry.lock",
            "requirements.txt",
            "Gemfile.lock",
            "composer.lock",
            "gradle.lockfile",
            "pom.xml",
            ".tool-versions",
            "rust-toolchain.toml",
        ],
    )?;
    Ok(digest(&json!([
        policy,
        std::env::consts::OS,
        std::env::consts::ARCH,
        manifests
    ])))
}

// Keep the file's mode and object ID. A revert remains a descendant of the fix,
// so checking commit ancestry alone would let stale observations back in.
fn files(root: &Path, head: &str, paths: &[&str]) -> Result<BTreeMap<String, String>> {
    let mut args = vec!["--literal-pathspecs", "ls-tree", "-z", head, "--"];
    args.extend(paths);
    let raw = git_bytes(root, &args)?;
    Ok(std::str::from_utf8(&raw)?
        .split_terminator('\0')
        .filter_map(|line| line.split_once('\t'))
        .filter(|(entry, _)| entry.contains(" blob "))
        .map(|(entry, path)| (path.to_owned(), entry.to_owned()))
        .collect())
}

impl Runtime {
    /// A named regression or a failed candidate that was actually edited and rechecked.
    /// Called before the approval transaction. Its return value lives in that approval.
    pub(super) fn repair_observation(&self, task: &Task) -> Result<Option<Value>> {
        let validation = &task.data["validation"];
        let red = &validation["regression"]["red"];
        let failure = &task.data["last_failure"];
        let source = if red.is_object() {
            red
        } else if failure["kind"] == "check" {
            failure
        } else {
            return Ok(None);
        };
        let Some(before) = commit_sha(&source["head"]) else {
            return Ok(None);
        };
        let head = string(validation, "head")?;
        let Some(check) = self
            .settings
            .checks
            .iter()
            .find(|c| source["check"] == c.name)
        else {
            return Ok(None);
        };
        let green = &validation["checks"][&check.name];
        if before == head
            || !check_passed(green)
            || task.data["unstable_checks"][&check.name] == true
        {
            return Ok(None);
        }
        let failed = if red.is_object() {
            &red["result"]["assertions"]
        } else {
            &failure["failed_assertions"]
        };
        let assertions: Vec<_> = failed
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(id, item)| {
                item["state"] == "fail"
                    && valid_assertion_id(id)
                    && green["assertions"][*id]["state"] == "pass"
            })
            .map(|(id, _)| id)
            .take(3)
            .collect();
        let base = string(validation, "base")?;
        let changed = self.checkpoint_paths(base, head)?;
        // A post-hoc test-only commit can be a sibling of the final candidate.
        let repaired = if red.is_object() {
            let tests = strings(&task.data["regression"]["test_paths"])?;
            changed
                .into_iter()
                .filter(|p| !tests.contains(p))
                .collect::<BTreeSet<_>>()
        } else {
            self.checkpoint_paths(before, head)?
                .intersection(&changed)
                .cloned()
                .collect()
        };
        let readable = file_scope(&self.settings.readable_paths)?;
        let paths: Vec<_> = repaired
            .iter()
            .map(String::as_str)
            .filter(|p| p.len() <= 240 && readable(p))
            .take(24)
            .collect();
        if paths.is_empty() {
            return Ok(None);
        }
        let blobs = files(&self.root, head, &paths)?;
        let environment = environment(&self.root, head, &self.settings.policy)?;
        Ok((!blobs.is_empty()).then(|| {
            json!({"check":check.name,"check_key":check_key(check),
            "failed_head":before,"passed_head":head,"regression":red.is_object(),
            "assertions":assertions,"files":blobs,"observed_at":now(),"environment":environment})
        }))
    }

    pub(super) fn related_repairs(&self, base: &str, paths: &[String]) -> Result<Vec<Value>> {
        if !self.settings.repair_history {
            return Ok(vec![]);
        }
        let recent: Vec<(String, Value, Option<String>)> = self.store.read(|db| db.rows(
            "SELECT t.id, json_extract(t.data,'$.review.repair'),
                coalesce(json_extract(root.data,'$.merge_commit'),json_extract(root.data,'$.candidate'))
             FROM tasks t JOIN tasks root ON root.id=coalesce(t.parent_id,t.id)
             WHERE t.phase='done' AND json_type(t.data,'$.review.repair')='object'
                AND json_extract(t.data,'$.review.verdict')='approve'
                AND json_extract(t.data,'$.review.head')=json_extract(t.data,'$.candidate')
                AND json_extract(t.data,'$.review.repair.passed_head')=json_extract(t.data,'$.candidate')
                AND root.phase='done' AND (t.parent_id IS NULL OR t.id IN
                    (SELECT value FROM json_each(root.data,'$.children')))
             ORDER BY t.rowid DESC LIMIT 256", [], |row| row.try_into()))?;
        let readable = file_scope(&self.settings.readable_paths)?;
        let candidate_paths: Vec<&str> = if paths.is_empty() {
            let mut seen = BTreeSet::new();
            for (_, r, _) in &recent {
                if let Some(files) = r["files"].as_object() {
                    for path in files.keys() {
                        if readable(path) {
                            seen.insert(path.as_str());
                        }
                    }
                }
            }
            seen.into_iter().collect()
        } else {
            paths
                .iter()
                .map(String::as_str)
                .filter(|p| {
                    readable(p) && recent.iter().any(|(_, r, _)| r["files"].get(*p).is_some())
                })
                .collect()
        };
        if candidate_paths.is_empty() {
            return Ok(vec![]);
        }
        let current = files(&self.root, base, &candidate_paths)?;
        let environment = environment(&self.root, base, &self.settings.policy)?;
        let mut hints = Vec::new();
        let mut seen = BTreeSet::new();
        let mut probes = 0;
        for (id, repair, landed) in recent {
            let Some(landed) = landed.as_deref().filter(|s| crate::settings::valid_sha(s)) else {
                continue;
            };
            let Some(check) = self
                .settings
                .checks
                .iter()
                .find(|c| repair["check"] == c.name && repair["check_key"] == check_key(c))
            else {
                continue;
            };
            let matches: Vec<_> = current
                .iter()
                .filter(|(p, blob)| {
                    repair["files"][*p] == **blob && !seen.contains(&(*p, &check.name))
                })
                .map(|(p, _)| p)
                .collect();
            if matches.is_empty() {
                continue;
            }
            probes += 1;
            if probes > 24 {
                break;
            }
            if !is_ancestor(&self.root, landed, base)? {
                continue;
            }
            // Integration or merge resolution may have overwritten a reviewed fix.
            let path = if repair["passed_head"] == landed || landed == base {
                matches[0]
            } else {
                let paths: Vec<_> = matches.iter().map(|p| p.as_str()).collect();
                let delivered = files(&self.root, landed, &paths)?;
                let Some(path) = matches
                    .into_iter()
                    .find(|p| delivered.get(*p) == current.get(*p))
                else {
                    continue;
                };
                path
            };
            let hint = json!({"task":id,"path":path,"check":check.name,"assertions":repair["assertions"],
                "regression":repair["regression"],"commit":landed,"observed_at":repair["observed_at"],
                "same_environment":repair["environment"].as_str().map(|key|key == environment),
                "requires_fresh_validation":true});
            if hint.to_string().len() > 2048 {
                continue;
            }
            hints.push(hint);
            seen.insert((path, &check.name));
            if hints.len() == 5 {
                break;
            }
        }
        Ok(hints)
    }

    pub(super) fn add_guidance(&self, context: &mut Value, paths: Option<&[String]>) -> Result<()> {
        let mut rules = Vec::new();
        for rule in &self.settings.guidance {
            let applies = file_scope(&rule.paths)?;
            if paths.is_none_or(|paths| paths.iter().any(|p| applies(p))) {
                rules.push(rule);
            }
        }
        if !rules.is_empty() {
            context["project_guidance"] = json!(rules);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{init_repo, local_runtime};
    use std::fs;

    const PROJECT: &str = "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n";

    #[test]
    fn guidance_is_scoped_and_part_of_the_policy() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let config = format!("{PROJECT}[[guidance]]\npaths=['src/a/**']\nnote='preserve order'\n");
        let rt = local_runtime(dir.path(), &config)?;
        let scoped = |paths: Option<&[String]>| {
            let mut context = json!({});
            rt.add_guidance(&mut context, paths).unwrap();
            context
        };
        assert_eq!(
            scoped(None)["project_guidance"][0]["note"],
            "preserve order"
        );
        assert_eq!(scoped(Some(&["src/a/x.rs".into()])), scoped(None));
        assert_eq!(scoped(Some(&["src/b/x.rs".into()])), json!({}));
        let load = |s: &str| Settings::from_text(s, dir.path());
        assert_ne!(load(PROJECT)?.policy, rt.settings.policy);
        assert!(load(&config.replace("preserve order", &"x".repeat(2400))).is_err());
        assert!(load(&config.replace("src/a/**", "../x")).is_err());
        Ok(())
    }

    fn commit_file(root: &Path, text: &str) -> Result<String> {
        fs::write(root.join("src/a.rs"), text)?;
        git_text(root, &["add", "src/a.rs"])?;
        git_text(root, &["commit", "-qm", text])?;
        git_text(root, &["rev-parse", "HEAD"])
    }

    #[test]
    fn a_fix_dropped_at_merge_is_not_evidence_for_a_later_identical_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let rt = local_runtime(dir.path(), PROJECT)?;
        let root = &rt.root;
        init_repo(root)?;
        fs::create_dir(root.join("src"))?;
        let commit = |text| commit_file(root, text);
        let base = commit("original")?;
        let failed = commit("failed")?;
        fs::write(root.join("src/b.rs"), "retained")?;
        git_text(root, &["add", "src/b.rs"])?;
        let passed = commit("repaired")?;
        let merged = commit("overwritten")?;
        let current = commit("repaired")?;
        let mut task = rt.store.write(|db| {
            db.add_local(
                &crate::settings::spec_from_text("dropped fix")?,
                json!({"candidate":passed,"merge_commit":merged,
                "last_failure":{"kind":"check","check":"unit","head":failed},
                "validation":{"base":base,"head":passed,"checks":{"unit":{"exit":0}}}}),
            )
        })?;
        let repair = rt.repair_observation(&task)?.unwrap();
        task.data["review"] = json!({"verdict":"approve","head":passed,"repair":repair});
        rt.store.write(|db| {
            db.test_transition(&task, "done", "merged", task.data.clone(), json!({}))
        })?;
        assert!(
            rt.related_repairs(&current, &["src/a.rs".into()])?
                .is_empty()
        );
        let hints = rt.related_repairs(&current, &["src/a.rs".into(), "src/b.rs".into()])?;
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0]["path"], "src/b.rs");
        assert_eq!(hints[0]["commit"], merged);
        Ok(())
    }

    #[test]
    fn repairs_require_landed_code_current_files_and_current_check() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut rt = local_runtime(dir.path(), PROJECT)?;
        let root = &rt.root;
        init_repo(root)?;
        fs::create_dir(root.join("src"))?;
        let commit = |text| commit_file(root, text);
        let base = commit("original")?;
        let failed = commit("failed")?;
        let passed = commit("repaired")?;
        let mut task = rt.store.write(|db| db.add_local(
            &crate::settings::spec_from_text("private title")?,
            json!({"candidate":passed,"last_failure":{"kind":"check","check":"unit","head":failed,"output":"private"},
                "validation":{"base":base,"head":passed,"checks":{"unit":{"exit":0}}}}),
        ))?;
        let evidence = rt.repair_observation(&task)?.unwrap();
        assert!(!evidence.to_string().contains("private"));
        task.data["review"] = json!({"verdict":"approve","head":passed,"repair":evidence});
        let approved = rt.store.write(|db| {
            db.test_transition(
                &task,
                "publish",
                "candidate_approved",
                task.data.clone(),
                json!({}),
            )
        })?;
        let paths = ["src/a.rs".to_owned()];
        assert!(rt.related_repairs(&passed, &paths)?.is_empty());
        rt.store
            .write(|db| db.patch_task(&approved, "done", "merged", json!({}), json!({})))?;
        assert!(rt.related_repairs(&base, &paths)?.is_empty());
        let hints = rt.related_repairs(&passed, &paths)?;
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0]["same_environment"], true);
        assert_eq!(rt.related_repairs(&passed, &[])?, hints);
        fs::write(root.join("Cargo.lock"), "new versions")?;
        git_text(root, &["add", "Cargo.lock"])?;
        git_text(root, &["commit", "-qm", "upgrade"])?;
        let upgraded = git_text(root, &["rev-parse", "HEAD"])?;
        let stale = rt.related_repairs(&upgraded, &paths)?;
        assert_eq!(stale[0]["same_environment"], false);
        assert_eq!(stale[0]["requires_fresh_validation"], true);
        assert!(
            rt.related_repairs(&passed, &["src/b.rs".into()])?
                .is_empty()
        );
        let reverted = commit("original")?;
        assert!(rt.related_repairs(&reverted, &paths)?.is_empty());
        rt.settings.repair_history = false;
        assert!(rt.related_repairs(&passed, &paths)?.is_empty());
        rt.settings.repair_history = true;
        rt.settings.readable_paths = vec!["other/**".into()];
        assert!(rt.related_repairs(&passed, &paths)?.is_empty());
        rt.settings.readable_paths = vec!["src/**".into()];
        rt.settings.checks[0].argv.push("different".into());
        assert!(rt.related_repairs(&passed, &paths)?.is_empty());
        Ok(())
    }
}
