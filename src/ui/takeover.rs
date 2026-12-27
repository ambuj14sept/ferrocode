//! The "This repository is open in another tab" dialog: one tab per
//! repository+branch, so a second tab opening the same one is asked whether
//! to take over ("Use here"), and whichever tab loses becomes read-only.

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::state::AppState;
use crate::{actions, tabs};

#[component]
pub fn TakeoverDialog() -> impl IntoView {
    let state = expect_context::<AppState>();

    // Back to the welcome screen; nothing was claimed, so nothing to undo.
    let cancel = move || {
        state.takeover_open.set(None);
        spawn_local(actions::close_workspace(state));
    };
    // Stay read-only: the repository stays open, the other tab keeps editing.
    let read_only = move || {
        log::info!("staying read-only; the other tab keeps editing");
        state.takeover_open.set(None);
    };
    // "Use here": this tab becomes the editing one; the other is told.
    let use_here = move || {
        let Some(id) = state.takeover_open.get_untracked() else {
            return;
        };
        state.takeover_open.set(None);
        spawn_local(tabs::take_over(state, id));
    };
    let on_key = move |ev: leptos::ev::KeyboardEvent| match ev.key().as_str() {
        "Enter" => {
            ev.prevent_default();
            use_here();
        }
        "Escape" => cancel(),
        _ => {}
    };

    view! {
        <Show when=move || state.takeover_open.get().is_some()>
            <div class="scrim" on:click=move |_| read_only()>
                <div
                    class="dialog"
                    role="dialog"
                    aria-label="Repository open in another tab"
                    on:click=|ev| ev.stop_propagation()
                    on:keydown=on_key
                >
                    <h2>"This repository is open in another tab"</h2>
                    <p>
                        {move || {
                            state.takeover_open.get().map(|id| {
                                format!(
                                    "{id} is being edited in another tab of this browser. Only \
                                     one tab can edit a repository at a time; the tab that loses \
                                     it becomes read-only."
                                )
                            })
                        }}
                    </p>
                    <div class="dialog-actions">
                        <button class="btn btn-quiet" on:click=move |_| cancel()>
                            "Cancel"
                        </button>
                        <button class="btn btn-quiet" on:click=move |_| read_only()>
                            "Open read-only"
                        </button>
                        <button class="btn btn-primary" on:click=move |_| use_here()>
                            <i class="codicon codicon-edit"></i>
                            "Use here"
                        </button>
                    </div>
                </div>
            </div>
        </Show>
    }
}
