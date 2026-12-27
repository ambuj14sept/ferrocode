//! The file explorer: a lazily expanded tree, a path filter, new/delete file.

use ferrocode_core::changes::{self, ChangeKind};
use ferrocode_core::tree::{self, Row};
use leptos::prelude::*;
use leptos::task::spawn_local;

use super::run;
use crate::actions;
use crate::state::AppState;

/// How many matches the filter shows at most.
const SEARCH_LIMIT: usize = 200;

#[component]
pub fn Explorer() -> impl IntoView {
    let state = expect_context::<AppState>();
    let filter = RwSignal::new(String::new());
    let creating = RwSignal::new(false);
    let new_path = RwSignal::new(String::new());
    let new_error = RwSignal::new(None::<String>);

    let searching = Memo::new(move |_| !filter.with(|text| text.trim().is_empty()));
    let rows = Memo::new(move |_| {
        if searching.get() {
            let query = filter.get();
            state.changes.track();
            state.workspace.with(|ws| match ws {
                Some(ws) => {
                    let paths = state
                        .working
                        .with_untracked(|working| changes::live_paths(&ws.base, working));
                    tree::search(paths.iter().map(String::as_str), &query, SEARCH_LIMIT)
                }
                None => Vec::new(),
            })
        } else {
            state.tree.with(|nodes| {
                state
                    .expanded
                    .with(|expanded| tree::flatten(nodes, expanded))
            })
        }
    });

    let repo_name = move || {
        state
            .workspace
            .with(|ws| ws.as_ref().map(|ws| ws.repo.clone()))
    };
    let file_count = move || {
        state.workspace.with(|ws| {
            ws.as_ref().map(|ws| {
                let note = if ws.truncated {
                    " (list truncated by GitHub)"
                } else {
                    ""
                };
                format!("{} files{note}", ws.base.len())
            })
        })
    };

    let start_creating = move |_| {
        new_path.set(String::new());
        new_error.set(None);
        creating.set(true);
    };
    let submit_new = move || match actions::create_file(state, &new_path.get_untracked()) {
        Ok(()) => creating.set(false),
        Err(error) => new_error.set(Some(error)),
    };

    view! {
        <div class="panel-header">
            <span class="panel-title" title=file_count>
                {repo_name}
            </span>
            <span class="panel-actions">
                <button
                    class="icon-btn"
                    title="New file"
                    disabled=move || state.locked_out.get()
                    on:click=start_creating
                >
                    <i class="codicon codicon-new-file"></i>
                </button>
                <button
                    class="icon-btn"
                    title="Pull new commits from GitHub"
                    on:click=move |_| run(state, actions::sync(state))
                >
                    <i class="codicon codicon-refresh"></i>
                </button>
                <button
                    class="icon-btn"
                    title="Collapse all folders"
                    on:click=move |_| state.expanded.update(|expanded| expanded.clear())
                >
                    <i class="codicon codicon-collapse-all"></i>
                </button>
                <button
                    class="icon-btn"
                    title="Close this repository"
                    on:click=move |_| spawn_local(actions::close_workspace(state))
                >
                    <i class="codicon codicon-close"></i>
                </button>
            </span>
        </div>

        <Show when=move || creating.get()>
            <div class="new-file">
                <input
                    class="input"
                    type="text"
                    placeholder="path/to/new-file.ext, then Enter"
                    autofocus=true
                    prop:value=move || new_path.get()
                    on:input=move |ev| {
                        new_path.set(event_target_value(&ev));
                        new_error.set(None);
                    }
                    on:keydown=move |ev| match ev.key().as_str() {
                        "Enter" => {
                            // Without this the same key press lands in the
                            // editor, which takes focus as the file opens.
                            ev.prevent_default();
                            submit_new();
                        }
                        "Escape" => creating.set(false),
                        _ => {}
                    }
                />
                {move || new_error.get().map(|error| view! { <div class="field-error">{error}</div> })}
            </div>
        </Show>

        <div class="filter">
            <input
                class="input"
                type="search"
                placeholder="Filter files by name or path"
                prop:value=move || filter.get()
                on:input=move |ev| filter.set(event_target_value(&ev))
            />
        </div>

        <div class="tree" role="tree">
            <For
                each=move || rows.get()
                key=move |row| (row.path.clone(), row.is_dir, row.depth, searching.get_untracked())
                children=move |row| view! { <ExplorerRow row=row searching=searching.get_untracked()/> }
            />
            <Show when=move || rows.with(Vec::is_empty)>
                <div class="empty-note">
                    {move || {
                        if searching.get() { "No files match the filter." } else { "This repository has no files." }
                    }}
                </div>
            </Show>
        </div>
    }
}

#[component]
fn ExplorerRow(row: Row, searching: bool) -> impl IntoView {
    let state = expect_context::<AppState>();
    let Row {
        path,
        name,
        depth,
        is_dir,
    } = row;
    let folder_prefix = format!("{path}/");
    let parent = path
        .rsplit_once('/')
        .map(|(dir, _)| dir.to_string())
        .unwrap_or_default();
    let path = StoredValue::new(path);

    // For a file: its pending change. For a folder: whether anything inside changed.
    let status = Memo::new(move |_| {
        state.changes.with(|changes| {
            if is_dir {
                changes
                    .iter()
                    .any(|change| change.path.starts_with(&folder_prefix))
                    .then_some((ChangeKind::Modified, false))
            } else {
                path.with_value(|path| {
                    changes
                        .iter()
                        .find(|change| &change.path == path)
                        .map(|change| (change.kind, change.conflict))
                })
            }
        })
    });
    let is_expanded = move || {
        is_dir
            && state
                .expanded
                .with(|expanded| path.with_value(|p| expanded.contains(p)))
    };
    let is_active = move || {
        !is_dir
            && state
                .active
                .with(|active| path.with_value(|p| active.as_ref() == Some(p)))
    };

    let row_class = move || {
        let mut class = String::from("row");
        if is_active() {
            class.push_str(" active");
        }
        match status.get() {
            Some((_, true)) => class.push_str(" conflict"),
            Some((ChangeKind::Added, _)) => class.push_str(" added"),
            Some((ChangeKind::Modified, _)) => class.push_str(" modified"),
            Some((ChangeKind::Deleted, _)) => class.push_str(" deleted"),
            None => {}
        }
        class
    };
    let icon_class = move || {
        if !is_dir {
            "codicon codicon-file"
        } else if is_expanded() {
            "codicon codicon-chevron-down"
        } else {
            "codicon codicon-chevron-right"
        }
    };
    let badge = move || {
        status.get().map(|(kind, conflict)| {
            if is_dir {
                "●"
            } else if conflict {
                "!"
            } else {
                kind.letter()
            }
        })
    };

    let on_click = move |_| {
        if is_dir {
            path.with_value(|p| actions::toggle_dir(state, p));
        } else {
            spawn_local(actions::open_file(state, path.get_value(), false));
        }
    };
    let on_delete = move |ev: leptos::ev::MouseEvent| {
        ev.stop_propagation();
        let question = format!(
            "Delete {}? It is removed from the repository when you commit.",
            path.get_value()
        );
        let confirmed = web_sys::window()
            .and_then(|window| window.confirm_with_message(&question).ok())
            .unwrap_or(false);
        if confirmed {
            path.with_value(|p| actions::delete_file(state, p));
        }
    };

    view! {
        <div
            class=row_class
            role="treeitem"
            style=format!("padding-left: {}px", 8 + depth * 14)
            title=path.get_value()
            on:click=on_click
        >
            <i class=icon_class></i>
            <span class="row-name">{name}</span>
            {(searching && !parent.is_empty()).then(|| view! { <span class="row-dir">{parent}</span> })}
            <span class="row-spacer"></span>
            {(!is_dir)
                .then(|| {
                    view! {
                        <button class="icon-btn row-action" title="Delete file" on:click=on_delete>
                            <i class="codicon codicon-trash"></i>
                        </button>
                    }
                })}
            <span class="row-badge">{badge}</span>
        </div>
    }
}
