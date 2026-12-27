//! The sidebar's search over the repository's file contents.
//!
//! What is searched is what this browser has: every file's uncommitted
//! version when there is one, otherwise the repository's version (fetched
//! and cached when it has not been read before). The results fill the
//! signal in the state as they are found; starting a new search cancels the
//! old one.

use ferrocode_core::changes;
use ferrocode_core::search::{self, TextMatch};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::state::{AppState, SearchStatus};
use crate::{actions, helper};

/// The most matches one search reports in all.
pub(crate) const MAX_MATCHES: usize = 1000;

/// The matches found in one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMatches {
    pub path: String,
    pub matches: Vec<TextMatch>,
}

/// Starts (or restarts) the search for the query in the state. An empty
/// query only clears what was found before.
pub fn start(state: AppState) {
    let generation = state.search_generation.get_untracked() + 1;
    state.search_generation.set(generation);
    state.search_results.set(Vec::new());
    let query = state.search_query.get_untracked();
    let (case, word) = (
        state.search_case.get_untracked(),
        state.search_word.get_untracked(),
    );
    if query.trim().is_empty() {
        state.search_status.set(SearchStatus::Idle);
        return;
    }
    // The helper, when it has this repository in a local folder, searches
    // that full copy (terminal commands' edits included) and streams what
    // it finds; otherwise GitHub's copy is fetched file by file.
    if helper::search(state, generation) {
        state.search_status.set(SearchStatus::Searching);
        return;
    }
    // Every file of the repository, including ones not committed yet.
    let paths: Vec<String> = state.workspace.with_untracked(|ws| {
        ws.as_ref()
            .map(|ws| {
                let base = &ws.base;
                state
                    .working
                    .with_untracked(|working| changes::live_paths(base, working))
            })
            .unwrap_or_default()
    });
    let total = paths.len();
    state.search_status.set(SearchStatus::Running { done: 0, total });
    log::info!(
        "searching {} file(s) for {:?} (case {}, whole word {})",
        total,
        query,
        if case { "sensitive" } else { "insensitive" },
        if word { "yes" } else { "no" }
    );
    spawn_local(async move {
        let mut found = 0usize;
        let mut truncated = false;
        for (done, path) in paths.into_iter().enumerate() {
            // A newer search (or a cancel) has taken over.
            if state.search_generation.get_untracked() != generation {
                return;
            }
            let content = content_of(&state, &path).await;
            let running = SearchStatus::Running {
                done: done + 1,
                total,
            };
            state.search_status.set(running);
            let Some(content) = content else {
                continue;
            };
            let matches = search::text_matches(&content, &query, case, word);
            if matches.is_empty() {
                continue;
            }
            found += matches.len();
            state.search_results.update(|results| {
                results.push(FileMatches {
                    path: path.clone(),
                    matches,
                })
            });
            if found >= MAX_MATCHES {
                truncated = true;
                break;
            }
        }
        if state.search_generation.get_untracked() == generation {
            state.search_status.set(SearchStatus::Done { truncated });
            log::info!(
                "the search found {found} match(es) in {} file(s){}",
                state.search_results.with_untracked(|results| results.len()),
                if truncated { " (cut short at the limit)" } else { "" }
            );
        }
    });
}

/// Stops the search under way, if there is one.
pub fn cancel(state: AppState) {
    state.search_generation.update(|generation| *generation += 1);
    state.search_status.set(SearchStatus::Idle);
    helper::search_cancel();
    log::info!("the search was stopped");
}

/// A file's content as this browser has it: its uncommitted version when
/// there is one, otherwise the repository's version, fetched and cached
/// when it has not been read before. Binary and oversized files, and files
/// deleted here, have nothing to search.
async fn content_of(state: &AppState, path: &str) -> Option<String> {
    match state.working.with_untracked(|working| {
        working.get(path).map(|file| file.content.clone())
    }) {
        Some(Some(content)) => Some(content),
        Some(None) => None,
        None => match crate::actions::load_base(*state, path).await {
            Ok(crate::actions::Loaded::Text(text)) => Some(text),
            _ => None,
        },
    }
}
