use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use serde_json::{Map, Value};

use super::{identifier, known_tool};

pub(super) fn expand(definition: &mut Value, base: &Path) -> Result<()> {
    resolve(
        definition,
        Some(&|file| {
            let path = base.join(file);
            ensure!(path.is_file(), "missing prompt file {}", path.display());
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))
        }),
    )
}

/// Bound workflows use the same directory-relative, no-follow opener for
/// the definition and every prompt. Read from the checked handle exactly once.
pub(super) fn expand_bound(definition: &mut Value, base: &Path, root: &Path) -> Result<()> {
    let directory = base
        .strip_prefix(root)
        .context("Workflow directory outside project")?;
    resolve(
        definition,
        Some(&|file| {
            let path = directory
                .join(file)
                .components()
                .filter(|c| *c != Component::CurDir)
                .collect::<PathBuf>();
            let relative = path.to_str().context("Invalid workflow prompt path")?;
            let handle = crate::settings::open_workflow_file(root, relative)?;
            Ok(io::read_to_string(handle)?)
        }),
    )
}

type Reader<'a> = Option<&'a dyn Fn(&Path) -> Result<String>>;

/// Share the traversal and path grammar without touching the filesystem for drafts.
pub(super) fn resolve(definition: &mut Value, read: Reader<'_>) -> Result<()> {
    expand_hooks(definition, "hooks", read)?;
    if let Some(roles) = definition.get_mut("roles").and_then(Value::as_object_mut) {
        for (id, role) in roles {
            expand_one(role, &format!("roles.{id}.prompt"), read)?;
            expand_hooks(role, &format!("roles.{id}.hooks"), read)?;
        }
    }
    Ok(())
}

fn expand_hooks(scope: &mut Value, at: &str, read: Reader<'_>) -> Result<()> {
    if let Some(events) = scope.get_mut("hooks").and_then(Value::as_object_mut) {
        for (event, list) in events {
            if let Some(items) = list.as_array_mut() {
                for (index, item) in items.iter_mut().enumerate() {
                    if item["handler"] == "sample" {
                        expand_one(item, &format!("{at}.{event}[{index}].prompt"), read)?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn expand_one(item: &mut Value, at: &str, read: Reader<'_>) -> Result<()> {
    let Some(Value::String(prompt)) = item.get_mut("prompt") else {
        return Ok(());
    };
    let raw = prompt.trim();
    // Recognize file references by syntax, never by probing arbitrary prompt text.
    // A single /tool is a reference. A whole ./path explicitly selects a file.
    let file = Path::new(raw);
    // Even path spellings the file loader treats as literals (e.g. an
    // extensionless absolute path) are unsuitable as a complete draft prompt.
    if read.is_none() && !raw.contains(char::is_whitespace) {
        let tool = raw.strip_prefix('/').is_some_and(known_tool);
        let local = file.is_absolute()
            || raw.starts_with(['~', '\\'])
            || raw
                .get(..5)
                .is_some_and(|s| s.eq_ignore_ascii_case("file:"))
            || raw.get(1..3).is_some_and(|s| matches!(s, ":/" | ":\\"));
        ensure!(!local || tool, "{at} must be inline text, got {raw:?}");
    }
    let explicit = raw.starts_with("./") || raw.starts_with("../");
    let document = file
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| {
            ["md", "txt", "markdown", "prompt"]
                .iter()
                .any(|candidate| ext.eq_ignore_ascii_case(candidate))
        });
    if raw.contains(['\r', '\n'])
        || raw.contains("://")
        || (!explicit && (raw.contains(char::is_whitespace) || raw.contains('@') || !document))
    {
        return Ok(());
    }
    ensure!(
        file.is_relative() && !raw.starts_with(['~', '\\']) && !raw.contains(':'),
        "{at} requires a relative prompt path, got {raw:?}"
    );
    let read = read.with_context(|| format!("{at} must be inline text, got {raw:?}"))?;
    *prompt = read(file).map_err(|error| anyhow::anyhow!("{at} ({raw:?}): {error:#}"))?;
    Ok(())
}

/// Scan original text on both sides of a marker. Markdown can split an email or
/// a URL into several events, so an event boundary alone is never a word boundary.
pub(super) fn references(prompt: &str, at: &str, roles: &Map<String, Value>) -> Result<()> {
    if !prompt.contains(['@', '/']) {
        return Ok(());
    }
    let mut code = false;
    for (event, range) in Parser::new(prompt).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(_)) => code = true,
            Event::End(TagEnd::CodeBlock) => code = false,
            Event::Text(_) if !code => {
                for (offset, marker) in prompt[range.clone()].match_indices(['@', '/']) {
                    let start = range.start + offset;
                    if prompt[..start]
                        .chars()
                        .next_back()
                        .is_some_and(|ch| !boundary(ch))
                    {
                        continue;
                    }
                    let token = prompt[start + 1..]
                        .split(boundary)
                        .next()
                        .unwrap_or_default()
                        .trim_end_matches(['.', ',', ';', ':', '?', '!']);
                    if !identifier(token) {
                        continue;
                    }
                    let exists = if marker == "@" {
                        roles.contains_key(token)
                    } else {
                        known_tool(token)
                    };
                    ensure!(exists, "Unknown reference {marker}{token} in {at}");
                }
            }
            _ => (),
        }
    }
    Ok(())
}

fn boundary(c: char) -> bool {
    c.is_whitespace() || "，。；：？！、（）【】《》「」『』“”‘’…".contains(c)
}
