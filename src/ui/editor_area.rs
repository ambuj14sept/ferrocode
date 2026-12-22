//! Tabs and the editor surface (Monaco), plus what is shown instead of it.

use ferrocode_core::changes::ChangeKind;
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::prelude::*;

use crate::logging::now_ms;
use crate::state::{AppState, ToastKind};
use crate::{actions, editor};

#[component]
pub fn Tabs() -> impl IntoView {
    let state = expect_context::<AppState>();

    let active_change = move || {
        let active = state.active.get()?;
        state
            .changes
            .with(|changes| changes.iter().find(|change| change.path == active).cloned())
    };
    let toggle_diff = move |_| {
        if let Some(path) = state.active.get_untracked() {
            let diff = !state.diff_mode.get_untracked();
            spawn_local(actions::open_file(state, path, diff));
        }
    };

    view! {
        <div class="tabs" role="tablist">
            <div class="tab-strip">
                <For
                    each=move || state.tabs.get()
                    key=|path| path.clone()
                    children=move |path| view! { <Tab path=path/> }
                />
            </div>
            <Show when=move || {
                active_change().is_some_and(|change| change.kind != ChangeKind::Deleted)
            }>
                <button
                    class="btn btn-quiet tab-action"
                    title="Switch between the file and its changes"
                    on:click=toggle_diff
                >
                    <i class="codicon codicon-diff"></i>
                    {move || if state.diff_mode.get() { "Show file" } else { "Show changes" }}
                </button>
            </Show>
        </div>
    }
}

#[component]
fn Tab(path: String) -> impl IntoView {
    let state = expect_context::<AppState>();
    let name = path.rsplit('/').next().unwrap_or(&path).to_string();
    let path = StoredValue::new(path);

    let status = Memo::new(move |_| {
        state.changes.with(|changes| {
            path.with_value(|path| {
                changes
                    .iter()
                    .find(|change| &change.path == path)
                    .map(|change| (change.kind, change.conflict))
            })
        })
    });
    let class = move || {
        let mut class = String::from("tab");
        let active = state
            .active
            .with(|active| path.with_value(|p| active.as_ref() == Some(p)));
        if active {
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
    let badge = move || {
        status
            .get()
            .map(|(kind, conflict)| if conflict { "!" } else { kind.letter() })
    };

    view! {
        <div
            class=class
            role="tab"
            title=path.get_value()
            on:click=move |_| spawn_local(actions::open_file(state, path.get_value(), false))
        >
            <span class="tab-name">{name}</span>
            <span class="tab-badge">{badge}</span>
            <button
                class="icon-btn tab-close"
                title="Close"
                on:click=move |ev| {
                    ev.stop_propagation();
                    path.with_value(|p| actions::close_tab(state, p));
                }
            >
                <i class="codicon codicon-close"></i>
            </button>
        </div>
    }
}

#[component]
pub fn EditorArea() -> impl IntoView {
    let state = expect_context::<AppState>();
    let editor_host = NodeRef::<html::Div>::new();
    let diff_host = NodeRef::<html::Div>::new();
    let started = StoredValue::new(false);

    // Create the Monaco editors once both host elements are in the page.
    Effect::new(move |_| {
        let (Some(container), Some(diff_container)) = (editor_host.get(), diff_host.get()) else {
            return;
        };
        if started.get_value() {
            return;
        }
        started.set_value(true);

        spawn_local(async move {
            let begun = now_ms();
            log::info!("loading the Monaco editor");

            let on_change =
                Closure::<dyn FnMut(String, String)>::new(move |path: String, content: String| {
                    actions::on_editor_change(state, path, content);
                });
            let on_cursor = Closure::<dyn FnMut(u32, u32)>::new(move |line: u32, column: u32| {
                state.cursor.set((line, column));
            });
            let on_save = Closure::<dyn FnMut()>::new(move || {
                log::info!("save requested: edits are already stored in this browser");
                state.notify(
                    ToastKind::Info,
                    "Edits are saved in this browser as you type. Commit to push them to GitHub.",
                );
            });

            match editor::init(
                &container,
                &diff_container,
                &on_change,
                &on_cursor,
                &on_save,
            )
            .await
            {
                Ok(version) => {
                    log::info!(
                        "Monaco {} ready in {:.0}ms",
                        version.as_string().unwrap_or_default(),
                        now_ms() - begun
                    );
                    state.editor_ready.set(true);
                    actions::show_active(state).await;
                }
                Err(error) => {
                    let detail = js_sys::Error::from(error).message();
                    log::error!("the editor failed to load: {detail}");
                    state.editor_error.set(Some(format!(
                        "The editor could not be loaded: {detail} It is downloaded from \
                         cdn.jsdelivr.net, so check the network connection and reload."
                    )));
                }
            }
            // The editor keeps calling these for the life of the page.
            on_change.forget();
            on_cursor.forget();
            on_save.forget();
        });
    });

    let showing_file = move || {
        state.editor_ready.get()
            && state.active.with(Option::is_some)
            && state.placeholder.with(Option::is_none)
    };
    let display = |visible: bool| if visible { "block" } else { "none" };

    view! {
        <div class="editor-area">
            <div
                class="editor-host"
                node_ref=editor_host
                style:display=move || display(showing_file() && !state.diff_mode.get())
            ></div>
            <div
                class="editor-host"
                node_ref=diff_host
                style:display=move || display(showing_file() && state.diff_mode.get())
            ></div>
            <Show when=move || !showing_file()>
                <Overlay/>
            </Show>
        </div>
    }
}

/// What fills the editor area when no file is being shown.
#[component]
fn Overlay() -> impl IntoView {
    let state = expect_context::<AppState>();
    view! {
        <div class="overlay">
            {move || {
                if let Some(error) = state.editor_error.get() {
                    return view! { <p class="overlay-error">{error}</p> }.into_any();
                }
                if state.workspace.with(Option::is_none) {
                    return view! { <Welcome/> }.into_any();
                }
                if let Some(message) = state.placeholder.get() {
                    return view! {
                        <div class="overlay-message">
                            <i class="codicon codicon-file-binary"></i>
                            <p>{message}</p>
                        </div>
                    }
                        .into_any();
                }
                if state.active.with(Option::is_some) {
                    return view! { <p class="overlay-hint">"Loading the editor…"</p> }.into_any();
                }
                view! {
                    <div class="overlay-message">
                        <i class="codicon codicon-files"></i>
                        <p>"Select a file in the explorer to start editing."</p>
                        <p class="overlay-hint">
                            "Edits are stored in this browser as you type and survive a reload. "
                            "Nothing reaches GitHub until you commit."
                        </p>
                    </div>
                }
                    .into_any()
            }}
        </div>
    }
}

#[component]
fn Welcome() -> impl IntoView {
    let state = expect_context::<AppState>();
    view! {
        <div class="welcome">
            <h1>"Edit a GitHub repository in your browser"</h1>
            <p>
                "ferrocode opens a repository straight from GitHub, keeps your edits in this "
                "browser, and commits them back with one click. Nothing is cloned to your disk "
                "and there is no server in between."
            </p>
            <button class="btn btn-primary" on:click=move |_| state.connect_open.set(true)>
                <i class="codicon codicon-repo"></i>
                "Open a repository"
            </button>
            <ul class="welcome-points">
                <li>"Public repositories open without signing in (read-only)."</li>
                <li>"Add a GitHub access token to open private repositories and to commit."</li>
                <li>"Every request and storage operation is logged in the Output panel."</li>
            </ul>
        </div>
    }
}
