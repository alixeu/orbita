//! Local feedback independent of project configuration. Runtime admission is
//! still required at launch, including the project's checks and model profiles.
use super::{Event, Workflow};
use orbita::workflow::roles::uses_native_search;
use pulldown_cmark::{Event as Markdown, Parser, Tag, TagEnd};

/// Keep the source spans for safe in-place editing. Follow the Markdown and
/// token grammar of workflow/config/prompt.rs, including original boundaries
/// across adjacent Markdown events. template::parse remains authoritative.
pub fn reference_spans(text: &str) -> Vec<(usize, String)> {
    fn boundary(c: char) -> bool {
        c.is_whitespace() || "，。；：？！、（）【】《》「」『』“”‘’…".contains(c)
    }
    let mut spans = Vec::new();
    if !text.contains('@') {
        return spans;
    }
    let mut code = false;
    for (event, range) in Parser::new(text).into_offset_iter() {
        match event {
            Markdown::Start(Tag::CodeBlock(_)) => code = true,
            Markdown::End(TagEnd::CodeBlock) => code = false,
            Markdown::Text(_) if !code => {
                for (offset, _) in text[range.clone()].match_indices('@') {
                    let start = offset + range.start;
                    if text[..start]
                        .chars()
                        .next_back()
                        .is_some_and(|c| !boundary(c))
                    {
                        continue;
                    }
                    let id = text[start + 1..]
                        .split(boundary)
                        .next()
                        .unwrap_or_default()
                        .trim_end_matches(['.', ',', ';', ':', '?', '!']);
                    if id.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    {
                        spans.push((start, id.to_owned()));
                    }
                }
            }
            _ => {}
        }
    }
    spans
}

/// An incomplete but structurally valid definition is still a useful draft.
pub fn delivery_issue(flow: &Workflow) -> Option<String> {
    if flow.is_reply() {
        return None;
    }
    let Some(reviewer) = flow.final_reviewer() else {
        return Some("还缺独立复核人。请在入口交付前安排另一位角色同步终审。".into());
    };
    let review = format!("agent:{reviewer}");
    let raw = flow.definition();
    let steps = |id: &str| {
        raw["roles"][id]["hooks"]["after_agent"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
    };
    let entry = steps(&flow.entry);
    if entry
        .iter()
        .filter(|step| step["handler"] == review)
        .count()
        > 1
    {
        return Some(format!("入口交付时重复调用了终审人 @{reviewer}。"));
    }
    let checks = |id: &str| steps(id).iter().any(|step| step["handler"] == "run_checks");
    let code = checks(&flow.entry);
    if code
        && !entry
            .iter()
            .rev()
            .nth(1)
            .is_some_and(|step| step["handler"] == "run_checks")
    {
        return Some("请将项目检查紧挨着放在入口的独立终审之前。".into());
    }
    for hook in &flow.hooks {
        let id = &hook.role;
        let search = uses_native_search(&raw["roles"][id]);
        match hook.handler.as_str() {
            "sample" if hook.event == Event::BeforeWorkflow => {
                return Some("工作流启动前尚无会话，无法进行单次采样。".into());
            }
            "collect_citations" if !search => {
                return Some(format!("@{id} 没有公开检索能力，无法核验检索引用。"));
            }
            "run_checks" => {
                let rest = &steps(id)[hook.index + 1..];
                if search
                    || !code
                    || !(rest.is_empty()
                        || matches!(rest,[last] if last["handler"] == review && last["async"] != true))
                {
                    return Some(format!(
                        "@{id} 的项目检查应位于代码实施角色的末尾或同步终审之前。"
                    ));
                }
            }
            handler if handler.starts_with("agent:") => {
                let target = &handler["agent:".len()..];
                if checks(target) {
                    return Some(format!("规则调用的 @{target} 不能执行项目检查。"));
                }
            }
            _ => {}
        }
    }
    None
}
