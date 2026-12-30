//! Structural PNG inspection and model-facing diagnostic payloads for rendered visuals.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use super::render::{
    MAX_PNG_BYTES, PNG_MAGIC, parse_png_dimensions, sanitize_asset_id, sha256_hex,
};

/// Keep the diagnostics and the image sent to the editor bound to the same bytes.
pub(crate) struct VisualInspection {
    pub digest: String,
    pub payload: Value,
    pub image_base64: String,
}

pub(crate) fn inspect_visual(asset_id: &str, path: &Path) -> Result<VisualInspection> {
    let clean_id = sanitize_asset_id(asset_id)?;
    let bytes =
        fs::read(path).with_context(|| format!("Could not read PNG visual for '{clean_id}'."))?;
    let byte_len = bytes.len();
    ensure!(
        (1..=MAX_PNG_BYTES).contains(&byte_len),
        "PNG visual '{clean_id}' size {byte_len} bytes is outside 1..={MAX_PNG_BYTES}."
    );
    ensure!(
        bytes.len() >= 26 && bytes.starts_with(PNG_MAGIC),
        "PNG visual '{clean_id}' has an invalid or truncated header."
    );
    let (width, height) = parse_png_dimensions(&bytes)?;
    let bit_depth = bytes[24];
    let color_type = bytes[25];
    let aspect_ratio = f64::from(width) / f64::from(height);

    let mut warnings = Vec::new();
    if aspect_ratio > 4.0 {
        warnings.push(format!(
            "Image is unusually wide ({aspect_ratio:.2}:1); consider stacking content vertically for readability on GitHub."
        ));
    } else if aspect_ratio < 0.2 {
        warnings.push(format!(
            "Image is unusually tall ({aspect_ratio:.2}:1); consider splitting into multiple focused diagrams."
        ));
    }
    if width < 200 || height < 200 {
        warnings.push(format!(
            "Image dimensions ({width}x{height}) are very small; labels may be unreadable."
        ));
    }
    if byte_len > 5_000_000 {
        warnings.push(format!(
            "Image file size ({byte_len} bytes) exceeds 5 MB; simplify decorative elements or split the diagram."
        ));
    }
    if byte_len < 1_000 {
        warnings.push(format!(
            "Image file size ({byte_len} bytes) is unusually small; verify the diagram did not render blank."
        ));
    }

    let artifact = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("visual.png");
    let digest = sha256_hex(&bytes);
    let payload = json!({
        "asset_id": clean_id,
        "artifact": artifact,
        "width": width,
        "height": height,
        "bit_depth": bit_depth,
        "color_type": color_type,
        "aspect_ratio": (aspect_ratio * 100.0).round() / 100.0,
        "byte_len": byte_len,
        "digest": digest,
        "warnings": warnings,
        "status": if warnings.is_empty() { "ok" } else { "warnings" },
    });
    Ok(VisualInspection {
        digest,
        payload,
        image_base64: STANDARD.encode(bytes),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_png(width: u32, height: u32, extra_len: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(33 + extra_len);
        bytes.extend_from_slice(PNG_MAGIC);
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.resize(bytes.len() + extra_len, 0);
        bytes
    }

    #[test]
    fn inspects_healthy_png_and_builds_safe_payload() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("arch.png");
        fs::write(&path, test_png(1200, 800, 2048))?;

        let payload = inspect_visual("arch", &path)?.payload;
        assert_eq!(payload["width"], 1200);
        assert_eq!(payload["height"], 800);
        assert_eq!(payload["bit_depth"], 8);
        assert_eq!(payload["color_type"], 6);
        assert_eq!(payload["warnings"], json!([]));
        assert_eq!(payload["asset_id"], "arch");
        assert_eq!(payload["artifact"], "arch.png");
        assert_eq!(payload["status"], "ok");
        assert!(!payload.to_string().contains(dir.path().to_str().unwrap()));
        Ok(())
    }

    #[test]
    fn flags_extreme_aspect_ratio_small_dimensions_and_tiny_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("tiny.png");
        fs::write(&path, test_png(500, 100, 16))?;

        let payload = inspect_visual("tiny", &path)?.payload;
        for expected in ["wide", "very small", "blank"] {
            assert!(
                crate::array_items(&payload["warnings"])
                    .any(|w| w.as_str().unwrap().contains(expected))
            );
        }
        assert_eq!(payload["status"], "warnings");
        Ok(())
    }

    #[test]
    fn encodes_valid_png_as_base64_and_rejects_non_png() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("ok.png");
        let data = test_png(640, 480, 100);
        fs::write(&path, &data)?;
        let info = inspect_visual("ok", &path)?;
        assert_eq!(info.digest, sha256_hex(&data));
        assert_eq!(info.payload["digest"], info.digest);
        assert_eq!(STANDARD.decode(info.image_base64)?, data);

        let bad = dir.path().join("bad.png");
        fs::write(&bad, b"GIF89a")?;
        assert!(inspect_visual("bad", &bad).is_err());
        fs::write(&bad, test_png(0, 100, 0))?;
        assert!(inspect_visual("bad", &bad).is_err());
        fs::write(&bad, &data[..20])?;
        assert!(inspect_visual("bad", &bad).is_err());
        Ok(())
    }
}
