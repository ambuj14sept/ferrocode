//! The "Open repository" dialog.

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::actions::{self, ConnectInput};
use crate::github::DEFAULT_API_BASE;
use crate::state::AppState;
use crate::storage;

#[component]
pub fn ConnectDialog() -> impl IntoView {
    let state = expect_context::<AppState>();
    let (current_repo, current_branch) = state.workspace.with_untracked(|ws| match ws {
        Some(ws) => (ws.full_name(), ws.branch.clone()),
        None => (String::new(), String::new()),
    });

    let repo = RwSignal::new(current_repo);
    let branch = RwSignal::new(current_branch);
    let token = RwSignal::new(storage::token().unwrap_or_default());
    let api_base =
        RwSignal::new(storage::api_base().unwrap_or_else(|| DEFAULT_API_BASE.to_string()));
    let error = RwSignal::new(None::<String>);
    let submitting = RwSignal::new(false);

    let submit = move || {
        if submitting.get_untracked() {
            return;
        }
        submitting.set(true);
        error.set(None);
        let input = ConnectInput {
            repo: repo.get_untracked(),
            branch: branch.get_untracked(),
            token: token.get_untracked(),
            api_base: api_base.get_untracked(),
        };
        spawn_local(async move {
            let result = actions::open_repository(state, input).await;
            // On success the dialog has been closed and these signals are gone.
            submitting.try_set(false);
            if let Err(message) = result {
                log::error!("could not open the repository: {message}");
                error.try_set(Some(message));
            }
        });
    };
    let close = move || {
        if !submitting.get_untracked() {
            state.connect_open.set(false);
        }
    };
    let on_key = move |ev: leptos::ev::KeyboardEvent| match ev.key().as_str() {
        "Enter" => {
            ev.prevent_default();
            submit();
        }
        "Escape" => close(),
        _ => {}
    };

    view! {
        <div class="scrim" on:click=move |_| close()>
            <div
                class="dialog"
                role="dialog"
                aria-label="Open repository"
                on:click=|ev| ev.stop_propagation()
                on:keydown=on_key
            >
                <h2>"Open a GitHub repository"</h2>

                <label class="field">
                    <span class="field-label">"Repository"</span>
                    <input
                        class="input"
                        type="text"
                        placeholder="owner/repo or https://github.com/owner/repo"
                        autofocus=true
                        prop:value=move || repo.get()
                        on:input=move |ev| repo.set(event_target_value(&ev))
                    />
                </label>

                <label class="field">
                    <span class="field-label">"Branch"</span>
                    <input
                        class="input"
                        type="text"
                        placeholder="Leave empty for the default branch"
                        prop:value=move || branch.get()
                        on:input=move |ev| branch.set(event_target_value(&ev))
                    />
                </label>

                <label class="field">
                    <span class="field-label">"Access token"</span>
                    <input
                        class="input"
                        type="password"
                        placeholder="Optional for public repositories; needed to commit"
                        autocomplete="off"
                        prop:value=move || token.get()
                        on:input=move |ev| token.set(event_target_value(&ev))
                    />
                    <span class="field-help">
                        "Create a "
                        <a
                            href="https://github.com/settings/personal-access-tokens/new"
                            target="_blank"
                            rel="noreferrer"
                        >
                            "fine-grained token"
                        </a>
                        " with Contents: Read and write for the repository. It is kept in this "
                        "browser's storage and sent only to the GitHub API."
                    </span>
                </label>

                <details class="advanced">
                    <summary>"GitHub Enterprise"</summary>
                    <label class="field">
                        <span class="field-label">"API address"</span>
                        <input
                            class="input"
                            type="text"
                            placeholder=DEFAULT_API_BASE
                            prop:value=move || api_base.get()
                            on:input=move |ev| api_base.set(event_target_value(&ev))
                        />
                        <span class="field-help">
                            "For GitHub Enterprise Server use https://your-host/api/v3."
                        </span>
                    </label>
                </details>

                {move || error.get().map(|message| view! { <div class="notice notice-error">{message}</div> })}

                <div class="dialog-actions">
                    <button
                        class="btn btn-quiet"
                        disabled=move || submitting.get()
                        on:click=move |_| close()
                    >
                        "Cancel"
                    </button>
                    <button
                        class="btn btn-primary"
                        disabled=move || submitting.get() || repo.with(|text| text.trim().is_empty())
                        on:click=move |_| submit()
                    >
                        {move || if submitting.get() { "Opening…" } else { "Open" }}
                    </button>
                </div>
            </div>
        </div>
    }
}
