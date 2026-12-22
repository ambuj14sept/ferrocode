//! The messages the editor and the helper exchange.
//!
//! Each message is one JSON object in one WebSocket text frame, with a
//! `type` field naming it. Both sides are compiled from these definitions,
//! so they cannot drift apart.

use serde::{Deserialize, Serialize};

/// Bumped whenever a message changes shape.
pub const PROTOCOL_VERSION: u32 = 1;

/// Files larger than this are not copied between the editor and the folder.
pub const MAX_SYNCED_BYTES: u64 = 2 * 1024 * 1024;

/// One file of a commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeFile {
    pub path: String,
    /// Git's mode, e.g. `100644`.
    pub mode: String,
    pub sha: String,
    pub size: Option<u64>,
}

/// A file that differs from the commit. `content: None` means deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub content: Option<String>,
}

/// Who commits made in the folder are attributed to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub name: String,
    pub email: String,
}

/// A built file kept by the helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub id: String,
    pub name: String,
    pub size: u64,
    /// What the file is, e.g. "macOS arm64 executable".
    pub kind: String,
    /// `owner/repo` it was built from.
    pub repo: String,
    pub branch: String,
    pub commit: String,
    /// True if files differed from that commit when it was stored.
    pub modified: bool,
    /// Seconds since 1970.
    pub created: u64,
    /// Where it can be downloaded from on GitHub, once published.
    pub published_url: Option<String>,
}

/// Editor → helper.
// One value per message, read and dropped: the size of `Open` costs nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    /// Show this repository as a folder (or re-attach to it if it already
    /// is), and bring the folder and the editor in line with each other.
    Open {
        owner: String,
        repo: String,
        branch: String,
        head_sha: String,
        /// Where git fetches from and pushes to.
        git_url: String,
        api_base: String,
        /// The GitHub token, if the editor has one. Kept in memory only.
        github_token: Option<String>,
        identity: Option<Identity>,
        tree: Vec<TreeFile>,
        /// Everything the editor has changed and not committed.
        changes: Vec<FileChange>,
    },
    /// Unmount the folder.
    Close,
    /// The editor changed a file.
    Edit {
        path: String,
        content: Option<String>,
    },
    /// The editor discarded its change to a file.
    Revert {
        path: String,
    },
    /// The editor moved to another commit (it pulled or committed).
    Head {
        sha: String,
        tree: Vec<TreeFile>,
    },
    TermOpen {
        id: u32,
        cols: u16,
        rows: u16,
    },
    TermInput {
        id: u32,
        data: String,
    },
    TermResize {
        id: u32,
        cols: u16,
        rows: u16,
    },
    TermClose {
        id: u32,
    },
    ArtifactsList,
    ArtifactDelete {
        id: String,
    },
    /// Upload to a GitHub release of the repository it was built from.
    ArtifactPublish {
        id: String,
    },
    Ping,
}

/// Helper → editor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    /// First message on every connection.
    Welcome {
        protocol: u32,
        version: String,
        /// e.g. "macos aarch64".
        platform: String,
    },
    /// The repository is mounted.
    Opened {
        folder: String,
        branch: String,
        head_sha: String,
    },
    /// The folder is no longer mounted.
    Closed {
        reason: String,
    },
    /// Something the editor asked for failed.
    Failed {
        what: String,
        error: String,
    },
    /// A file was changed through the folder (by a command in the terminal).
    Changed {
        path: String,
        content: Option<String>,
    },
    /// Git in the folder moved: a commit, pull, push or branch switch.
    GitHead {
        sha: String,
        /// `None` when HEAD is not on a branch.
        branch: Option<String>,
        /// The last commit known to be on GitHub for that branch.
        upstream: Option<String>,
    },
    /// Bytes from a terminal, base64-encoded.
    TermOutput {
        id: u32,
        data: String,
    },
    TermExit {
        id: u32,
        code: Option<i32>,
    },
    Artifacts {
        items: Vec<Artifact>,
    },
    ArtifactPublished {
        id: String,
        url: String,
    },
    /// A line of the helper's own log.
    Log {
        level: String,
        target: String,
        message: String,
    },
    Pong,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_tagged_objects() {
        let json = serde_json::to_string(&ClientMsg::Edit {
            path: "a.txt".into(),
            content: None,
        })
        .unwrap();
        assert_eq!(json, r#"{"type":"edit","path":"a.txt","content":null}"#);
        assert_eq!(
            serde_json::to_string(&ClientMsg::Ping).unwrap(),
            r#"{"type":"ping"}"#
        );

        let parsed: ServerMsg =
            serde_json::from_str(r#"{"type":"term_exit","id":3,"code":0}"#).unwrap();
        assert_eq!(
            parsed,
            ServerMsg::TermExit {
                id: 3,
                code: Some(0)
            }
        );
        let parsed: ServerMsg = serde_json::from_str(
            r#"{"type":"git_head","sha":"abc","branch":null,"upstream":null}"#,
        )
        .unwrap();
        assert_eq!(
            parsed,
            ServerMsg::GitHead {
                sha: "abc".into(),
                branch: None,
                upstream: None
            }
        );
    }

    #[test]
    fn unknown_messages_are_rejected() {
        assert!(serde_json::from_str::<ClientMsg>(r#"{"type":"format_disk"}"#).is_err());
        assert!(serde_json::from_str::<ClientMsg>(r#"{"path":"a"}"#).is_err());
    }
}
