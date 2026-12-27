//! The source-control view: pending changes, and commit & push.

use ferrocode_core::changes::Change;
use ferrocode_core::git;
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::actions;
use crate::state::AppState;

#[component]
pub fn SourceControl() -> impl IntoView {
    let state = expect_context::<AppState>();
    let new_branch = RwSignal::new(String::new());
    let use_new_branch = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);

    let branch = move || {
        state
            .workspace
            .with(|ws| ws.as_ref().map(|ws| ws.branch.clone()).unwrap_or_default())
    };
    let conflicts = move || {
        state
            .changes
            .with(|changes| changes.iter().filter(|change| change.conflict).count())
    };
    let cannot_push = move || {
        state
            .workspace
            .with(|ws| ws.as_ref().and_then(|ws| ws.can_push) == Some(false))
    };

    let can_commit = move || {
        state.has_token.get()
            && !state.locked_out.get()
            && state.busy.with(Option::is_none)
            && state.changes.with(|changes| !changes.is_empty())
            && conflicts() == 0
            && !state
                .commit_message
                .with(|message| message.trim().is_empty())
            && (!use_new_branch.get() || !new_branch.with(|name| name.trim().is_empty()))
    };
    let button_label = move || {
        if use_new_branch.get() {
            let name = new_branch.get();
            if name.trim().is_empty() {
                "Commit & push to a new branch".to_string()
            } else {
                format!("Commit & push to new branch {}", name.trim())
            }
        } else {
            format!("Commit & push to {}", branch())
        }
    };

    let commit = move || {
        if !can_commit() {
            return;
        }
        error.set(None);
        let message = state.commit_message.get_untracked();
        let target = use_new_branch
            .get_untracked()
            .then(|| new_branch.get_untracked().trim().to_string());
        spawn_local(async move {
            match actions::commit_and_push(state, message, target).await {
                Ok(_) => {
                    state.commit_message.set(String::new());
                    new_branch.try_set(String::new());
                    use_new_branch.try_set(false);
                }
                Err(message) => {
                    error.try_set(Some(message));
                }
            }
        });
    };

    view! {
        <div class="panel-header">
            <span class="panel-title">"Source Control"</span>
        </div>

        <div class="commit-box">
            <textarea
                class="input commit-message"
                rows="3"
                placeholder="Commit message (Ctrl/Cmd+Enter to commit)"
                prop:value=move || state.commit_message.get()
                on:input=move |ev| state.commit_message.set(event_target_value(&ev))
                on:keydown=move |ev| {
                    if ev.key() == "Enter" && (ev.ctrl_key() || ev.meta_key()) {
                        ev.prevent_default();
                        commit();
                    }
                }
            ></textarea>

            <label class="checkbox">
                <input
                    type="checkbox"
                    prop:checked=move || use_new_branch.get()
                    on:change=move |ev| use_new_branch.set(event_target_checked(&ev))
                />
                "Push to a new branch instead"
            </label>
            <Show when=move || use_new_branch.get()>
                <input
                    class="input"
                    type="text"
                    placeholder="new-branch-name"
                    prop:value=move || new_branch.get()
                    on:input=move |ev| new_branch.set(event_target_value(&ev))
                />
            </Show>

            <button class="btn btn-primary" disabled=move || !can_commit() on:click=move |_| commit()>
                <i class="codicon codicon-cloud-upload"></i>
                {button_label}
            </button>

            <Show when=move || !state.has_token.get()>
                <div class="notice">
                    "Read-only: add a GitHub token to commit. "
                    <a href="#" on:click=move |ev| {
                        ev.prevent_default();
                        state.connect_open.set(true);
                    }>"Add token"</a>
                </div>
            </Show>
            <Show when=cannot_push>
                <div class="notice notice-warn">
                    "This token does not have push access to the repository."
                </div>
            </Show>
            <Show when=move || state.remote_ahead.get()>
                <div class="notice notice-warn">
                    "The branch has new commits on GitHub. They are pulled in automatically before your commit."
                </div>
            </Show>
            <Show when=move || { conflicts() > 0 }>
                <div class="notice notice-error">
                    "Files marked ! also changed on GitHub. Keep your version or discard it before committing."
                </div>
            </Show>
            {move || error.get().map(|message| view! { <div class="notice notice-error">{message}</div> })}
        </div>

        <div class="section-title">
            "Changes"
            <span class="count">{move || state.changes.with(Vec::len)}</span>
        </div>
        <div class="tree">
            <For
                each=move || state.changes.get()
                key=|change| (change.path.clone(), change.kind.letter(), change.conflict)
                children=move |change| view! { <ChangeRow change=change/> }
            />
            <Show when=move || state.changes.with(Vec::is_empty)>
                <div class="empty-note">
                    "No changes. Edit a file and it appears here, saved in this browser until you commit."
                </div>
            </Show>
        </div>

        {move || {
            state
                .last_commit
                .get()
                .map(|commit| {
                    view! {
                        <div class="last-commit">
                            <i class="codicon codicon-check"></i>
                            "Pushed "
                            <a href=commit.url target="_blank" rel="noreferrer">
                                {git::short(&commit.sha).to_string()}
                            </a>
                            " to "
                            {commit.branch}
                        </div>
                    }
                })
        }}
    }
}

#[component]
fn ChangeRow(change: Change) -> impl IntoView {
    let state = expect_context::<AppState>();
    let Change {
        path,
        kind,
        conflict,
    } = change;
    let (dir, name) = match path.rsplit_once('/') {
        Some((dir, name)) => (dir.to_string(), name.to_string()),
        None => (String::new(), path.clone()),
    };
    let path = StoredValue::new(path);
    let class = format!(
        "row {}",
        if conflict {
            "conflict"
        } else {
            match kind.letter() {
                "A" => "added",
                "D" => "deleted",
                _ => "modified",
            }
        }
    );
    let is_active = move || {
        state
            .active
            .with(|active| path.with_value(|p| active.as_ref() == Some(p)))
    };

    let open_diff = move |_| spawn_local(actions::open_file(state, path.get_value(), true));
    let discard = move |ev: leptos::ev::MouseEvent| {
        ev.stop_propagation();
        let question = format!(
            "Discard your changes to {}? This cannot be undone.",
            path.get_value()
        );
        let confirmed = web_sys::window()
            .and_then(|window| window.confirm_with_message(&question).ok())
            .unwrap_or(false);
        if confirmed {
            path.with_value(|p| actions::discard_change(state, p));
        }
    };
    let keep = move |ev: leptos::ev::MouseEvent| {
        ev.stop_propagation();
        path.with_value(|p| actions::keep_mine(state, p));
    };

    view! {
        <div class=class class:active=is_active title=path.get_value() on:click=open_diff>
            <i class="codicon codicon-diff"></i>
            <span class="row-name">{name}</span>
            <span class="row-dir">{dir}</span>
            <span class="row-spacer"></span>
            {conflict
                .then(|| {
                    view! {
                        <button
                            class="icon-btn row-action"
                            title="Keep my version (overwrite the change made on GitHub)"
                            on:click=keep
                        >
                            <i class="codicon codicon-check"></i>
                        </button>
                    }
                })}
            <button class="icon-btn row-action" title="Discard my change" on:click=discard>
                <i class="codicon codicon-discard"></i>
            </button>
            <span class="row-badge">{if conflict { "!" } else { kind.letter() }}</span>
        </div>
    }
}
