//! Upload rendered PNG visuals as GitHub Release assets under a single managed prerelease tag.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use super::render::{
    MAX_PNG_BYTES, PNG_MAGIC, parse_png_dimensions, sanitize_asset_id, sha256_hex,
};
use crate::github::discussions::{editor_request, editor_response};
use crate::process;

pub(crate) const VISUALS_RELEASE_TAG: &str = "pi-loop-visuals";
const CURL_TIMEOUT: Duration = Duration::from_secs(30);
const CURL_OUTPUT_LIMIT: usize = 4_000_000;

/// Confirmed remote location for an uploaded GitHub Release visual asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UploadedAsset {
    pub asset_id: String,
    pub digest: String,
    pub release_id: i64,
    pub asset_name: String,
    pub remote_url: String,
}

/// Transport seam for GitHub Releases API and binary uploads.
pub(crate) trait ReleaseTransport {
    fn get_release_by_tag(&self, repo: &str, tag: &str) -> Result<Option<Value>>;
    fn create_release(&self, repo: &str, body: &Value) -> Result<Value>;
    fn upload_asset(
        &self,
        upload_url: &str,
        asset_name: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> Result<Value>;
    fn delete_asset(&self, repo: &str, asset_id: i64) -> Result<()>;
}

/// Validate `owner/repo` syntax before constructing GitHub API or download URLs.
fn validate_repository(repo: &str) -> Result<()> {
    let (owner, name) = repo
        .split_once('/')
        .context("Repository must be in 'owner/name' format.")?;
    let valid_part = |part: &str| {
        !part.is_empty()
            && !part.contains("..")
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    };
    ensure!(
        !name.contains('/') && valid_part(owner) && valid_part(name),
        "Invalid GitHub repository identifier '{repo}'."
    );
    Ok(())
}

/// Build the deterministic sanitized ASCII filename for a release asset.
pub(crate) fn asset_filename(
    task_id: &str,
    version: i64,
    asset_id: &str,
    digest: &str,
) -> Result<String> {
    ensure!(version >= 1, "Publication version must be at least 1.");
    let clean_asset = sanitize_asset_id(asset_id)?;
    let task_short: String = task_id
        .bytes()
        .filter(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
        .take(12)
        .map(|b| (b as char).to_ascii_lowercase())
        .collect();
    ensure!(
        !task_short.is_empty(),
        "Task ID '{task_id}' does not contain any valid ASCII filename characters."
    );
    let digest_short: String = digest
        .bytes()
        .filter(|b| b.is_ascii_hexdigit())
        .take(12)
        .map(|b| (b as char).to_ascii_lowercase())
        .collect();
    ensure!(
        digest_short.len() == 12,
        "PNG digest must contain at least 12 hexadecimal characters."
    );
    Ok(format!(
        "{task_short}-{version}-{clean_asset}-{digest_short}.png"
    ))
}

fn normalize_upload_url(raw_template: &str) -> Result<String> {
    let base = raw_template
        .split('{')
        .next()
        .unwrap_or(raw_template)
        .trim();
    ensure!(
        base.starts_with("https://uploads.github.com/"),
        "Refusing unexpected GitHub release upload host: must start with 'https://uploads.github.com/'."
    );
    let rest = &base["https://uploads.github.com/".len()..];
    ensure!(
        !rest.is_empty()
            && !base.contains('@')
            && !base.contains('?')
            && !base.contains('#')
            && !base.bytes().any(|b| b <= 0x20 || b == 0x7f),
        "Invalid GitHub release upload URL."
    );
    Ok(base.to_owned())
}

fn validate_download_url(repo: &str, url: &str) -> Result<()> {
    let expected_prefix = format!("https://github.com/{repo}/releases/download/");
    ensure!(
        url.len() > expected_prefix.len()
            && url.as_bytes()[..expected_prefix.len()]
                .eq_ignore_ascii_case(expected_prefix.as_bytes()),
        "GitHub asset download URL does not match repository '{repo}'."
    );
    let rest = &url[expected_prefix.len()..];
    ensure!(
        !url.contains('@')
            && !rest.split('/').any(|seg| seg == "..")
            && !url.bytes().any(|b| b <= 0x20 || b == 0x7f),
        "Invalid GitHub asset download URL."
    );
    Ok(())
}

/// Upload a validated PNG visual to the repository's managed `pi-loop-visuals` prerelease.
pub(crate) fn upload_release_asset(
    transport: &dyn ReleaseTransport,
    repository: &str,
    task_id: &str,
    version: i64,
    asset_id: &str,
    png_bytes: &[u8],
) -> Result<UploadedAsset> {
    validate_repository(repository)?;
    ensure!(
        (1..=MAX_PNG_BYTES).contains(&png_bytes.len()) && png_bytes.starts_with(PNG_MAGIC),
        "Asset payload must be a valid PNG between 1 and {MAX_PNG_BYTES} bytes."
    );
    parse_png_dimensions(png_bytes)?;

    let clean_asset = sanitize_asset_id(asset_id)?;
    let digest = sha256_hex(png_bytes);
    let asset_name = asset_filename(task_id, version, &clean_asset, &digest)?;

    let release = match transport.get_release_by_tag(repository, VISUALS_RELEASE_TAG)? {
        Some(existing) => existing,
        None => transport.create_release(
            repository,
            &json!({
                "tag_name": VISUALS_RELEASE_TAG,
                "name": "orbita Visuals",
                "body": "Managed prerelease hosting rendered diagrams for orbita GitHub publications.",
                "draft": false,
                "prerelease": true,
                "make_latest": "false"
            }),
        )?,
    };

    let release_id = crate::positive_id(&release["id"])
        .context("GitHub release response is missing a positive numeric 'id'.")?;

    // Reuse an already-uploaded identical asset idempotently; remove stale incomplete entries.
    if let Some(assets) = release["assets"].as_array() {
        for existing in assets {
            if existing["name"].as_str() != Some(asset_name.as_str()) {
                continue;
            }
            if existing["state"].as_str() == Some("uploaded")
                && let Some(url) = existing["browser_download_url"].as_str()
            {
                validate_download_url(repository, url)?;
                return Ok(UploadedAsset {
                    asset_id: clean_asset,
                    digest,
                    release_id,
                    asset_name,
                    remote_url: url.to_owned(),
                });
            }
            if let Some(stale_id) = crate::positive_id(&existing["id"]) {
                transport.delete_asset(repository, stale_id)?;
            }
        }
    }

    let raw_upload_url = release["upload_url"]
        .as_str()
        .context("GitHub release response is missing 'upload_url'.")?;
    let upload_url = normalize_upload_url(raw_upload_url)?;

    let uploaded = transport.upload_asset(&upload_url, &asset_name, "image/png", png_bytes)?;
    ensure!(
        uploaded["state"].as_str() == Some("uploaded"),
        "GitHub did not confirm uploaded state for asset '{asset_name}'."
    );
    let remote_url = uploaded["browser_download_url"]
        .as_str()
        .context("GitHub asset upload response is missing 'browser_download_url'.")?;
    validate_download_url(repository, remote_url)?;

    Ok(UploadedAsset {
        asset_id: clean_asset,
        digest,
        release_id,
        asset_name,
        remote_url: remote_url.to_owned(),
    })
}

/// Production `ReleaseTransport` backed by `/usr/bin/curl` with credentials passed via stdin.
pub(crate) struct CurlReleaseTransport<'a> {
    pub before_write: &'a dyn Fn() -> Result<crate::store::TaskLock>,
    pub stop: Option<&'a AtomicBool>,
    pub token: &'a str,
}

impl CurlReleaseTransport<'_> {
    fn auth_config(&self, body: Option<&Value>) -> Result<String> {
        ensure!(
            !self.token.is_empty()
                && !self
                    .token
                    .bytes()
                    .any(|b| b == b'\r' || b == b'\n' || b == 0),
            "Invalid GitHub authorization token."
        );
        crate::github::auth_config(self.token, body)
    }

    fn execute(
        &self,
        method: &str,
        url: &str,
        content_type: &str,
        config: &str,
        binary_file: Option<&std::path::Path>,
    ) -> Result<(u16, Vec<u8>)> {
        let _guard = (method != "GET")
            .then(|| (self.before_write)())
            .transpose()?;
        let mut curl = editor_request(method, content_type);
        curl.args(["--connect-timeout", "10", "--max-time", "30"]);
        if let Some(path) = binary_file {
            curl.arg("--data-binary")
                .arg(format!("@{}", path.display()));
        }
        curl.arg(url);

        let output = process::run(
            &mut curl,
            Some(config.as_bytes()),
            CURL_TIMEOUT,
            CURL_OUTPUT_LIMIT,
            self.stop,
        )?;
        ensure!(
            output.status.success(),
            "GitHub release transport failed for {method}."
        );
        let (status, _, response) = editor_response(&output.stdout)?;
        Ok((status, response.to_vec()))
    }
}

impl ReleaseTransport for CurlReleaseTransport<'_> {
    fn get_release_by_tag(&self, repo: &str, tag: &str) -> Result<Option<Value>> {
        validate_repository(repo)?;
        let encoded_tag: String = form_urlencoded::byte_serialize(tag.as_bytes()).collect();
        let url = format!("https://api.github.com/repos/{repo}/releases/tags/{encoded_tag}");
        let config = self.auth_config(None)?;
        let (status, body) = self.execute("GET", &url, "application/json", &config, None)?;
        if status == 404 {
            return Ok(None);
        }
        ensure!(
            (200..300).contains(&status),
            "GitHub release lookup returned HTTP {status}: {}",
            process::text(&body)
        );
        Ok(Some(
            serde_json::from_slice(&body).context("Invalid JSON in GitHub release response.")?,
        ))
    }

    fn create_release(&self, repo: &str, body: &Value) -> Result<Value> {
        validate_repository(repo)?;
        let url = format!("https://api.github.com/repos/{repo}/releases");
        let config = self.auth_config(Some(body))?;
        let (status, response) = self.execute("POST", &url, "application/json", &config, None)?;
        ensure!(
            (200..300).contains(&status),
            "GitHub release creation returned HTTP {status}: {}",
            process::text(&response)
        );
        serde_json::from_slice(&response).context("Invalid JSON in created GitHub release.")
    }

    fn upload_asset(
        &self,
        upload_url: &str,
        asset_name: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> Result<Value> {
        let base = normalize_upload_url(upload_url)?;
        let encoded_name: String = form_urlencoded::byte_serialize(asset_name.as_bytes()).collect();
        let full_url = format!("{base}?name={encoded_name}");

        let temp_dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .context("Could not create temporary directory for asset upload.")?;
        let payload_path = temp_dir.path().join("payload.png");
        fs::write(&payload_path, bytes).context("Could not stage PNG payload for upload.")?;

        let config = self.auth_config(None)?;
        let (status, response) = self.execute(
            "POST",
            &full_url,
            content_type,
            &config,
            Some(&payload_path),
        )?;
        ensure!(
            (200..300).contains(&status),
            "GitHub release asset upload returned HTTP {status}: {}",
            process::text(&response)
        );
        serde_json::from_slice(&response).context("Invalid JSON in GitHub asset upload response.")
    }

    fn delete_asset(&self, repo: &str, asset_id: i64) -> Result<()> {
        validate_repository(repo)?;
        let url = format!("https://api.github.com/repos/{repo}/releases/assets/{asset_id}");
        let config = self.auth_config(None)?;
        let (status, response) = self.execute("DELETE", &url, "application/json", &config, None)?;
        if (200..300).contains(&status) || status == 404 {
            return Ok(());
        }
        bail!(
            "GitHub release asset deletion returned HTTP {status}: {}",
            process::text(&response)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn sample_png() -> Vec<u8> {
        let mut bytes = Vec::with_capacity(33);
        bytes.extend_from_slice(PNG_MAGIC);
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&800u32.to_be_bytes());
        bytes.extend_from_slice(&400u32.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes
    }

    struct FakeTransport {
        existing: RefCell<Option<Value>>,
        created: RefCell<Vec<Value>>,
        uploaded: RefCell<Vec<(String, String, String, usize)>>,
        deleted: RefCell<Vec<i64>>,
        upload_response: Value,
    }

    impl ReleaseTransport for FakeTransport {
        fn get_release_by_tag(&self, _repo: &str, tag: &str) -> Result<Option<Value>> {
            assert_eq!(tag, VISUALS_RELEASE_TAG);
            Ok(self.existing.borrow().clone())
        }

        fn create_release(&self, _repo: &str, body: &Value) -> Result<Value> {
            self.created.borrow_mut().push(body.clone());
            Ok(json!({
                "id": 42,
                "upload_url": "https://uploads.github.com/repos/owner/repo/releases/42/assets{?name,label}",
                "assets": []
            }))
        }

        fn upload_asset(
            &self,
            upload_url: &str,
            asset_name: &str,
            content_type: &str,
            bytes: &[u8],
        ) -> Result<Value> {
            self.uploaded.borrow_mut().push((
                upload_url.to_owned(),
                asset_name.to_owned(),
                content_type.to_owned(),
                bytes.len(),
            ));
            Ok(self.upload_response.clone())
        }

        fn delete_asset(&self, _repo: &str, asset_id: i64) -> Result<()> {
            self.deleted.borrow_mut().push(asset_id);
            Ok(())
        }
    }

    #[test]
    fn creates_prerelease_and_uploads_png_when_missing() -> Result<()> {
        let png = sample_png();
        let digest = sha256_hex(&png);
        let expected_name = asset_filename("task_1234567890", 2, "arch-map", &digest)?;
        let expected_url = format!(
            "https://github.com/owner/repo/releases/download/{VISUALS_RELEASE_TAG}/{expected_name}"
        );
        let transport = FakeTransport {
            existing: RefCell::new(None),
            created: RefCell::new(Vec::new()),
            uploaded: RefCell::new(Vec::new()),
            deleted: RefCell::new(Vec::new()),
            upload_response: json!({
                "id": 100,
                "state": "uploaded",
                "browser_download_url": expected_url,
            }),
        };

        let result = upload_release_asset(
            &transport,
            "owner/repo",
            "task_1234567890",
            2,
            "arch-map",
            &png,
        )?;
        assert_eq!(result.release_id, 42);
        assert_eq!(result.asset_name, expected_name);
        assert_eq!(result.remote_url, expected_url);
        assert_eq!(transport.created.borrow().len(), 1);
        assert_eq!(transport.created.borrow()[0]["prerelease"], true);
        assert_eq!(transport.created.borrow()[0]["draft"], false);
        assert_eq!(transport.created.borrow()[0]["make_latest"], "false");
        assert_eq!(transport.uploaded.borrow().len(), 1);
        assert_eq!(
            transport.uploaded.borrow()[0].0,
            "https://uploads.github.com/repos/owner/repo/releases/42/assets"
        );
        Ok(())
    }

    #[test]
    fn reuses_existing_uploaded_asset_idempotently() -> Result<()> {
        let png = sample_png();
        let digest = sha256_hex(&png);
        let name = asset_filename("t1", 1, "flow", &digest)?;
        let url =
            format!("https://github.com/OWNER/REPO/releases/download/{VISUALS_RELEASE_TAG}/{name}");
        let transport = FakeTransport {
            existing: RefCell::new(Some(json!({
                "id": 77,
                "upload_url": "https://uploads.github.com/repos/owner/repo/releases/77/assets{?name,label}",
                "assets": [{
                    "id": 9,
                    "name": name,
                    "state": "uploaded",
                    "browser_download_url": url
                }]
            }))),
            created: RefCell::new(Vec::new()),
            uploaded: RefCell::new(Vec::new()),
            deleted: RefCell::new(Vec::new()),
            upload_response: json!({}),
        };

        let result = upload_release_asset(&transport, "owner/repo", "t1", 1, "flow", &png)?;
        assert_eq!(result.release_id, 77);
        assert_eq!(result.remote_url, url);
        assert!(transport.created.borrow().is_empty());
        assert!(transport.uploaded.borrow().is_empty());
        Ok(())
    }

    #[test]
    fn deletes_incomplete_duplicate_before_reuploading() -> Result<()> {
        let png = sample_png();
        let digest = sha256_hex(&png);
        let name = asset_filename("t1", 1, "seq", &digest)?;
        let url =
            format!("https://github.com/owner/repo/releases/download/{VISUALS_RELEASE_TAG}/{name}");
        let transport = FakeTransport {
            existing: RefCell::new(Some(json!({
                "id": 88,
                "upload_url": "https://uploads.github.com/repos/owner/repo/releases/88/assets{?name,label}",
                "assets": [{
                    "id": 55,
                    "name": name,
                    "state": "starter",
                    "browser_download_url": ""
                }]
            }))),
            created: RefCell::new(Vec::new()),
            uploaded: RefCell::new(Vec::new()),
            deleted: RefCell::new(Vec::new()),
            upload_response: json!({
                "id": 56,
                "state": "uploaded",
                "browser_download_url": url
            }),
        };

        let result = upload_release_asset(&transport, "owner/repo", "t1", 1, "seq", &png)?;
        assert_eq!(*transport.deleted.borrow(), vec![55]);
        assert_eq!(transport.uploaded.borrow().len(), 1);
        assert_eq!(result.remote_url, url);
        Ok(())
    }

    #[test]
    fn rejects_invalid_png_and_untrusted_urls() {
        let png = sample_png();
        let bad_upload = FakeTransport {
            existing: RefCell::new(Some(json!({
                "id": 1,
                "upload_url": "https://evil.example/upload{?name}",
                "assets": []
            }))),
            created: RefCell::new(Vec::new()),
            uploaded: RefCell::new(Vec::new()),
            deleted: RefCell::new(Vec::new()),
            upload_response: json!({}),
        };
        assert!(upload_release_asset(&bad_upload, "owner/repo", "t1", 1, "a", &png).is_err());

        let bad_download = FakeTransport {
            existing: RefCell::new(Some(json!({
                "id": 1,
                "upload_url": "https://uploads.github.com/repos/owner/repo/releases/1/assets{?name}",
                "assets": []
            }))),
            created: RefCell::new(Vec::new()),
            uploaded: RefCell::new(Vec::new()),
            deleted: RefCell::new(Vec::new()),
            upload_response: json!({
                "id": 2,
                "state": "uploaded",
                "browser_download_url": "https://github.com/other/repo/releases/download/pi-loop-visuals/x.png"
            }),
        };
        assert!(upload_release_asset(&bad_download, "owner/repo", "t1", 1, "a", &png).is_err());

        assert!(
            upload_release_asset(&bad_download, "owner/repo", "t1", 1, "a", b"not-png").is_err()
        );
    }
}
