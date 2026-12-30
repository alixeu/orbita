//! Inspect only the supplied snapshot and submitted documents, before publication.

use std::collections::{BTreeMap, BTreeSet};

use super::bundle::{MAX_BYTES, MAX_FILES};
use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};
use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::LazyLock;

const MAX_BROKEN_LINKS: usize = 20;
const MAX_TABLES: usize = 40;
const LINK_PAGE_SIZE: usize = 50;

pub(crate) fn bundle_limits() -> (usize, usize) {
    (MAX_FILES, MAX_BYTES)
}

pub(crate) fn validate_documents(data: &Value, context: &Value) -> anyhow::Result<()> {
    super::bundle::validate(data, context).map_err(|error| {
        let Some(docs) = data["documents"].as_array() else {
            return error;
        };
        let bytes = docs
            .iter()
            .filter_map(|d| Some(d["path"].as_str()?.len() + d["text"].as_str()?.len()))
            .sum();
        budget_error(error, docs.len(), bytes)
    })
}

// Keep bundle validation authoritative. Only compute a breakdown on the error path.
fn budget_error(error: anyhow::Error, files: usize, bytes: usize) -> anyhow::Error {
    let mut excess = Vec::new();
    if files > MAX_FILES {
        excess.push(format!(
            "files {files}/{MAX_FILES}, over limit by {} file(s)",
            files - MAX_FILES
        ));
    }
    if bytes > MAX_BYTES {
        excess.push(format!(
            "paths and content total {bytes}/{MAX_BYTES} bytes, over limit by {} byte(s)",
            bytes - MAX_BYTES
        ));
    }
    if excess.is_empty() {
        error
    } else {
        anyhow::anyhow!("{error} {}. Adjust and retry.", excess.join("; "))
    }
}

#[derive(Clone, Copy, Default, Serialize)]
struct Measurement {
    bytes: usize,
    chars: usize,
    han: usize,
    lines: usize,
}

pub(crate) fn count_han(text: &str) -> usize {
    static HAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{Han}").unwrap());
    HAN.find_iter(text).count()
}

impl Measurement {
    fn of(text: &str) -> Self {
        Self {
            bytes: text.len(),
            chars: text.chars().count(),
            han: count_han(text),
            lines: text.lines().count(),
        }
    }

    fn merge(&mut self, other: Self) {
        self.bytes += other.bytes;
        self.chars += other.chars;
        self.han += other.han;
        self.lines += other.lines;
    }
}

pub(crate) fn markdown(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| {
        ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
    })
}

pub(crate) fn inspect(documents: &[Value], original: &BTreeMap<String, String>) -> Value {
    Snapshot {
        original,
        unread: &BTreeSet::new(),
    }
    .inspect(documents)
}

/// Check only regressions from surviving Markdown into the new tree. Removed
/// sources are not themselves active documents, even if copied to an archive.
pub(super) fn migration_inbound(
    baseline: &BTreeMap<String, String>,
    final_files: &BTreeMap<String, String>,
    documents: &[Value],
) -> (usize, Vec<Value>) {
    let unread = BTreeSet::new();
    let original = Snapshot {
        original: baseline,
        unread: &unread,
    };
    let submitted = documents
        .iter()
        .filter_map(|d| Some((d["path"].as_str()?, d["text"].as_str()?)))
        .collect::<Vec<_>>();
    let mut targets = LinkTargets::new(&original, &submitted);
    targets.visible = final_files.keys().map(String::as_str).collect();
    let mut check = LinkCheck::new(0, MAX_BROKEN_LINKS);
    for (path, text) in baseline {
        if markdown(path)
            && !text.is_empty()
            && final_files.contains_key(path)
            && !targets.submitted.contains_key(path.as_str())
        {
            check.check(path, text, &mut targets, None);
        }
    }
    (check.broken.count, check.broken.examples)
}

/// The frozen tree as the candidate leaves it. `original` has a key for every file
/// in the tree: its text when the inspection read it, or an empty string when it
/// did not need it. `unread` lists the files that were needed but could not be
/// read; links into them are never reported as broken.
pub(crate) struct Snapshot<'a> {
    pub original: &'a BTreeMap<String, String>,
    pub unread: &'a BTreeSet<String>,
}

impl Snapshot<'_> {
    pub(crate) fn inspect(&self, documents: &[Value]) -> Value {
        let submitted: Vec<(&str, &str)> = documents
            .iter()
            .filter_map(|doc| Some((doc["path"].as_str()?, doc["text"].as_str()?)))
            .collect();

        let bundle_files = submitted.len();
        let bundle_bytes: usize = submitted.iter().map(|(p, t)| p.len() + t.len()).sum();
        let mut totals = Measurement::default();
        let files: Vec<_> = submitted
            .iter()
            .map(|&(path, text)| {
                let size = Measurement::of(text);
                totals.merge(size);
                let mut row = json!({"path":path,"bytes":size.bytes,"chars":size.chars,"han":size.han,"lines":size.lines});
                if let Some(before) = self.original.get(path).filter(|_| !self.unread.contains(path)) {
                    row["baseline"] = json!(Measurement::of(before));
                }
                row
            })
            .collect();

        let anchors = anchor_targets(documents);
        let incomplete: Vec<&str> = self
            .unread
            .iter()
            .filter(|path| {
                anchors.contains(*path) || submitted.iter().any(|(p, _)| *p == path.as_str())
            })
            .map(String::as_str)
            .collect();

        let mut snapshot = LinkTargets::new(self, &submitted);
        let mut links = LinkCheck::new(0, MAX_BROKEN_LINKS);
        let mut tables = Vec::new();
        for &(path, text) in &submitted {
            if markdown(path) {
                links.check(path, text, &mut snapshot, Some(&mut tables));
            }
        }
        // Never ask a writer to edit files outside the candidate. Report only
        // regressions in untouched sources, separately from author errors, and
        // only when a submitted path overwrites an existing file.
        let mut inbound = LinkCheck::new(0, MAX_BROKEN_LINKS);
        if submitted
            .iter()
            .any(|(path, _)| self.original.contains_key(*path))
        {
            inbound.check_inbound(&mut snapshot);
        }
        let LinkCheck {
            broken: links,
            review,
            table_count,
        } = links;
        let inbound = inbound.broken;
        let links_by_file = links.by_file_summary();
        let inbound_by_file = inbound.by_file_summary();
        let mut report = json!({
            "bundle":{"files":bundle_files, "bytes":bundle_bytes, "max_files":MAX_FILES, "max_bytes":MAX_BYTES,
                "remaining_files":MAX_FILES.saturating_sub(bundle_files), "remaining_bytes":MAX_BYTES.saturating_sub(bundle_bytes)},
            "scope":"bundle counts every submitted format by the total UTF-8 bytes of paths and content. totals and file_measurements cover every submitted file: bytes counts UTF-8 bytes, chars includes whitespace and markup, han counts Unicode Han characters, lines counts lines. file_measurements[].baseline measures the frozen file that an overwritten path replaces. Tables and links are parsed from Markdown (.md, .markdown) only. Relative file links, images, and standard Markdown heading anchors are checked. When a submitted path overwrites an existing file, newly broken inbound links from untouched Markdown files are counted separately; inbound_incomplete is the number of files that could not be read for that check.",
            "totals":{"files":bundle_files,"bytes":totals.bytes,"chars":totals.chars,"han":totals.han,"lines":totals.lines},
            "file_measurements":files,
            "broken_link_count":links.count, "broken_links":links.examples,
            "broken_inbound_count":inbound.count,"broken_inbound_links":inbound.examples,
            "broken_link_file_count":links.by_file.len(), "broken_inbound_file_count":inbound.by_file.len(),
            "table_count":table_count, "tables":tables,
        });
        if review.count > 0 {
            report["link_review_count"] = json!(review.count);
            report["link_review"] = json!(review.examples);
            report["link_review_hint"] = json!(
                "Use link_kind='review' to paginate. intent must compare link text against the target section; route, external, and unread_anchor must be verified against the publication environment."
            );
        }
        if !incomplete.is_empty() {
            report["incomplete_baselines"] = json!(incomplete);
        }
        if links.count > 0 {
            report["broken_links_by_file"] = json!(links_by_file);
        }
        if inbound.count > 0 {
            report["broken_inbound_by_file"] = json!(inbound_by_file);
        }
        report
    }

    pub(crate) fn links_page(&self, documents: &[Value], kind: &str, offset: usize) -> Value {
        let submitted: Vec<_> = documents
            .iter()
            .filter_map(|doc| Some((doc["path"].as_str()?, doc["text"].as_str()?)))
            .collect();
        let mut snapshot = LinkTargets::new(self, &submitted);
        let mut check = LinkCheck::new(offset, LINK_PAGE_SIZE);
        if kind == "inbound" {
            check.check_inbound(&mut snapshot);
        } else {
            let mut ignored = Vec::new();
            for (path, text) in submitted {
                if markdown(path) {
                    check.check(path, text, &mut snapshot, Some(&mut ignored));
                }
            }
        }
        let check = if kind == "review" {
            check.review
        } else {
            check.broken
        };
        let next = offset.saturating_add(check.examples.len());
        json!({
            "link_kind": kind, "total_count": check.count, "offset": offset,
            "next_offset": (next < check.count).then_some(next),
            "file_count":check.by_file.len(), "by_file":check.by_file_summary(),
            "links":check.examples,
        })
    }
}

// Decode after removing the URL suffix so %23 and %3F remain filename characters.
pub(super) fn decode_path(path: &str) -> String {
    let mut bytes = Vec::with_capacity(path.len());
    let mut rest = path.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        if let [b'%', a, b, more @ ..] = rest
            && let Some(hi) = (*a as char).to_digit(16)
            && let Some(lo) = (*b as char).to_digit(16)
        {
            bytes.push((hi * 16 + lo) as u8);
            rest = more;
        } else {
            bytes.push(byte);
            rest = tail;
        }
    }
    String::from_utf8(bytes).unwrap_or_else(|_| path.to_owned())
}

fn resolve(source: &str, relative: &str) -> Option<String> {
    let mut parts: Vec<_> = source.split('/').collect();
    parts.pop();
    for part in relative.split('/') {
        match part {
            "" | "." => continue,
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

const MARKDOWN: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_FOOTNOTES)
    .union(Options::ENABLE_STRIKETHROUGH);

// Links to another Markdown file's anchors are the only submitted links that
// need the text of a file the candidate does not overwrite.
pub(crate) fn anchor_targets(docs: &[Value]) -> BTreeSet<String> {
    let mut targets = BTreeSet::new();
    for doc in docs {
        let (Some(path), Some(text)) = (doc["path"].as_str(), doc["text"].as_str()) else {
            continue;
        };
        if !markdown(path) || !text.contains('#') {
            continue;
        }
        for event in Parser::new_ext(text, MARKDOWN) {
            if let Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) = event
                && let Some((url, fragment)) = dest_url.split_once('#')
                && !fragment.is_empty()
                && !url.is_empty()
                && let Some(target) = resolve(path, &decode_path(url.split('?').next().unwrap()))
                && markdown(&target)
            {
                targets.insert(target);
            }
        }
    }
    targets
}

// GitHub-style heading IDs, including inline formatting and repeated headings.
fn anchors(text: &str) -> BTreeSet<String> {
    static HTML_ID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)\s(?:id|name)\s*=\s*["']([^"']+)["']"#).unwrap());
    let mut ids = BTreeSet::new();
    let mut title = None;
    let mut next = BTreeMap::new();
    for event in Parser::new_ext(text, MARKDOWN) {
        match event {
            Event::Start(Tag::Heading { .. }) => title = Some(String::new()),
            Event::Text(s) | Event::Code(s) => {
                if let Some(t) = &mut title {
                    t.push_str(&s);
                }
            }
            Event::Html(s) | Event::InlineHtml(s) => {
                ids.extend(HTML_ID.captures_iter(&s).map(|c| c[1].to_owned()));
            }
            Event::End(TagEnd::Heading(_)) => {
                let slug: String = title
                    .take()
                    .unwrap_or_default()
                    .to_lowercase()
                    .chars()
                    .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
                    .map(|c| if c == ' ' { '-' } else { c })
                    .collect();
                let suffix = next.entry(slug.clone()).or_insert(0usize);
                let mut id = slug.clone();
                while !ids.insert(id) {
                    *suffix += 1;
                    id = format!("{slug}-{suffix}");
                }
            }
            _ => {}
        }
    }
    ids
}

struct LinkTargets<'a> {
    /// Every path that exists once the candidate is applied.
    visible: BTreeSet<&'a str>,
    unread: &'a BTreeSet<String>,
    baseline: &'a BTreeMap<String, String>,
    submitted: BTreeMap<&'a str, &'a str>,
    anchors: BTreeMap<(bool, String), BTreeSet<String>>,
}

impl<'a> LinkTargets<'a> {
    fn new(snapshot: &'a Snapshot<'_>, submitted: &[(&'a str, &'a str)]) -> Self {
        let visible: BTreeSet<_> = submitted
            .iter()
            .map(|&(p, _)| p)
            .chain(snapshot.original.keys().map(String::as_str))
            .collect();
        Self {
            visible,
            unread: snapshot.unread,
            baseline: snapshot.original,
            submitted: submitted.iter().copied().collect(),
            anchors: BTreeMap::new(),
        }
    }

    fn has_anchor(&mut self, file: &str, fragment: &str, before: bool) -> bool {
        let body = if before {
            None
        } else {
            self.submitted.get(file).copied()
        }
        .or_else(|| self.baseline.get(file).map(String::as_str));
        let Some(text) = body else {
            return false;
        };
        self.anchors
            .entry((before, file.to_owned()))
            .or_insert_with(|| anchors(text))
            .contains(fragment)
    }

    fn issue(
        &mut self,
        file: Option<&str>,
        fragment: Option<&str>,
        inbound: bool,
    ) -> Option<&'static str> {
        let Some(file) = file else {
            return (!inbound).then_some("outside_snapshot");
        };
        // Only overwritten or removed targets can regress. Include directory links.
        if inbound && !self.submitted.contains_key(file) {
            let prefix = format!("{file}/");
            if self.visible.contains(file)
                || (!self.baseline.contains_key(file)
                    && !self
                        .baseline
                        .range(prefix.clone()..)
                        .next()
                        .is_some_and(|(p, _)| p.starts_with(&prefix)))
            {
                return None;
            }
        } else if inbound && !self.baseline.contains_key(file) {
            return None;
        }
        // An anchor that was already missing before this candidate is not a regression.
        if inbound
            && let Some(anchor) = fragment.filter(|f| !f.is_empty() && markdown(file))
            && !self.has_anchor(file, &decode_path(anchor), true)
        {
            return None;
        }
        if !self.visible.contains(file) {
            let prefix = format!("{file}/");
            if self
                .visible
                .range(prefix.as_str()..)
                .next()
                .is_some_and(|p| p.starts_with(&prefix))
            {
                return None;
            }
            return Some("missing_file");
        }
        let anchor = decode_path(fragment.filter(|f| !f.is_empty() && markdown(file))?);
        if !self.submitted.contains_key(file) && self.unread.contains(file) {
            return None;
        }
        (!self.has_anchor(file, &anchor, false)).then_some("missing_anchor")
    }
}

struct LinkList {
    offset: usize,
    limit: usize,
    count: usize,
    examples: Vec<Value>,
    by_file: BTreeMap<String, usize>,
}

impl LinkList {
    fn new(offset: usize, limit: usize) -> Self {
        Self {
            offset,
            limit,
            count: 0,
            examples: Vec::new(),
            by_file: BTreeMap::new(),
        }
    }

    fn record(&mut self, path: &str, example: impl FnOnce() -> Value) {
        self.count += 1;
        *self.by_file.entry(path.to_owned()).or_insert(0) += 1;
        if self.count > self.offset && self.examples.len() < self.limit {
            self.examples.push(example());
        }
    }

    fn by_file_summary(&self) -> Vec<Value> {
        let mut rows: Vec<_> = self.by_file.iter().collect();
        rows.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        rows.into_iter()
            .take(50)
            .map(|(path, count)| json!({"path": path, "count": count}))
            .collect()
    }
}

struct LinkCheck {
    broken: LinkList,
    review: LinkList,
    table_count: usize,
}

impl LinkCheck {
    fn new(offset: usize, limit: usize) -> Self {
        Self {
            broken: LinkList::new(offset, limit),
            review: LinkList::new(offset, limit),
            table_count: 0,
        }
    }

    fn check_inbound(&mut self, snapshot: &mut LinkTargets<'_>) {
        for (path, text) in snapshot.baseline {
            if markdown(path) && !text.is_empty() && !snapshot.submitted.contains_key(path.as_str())
            {
                self.check(path, text, snapshot, None);
            }
        }
    }

    fn check(
        &mut self,
        path: &str,
        text: &str,
        snapshot: &mut LinkTargets<'_>,
        mut tables: Option<&mut Vec<Value>>,
    ) {
        for (event, range) in Parser::new_ext(text, MARKDOWN).into_offset_iter() {
            let Event::Start(tag) = event else { continue };
            let external = matches!(
                tag,
                Tag::Link {
                    link_type: LinkType::Email | LinkType::Autolink,
                    ..
                }
            );
            let target = match tag {
                Tag::Table(_) => {
                    let Some(tables) = tables.as_deref_mut() else {
                        continue;
                    };
                    // A table head is a separate event. Count body rows only.
                    self.table_count += 1;
                    if self.table_count > MAX_TABLES {
                        continue;
                    }
                    let line = text[..range.start].matches('\n').count() + 1;
                    tables.push(json!({"path":path,"line":line,"rows":0}));
                    continue;
                }
                Tag::TableRow => {
                    if self.table_count <= MAX_TABLES
                        && let Some(table) = tables.as_deref_mut().and_then(|t| t.last_mut())
                    {
                        table["rows"] = json!(table["rows"].as_u64().unwrap_or(0) + 1);
                    }
                    continue;
                }
                Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => dest_url,
                _ => continue,
            };
            let raw = target.split(['?', '#']).next().unwrap();
            let fragment = target.split_once('#').map(|(_, f)| f);
            let relative = decode_path(raw);
            let skipped = if external
                || raw.starts_with("//")
                || raw.split('/').next().unwrap().contains(':')
            {
                Some("external")
            } else if raw.starts_with('/')
                || (raw.is_empty() && fragment.is_none())
                || !raw.is_empty()
                    && (std::path::Path::new(&relative).extension().is_none()
                        || relative.ends_with('/'))
            {
                Some("route")
            } else {
                None
            };
            let resolved = if skipped.is_some() {
                None
            } else if raw.is_empty() {
                Some(path.to_owned())
            } else {
                resolve(path, &relative)
            };
            let inbound = tables.is_none();
            let issue = if skipped.is_none() {
                snapshot.issue(resolved.as_deref(), fragment, inbound)
            } else {
                None
            };
            if inbound && issue.is_none() {
                continue;
            }
            let reason = issue.or(skipped).unwrap_or_else(|| {
                if fragment.is_some()
                    && resolved.as_deref().is_some_and(|file| {
                        !snapshot.submitted.contains_key(file) && snapshot.unread.contains(file)
                    })
                {
                    "unread_anchor"
                } else {
                    "intent"
                }
            });
            let list = if issue.is_some() {
                &mut self.broken
            } else {
                &mut self.review
            };
            list.record(path, || {
                let line = text[..range.start].matches('\n').count() + 1;
                let mut row = json!({
                    "path":path, "line":line, "byte_offset":range.start,
                    "target":target.chars().take(1024).collect::<String>(),
                    "resolved":resolved.as_deref().map(|s|s.chars().take(1024).collect::<String>()),
                    "reason":reason,
                });
                if target.len() > row["target"].as_str().unwrap().len()
                    || resolved
                        .as_deref()
                        .is_some_and(|p| p.len() > row["resolved"].as_str().unwrap().len())
                {
                    row["truncated"] = json!(true);
                }
                if issue.is_none() {
                    row["source"] = json!(text[range].chars().take(160).collect::<String>());
                    // Only quote submitted text. The frozen tree is not a source
                    // of arbitrary excerpts in a candidate tool response.
                    if fragment.is_none()
                        && let Some(body) = resolved
                            .as_deref()
                            .filter(|file| markdown(file))
                            .and_then(|p| snapshot.submitted.get(p))
                    {
                        row["target_preview"] = json!(body.chars().take(120).collect::<String>());
                    }
                }
                row
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(
        files: &[(&str, &str)],
        unread: &[&str],
        docs: &[Value],
    ) -> (BTreeMap<String, String>, BTreeSet<String>, Value) {
        let original: BTreeMap<_, _> = files
            .iter()
            .map(|(p, t)| (p.to_string(), t.to_string()))
            .collect();
        let unread: BTreeSet<_> = unread.iter().map(|p| p.to_string()).collect();
        let report = Snapshot {
            original: &original,
            unread: &unread,
        }
        .inspect(docs);
        (original, unread, report)
    }

    #[test]
    fn measures_every_submitted_file_and_the_frozen_file_it_overwrites() {
        let docs = [
            json!({"path":"proposal.md","text":"😀"}),
            json!({"path":"docs/new.MARKDOWN","text":"# 中文\n"}),
            json!({"path":"docs/keep.MD","text":"a\nb"}),
            json!({"path":"docs/data.csv","text":"x,y\n1,2\n"}),
        ];
        let (original, _, report) = snapshot(
            &[("docs/keep.MD", "old"), ("docs/other.md", "untouched")],
            &[],
            &docs,
        );
        assert!(original.contains_key("docs/keep.MD"));
        let rows = report["file_measurements"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(
            rows[0],
            json!({"path":"proposal.md","bytes":4,"chars":1,"han":0,"lines":1})
        );
        assert_eq!(
            rows[1],
            json!({"path":"docs/new.MARKDOWN","bytes":9,"chars":5,"han":2,"lines":1})
        );
        assert_eq!(
            rows[2]["baseline"],
            json!({"bytes":3,"chars":3,"han":0,"lines":1})
        );
        assert_eq!(rows[3]["lines"], 2);
        assert!(rows[3].get("baseline").is_none());
        assert_eq!(
            report["totals"],
            json!({"files":4,"bytes":24,"chars":17,"han":2,"lines":6})
        );
        assert_eq!(report["bundle"]["bytes"], 77);
    }

    #[test]
    fn overwriting_a_file_reports_only_newly_broken_inbound_anchors() {
        let docs = [
            json!({"path":"docs/design/new.md","text":"# 新标题\n[跳转](#不存在) [OK](#新标题) [OK](#%E6%96%B0%E6%A0%87%E9%A2%98)\n# 新标题\n[OK](#新标题-1)"}),
        ];
        let files = [
            (
                "README.md",
                "[旧](docs/design/old.md) [原已坏](docs/design/absent.md) [章节](docs/design/new.md#旧标题) [仍在](docs/design/new.md)",
            ),
            ("docs/design/old.md", "[删除页](old.md)"),
            ("docs/design/new.md", "# 旧标题"),
        ];
        let (original, unread, report) = snapshot(&files, &[], &docs);
        assert_eq!(report["file_measurements"][0]["baseline"]["han"], 3);
        assert_eq!(report["broken_link_count"], 1);
        assert_eq!(report["broken_links"][0]["reason"], "missing_anchor");
        assert_eq!(report["broken_inbound_count"], 1);
        assert_eq!(report["broken_inbound_links"][0]["path"], "README.md");
        assert_eq!(report["broken_inbound_links"][0]["line"], 1);
        assert_eq!(
            report["broken_inbound_links"][0]["reason"],
            "missing_anchor"
        );
        assert_eq!(
            report["broken_inbound_links"],
            Snapshot {
                original: &original,
                unread: &unread
            }
            .links_page(&docs, "inbound", 0)["links"]
        );
    }

    fn report_original(files: &[(&str, &str)]) -> BTreeMap<String, String> {
        files
            .iter()
            .map(|(p, t)| (p.to_string(), t.to_string()))
            .collect()
    }

    #[test]
    fn a_new_file_never_breaks_inbound_links_and_links_into_frozen_anchors_resolve() {
        let files = [
            ("index.md", "[support](manual/help.md#api-usage)"),
            ("manual/help.md", "# API Usage"),
        ];
        let (original, _, _) = snapshot(&files, &[], &[]);
        let docs =
            [json!({"path":"manual/help.md","text":"# API reference\n[see](#api-reference)"})];
        let unread = BTreeSet::new();
        let overwritten = Snapshot {
            original: &original,
            unread: &unread,
        }
        .inspect(&docs);
        assert_eq!(overwritten["broken_link_count"], 0);
        assert_eq!(overwritten["broken_inbound_count"], 1);
        let single = inspect(
            &[json!({"path":"memo.md","text":"[docs](manual/help.md#api-usage)"})],
            &original,
        );
        assert_eq!(single["broken_link_count"], 0);
        assert_eq!(single["broken_inbound_count"], 0);
    }

    #[test]
    fn unread_anchor_targets_are_listed_and_never_counted_as_broken() {
        let files = [("guide/keep.md", "")];
        let unread: BTreeSet<_> = ["guide/keep.md".to_owned()].into_iter().collect();
        let original = report_original(&files);
        let docs =
            [json!({"path":"memo.md","text":"[old](guide/keep.md#setup) [file](guide/keep.md)"})];
        let report = Snapshot {
            original: &original,
            unread: &unread,
        }
        .inspect(&docs);
        assert_eq!(report["broken_link_count"], 0);
        assert_eq!(report["incomplete_baselines"], json!(["guide/keep.md"]));
        assert_eq!(report["link_review_count"], 2);
        assert_eq!(report["link_review"][0]["reason"], "unread_anchor");
    }

    #[test]
    fn counts_each_wrong_sibling_link_on_line_18() {
        let source = "docs/design/01-product/goals-and-scope.md";
        let target = "11-experience/product-views.md";
        let text = format!(
            "{}[甲]({target}) [乙]({target}) [丙]({target}) [正确](../{target})",
            "\n".repeat(17)
        );
        let docs = [
            json!({"path":source,"text":text}),
            json!({"path":format!("docs/design/{target}"),"text":"视图"}),
        ];
        let result = inspect(&docs, &BTreeMap::new());
        assert_eq!(result["broken_link_count"], 3);
        let links = result["broken_links"].as_array().unwrap();
        assert_eq!(links.len(), 3);
        for link in links {
            assert_eq!(link["path"], source);
            assert_eq!(link["line"], 18);
            assert_eq!(link["target"], target);
            assert_eq!(link["resolved"], format!("docs/design/01-product/{target}"));
        }
    }

    #[test]
    fn existing_frozen_files_resolve_and_only_escaping_targets_are_broken() {
        let files = [
            ("docs/design/old.md", "old"),
            ("docs/design/plot.png", ""),
            ("docs/design-extra/keep.md", "# Here"),
            ("docs/a +中#.csv", ""),
            ("docs/v1.0/readme.md", "keep"),
        ];
        let docs = [
            json!({"path":"docs/design/new.md", "text":concat!(
                "[old](./old.md#section) ![plot](plot.png)\n",
                "[keep](../design-extra/keep.md?q=1#here) [table](../a%20+%E4%B8%AD%23.csv)\n",
                "[data](data.json) [directory](../v1.0) [dir](../) [up](../../../../x.md)"
            )}),
            json!({"path":"docs/design/data.json", "text":"{}"}),
        ];
        let result = inspect(&docs, &report_original(&files));
        // `old.md` exists but has no `section` anchor; everything else resolves or is a route.
        assert_eq!(result["broken_link_count"], 2);
        assert_eq!(result["broken_links"][0]["resolved"], "docs/design/old.md");
        assert_eq!(result["broken_links"][0]["reason"], "missing_anchor");
        assert_eq!(result["broken_links"][1]["reason"], "outside_snapshot");
    }

    #[test]
    fn checks_reference_links_at_use_and_skips_non_file_targets_and_code() {
        let text = "[web](https://example.com/x.md) [cdn](//host/x.md) [root](/docs/a.md)\n\
                    [mail](mailto:a@example.com) <a@example.com> [here](#) [dir](guide/)\n\
                    `[code](bad.md)`\n\n```\n[example](other.md)\n```\n\n[see][ref]\n\n[ref]: missing.md";
        let result = inspect(&[json!({"path":"a.md","text":text})], &BTreeMap::new());
        assert_eq!(result["broken_link_count"], 1);
        assert_eq!(result["broken_links"][0]["line"], 9);
    }

    #[test]
    fn measures_table_bodies() {
        let path = "docs/design/09-validation/gates.md";
        let docs = [json!({"path":path,"text":"# 验收\n\n|目标|\n|---|\n|甲|\n|乙|\n"})];
        let result = inspect(&docs, &BTreeMap::new());
        assert_eq!(result["tables"], json!([{"path":path,"line":3,"rows":2}]));
        assert_eq!(result["table_count"], 1);
    }

    #[test]
    fn bundle_budget_includes_names() {
        let docs = [
            json!({"path":"a.md","text":"中"}),
            json!({"path":"b.csv","text":"x"}),
            json!({"path":"c.csv","text":"y"}),
        ];
        let report = inspect(&docs, &BTreeMap::new());
        assert_eq!(report["bundle"]["files"], 3);
        assert_eq!(report["bundle"]["bytes"], 19);
        assert_eq!(
            report["bundle"]["remaining_bytes"],
            super::super::bundle::MAX_BYTES - 19
        );
    }

    #[test]
    fn review_lists_unchecked_targets_and_link_intent() {
        let docs = [
            json!({"path":"index.md","text":"[退款时限](order.md) [路由](refund) [外部](https://example.org/)"}),
            json!({"path":"order.md","text":"# 下单说明"}),
        ];
        let snapshot = Snapshot {
            original: &BTreeMap::new(),
            unread: &BTreeSet::new(),
        };
        let report = snapshot.inspect(&docs);
        assert_eq!(report["broken_link_count"], 0);
        assert_eq!(report["link_review_count"], 3);
        let page = snapshot.links_page(&docs, "review", 0);
        assert_eq!(page["links"][0]["source"], "[退款时限](order.md)");
        assert_eq!(page["links"][0]["target_preview"], "# 下单说明");
        assert_eq!(page["links"][1]["reason"], "route");
        assert_eq!(page["links"][2]["reason"], "external");
    }

    #[test]
    fn inbound_pages_cover_every_occurrence() {
        let mut original = BTreeMap::new();
        for i in 0..53 {
            original.insert(format!("ref{i}.md"), "[old](guide/a.md#setup)\n".repeat(38));
        }
        original.insert("guide/a.md".to_owned(), "# Setup".to_owned());
        let docs = [json!({"path":"guide/a.md","text":"# Getting started"})];
        let unread = BTreeSet::new();
        let snapshot = Snapshot {
            original: &original,
            unread: &unread,
        };
        let report = snapshot.inspect(&docs);
        assert_eq!(report["broken_inbound_count"], 2014);
        let mut offset = 0;
        let mut positions = BTreeSet::new();
        loop {
            let page = snapshot.links_page(&docs, "inbound", offset);
            assert_eq!(page["total_count"], 2014);
            for link in page["links"].as_array().unwrap() {
                assert!(
                    positions.insert((link["path"].to_string(), link["line"].as_u64().unwrap()))
                );
            }
            let Some(next) = page["next_offset"].as_u64() else {
                break;
            };
            assert!(next as usize > offset);
            offset = next as usize;
        }
        assert_eq!(positions.len(), 2014);
        assert_eq!(report["broken_inbound_file_count"], 53);
        assert_eq!(
            report["broken_inbound_by_file"].as_array().unwrap().len(),
            50
        );
        // Restoring the anchor clears every inbound regression.
        let docs = [json!({"path":"guide/a.md","text":"# Setup\n# Getting started"})];
        assert_eq!(snapshot.inspect(&docs)["broken_inbound_count"], 0);
    }

    #[test]
    fn caps_examples_but_counts_all_occurrences() {
        let count = MAX_BROKEN_LINKS + 3;
        let docs = [json!({"path":"a.md", "text":"[bad](gone.md)\n".repeat(count)})];
        let result = inspect(&docs, &BTreeMap::new());
        assert_eq!(result["broken_link_count"], count);
        assert_eq!(
            result["broken_links"].as_array().unwrap().len(),
            MAX_BROKEN_LINKS
        );
    }
}
