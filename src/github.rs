//! GitHub REST client, called straight from the browser.
//!
//! Reading uses the tree and blob endpoints; committing uses the Git Data API
//! (blobs → tree → commit → ref), which builds a real commit without any
//! local clone. Every request is logged with its duration, status and the
//! remaining rate limit. The token is never logged.

use std::cell::Cell;

use gloo_net::http::{Request, Response};
use leptos::prelude::*;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};

use crate::logging::now_ms;

pub const DEFAULT_API_BASE: &str = "https://api.github.com";
const ACCEPT_JSON: &str = "application/vnd.github+json";
const ACCEPT_RAW: &str = "application/vnd.github.raw+json";
const API_VERSION: &str = "2022-11-28";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RateLimit {
    pub remaining: u32,
    pub limit: u32,
}

thread_local! {
    static REQUEST_ID: Cell<u32> = const { Cell::new(0) };
    static RATE_SIGNAL: Cell<Option<RwSignal<Option<RateLimit>>>> = const { Cell::new(None) };
}

/// Connects the client to the signal the status bar shows the rate limit from.
pub fn attach_rate_signal(signal: RwSignal<Option<RateLimit>>) {
    RATE_SIGNAL.with(|cell| cell.set(Some(signal)));
}

#[derive(Debug, Clone, PartialEq)]
pub enum GhError {
    /// The request never got a response (offline, DNS, blocked by CORS).
    Network { url: String, detail: String },
    /// GitHub answered with an error status.
    Api {
        status: u16,
        url: String,
        message: String,
    },
    /// The response body was not what the API documents.
    Decode { url: String, detail: String },
}

impl GhError {
    pub fn status(&self) -> Option<u16> {
        match self {
            GhError::Api { status, .. } => Some(*status),
            _ => None,
        }
    }
}

impl std::fmt::Display for GhError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GhError::Network { detail, .. } => write!(
                f,
                "Could not reach GitHub ({detail}). Check your connection and the API address."
            ),
            GhError::Decode { detail, .. } => {
                write!(
                    f,
                    "GitHub sent a response this app could not read ({detail})."
                )
            }
            GhError::Api {
                status, message, ..
            } => {
                let hint = match status {
                    401 => " The token is missing, wrong or expired.",
                    403 if message.to_lowercase().contains("rate limit") => {
                        " Add a token to raise the limit, or wait for it to reset."
                    }
                    403 => " The token does not have permission for this.",
                    404 => " Not found, or the token cannot see it (private repositories need a token with access).",
                    409 => " The repository may be empty, or the branch changed underneath.",
                    422 => " GitHub rejected the request; the branch may have moved or be protected.",
                    _ => "",
                };
                write!(f, "GitHub error {status}: {message}.{hint}")
            }
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct User {
    pub login: String,
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub name: Option<String>,
    /// Only present if the user made their address public.
    #[serde(default)]
    pub email: Option<String>,
}

impl User {
    /// How git commits by this user are signed off: their public name and
    /// address, or GitHub's private stand-in address.
    pub fn identity(&self) -> ferrocode_core::protocol::Identity {
        ferrocode_core::protocol::Identity {
            name: self
                .name
                .clone()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| self.login.clone()),
            email: self
                .email
                .clone()
                .filter(|email| !email.trim().is_empty())
                .unwrap_or_else(|| format!("{}+{}@users.noreply.github.com", self.id, self.login)),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct Permissions {
    #[serde(default)]
    pub push: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RepoInfo {
    pub full_name: String,
    pub default_branch: String,
    #[serde(default)]
    pub private: bool,
    #[serde(default)]
    pub html_url: String,
    /// Only present when the request was authenticated.
    #[serde(default)]
    pub permissions: Option<Permissions>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ShaRef {
    pub sha: String,
}

#[derive(Debug, Clone, Deserialize)]
struct GitRef {
    object: ShaRef,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitCommit {
    pub sha: String,
    pub tree: ShaRef,
    #[serde(default)]
    pub html_url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitTreeItem {
    pub path: String,
    pub mode: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub sha: String,
    #[serde(default)]
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitTree {
    pub tree: Vec<GitTreeItem>,
    #[serde(default)]
    pub truncated: bool,
}

/// One entry of a tree being created. `sha: None` deletes the path.
#[derive(Debug, Clone, Serialize)]
pub struct NewTreeEntry {
    pub path: String,
    pub mode: String,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub sha: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Client {
    pub api_base: String,
    pub owner: String,
    pub repo: String,
    pub token: Option<String>,
}

/// Percent-encodes each segment of a ref name while keeping its slashes.
fn encode_ref(name: &str) -> String {
    name.split('/')
        .map(|segment| String::from(js_sys::encode_uri_component(segment)))
        .collect::<Vec<_>>()
        .join("/")
}

impl Client {
    pub fn new(api_base: &str, owner: &str, repo: &str, token: Option<String>) -> Self {
        Client {
            api_base: api_base.trim().trim_end_matches('/').to_string(),
            owner: owner.to_string(),
            repo: repo.to_string(),
            token: token.filter(|t| !t.trim().is_empty()),
        }
    }

    fn repo_path(&self, rest: &str) -> String {
        format!("/repos/{}/{}{}", self.owner, self.repo, rest)
    }

    /// Sends one request and logs both directions. Returns the response only
    /// for a 2xx status; anything else becomes a `GhError`.
    async fn send(
        &self,
        method: &'static str,
        path: &str,
        body: Option<Value>,
        accept: &str,
        cacheable: bool,
    ) -> Result<Response, GhError> {
        let url = format!("{}{}", self.api_base, path);
        let id = REQUEST_ID.with(|counter| {
            counter.set(counter.get() + 1);
            counter.get()
        });
        let auth = if self.token.is_some() {
            "token"
        } else {
            "anonymous"
        };
        log::debug!("#{id} → {method} {path} ({auth})");
        let started = now_ms();

        let mut builder = match method {
            "POST" => Request::post(&url),
            "PATCH" => Request::patch(&url),
            _ => Request::get(&url),
        }
        .header("Accept", accept)
        .header("X-GitHub-Api-Version", API_VERSION);
        if let Some(token) = &self.token {
            builder = builder.header("Authorization", &format!("Bearer {token}"));
        }
        if !cacheable {
            // GitHub lets browsers cache GETs for 60 seconds, which would
            // hide a commit that was pushed a moment ago.
            builder = builder.cache(web_sys::RequestCache::NoStore);
        }

        let sent = match body {
            Some(body) => match builder.json(&body) {
                Ok(request) => request.send().await,
                Err(error) => Err(error),
            },
            None => builder.send().await,
        };
        let response = sent.map_err(|error| {
            log::error!(
                "#{id} ✗ {method} {path} failed after {:.0}ms: {error}",
                now_ms() - started
            );
            GhError::Network {
                url: url.clone(),
                detail: error.to_string(),
            }
        })?;

        let elapsed = now_ms() - started;
        let status = response.status();
        let headers = response.headers();
        let header_u32 = |name: &str| {
            headers
                .get(name)
                .and_then(|value| value.parse::<u32>().ok())
        };
        let rate = match (
            header_u32("x-ratelimit-remaining"),
            header_u32("x-ratelimit-limit"),
        ) {
            (Some(remaining), Some(limit)) => Some(RateLimit { remaining, limit }),
            _ => None,
        };
        let rate_text = rate
            .map(|r| format!(", rate limit {}/{}", r.remaining, r.limit))
            .unwrap_or_default();
        let request_id = headers
            .get("x-github-request-id")
            .map(|value| format!(", github-request-id {value}"))
            .unwrap_or_default();

        if let Some(rate) = rate {
            if let Some(signal) = RATE_SIGNAL.with(Cell::get) {
                signal.try_set(Some(rate));
            }
            if rate.remaining < 10 {
                log::warn!(
                    "only {} of {} GitHub API requests left in this window",
                    rate.remaining,
                    rate.limit
                );
            }
        }

        if response.ok() {
            log::debug!(
                "#{id} ← {status} {method} {path} in {elapsed:.0}ms{rate_text}{request_id}"
            );
            return Ok(response);
        }

        let text = response.text().await.unwrap_or_default();
        let message = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|value| value.get("message")?.as_str().map(str::to_string))
            .unwrap_or_else(|| {
                if text.is_empty() {
                    response.status_text()
                } else {
                    text.chars().take(200).collect()
                }
            });
        log::error!(
            "#{id} ← {status} {method} {path} in {elapsed:.0}ms: {message}{rate_text}{request_id}"
        );
        Err(GhError::Api {
            status,
            url,
            message,
        })
    }

    async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, GhError> {
        let response = self.send("GET", path, None, ACCEPT_JSON, false).await?;
        decode(response, path).await
    }

    async fn write_json<T: DeserializeOwned>(
        &self,
        method: &'static str,
        path: &str,
        body: Value,
    ) -> Result<T, GhError> {
        let response = self
            .send(method, path, Some(body), ACCEPT_JSON, false)
            .await?;
        decode(response, path).await
    }

    /// Who the token belongs to. Also the cheapest way to check a token works.
    pub async fn user(&self) -> Result<User, GhError> {
        self.get_json("/user").await
    }

    pub async fn repo(&self) -> Result<RepoInfo, GhError> {
        self.get_json(&self.repo_path("")).await
    }

    /// The commit a branch currently points at.
    pub async fn branch_head(&self, branch: &str) -> Result<String, GhError> {
        let reference: GitRef = self
            .get_json(&self.repo_path(&format!("/git/ref/heads/{}", encode_ref(branch))))
            .await?;
        Ok(reference.object.sha)
    }

    pub async fn commit(&self, sha: &str) -> Result<GitCommit, GhError> {
        self.get_json(&self.repo_path(&format!("/git/commits/{sha}")))
            .await
    }

    /// Every file in a tree, in one request.
    pub async fn tree(&self, tree_sha: &str) -> Result<GitTree, GhError> {
        self.get_json(&self.repo_path(&format!("/git/trees/{tree_sha}?recursive=1")))
            .await
    }

    /// The raw bytes of a blob. Blobs are immutable, so the browser may cache them.
    pub async fn blob(&self, sha: &str) -> Result<Vec<u8>, GhError> {
        let path = self.repo_path(&format!("/git/blobs/{sha}"));
        let response = self.send("GET", &path, None, ACCEPT_RAW, true).await?;
        response.binary().await.map_err(|error| GhError::Decode {
            url: path,
            detail: error.to_string(),
        })
    }

    /// Uploads file content and returns its blob SHA.
    pub async fn create_blob(&self, content: &str) -> Result<String, GhError> {
        let created: ShaRef = self
            .write_json(
                "POST",
                &self.repo_path("/git/blobs"),
                json!({ "content": content, "encoding": "utf-8" }),
            )
            .await?;
        Ok(created.sha)
    }

    /// Creates a tree that is `base_tree` with `entries` applied on top.
    pub async fn create_tree(
        &self,
        base_tree: &str,
        entries: &[NewTreeEntry],
    ) -> Result<String, GhError> {
        let created: ShaRef = self
            .write_json(
                "POST",
                &self.repo_path("/git/trees"),
                json!({ "base_tree": base_tree, "tree": entries }),
            )
            .await?;
        Ok(created.sha)
    }

    /// Creates a commit authored by the token's user.
    pub async fn create_commit(
        &self,
        message: &str,
        tree: &str,
        parent: &str,
    ) -> Result<GitCommit, GhError> {
        self.write_json(
            "POST",
            &self.repo_path("/git/commits"),
            json!({ "message": message, "tree": tree, "parents": [parent] }),
        )
        .await
    }

    /// Moves a branch to `sha`. Never forces: GitHub refuses unless it is a
    /// fast-forward, so nobody else's commits can be overwritten.
    pub async fn update_ref(&self, branch: &str, sha: &str) -> Result<(), GhError> {
        let _: Value = self
            .write_json(
                "PATCH",
                &self.repo_path(&format!("/git/refs/heads/{}", encode_ref(branch))),
                json!({ "sha": sha, "force": false }),
            )
            .await?;
        Ok(())
    }

    /// Creates a new branch pointing at `sha`.
    pub async fn create_ref(&self, branch: &str, sha: &str) -> Result<(), GhError> {
        let _: Value = self
            .write_json(
                "POST",
                &self.repo_path("/git/refs"),
                json!({ "ref": format!("refs/heads/{branch}"), "sha": sha }),
            )
            .await?;
        Ok(())
    }
}

async fn decode<T: DeserializeOwned>(response: Response, path: &str) -> Result<T, GhError> {
    response.json::<T>().await.map_err(|error| {
        log::error!("could not decode the response of {path}: {error}");
        GhError::Decode {
            url: path.to_string(),
            detail: error.to_string(),
        }
    })
}
