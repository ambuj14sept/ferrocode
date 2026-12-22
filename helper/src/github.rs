//! The one GitHub REST call the helper makes: the full file list of a commit.
//!
//! File *contents* never come through here (see `gitstore`); this only says
//! which paths exist, how big they are and which git object holds each one.

use std::time::Instant;

use serde::{Deserialize, Serialize};

pub const DEFAULT_API_BASE: &str = "https://api.github.com";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TreeItem {
    pub path: String,
    pub mode: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub sha: String,
    #[serde(default)]
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Tree {
    pub tree: Vec<TreeItem>,
    #[serde(default)]
    pub truncated: bool,
}

/// Lists every path in `commit_sha`.
pub async fn list_tree(
    api_base: &str,
    owner: &str,
    repo: &str,
    commit_sha: &str,
    token: Option<&str>,
) -> Result<Tree, String> {
    let url = format!("{api_base}/repos/{owner}/{repo}/git/trees/{commit_sha}?recursive=1");
    let started = Instant::now();
    let client = reqwest::Client::builder()
        .user_agent("ferrocode-helper")
        .build()
        .map_err(|e| format!("could not set up the HTTP client: {e}"))?;
    let mut request = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|e| format!("could not reach GitHub: {e}"))?;
    let status = response.status();
    let remaining = response
        .headers()
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("?")
        .to_string();
    log::debug!(
        "GET /repos/{owner}/{repo}/git/trees/{}?recursive=1 → {} in {:.0}ms (rate limit left: {remaining})",
        &commit_sha[..commit_sha.len().min(7)],
        status.as_u16(),
        started.elapsed().as_secs_f64() * 1000.0
    );
    if !status.is_success() {
        let hint = match status.as_u16() {
            401 => " (the token was rejected)",
            403 | 429 => " (rate limited or forbidden; set GITHUB_TOKEN)",
            404 => " (not found, or private and no token was given; set GITHUB_TOKEN)",
            _ => "",
        };
        return Err(format!(
            "GitHub answered {} for the file list{hint}",
            status.as_u16()
        ));
    }
    response
        .json::<Tree>()
        .await
        .map_err(|e| format!("could not read GitHub's file list: {e}"))
}
