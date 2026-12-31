//! Application state: a handful of signals shared through Leptos context.

use std::collections::BTreeSet;

use ferrocode_core::changes::{self, BaseTree, Change, WorkingSet};
use ferrocode_core::protocol::{Artifact, Identity, TermTarget};
use ferrocode_core::terminal_view::TerminalView;
use ferrocode_core::tree::{self, Node};
use leptos::prelude::*;
use serde::{Deserialize, Serialize};

use crate::github::RateLimit;

/// A repository branch opened at a particular commit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub api_base: String,
    pub owner: String,
    pub repo: String,
    pub branch: String,
    pub default_branch: String,
    pub html_url: String,
    pub private: bool,
    /// `None` when opened without a token, so the permission is unknown.
    pub can_push: Option<bool>,
    /// Commit the base tree was read from.
    pub head_sha: String,
    pub tree_sha: String,
    /// Every file at `head_sha`.
    pub base: BaseTree,
    /// GitHub cut the file list short (very large repository).
    pub truncated: bool,
}

impl Workspace {
    /// Identifies this repository and branch in browser storage.
    pub fn id(&self) -> String {
        format!("{}/{}@{}", self.owner, self.repo, self.branch)
    }

    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }
}

/// UI state restored after a reload.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub tabs: Vec<String>,
    pub active: Option<String>,
    pub expanded: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarView {
    Explorer,
    Search,
    SourceControl,
}

/// What the sidebar's search is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchStatus {
    /// No search has been asked for (or the last one was cancelled).
    Idle,
    /// Under way, with how many of the files have been looked at.
    Running { done: usize, total: usize },
    /// The helper is searching its local copy of the repository; how far
    /// it has got is not known.
    Searching,
    /// Finished; `truncated` says the match limit cut it short.
    Done { truncated: bool },
}

/// What is shown in the panel under the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelTab {
    Output,
    Terminal,
    Builds,
}

/// How things stand with the native helper (`ferrocoded serve`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperStatus {
    /// This browser has never been given a helper's address.
    NotPaired,
    Launching,
    Pairing(String),
    SetupError(String),
    ProjectError(String),
    /// Paired, but the helper is not answering; retrying in the background.
    Offline,
    /// Connected; no repository of this editor is mounted.
    Connected,
    /// The helper is mounting the open repository.
    Opening,
    /// The open repository is mounted at `folder`.
    Attached {
        folder: String,
    },
}

/// Where git in the helper's folder stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderGit {
    pub sha: String,
    /// `None` when no branch is checked out.
    pub branch: Option<String>,
    /// The branch's last commit known to be on GitHub.
    pub upstream: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Toast {
    pub id: u64,
    pub kind: ToastKind,
    pub text: String,
    /// Optional link shown after the text: (label, url).
    pub link: Option<(String, String)>,
}

/// The last commit pushed from this browser.
#[derive(Debug, Clone, PartialEq)]
pub struct PushedCommit {
    pub sha: String,
    pub url: String,
    pub branch: String,
}

thread_local! {
    static TOAST_ID: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Copy)]
pub struct AppState {
    pub workspace: RwSignal<Option<Workspace>>,
    /// Files that differ from the base tree.
    pub working: RwSignal<WorkingSet>,
    pub tabs: RwSignal<Vec<String>>,
    pub active: RwSignal<Option<String>>,
    /// The active tab is shown as a diff against the repository version.
    pub diff_mode: RwSignal<bool>,
    pub expanded: RwSignal<BTreeSet<String>>,
    pub sidebar: RwSignal<SidebarView>,
    pub panel_open: RwSignal<bool>,
    pub connect_open: RwSignal<bool>,
    /// Description of the long operation in progress, if any.
    pub busy: RwSignal<Option<String>>,
    pub toast: RwSignal<Option<Toast>>,
    /// Login of the token's owner.
    pub user: RwSignal<Option<String>>,
    pub has_token: RwSignal<bool>,
    pub rate: RwSignal<Option<RateLimit>>,
    pub cursor: RwSignal<(u32, u32)>,
    pub language: RwSignal<String>,
    /// Shown in place of the editor when the active file cannot be edited.
    pub placeholder: RwSignal<Option<String>>,
    pub editor_ready: RwSignal<bool>,
    /// Why the editor could not be loaded.
    pub editor_error: RwSignal<Option<String>>,
    /// The branch has commits this workspace has not pulled.
    pub remote_ahead: RwSignal<bool>,
    pub last_commit: RwSignal<Option<PushedCommit>>,
    /// The commit message being typed (kept here so it survives switching panels).
    pub commit_message: RwSignal<String>,
    pub log_tick: RwSignal<u64>,
    /// The stored session has been loaded, so it is safe to save over it.
    pub restored: RwSignal<bool>,
    /// Another tab of this browser is editing the open repository (one tab
    /// per repository+branch); this tab is read-only until it takes over.
    pub locked_out: RwSignal<bool>,
    /// The repository another tab is editing, with the "Use here?" dialog up.
    pub takeover_open: RwSignal<Option<String>>,
    /// The fuzzy file finder's box is up (Cmd/Ctrl+P).
    pub quick_open: RwSignal<bool>,
    // ---- the sidebar's search over file contents ----
    pub search_query: RwSignal<String>,
    /// Distinguish upper and lower case.
    pub search_case: RwSignal<bool>,
    /// Only match between non-word characters.
    pub search_word: RwSignal<bool>,
    /// What the last search found, file by file, newest work at the end.
    pub search_results: RwSignal<Vec<crate::search::FileMatches>>,
    pub search_status: RwSignal<SearchStatus>,
    /// Bumped whenever a new search starts, so an old one stops.
    pub search_generation: RwSignal<u64>,

    pub panel_tab: RwSignal<PanelTab>,
    pub helper: RwSignal<HelperStatus>,
    pub folder_git: RwSignal<Option<FolderGit>>,
    /// The shared list belongs to the mount. Selection belongs to this page.
    pub shells: RwSignal<Vec<u64>>,
    pub terminal: RwSignal<TerminalView>,
    /// Builds stored by the helper.
    pub artifacts: RwSignal<Vec<Artifact>>,
    /// Who commits are attributed to, once GitHub has said who the token
    /// belongs to.
    pub identity: RwSignal<Option<Identity>>,

    /// The colour theme in use: an id from `ferrocode_core::theme`.
    pub theme: RwSignal<&'static str>,
    /// The list of themes is open.
    pub theme_picker: RwSignal<bool>,

    /// Pending changes, derived from `workspace` and `working`.
    pub changes: Memo<Vec<Change>>,
    /// The explorer hierarchy, derived from the base tree and pending changes.
    pub tree: Memo<Vec<Node>>,
}

impl AppState {
    pub fn new() -> Self {
        let workspace = RwSignal::new(None::<Workspace>);
        let working = RwSignal::new(WorkingSet::new());

        let changes = Memo::new(move |_| {
            workspace.with(|ws| match ws {
                Some(ws) => working.with(|working| changes::changes(&ws.base, working)),
                None => Vec::new(),
            })
        });

        // Depends on `changes` rather than `working` so that typing, which
        // rewrites `working` on every pause, only rebuilds the tree when a
        // file is actually added or removed.
        let tree = Memo::new(move |_| {
            changes.track();
            workspace.with(|ws| match ws {
                Some(ws) => {
                    let paths =
                        working.with_untracked(|working| changes::live_paths(&ws.base, working));
                    tree::build(paths.iter().map(String::as_str))
                }
                None => Vec::new(),
            })
        });

        AppState {
            workspace,
            working,
            tabs: RwSignal::new(Vec::new()),
            active: RwSignal::new(None),
            diff_mode: RwSignal::new(false),
            expanded: RwSignal::new(BTreeSet::new()),
            sidebar: RwSignal::new(SidebarView::Explorer),
            panel_open: RwSignal::new(false),
            connect_open: RwSignal::new(false),
            busy: RwSignal::new(None),
            toast: RwSignal::new(None),
            user: RwSignal::new(None),
            has_token: RwSignal::new(false),
            rate: RwSignal::new(None),
            cursor: RwSignal::new((1, 1)),
            language: RwSignal::new(String::new()),
            placeholder: RwSignal::new(None),
            editor_ready: RwSignal::new(false),
            editor_error: RwSignal::new(None),
            remote_ahead: RwSignal::new(false),
            last_commit: RwSignal::new(None),
            commit_message: RwSignal::new(String::new()),
            log_tick: RwSignal::new(0),
            restored: RwSignal::new(false),
            locked_out: RwSignal::new(false),
            takeover_open: RwSignal::new(None),
            quick_open: RwSignal::new(false),
            search_query: RwSignal::new(String::new()),
            search_case: RwSignal::new(false),
            search_word: RwSignal::new(false),
            search_results: RwSignal::new(Vec::new()),
            search_status: RwSignal::new(SearchStatus::Idle),
            search_generation: RwSignal::new(0),
            panel_tab: RwSignal::new(PanelTab::Output),
            helper: RwSignal::new(HelperStatus::NotPaired),
            folder_git: RwSignal::new(None),
            shells: RwSignal::new(Vec::new()),
            terminal: RwSignal::new(TerminalView::Requested(TermTarget::First)),
            artifacts: RwSignal::new(Vec::new()),
            identity: RwSignal::new(None),
            theme: RwSignal::new(crate::theme::stored().id),
            theme_picker: RwSignal::new(false),
            changes,
            tree,
        }
    }

    pub fn notify(&self, kind: ToastKind, text: impl Into<String>) {
        self.notify_with_link(kind, text, None);
    }

    pub fn notify_with_link(
        &self,
        kind: ToastKind,
        text: impl Into<String>,
        link: Option<(String, String)>,
    ) {
        let id = TOAST_ID.with(|counter| {
            counter.set(counter.get() + 1);
            counter.get()
        });
        self.toast.set(Some(Toast {
            id,
            kind,
            text: text.into(),
            link,
        }));
        // Errors stay until dismissed; everything else fades on its own.
        if kind != ToastKind::Error {
            let toast = self.toast;
            set_timeout(
                move || {
                    if toast.with_untracked(|t| t.as_ref().map(|t| t.id)) == Some(id) {
                        toast.set(None);
                    }
                },
                std::time::Duration::from_secs(6),
            );
        }
    }
}
