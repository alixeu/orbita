//! Compare independently verified outcomes and partition large diffs without dropping lines.

mod round;
pub(super) use round::{Round, approved, coverage_rows, scope_question, scope_request};
pub(crate) use round::{observe, require_approval, validate_snapshot};
#[cfg(test)]
pub(crate) use round::{test_approval, test_bound_approval};

use serde_json::{Value, json};
use std::{collections::BTreeSet, ops::Range};

// Compare only explicit verdicts on stable requirement IDs. An early return leaves
// other items unverified and can never establish either a fix or a regression.
pub(super) fn acceptance_delta(previous: &Value, review: &Value) -> Value {
    let ids = |state: &str| -> BTreeSet<u64> {
        crate::array_items(&review["acceptance"])
            .filter(|item| item["state"] == state)
            .filter_map(|item| item["id"].as_u64())
            .collect()
    };
    let prior = |key: &str| -> BTreeSet<u64> {
        crate::array_items(&previous[key])
            .filter_map(Value::as_u64)
            .collect()
    };
    let (verified, failed) = (ids("verified"), ids("failed"));
    let (passed, broken) = (prior("verified"), prior("failed"));
    json!({"head": review["head"], "verified":verified, "failed":failed, "unverified":ids("unverified"),
        "new":failed.iter().filter(|id| !passed.contains(id) && !broken.contains(id)).collect::<Vec<_>>(),
        "persistent":failed.intersection(&broken).collect::<Vec<_>>(),
        "resolved":verified.intersection(&broken).collect::<Vec<_>>(),
        "regressed":failed.intersection(&passed).collect::<Vec<_>>()})
}

pub(crate) fn ranges(
    weights: impl IntoIterator<Item = usize>,
    limit: usize,
) -> Option<Vec<Range<usize>>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    let mut end = 0;
    let mut used = 0;
    for (index, weight) in weights.into_iter().enumerate() {
        if weight > limit {
            return None;
        }
        if used > limit - weight {
            ranges.push(start..index);
            start = index;
            used = 0;
        }
        end = index + 1;
        used += weight;
    }
    if start < end {
        ranges.push(start..end);
    }
    Some(ranges)
}

pub(super) struct Part<'a> {
    pub text: &'a str,
    pub file_header: Option<&'a str>,
    pub hunk_header: Option<&'a str>,
}

pub(super) fn diff_parts(diff: &str, limit: usize) -> Option<Vec<Part<'_>>> {
    let mut file = None;
    let mut hunk = None;
    let lines: Vec<_> = diff
        .split_inclusive('\n')
        .map(|line| {
            if line.starts_with("diff --git ") {
                file = Some(line.trim_end());
                hunk = None;
            } else if line.starts_with("@@ ") {
                hunk = Some(line.trim_end());
            }
            (line, file, hunk)
        })
        .collect();
    let spans = ranges(lines.iter().map(|(line, _, _)| line.chars().count()), limit)?;
    let mut offset = 0;
    Some(
        spans
            .into_iter()
            .map(|range| {
                let (_, file_header, hunk_header) = lines[range.start];
                let bytes = lines[range]
                    .iter()
                    .map(|(line, _, _)| line.len())
                    .sum::<usize>();
                let text = &diff[offset..offset + bytes];
                offset += bytes;
                Part {
                    text,
                    file_header,
                    hunk_header,
                }
            })
            .collect(),
    )
}

#[test]
fn changes_require_explicit_evidence_and_ignore_review_order() {
    let before = json!({"verified":[1,2],"failed":[3,4,5],"unverified":[6]});
    let review = json!({"head":"next","acceptance":[
        {"id":6,"state":"failed"},{"id":5,"state":"unverified"},{"id":1,"state":"failed"},
        {"id":4,"state":"failed"},{"id":2,"state":"unverified"},{"id":3,"state":"verified"}]});
    assert_eq!(
        acceptance_delta(&before, &review),
        json!({
        "head":"next","verified":[3],"failed":[1,4,6],"unverified":[2,5],
        "new":[6],"persistent":[4],"resolved":[3],"regressed":[1]})
    );
}
