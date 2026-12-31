//! The messages the editor and the helper exchange.
//!
//! Each message is one JSON object in one WebSocket text frame, with a
//! `type` field naming it. Both sides are compiled from these definitions,
//! so they cannot drift apart.

use serde::{Deserialize, Serialize};

/// Bumped whenever a message changes shape.
pub const PROTOCOL_VERSION: u32 = 4;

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

/// A page-local terminal id identifies a stream, never a shared shell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TermTarget {
    /// Join the first live shell, or create the first one atomically.
    #[default]
    First,
    /// Always start an independent shell in the mounted folder.
    New,
    /// Join this exact live shell. Never silently substitute another.
    Join(u64),
}

/// Editor → helper.
// One value per message, read and dropped: the size of `Open` costs nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    /// Resolve the local destination before requesting any files or credentials.
    Preview {
        owner: String,
        repo: String,
        git_url: String,
    },
    /// Show this repository as a folder (or re-attach to it if it already
    /// is), and bring the folder and the editor in line with each other.
    ///
    /// The same repository on another branch than the one mounted is only
    /// switched with `force`, after the editor asked whoever is looking.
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
        /// Switch the folder to another branch of a repository that is
        /// already mounted (`BranchInUse` said which one is there).
        #[serde(default)]
        force: bool,
    },
    /// Detach this editor. Unmount when the last editor explicitly closes.
    ///
    /// A command running in any shell is only ended with `force`, after the
    /// editor asked whoever is looking (`FolderBusy` said which one).
    Close {
        #[serde(default)]
        force: bool,
    },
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
        #[serde(default)]
        target: TermTarget,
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
    /// Ends the shell behind terminal `id`.
    ///
    /// A command running in it is only ended with `force`, after the
    /// editor asked whoever is looking (`TermBusy` said which one).
    TermClose {
        id: u32,
        #[serde(default)]
        force: bool,
    },
    ArtifactsList,
    ArtifactDelete {
        id: String,
    },
    /// Upload to a GitHub release of the repository it was built from.
    ArtifactPublish {
        id: String,
    },
    /// Search the repository's files in the helper's local folder for this
    /// text. The id names the search; a newer one (or a cancel) stops it.
    Search {
        id: u64,
        query: String,
        #[serde(default)]
        case_sensitive: bool,
        #[serde(default)]
        whole_word: bool,
    },
    /// Stop the search under way, without starting another.
    SearchCancel {},
    Ping,
}

/// Helper → editor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    Destination {
        git_url: String,
        folder: String,
    },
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
    /// The repository is mounted on another branch; the editor is asked
    /// whether to switch it (and re-sends its open with force).
    BranchInUse {
        owner: String,
        repo: String,
        /// The branch the folder is on.
        branch: String,
        folder: String,
    },
    /// The shell behind terminal `id` has `command` running in it; it is
    /// only ended when the editor asks again with force.
    TermBusy {
        id: u32,
        command: String,
    },
    /// The repository's folder has `command` running in its shell; it is
    /// only unmounted (ending that command) when the editor asks again
    /// with force. Otherwise it stays until it has been idle a while.
    FolderBusy {
        owner: String,
        repo: String,
        command: String,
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
    /// Live shell numbers in the currently mounted repository, oldest first.
    Terminals {
        shells: Vec<u64>,
    },
    /// This page's output stream now follows this shared shell.
    TermAttached {
        id: u32,
        shell: u64,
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
    /// Matches found in one file of the folder, as part of search `id`.
    SearchResults {
        id: u64,
        path: String,
        matches: Vec<crate::search::TextMatch>,
    },
    /// Search `id` is finished: this many files were looked at, and
    /// `truncated` says the match limit cut it short.
    SearchDone {
        id: u64,
        files: usize,
        truncated: bool,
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
    fn terminal_selection_distinguishes_a_page_stream_from_a_shared_shell() {
        for target in [TermTarget::First, TermTarget::New, TermTarget::Join(42)] {
            let request = ClientMsg::TermOpen {
                id: 3,
                target,
                cols: 80,
                rows: 24,
            };
            let json = serde_json::to_string(&request).unwrap();
            assert_eq!(serde_json::from_str::<ClientMsg>(&json).unwrap(), request);
        }
        for message in [
            ServerMsg::Terminals {
                shells: vec![17, 42],
            },
            ServerMsg::TermAttached { id: 3, shell: 42 },
        ] {
            let json = serde_json::to_string(&message).unwrap();
            assert_eq!(serde_json::from_str::<ServerMsg>(&json).unwrap(), message);
        }
    }

    #[test]
    fn unknown_messages_are_rejected() {
        assert!(serde_json::from_str::<ClientMsg>(r#"{"type":"format_disk"}"#).is_err());
        assert!(serde_json::from_str::<ClientMsg>(r#"{"path":"a"}"#).is_err());
    }

    #[test]
    fn a_branch_in_use_names_the_repository_and_its_branch() {
        let parsed: ServerMsg = serde_json::from_str(
            r#"{"type":"branch_in_use","owner":"demo","repo":"site","branch":"main","folder":"/home/you/ferrocode/demo/site"}"#,
        )
        .unwrap();
        assert_eq!(
            parsed,
            ServerMsg::BranchInUse {
                owner: "demo".into(),
                repo: "site".into(),
                branch: "main".into(),
                folder: "/home/you/ferrocode/demo/site".into(),
            }
        );
    }

    #[test]
    fn an_open_without_force_is_read_as_unforced() {
        let parsed: ClientMsg = serde_json::from_str(
            r#"{"type":"open","owner":"demo","repo":"site","branch":"main","head_sha":"0000000000000000000000000000000000000000","git_url":"","api_base":"","github_token":null,"identity":null,"tree":[],"changes":[]}"#,
        )
        .unwrap();
        match parsed {
            ClientMsg::Open { force, .. } => assert!(!force),
            other => panic!("not an open: {other:?}"),
        }
    }

    #[test]
    fn a_close_or_term_close_without_force_is_read_as_unforced() {
        match serde_json::from_str::<ClientMsg>(r#"{"type":"close"}"#).unwrap() {
            ClientMsg::Close { force } => assert!(!force),
            other => panic!("not a close: {other:?}"),
        }
        match serde_json::from_str::<ClientMsg>(r#"{"type":"term_close","id":7}"#).unwrap() {
            ClientMsg::TermClose { id: 7, force } => assert!(!force),
            other => panic!("not a term close: {other:?}"),
        }
        assert_eq!(
            serde_json::to_string(&ClientMsg::Close { force: true }).unwrap(),
            r#"{"type":"close","force":true}"#
        );
    }

    #[test]
    fn busy_messages_name_the_command_that_is_running() {
        let parsed: ServerMsg =
            serde_json::from_str(r#"{"type":"term_busy","id":4,"command":"cargo"}"#).unwrap();
        assert_eq!(
            parsed,
            ServerMsg::TermBusy {
                id: 4,
                command: "cargo".into(),
            }
        );
        let parsed: ServerMsg = serde_json::from_str(
            r#"{"type":"folder_busy","owner":"demo","repo":"site","command":"cargo"}"#,
        )
        .unwrap();
        assert_eq!(
            parsed,
            ServerMsg::FolderBusy {
                owner: "demo".into(),
                repo: "site".into(),
                command: "cargo".into(),
            }
        );
    }
}
