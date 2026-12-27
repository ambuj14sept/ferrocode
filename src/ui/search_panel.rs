//! The sidebar's search panel: a query over the repository's file
//! contents, with what was found listed file by file, and a click on a
//! match opening that file at that line.

use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::state::{AppState, SearchStatus, SidebarView};
use crate::{actions, search};

#[component]
pub fn SearchPanel() -> impl IntoView {
    let state = expect_context::<AppState>();
    let input = NodeRef::<html::Input>::new();

    // The query box takes the keyboard whenever the panel comes up.
    Effect::new(move |_| {
        if state.sidebar.get() == SidebarView::Search {
            if let Some(input) = input.get() {
                let _ = input.focus();
            }
        }
    });

    // Toggling an option re-runs a search that has already finished.
    let rerun = move || {
        if matches!(state.search_status.get_untracked(), SearchStatus::Done { .. }) {
            search::start(state);
        }
    };
    let toggle_case = move |_| {
        state.search_case.update(|set| *set = !*set);
        rerun();
    };
    let toggle_word = move |_| {
        state.search_word.update(|set| *set = !*set);
        rerun();
    };
    // A match's line, opened in the editor.
    let open = move |path: String, line: u32| {
        spawn_local(async move {
            actions::open_file_at(state, path, line).await;
        });
    };

    view! {
        <div class="panel-header">
            <span class="panel-title">"Search"</span>
            <span class="panel-actions"></span>
        </div>
        <div class="search-controls">
            <input
                class="input search-input"
                type="text"
                placeholder="Search files… (Enter)"
                node_ref=input
                prop:value=move || state.search_query.get()
                on:input=move |ev| state.search_query.set(event_target_value(&ev))
                on:keydown=move |ev| {
                    if ev.key() == "Enter" {
                        ev.prevent_default();
                        search::start(state);
                    }
                }
            />
            <span class="search-toggles">
                <button
                    class="icon-btn"
                    class:active=move || state.search_case.get()
                    title="Match case"
                    on:click=toggle_case
                >
                    <i class="codicon codicon-case-sensitive"></i>
                </button>
                <button
                    class="icon-btn"
                    class:active=move || state.search_word.get()
                    title="Whole word"
                    on:click=toggle_word
                >
                    <i class="codicon codicon-whole-word"></i>
                </button>
            </span>
        </div>
        <div class="search-status">
            {move || {
                let (files, matches) = state.search_results.with(|results| {
                    (
                        results.len(),
                        results.iter().map(|file| file.matches.len()).sum::<usize>(),
                    )
                });
                match state.search_status.get() {
                    SearchStatus::Idle => "Type a query and press Enter.".to_string(),
                    SearchStatus::Running { done, total } => {
                        format!("Searching… {done}/{total} file(s)")
                    }
                    SearchStatus::Searching => {
                        "Searching the helper's copy…".to_string()
                    }
                    SearchStatus::Done { truncated } => format!(
                        "{matches} match(es) in {files} file(s){}",
                        if truncated { " (stopped at the limit)" } else { "" }
                    ),
                }
            }}
            <Show when=move || {
                matches!(
                    state.search_status.get(),
                    SearchStatus::Running { .. } | SearchStatus::Searching
                )
            }>
                <button
                    class="icon-btn search-cancel"
                    title="Stop the search"
                    on:click=move |_| search::cancel(state)
                >
                    <i class="codicon codicon-debug-stop"></i>
                </button>
            </Show>
        </div>
        <div class="search-results">
            {move || {
                state
                    .search_results
                    .get()
                    .iter()
                    .map(|file| {
                        let path = file.path.clone();
                        let count = file.matches.len();
                        let lines: Vec<(u32, String)> = file
                            .matches
                            .iter()
                            .map(|found| (found.line, found.text.clone()))
                            .collect();
                        view! {
                            <div class="search-file">
                                <div class="search-file-head" title={path.clone()}>
                                    <span class="search-file-name">{path.clone()}</span>
                                    <span class="search-file-count">{count}</span>
                                </div>
                                {lines
                                    .into_iter()
                                    .map(|(line, text)| {
                                        let open = open;
                                        let path = path.clone();
                                        view! {
                                            <div
                                                class="search-match"
                                                on:click=move |_| open(path.clone(), line)
                                            >
                                                <span class="search-line">{line}</span>
                                                <span class="search-text">{text}</span>
                                            </div>
                                        }
                                    })
                                    .collect_view()}
                            </div>
                        }
                    })
                    .collect_view()
            }}
        </div>
    }
}
