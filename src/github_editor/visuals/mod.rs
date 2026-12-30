//! Generative UI visual rendering, PNG inspection, and GitHub Release asset uploads.

pub(crate) mod assets;
pub(crate) mod inspect;
pub(crate) mod render;

use anyhow::{Result, ensure};
use serde_json::Value;

pub(crate) use assets::{CurlReleaseTransport, upload_release_asset};
pub(crate) use inspect::inspect_visual;
pub(crate) use render::{RenderOptions, RenderedVisual, render_to_dir};

/// Parsed parameters for a generative UI `render_visual` tool call.
#[derive(Debug, Clone)]
pub(crate) struct VisualRequest {
    pub asset_id: String,
    pub title: Option<String>,
    pub html: String,
    pub options: RenderOptions,
}

/// Validate and normalize a JSON `render_visual` request from the model.
pub(crate) fn parse_visual_request(args: &Value) -> Result<VisualRequest> {
    let raw_asset_id = args["asset_id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Expected string field 'asset_id'."))?;
    let asset_id = render::sanitize_asset_id(raw_asset_id)?;

    let html = args["html"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Expected string field 'html'."))?;
    render::validate_html(html)?;

    let title = match args.get("title") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let text = value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Expected string field 'title'."))?
                .trim();
            if text.is_empty() {
                None
            } else {
                ensure!(
                    text.chars().count() <= 160,
                    "Visual 'title' must be at most 160 characters."
                );
                ensure!(
                    crate::redact(text) == text,
                    "Visual 'title' appears to contain sensitive credentials."
                );
                Some(text.to_owned())
            }
        }
    };

    let default = RenderOptions::default();
    let width = parse_opt_u32(args, "width", default.width)?;
    let max_height = parse_opt_u32(args, "max_height", default.max_height)?;

    Ok(VisualRequest {
        asset_id,
        title,
        html: html.to_owned(),
        options: RenderOptions { width, max_height }.clamped(),
    })
}

fn parse_opt_u32(args: &Value, key: &str, default: u32) -> Result<u32> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => {
            let number = value
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("Expected positive integer field '{key}'."))?;
            u32::try_from(number)
                .map_err(|_| anyhow::anyhow!("Field '{key}' is out of range for a 32-bit integer."))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_visual_request_with_defaults_and_clamping() -> Result<()> {
        let req = parse_visual_request(&json!({
            "asset_id": "arch_overview-1",
            "title": "  System Architecture  ",
            "html": "<html><body><svg width=\"400\" height=\"200\"></svg></body></html>",
            "width": 9999,
            "max_height": 10
        }))?;
        assert_eq!(req.asset_id, "arch_overview-1");
        assert_eq!(req.title.as_deref(), Some("System Architecture"));
        assert_eq!(req.options.width, render::MAX_WIDTH);
        assert_eq!(req.options.max_height, render::MIN_HEIGHT);
        Ok(())
    }

    #[test]
    fn rejects_invalid_visual_request_fields() {
        assert!(
            parse_visual_request(&json!({"asset_id": "../bad", "html": "<div></div>"})).is_err()
        );
        assert!(
            parse_visual_request(&json!({"asset_id": "ok", "html": "<script>alert(1)</script>"}))
                .is_err()
        );
        assert!(
            parse_visual_request(
                &json!({"asset_id": "ok", "html": "<div></div>", "width": "wide"})
            )
            .is_err()
        );
    }
}
