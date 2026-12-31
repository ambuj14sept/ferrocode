//! Built files kept by the helper, and publishing them to GitHub.
//!
//! Each artifact is a copy of the file under `<dir>/<id>/<name>`, listed in
//! `<dir>/index.json` together with the repository, branch and commit it was
//! built from.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use ferrocode_core::protocol::Artifact;
use serde::Deserialize;

pub struct ArtifactStore {
    dir: PathBuf,
    items: Mutex<Vec<Artifact>>,
}

/// Says what a file is from its first bytes.
pub fn describe(header: &[u8]) -> String {
    let u16_le = |at: usize| {
        header
            .get(at..at + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    let u32_le = |at: usize| {
        header
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    match header {
        [0xcf, 0xfa, 0xed, 0xfe, ..] => {
            let arch = match u32_le(4) {
                Some(0x0100_000c) => "arm64",
                Some(0x0100_0007) => "x86_64",
                _ => "unknown architecture",
            };
            let what = match u32_le(12) {
                Some(2) => "executable",
                Some(6) => "dynamic library",
                Some(1) => "object file",
                _ => "binary",
            };
            format!("macOS {arch} {what}")
        }
        [0xca, 0xfe, 0xba, 0xbe, ..] => "macOS universal binary".to_string(),
        [0x7f, b'E', b'L', b'F', ..] => {
            let arch = match u16_le(18) {
                Some(0x3e) => "x86_64",
                Some(0xb7) => "arm64",
                Some(0x03) => "x86",
                Some(0x28) => "arm",
                Some(0xf3) => "riscv",
                _ => "unknown architecture",
            };
            let what = match u16_le(16) {
                Some(2) | Some(3) => "executable",
                Some(1) => "object file",
                _ => "binary",
            };
            format!("Linux {arch} {what}")
        }
        [b'M', b'Z', ..] => "Windows executable".to_string(),
        [0x00, b'a', b's', b'm', ..] => "WebAssembly module".to_string(),
        [b'!', b'<', b'a', b'r', b'c', b'h', b'>', ..] => "static library".to_string(),
        [0x1f, 0x8b, ..] => "gzip archive".to_string(),
        [b'P', b'K', 0x03, 0x04, ..] => "zip archive".to_string(),
        [b'#', b'!', ..] => "script".to_string(),
        _ => "file".to_string(),
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Where an artifact was built from.
pub struct Origin {
    pub repo: String,
    pub branch: String,
    pub commit: String,
    pub modified: bool,
}

impl ArtifactStore {
    pub fn open(dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
        let items: Vec<Artifact> = std::fs::read(dir.join("index.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Ok(ArtifactStore {
            dir: dir.to_path_buf(),
            items: Mutex::new(items),
        })
    }

    /// Where `ferro store` copies a file before announcing it.
    pub fn staging_dir(&self) -> PathBuf {
        self.dir.join("incoming")
    }

    fn save(&self, items: &[Artifact]) {
        let result = serde_json::to_vec_pretty(items)
            .map_err(|e| e.to_string())
            .and_then(|json| {
                std::fs::write(self.dir.join("index.json"), json).map_err(|e| e.to_string())
            });
        if let Err(error) = result {
            log::error!("could not save the artifact list: {error}");
        }
    }

    /// Newest first.
    #[cfg(all(test, unix))]
    pub fn list(&self) -> Vec<Artifact> {
        let mut items = self.items.lock().unwrap().clone();
        items.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| b.id.cmp(&a.id)));
        items
    }

    /// The builds of one repository (`owner/repo`), newest first — what
    /// the editors of that repository are shown.
    pub fn list_for(&self, repo: &str) -> Vec<Artifact> {
        let mut items: Vec<Artifact> = self
            .items
            .lock()
            .unwrap()
            .iter()
            .filter(|item| item.repo == repo)
            .cloned()
            .collect();
        items.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| b.id.cmp(&a.id)));
        items
    }

    /// Takes over the file at `staged` (which must be in the staging
    /// directory) as a new artifact called `name`.
    pub fn register(&self, staged: &Path, name: &str, origin: Origin) -> Result<Artifact, String> {
        if name.is_empty() || name.contains('/') || name.starts_with('.') {
            return Err(format!("\"{name}\" is not a usable name"));
        }
        let staged = staged
            .canonicalize()
            .map_err(|e| format!("{}: {e}", staged.display()))?;
        let staging = self
            .staging_dir()
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if !staged.starts_with(&staging) {
            return Err("the file is not in the staging directory".to_string());
        }
        let id = ferrocode_native::random::hex::<5>()?;
        let home = self.dir.join(&id);
        std::fs::create_dir_all(&home).map_err(|e| e.to_string())?;
        let path = home.join(name);
        std::fs::rename(&staged, &path).map_err(|e| format!("could not keep {name}: {e}"))?;
        let mut header = [0u8; 64];
        let read = std::fs::File::open(&path)
            .and_then(|mut file| std::io::Read::read(&mut file, &mut header))
            .unwrap_or(0);
        let artifact = Artifact {
            id,
            name: name.to_string(),
            size: std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0),
            kind: describe(&header[..read]),
            repo: origin.repo,
            branch: origin.branch,
            commit: origin.commit,
            modified: origin.modified,
            created: now_secs(),
            published_url: None,
        };
        let mut items = self.items.lock().unwrap();
        items.push(artifact.clone());
        self.save(&items);
        log::info!(
            "stored artifact {} ({}, {} bytes) built from {}@{}{}",
            artifact.name,
            artifact.kind,
            artifact.size,
            artifact.repo,
            &artifact.commit[..artifact.commit.len().min(7)],
            if artifact.modified {
                " with uncommitted changes"
            } else {
                ""
            }
        );
        Ok(artifact)
    }

    pub fn find(&self, id: &str) -> Option<(Artifact, PathBuf)> {
        let items = self.items.lock().unwrap();
        let artifact = items.iter().find(|item| item.id == id)?.clone();
        let path = self.dir.join(&artifact.id).join(&artifact.name);
        Some((artifact, path))
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        let mut items = self.items.lock().unwrap();
        let before = items.len();
        items.retain(|item| item.id != id);
        if items.len() == before {
            return Err("no such artifact".to_string());
        }
        // `id` matched a stored artifact, so it is one of our own random names.
        let _ = std::fs::remove_dir_all(self.dir.join(id));
        self.save(&items);
        log::info!("deleted artifact {id}");
        Ok(())
    }

    pub fn set_published(&self, id: &str, url: &str) {
        let mut items = self.items.lock().unwrap();
        if let Some(item) = items.iter_mut().find(|item| item.id == id) {
            item.published_url = Some(url.to_string());
        }
        self.save(&items);
    }
}

#[derive(Deserialize)]
struct ReleaseAsset {
    id: u64,
    name: String,
}

#[derive(Deserialize)]
struct Release {
    upload_url: String,
    #[serde(default)]
    assets: Vec<ReleaseAsset>,
}

#[derive(Deserialize)]
struct UploadedAsset {
    browser_download_url: String,
}

fn percent_encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// The release tag an artifact of this commit is published under.
pub fn release_tag(commit: &str) -> String {
    format!("ferrocode-build-{}", &commit[..commit.len().min(7)])
}

/// Uploads the artifact to a GitHub release of its repository, creating the
/// release (tagged at the artifact's commit) if it does not exist. Returns
/// the download address.
pub async fn publish(
    api_base: &str,
    token: &str,
    artifact: &Artifact,
    file: &Path,
) -> Result<String, String> {
    let started = Instant::now();
    let client = reqwest::Client::builder()
        .user_agent("ferrocode-helper")
        .build()
        .map_err(|e| e.to_string())?;
    let api = format!("{}/repos/{}", api_base.trim_end_matches('/'), artifact.repo);
    let tag = release_tag(&artifact.commit);
    let with_headers = |request: reqwest::RequestBuilder| {
        request
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
    };
    let explain = |what: &str, status: reqwest::StatusCode| {
        let hint = match status.as_u16() {
            401 => " (the token was rejected)",
            403 | 404 => " (the token needs \"Contents: Read and write\" on this repository)",
            422 => " (the commit it was built from must be on GitHub; push it first)",
            _ => "",
        };
        format!("GitHub answered {} when {what}{hint}", status.as_u16())
    };

    log::info!(
        "publish [1/3] looking for release {tag} of {}",
        artifact.repo
    );
    let found = with_headers(client.get(format!("{api}/releases/tags/{tag}")))
        .send()
        .await
        .map_err(|e| format!("could not reach GitHub: {e}"))?;
    let release: Release = match found.status().as_u16() {
        200 => found.json().await.map_err(|e| e.to_string())?,
        404 => {
            log::info!(
                "publish [1/3] creating release {tag} at commit {}",
                &artifact.commit[..artifact.commit.len().min(7)]
            );
            let body = serde_json::json!({
                "tag_name": tag,
                "target_commitish": artifact.commit,
                "name": format!("Build of {}", &artifact.commit[..artifact.commit.len().min(7)]),
                "body": if artifact.modified {
                    "Built and published from ferrocode. The build included changes that were not committed."
                } else {
                    "Built and published from ferrocode."
                },
                "prerelease": true,
            });
            let created = with_headers(client.post(format!("{api}/releases")))
                .json(&body)
                .send()
                .await
                .map_err(|e| format!("could not reach GitHub: {e}"))?;
            if !created.status().is_success() {
                return Err(explain("creating the release", created.status()));
            }
            created.json().await.map_err(|e| e.to_string())?
        }
        _ => return Err(explain("looking for the release", found.status())),
    };

    if let Some(old) = release
        .assets
        .iter()
        .find(|asset| asset.name == artifact.name)
    {
        log::info!(
            "publish [2/3] replacing the existing {} in the release",
            artifact.name
        );
        let deleted = with_headers(client.delete(format!("{api}/releases/assets/{}", old.id)))
            .send()
            .await
            .map_err(|e| format!("could not reach GitHub: {e}"))?;
        if !deleted.status().is_success() {
            return Err(explain("replacing the old file", deleted.status()));
        }
    } else {
        log::info!("publish [2/3] no earlier {} in the release", artifact.name);
    }

    let upload_url = release
        .upload_url
        .split('{')
        .next()
        .unwrap_or_default()
        .to_string();
    let bytes = tokio::fs::read(file)
        .await
        .map_err(|e| format!("could not read {}: {e}", file.display()))?;
    log::info!(
        "publish [3/3] uploading {} ({} bytes)",
        artifact.name,
        bytes.len()
    );
    let uploaded = with_headers(client.post(format!(
        "{upload_url}?name={}",
        percent_encode(&artifact.name)
    )))
    .header("Content-Type", "application/octet-stream")
    .body(bytes)
    .send()
    .await
    .map_err(|e| format!("could not reach GitHub: {e}"))?;
    if !uploaded.status().is_success() {
        return Err(explain("uploading the file", uploaded.status()));
    }
    let asset: UploadedAsset = uploaded.json().await.map_err(|e| e.to_string())?;
    log::info!(
        "published {} in {:.1}s: {}",
        artifact.name,
        started.elapsed().as_secs_f64(),
        asset.browser_download_url
    );
    Ok(asset.browser_download_url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_common_binaries() {
        let mut macho = vec![
            0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0x00, 0x00, 0x01, 0, 0, 0, 0, 2, 0, 0, 0,
        ];
        assert_eq!(describe(&macho), "macOS arm64 executable");
        macho[4] = 0x07;
        assert_eq!(describe(&macho), "macOS x86_64 executable");
        let mut elf = vec![0u8; 20];
        elf[..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        elf[16] = 3;
        elf[18] = 0x3e;
        assert_eq!(describe(&elf), "Linux x86_64 executable");
        elf[18] = 0xb7;
        assert_eq!(describe(&elf), "Linux arm64 executable");
        assert_eq!(describe(b"MZ\x90\x00"), "Windows executable");
        assert_eq!(describe(b"\0asm\x01\0\0\0"), "WebAssembly module");
        assert_eq!(describe(b"#!/bin/sh\n"), "script");
        assert_eq!(describe(b"hello"), "file");
        assert_eq!(describe(b""), "file");
    }

    #[test]
    fn names_are_encoded_for_urls() {
        assert_eq!(percent_encode("my app (v1).bin"), "my%20app%20%28v1%29.bin");
        assert_eq!(release_tag("0123456789abcdef"), "ferrocode-build-0123456");
    }
}
