//! Isolated WebKit HTML/CSS/SVG -> PNG rendering for GitHub Editor visuals.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use regex::Regex;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use crate::process;

pub(crate) const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
pub(crate) const MAX_HTML_BYTES: usize = 512 * 1024;
pub(crate) const MAX_PNG_BYTES: usize = 10_000_000;
pub(crate) const DEFAULT_WIDTH: u32 = 1200;
pub(crate) const DEFAULT_MAX_HEIGHT: u32 = 2400;
pub(crate) const MIN_WIDTH: u32 = 320;
pub(crate) const MAX_WIDTH: u32 = 1800;
pub(crate) const MIN_HEIGHT: u32 = 200;
pub(crate) const MAX_HEIGHT: u32 = 4000;
const RENDER_TIMEOUT: Duration = Duration::from_secs(20);
const SWIFT_OUTPUT_LIMIT: usize = 64 * 1024;

/// Viewport constraints for a WebKit visual snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RenderOptions {
    pub width: u32,
    pub max_height: u32,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            width: DEFAULT_WIDTH,
            max_height: DEFAULT_MAX_HEIGHT,
        }
    }
}

impl RenderOptions {
    /// Clamp viewport dimensions to safe rendering bounds.
    pub(crate) fn clamped(self) -> Self {
        Self {
            width: self.width.clamp(MIN_WIDTH, MAX_WIDTH),
            max_height: self.max_height.clamp(MIN_HEIGHT, MAX_HEIGHT),
        }
    }
}

/// Metadata and file handle for a rendered PNG visual.
pub(crate) struct RenderedVisual {
    pub asset_id: String,
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub byte_len: usize,
    pub digest: String,
    _dir: Option<TempDir>,
}

/// Validate an `asset_id` matching `[A-Za-z0-9_-]{1,64}`.
pub(crate) fn sanitize_asset_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if super::super::contract::validate_asset_id(trimmed).is_err() {
        anyhow::bail!(
            "Invalid asset_id '{trimmed}'; expected 1..=64 ASCII characters matching [A-Za-z0-9_-]."
        );
    }
    Ok(trimmed.to_owned())
}

/// Validate LLM-authored HTML/CSS/SVG prior to rendering in WebKit.
pub(crate) fn validate_html(html: &str) -> Result<()> {
    static SCRIPT_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<\s*script\b").unwrap());

    ensure!(
        !html.trim().is_empty(),
        "Visual HTML content cannot be empty."
    );
    ensure!(
        html.len() <= MAX_HTML_BYTES,
        "Visual HTML exceeds the {MAX_HTML_BYTES}-byte limit ({} bytes).",
        html.len()
    );
    ensure!(
        !html.as_bytes().contains(&0),
        "Visual HTML must not contain NUL bytes."
    );
    ensure!(
        !SCRIPT_TAG.is_match(html),
        "Visual HTML must not contain <script> tags; author static HTML, CSS, and SVG only."
    );
    ensure!(
        crate::redact(html) == html,
        "Visual HTML appears to contain sensitive credentials or tokens."
    );
    Ok(())
}

/// Compute lowercase hex SHA-256 digest of bytes.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Parse PNG width and height directly from the IHDR chunk (bytes 16..24, big-endian u32).
pub(crate) fn parse_png_dimensions(bytes: &[u8]) -> Result<(u32, u32)> {
    ensure!(
        bytes.len() >= 24 && bytes.starts_with(PNG_MAGIC),
        "Invalid PNG header."
    );
    let ihdr_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    ensure!(ihdr_len == 13, "Invalid PNG IHDR chunk length: {ihdr_len}.");
    ensure!(&bytes[12..16] == b"IHDR", "Expected PNG IHDR chunk.");
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    ensure!(
        width > 0 && height > 0,
        "Invalid PNG dimensions: {width}x{height}."
    );
    Ok((width, height))
}

/// Render HTML/CSS/SVG into a caller-managed artifact directory as `<out_dir>/<asset_id>.png`.
pub(crate) fn render_to_dir(
    asset_id: &str,
    html: &str,
    options: RenderOptions,
    out_dir: &Path,
    stop: Option<&AtomicBool>,
) -> Result<RenderedVisual> {
    let clean_id = sanitize_asset_id(asset_id)?;
    validate_html(html)?;
    let options = options.clamped();
    fs::create_dir_all(out_dir)
        .with_context(|| format!("Could not create visual output directory {:?}", out_dir))?;

    let work_dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .context("Could not create isolated temporary directory for visual rendering.")?;
    let temp_png = work_dir.path().join("output.png");
    render_snapshot_into(work_dir.path(), &temp_png, html, options, stop)?;

    let bytes = fs::read(&temp_png).context("Could not read rendered PNG visual.")?;
    let (width, height) = validate_png_bytes(&bytes)?;

    let dest_path = out_dir.join(format!("{clean_id}.png"));
    let staged_path = out_dir.join(format!(".{clean_id}.png.tmp"));
    fs::write(&staged_path, &bytes)
        .with_context(|| format!("Could not write staged PNG visual to {:?}", staged_path))?;
    if let Err(err) = fs::rename(&staged_path, &dest_path) {
        let _ = fs::remove_file(&staged_path);
        return Err(err)
            .with_context(|| format!("Could not move rendered PNG visual to {:?}", dest_path));
    }

    Ok(RenderedVisual {
        asset_id: clean_id,
        path: dest_path,
        width,
        height,
        byte_len: bytes.len(),
        digest: sha256_hex(&bytes),
        _dir: None,
    })
}

fn validate_png_bytes(bytes: &[u8]) -> Result<(u32, u32)> {
    ensure!(
        (1..=MAX_PNG_BYTES).contains(&bytes.len()),
        "Rendered PNG size {} bytes is outside the allowed range 1..={MAX_PNG_BYTES}.",
        bytes.len()
    );
    parse_png_dimensions(bytes)
}

fn render_snapshot_into(
    work_dir: &Path,
    output_path: &Path,
    html: &str,
    options: RenderOptions,
    stop: Option<&AtomicBool>,
) -> Result<()> {
    ensure!(
        cfg!(target_os = "macos"),
        "WebKit visual rendering requires macOS."
    );
    let input_path = work_dir.join("input.html");
    fs::write(&input_path, html).context("Could not write temporary visual HTML input.")?;
    let output_name = output_path
        .file_name()
        .context("Missing PNG output filename.")?;

    let mut swift = Command::new("/usr/bin/swift");
    swift
        .arg("-")
        .arg("input.html")
        .arg(output_name)
        .arg(options.width.to_string())
        .arg(options.max_height.to_string())
        .current_dir(work_dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin");
    if let Some(home) = std::env::var_os("HOME") {
        swift.env("HOME", home);
    }

    let output = process::run(
        &mut swift,
        Some(include_bytes!(
            "../../../assets/github-editor/snapshot.swift"
        )),
        RENDER_TIMEOUT,
        SWIFT_OUTPUT_LIMIT,
        stop,
    )?;
    ensure!(
        output.status.success(),
        "WebKit visual snapshot failed: {}",
        process::diagnostic(&output)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_html_limits_scripts_nul_and_secrets() {
        assert!(validate_html("<html><body><svg width='10' height='10'/></body></html>").is_ok());
        assert!(validate_html("   ").is_err());
        assert!(validate_html(&"x".repeat(MAX_HTML_BYTES + 1)).is_err());
        assert!(validate_html("<div>a\0b</div>").is_err());
        assert!(validate_html("<div><SCRIPT src='x.js'></script></div>").is_err());
        assert!(validate_html("<div>< script >alert(1)</script></div>").is_err());
        assert!(validate_html("<div>ghp_1234567890abcdef123456</div>").is_err());
        assert!(validate_html("<div>Authorization: Bearer secret_token_value</div>").is_err());
        // Legitimate URL text inside a diagram label should remain allowed.
        assert!(validate_html("<text>POST https://api.github.com/repos</text>").is_ok());
    }
}
