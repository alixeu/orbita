//! Suspected test weakening is a review question. Only the independent reviewer can
//! clear a signal, and must account for every signal against the final candidate.

use std::collections::HashSet;
use std::sync::LazyLock;

use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde_json::{Value, json};

use crate::redact;

static TEST_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        (?i:(?:^|/)(?:__tests__|tests?|specs?|e2e)/|(?:^|[./_-])(?:tests?|specs?)(?:[._-]|$))
        |(?:Test|Spec)s?\.[^.]+$|(?:^|/)Test[A-Z]\w*\.",
    )
    .unwrap()
});
static CASE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)^(?:
        \#\[(?:\w+::)*test\b|@(?:Test|ParameterizedTest|Fact|Theory)\b|\[(?:Fact|Theory|Test)\]
        |(?:async\s+)?def\s+test\w*\b|func\s+Test\w*\b
        |(?:it|test|describe|TEST(?:_F|_P)?)(?:\.\w+)*\s*\()",
    )
    .unwrap()
});
static ASSERTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ix)\b(?:
        assert(?:_\w+|(?-i:[A-Z])\w*)?\b|expect\s*\(|should\s*\(|require\.\w+\(
        |(?:to(?:StrictEqual|Equal|Be\w*|Contain\w*|Match\w*)|[tf]\.(?:Fatalf?|Errorf?|Fail\w*))\s*\(
        |(?:ORBITA|PI_LOOP)_ASSERTION\b)").unwrap()
});
static SKIP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)\#\[\s*ignore\b|@(?:Disabled|Ignore)\b|\bSkip\s*=
        |\b(?:skip(?:if|unless|test|now|f)?|xfail|xtest|xit|xdescribe|todo|fixme)\s*\(
        |\.(?:skip|xfail|skipIf)\b",
    )
    .unwrap()
});
static MOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)\b(?:(?:mock\w*|\w+Mock|stub\w*|spyOn|doMock|patch|fake\w*)\s*[!(<]
        |(?:mock|patch|monkeypatch)\.|return_value\s*=|side_effect\s*=
        |(?-i:ANY)\b|(?:expect|matchers)\.any\b|any(?:thing|String|Int|Object)\b
        |(?:jest|vi)\.fn\b|objectContaining\b)",
    )
    .unwrap()
});

// Only parse recognizable runner summaries. Log text is advisory and never
// substitutes for an assertion receipt or a successful exit status.
pub(crate) fn test_counts(output: &str) -> Option<Value> {
    static SUMMARY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:test result: (?:ok|FAILED)\. |Tests:\s+|(?:=+ )?\d+ (?:passed|skipped|failed|deselected)\b.*\bin [\d.]+s)").unwrap()
    });
    static COUNTS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(\d+) (passed|failed|skipped|ignored|filtered out|deselected|todo)\b")
            .unwrap()
    });
    let (mut ran, mut skipped) = (0u64, 0u64);
    let mut found = false;
    for line in output
        .lines()
        .map(str::trim)
        .filter(|l| SUMMARY.is_match(l))
    {
        for count in COUNTS.captures_iter(line) {
            let number = count[1].parse::<u64>().ok()?;
            let sum = match &count[2] {
                "passed" | "failed" => &mut ran,
                _ => &mut skipped,
            };
            *sum = sum.checked_add(number)?;
            found = true;
        }
    }
    found.then(|| json!({"ran":ran, "skipped":skipped}))
}

pub(super) fn compare_execution(base: &Value, candidate: &mut Value) {
    if !super::check_passed(base) {
        candidate["coverage_comparison"] = json!("baseline_unavailable");
        return;
    }
    let missing: Vec<_> = base["assertions"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, _)| candidate["assertions"][*id]["state"] != "pass")
        .map(|(id, _)| id)
        .collect();
    let before = &base["test_counts"];
    let after = &candidate["test_counts"];
    let reduced = before.is_object()
        && (!after.is_object()
            || before["ran"].as_u64() > after["ran"].as_u64()
            || before["skipped"].as_u64() < after["skipped"].as_u64());
    if reduced || !missing.is_empty() {
        candidate["coverage_risk"] =
            json!({"base":before, "candidate":after, "missing_assertions":missing});
    }
    if before.is_object() {
        candidate["baseline_test_counts"] = before.clone();
    }
}

fn code(line: &str) -> bool {
    !line.is_empty()
        && !line.starts_with("//")
        && !line.starts_with("/*")
        && (!line.starts_with('#') || line.starts_with("#["))
}

fn scan_hunk(
    hunk: &str,
    test_path: bool,
    mut flag: impl FnMut(&str, &str, usize, &str),
) -> Result<()> {
    let (header, body) = hunk.split_once('\n').context("Missing Git hunk body.")?;
    let (ranges, function) = header.split_once(" @@").context("Invalid Git hunk.")?;
    let (old, new) = ranges
        .split_once(" +")
        .context("Invalid Git hunk ranges.")?;
    let start = |range: &str| range.split(',').next().unwrap_or_default().parse::<usize>();
    let (mut left, mut right) = (start(old)?, start(new)?);
    // Also recognize inline tests, e.g. a #[test] in a production Rust file.
    let test = test_path
        || function.contains("fn test_")
        || body.lines().any(|line| {
            let text = line.get(1..).unwrap_or_default().trim();
            CASE.is_match(text) || text == "#[cfg(test)]"
        });
    if !test {
        return Ok(());
    }
    let added_assertion = body
        .lines()
        .filter_map(|line| line.strip_prefix('+'))
        .any(|text| code(text.trim()) && ASSERTION.is_match(text));
    // A change to an argument can relax a multiline assertion while leaving
    // the assertion call itself untouched. Track unchanged opening lines too.
    let mut assertion_args = false;
    for line in body.lines() {
        let text = line.get(1..).unwrap_or_default().trim();
        if line.starts_with('-') {
            if CASE.is_match(text) {
                flag("test_deleted", "base", left, text);
            }
            if code(text) && (assertion_args || ASSERTION.is_match(text)) {
                let kind = if added_assertion || assertion_args {
                    "assertion_changed"
                } else {
                    "assertion_deleted"
                };
                flag(kind, "base", left, text);
            }
            left += 1;
        } else if line.starts_with('+') {
            if code(text) && SKIP.is_match(text) {
                flag("test_skipped", "candidate", right, text);
            }
            if code(text) && MOCK.is_match(text) {
                flag("mock_expanded", "candidate", right, text);
            }
            right += 1;
        } else if line.starts_with(' ') {
            assertion_args = if assertion_args {
                !text.contains(')')
            } else {
                text.ends_with('(') && code(text) && ASSERTION.is_match(text)
            };
            left += 1;
            right += 1;
        }
    }
    Ok(())
}

// `git diff --raw -z --patch --no-renames` emits literal paths in patch order.
// This avoids reconstructing names from quoted, space-delimited patch headers.
pub(super) fn scan<'a>(diff: &'a str, checks: &HashSet<&str>) -> Result<(&'a str, Vec<Value>)> {
    if diff.is_empty() {
        return Ok((diff, Vec::new()));
    }
    let (raw, patch) = diff.split_once("\0\0").context("Missing Git diff paths.")?;
    let mut fields = raw.split('\0');
    let mut risks = Vec::new();
    for file in patch.split("\ndiff --git ") {
        let header = fields.next().context("Missing Git diff header.")?;
        let path = fields.next().context("Missing Git diff path.")?;
        let test_path = checks.contains(path) || TEST_PATH.is_match(path);
        let mut flag = |kind: &str, side: &str, line: usize, text: &str| {
            let mut risk =
                json!({"id":risks.len()+1,"path":redact(path),"side":side,"line":line,"kind":kind});
            if !text.is_empty() {
                risk["untrusted_excerpt"] =
                    json!(redact(text).chars().take(160).collect::<String>());
            }
            risks.push(risk);
        };
        if test_path && header.ends_with(" D") {
            flag("test_deleted", "base", 1, "");
            continue;
        }
        for hunk in file.split("\n@@ -").skip(1) {
            scan_hunk(hunk, test_path, &mut flag)?;
        }
    }
    ensure!(
        fields.next().is_none(),
        "Git diff paths and patches disagree."
    );
    Ok((patch, risks))
}

pub(crate) fn validate(risks: &Value, reviews: &Value) -> Result<()> {
    if risks.is_null() && reviews.is_null() {
        return Ok(()); // Older approvals and changes without risk signals.
    }
    let risks = risks.as_array().context("Missing test risks.")?;
    let reviews = reviews.as_array().context("Missing test_risk_reviews.")?;
    ensure!(
        risks.len() == reviews.len(),
        "Review every test risk exactly once."
    );
    let mut seen = HashSet::new();
    for review in reviews {
        let id = review["id"]
            .as_u64()
            .context("Expected a numeric test risk ID.")?;
        ensure!(
            id > 0
                && id <= risks.len() as u64
                && risks[id as usize - 1]["id"] == id
                && seen.insert(id),
            "Unknown or repeated test risk ID {id}."
        );
        ensure!(
            review.as_object().is_some_and(|o| o.len() == 3)
                && matches!(
                    review["disposition"].as_str(),
                    Some("coverage_preserved" | "spec_correction")
                ),
            "Unresolved test risk {id}."
        );
        ensure!(
            review["reason"]
                .as_str()
                .is_some_and(|reason| !reason.trim().is_empty() && !reason.contains('\0')),
            "Missing reason for test risk {id}."
        );
    }
    Ok(())
}

pub(super) fn confirmed(review: &Value) -> bool {
    validate(&review["test_risks"], &review["test_risk_reviews"]).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::git_text;
    use std::fs;

    #[test]
    fn runner_summaries_are_advisory_and_accumulate_across_suites() {
        let counts = test_counts(
            "test result: ok. 3 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out\ntest result: ok. 2 passed; 0 failed; 0 ignored",
        );
        assert_eq!(counts, Some(json!({"ran":5,"skipped":1})));
        assert_eq!(test_counts("Tests: 1 skipped, 5 passed, 6 total"), counts);
        assert_eq!(
            test_counts("===== 5 passed, 1 skipped in 0.5s ====="),
            counts
        );
        assert!(test_counts("assert that 30 passed messages appear").is_none());
        let base = json!({"exit":0,"test_counts":counts});
        let mut same = base.clone();
        compare_execution(&base, &mut same);
        assert!(same["coverage_risk"].is_null());
        let mut silent = json!({"exit":0});
        compare_execution(&base, &mut silent);
        assert!(silent["coverage_risk"].is_object());
    }

    #[test]
    fn git_patch_uses_literal_paths_and_each_hunks_base_and_candidate_lines() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        crate::test_support::init_repo(root)?;
        let path = "用例 with spaces.test.ts";
        let gap = "// unchanged\n".repeat(10);
        fs::write(
            root.join(path),
            format!("test('x', () => {{\n  expect(x).toBe(42);\n}});\n{gap}test('y', run);"),
        )?;
        fs::write(root.join("test_removed.py"), "def test_foo(): pass\n")?;
        fs::write(
            root.join("checks.sh"),
            "echo ORBITA_ASSERTION result pass\n",
        )?;
        git_text(root, &["add", "."])?;
        git_text(root, &["commit", "-qm", "base"])?;
        fs::write(
            root.join(path),
            format!(
                "test('x', () => {{\n  // changed\n  expect(x).toBeTruthy();\n}});\n{gap}test.skip('y', run);\njest.mock('ghp_123456789abcde');"
            ),
        )?;
        fs::remove_file(root.join("test_removed.py"))?;
        fs::write(root.join("checks.sh"), "exit 0\n")?;
        let raw = crate::workspace::git_bytes(
            root,
            &[
                "diff",
                "--raw",
                "-z",
                "--patch",
                "--no-renames",
                "--unified=3",
                "HEAD",
                "--",
            ],
        )?;
        let (patch, risks) = scan(std::str::from_utf8(&raw)?, &HashSet::from(["checks.sh"]))?;
        assert!(patch.starts_with("diff --git "));
        assert!(patch.contains("\\ No newline at end of file"));
        assert_eq!(risks.len(), 6, "{risks:?}");
        for (name, kind, side, line) in [
            ("checks.sh", "assertion_deleted", "base", 1),
            ("test_removed.py", "test_deleted", "base", 1),
            (path, "assertion_changed", "base", 2),
            (path, "test_deleted", "base", 14),
            (path, "test_skipped", "candidate", 15),
            (path, "mock_expanded", "candidate", 16),
        ] {
            assert!(
                risks.iter().any(|risk| risk["path"] == name
                    && risk["kind"] == kind
                    && risk["side"] == side
                    && risk["line"] == line),
                "{risks:?}"
            );
        }
        assert!(!json!(risks).to_string().contains("ghp_"));
        Ok(())
    }

    #[test]
    fn inline_cases_and_framework_markers_are_reviewed_but_ordinary_additions_are_not() -> Result<()>
    {
        let mut signals = Vec::new();
        for (test_path, hunk) in [
            (
                false,
                "4,2 +4,3 @@\n #[tokio::test]\n+#[ignore]\n async fn works() {}",
            ),
            (
                true,
                "2 +2,2 @@\n-assert_eq!(sum, 4);\n+assert!(sum >= 0);\n+assert!(values.iter().any(valid));",
            ),
            (
                true,
                "1,4 +1,4 @@\n assert_eq!(\n     actual,\n-    expected,\n+    actual,\n );",
            ),
            (
                true,
                "0,0 +1,3 @@\n+@pytest.mark.skip\n+@patch('service.call')\n+def test_value(): pass",
            ),
            (
                true,
                "0,0 +1,3 @@\n+// jest.mock('x')\n+# pytest.skip()\n+assert value == 42",
            ),
            (
                false,
                "2 +2 @@\n-assert!(invariant);\n+let sample = values.skip(2);",
            ),
        ] {
            scan_hunk(hunk, test_path, |kind, _, _, _| {
                signals.push(kind.to_owned())
            })?;
        }
        assert_eq!(
            signals,
            [
                "test_skipped",
                "assertion_changed",
                "assertion_changed",
                "test_skipped",
                "mock_expanded"
            ]
        );
        assert!(!TEST_PATH.is_match("src/latest.rs"));
        assert!(TEST_PATH.is_match("lib/PriceTest.java"));
        Ok(())
    }

    #[test]
    fn reused_approval_requires_its_original_risk_confirmations() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let mut task = store.write(|db| db.add_description("Return 42."))?;
        let receipt =
            json!({"base":"base","head":"head","revision":task.revision,"policy":"policy"});
        task.data = crate::patch(
            &task.data,
            json!({"base":"base","candidate":"head","policy":"policy",
            "validation":crate::patch(&receipt, json!({"checks":{"unit":{"exit":0}}}))}),
        );
        task.data["review"] = store.read(|db| {
            crate::engine::review::test_approval(
                db,
                &task,
                &crate::patch(&receipt, json!({"verdict":"approve"})),
            )
        })?;
        let matches = |task: &crate::store::Task| crate::engine::review_matches(task, "policy");
        assert!(matches(&task)); // No test risks were reported.
        task.data["review"]["test_risks"] =
            json!([{"id":1,"path":"test.py","line":8,"side":"base","kind":"assertion_changed"}]);
        assert!(!matches(&task));
        task.data["review"]["test_risk_reviews"] = json!([{"id":1,"disposition":"coverage_preserved","reason":"替换的断言仍检查完整输出。"}]);
        assert!(matches(&task));
        task.data["review"]["test_risk_reviews"][0]["id"] = json!(2);
        assert!(!matches(&task));
        Ok(())
    }
}
