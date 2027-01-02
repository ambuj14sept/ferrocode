//! The user interface: a VS Code-style workbench built from Leptos components.

mod connect;
mod editor_area;
mod explorer;
mod log_panel;
mod panel;
mod quick_open;
mod search_panel;
mod source_control;
mod takeover;
mod theme_picker;

use ferrocode_core::git;
use leptos::leptos_dom::helpers::window_event_listener;
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::state::{AppState, HelperStatus, PanelTab, Session, SidebarView, ToastKind};
use crate::{actions, editor, github, helper, logging, route, storage, tabs, theme};

// Web releases work without any locally installed companion.
const WEB_ONLY: bool = option_env!("FERROCODE_WEB_ONLY").is_some();

/// Shows `tab` in the bottom panel, or closes the panel if it is already
/// showing it.
fn toggle_panel(state: AppState, tab: PanelTab) {
    let showing = state.panel_open.get_untracked() && state.panel_tab.get_untracked() == tab;
    state.panel_tab.set(tab);
    state.panel_open.set(!showing);
}

/// Runs a fallible action in the background, reporting failure as a toast.
/// (The action itself has already logged the details.)
pub(crate) fn run(
    state: AppState,
    action: impl std::future::Future<Output = Result<(), String>> + 'static,
) {
    spawn_local(async move {
        if let Err(error) = action.await {
            log::error!("{error}");
            state.notify(ToastKind::Error, error);
        }
    });
}

#[component]
pub fn App() -> impl IntoView {
    let state = AppState::new();
    provide_context(state);
    logging::attach_signal(state.log_tick);
    github::attach_rate_signal(state.rate);
    theme::start(state);

    spawn_local(actions::restore_session(state));
    if !WEB_ONLY {
        helper::start(state);
    }

    // Remember open tabs and expanded folders across reloads, per repository.
    Effect::new(move |_| {
        let id = state.workspace.with(|ws| ws.as_ref().map(|ws| ws.id()));
        let session = Session {
            tabs: state.tabs.get(),
            active: state.active.get(),
            expanded: state.expanded.get(),
        };
        if state.restored.get() {
            if let Some(id) = id {
                storage::spawn("saving the session", async move {
                    storage::save_session(&id, &session).await
                });
            }
        }
    });

    // Follow the address bar: Back and Forward move to the repository the
    // address names (or away from one when it names none).
    route::on_change(move |route| {
        let current = state.workspace.with_untracked(|ws| ws.as_ref().map(|ws| ws.id()));
        match route {
            Some(route) if current.as_deref().is_some_and(|id| route.names(id)) => {}
            Some(route) => spawn_local(async move {
                if let Err(error) = actions::open_route(state, route).await {
                    log::error!("could not follow the address: {error}");
                    state.notify(
                        ToastKind::Error,
                        format!("Could not open the repository in the address: {error}"),
                    );
                }
            }),
            None => {
                if current.is_some() {
                    spawn_local(actions::close_workspace(state));
                }
            }
        }
    });

    // One tab per repository: when another tab takes over, every editor in
    // this one becomes read-only (and editable again if it takes back).
    Effect::new(move |_| {
        let locked_out = state.locked_out.get();
        if state.editor_ready.get() {
            editor::set_read_only(locked_out);
        }
    });

    // A read-only tab quietly retries the claim when it comes back to the
    // front: the other tab may have closed, and then editing returns here.
    {
        let handle = window_event_listener(leptos::ev::visibilitychange, move |_| {
            let visible = web_sys::window()
                .and_then(|window| window.document())
                .is_some_and(|document| !document.hidden());
            if visible && state.locked_out.get_untracked() {
                spawn_local(tabs::retry(state));
            }
        });
        on_cleanup(move || handle.remove());
    }

    // And also on a timer: the other tab may close while this one stays in
    // the foreground, in which case no visibility change will ever come.
    // Keyboard shortcuts that work over the whole window.
    install_shortcuts(state);

    set_interval(
        move || {
            if state.locked_out.get_untracked()
                && state.takeover_open.get_untracked().is_none()
            {
                spawn_local(tabs::retry(state));
            }
        },
        std::time::Duration::from_secs(3),
    );

    view! {
        <div class="app">
            <TitleBar/>
            <div class="workbench">
                <ActivityBar/>
                <Show when=move || state.workspace.with(Option::is_some)>
                    <aside class="sidebar">
                        {move || match state.sidebar.get() {
                            SidebarView::Explorer => view! { <explorer::Explorer/> }.into_any(),
                            SidebarView::Search => {
                                view! { <search_panel::SearchPanel/> }.into_any()
                            }
                            SidebarView::SourceControl => {
                                view! { <source_control::SourceControl/> }.into_any()
                            }
                        }}
                    </aside>
                </Show>
                <main class="main">
                    <editor_area::Tabs/>
                    <editor_area::EditorArea/>
                    <panel::BottomPanel/>
                </main>
            </div>
            <StatusBar/>
            <Show when=move || state.connect_open.get()>
                <connect::ConnectDialog/>
            </Show>
            <takeover::TakeoverDialog/>
            <quick_open::QuickOpen/>
            <Show when=move || state.theme_picker.get()>
                <theme_picker::ThemePicker/>
            </Show>
            <ToastView/>
        </div>
    }
}

#[component]
fn TitleBar() -> impl IntoView {
    let state = expect_context::<AppState>();
    let title = move || {
        state.workspace.with(|ws| match ws {
            Some(ws) => format!("{} — {}", ws.full_name(), ws.branch),
            None => "No repository open".to_string(),
        })
    };
    view! {
        <header class="titlebar">
            <div class="brand">
                <span class="brand-mark">"Fe"</span>
                "ferrocode"
            </div>
            <div class="titlebar-title">{title}</div>
            <button class="btn btn-quiet" on:click=move |_| state.connect_open.set(true)>
                <i class="codicon codicon-repo"></i>
                "Open repository"
            </button>
        </header>
    }
}

/// Keyboard shortcuts that work over the whole window: quick open
/// (Cmd/Ctrl+P) and content search (Cmd/Ctrl+Shift+F).
fn install_shortcuts(state: AppState) {
    let handle = window_event_listener(leptos::ev::keydown, move |ev: leptos::ev::KeyboardEvent| {
        // Not while another dialog is up, nor outside a repository.
        if state.connect_open.get_untracked()
            || state.takeover_open.get_untracked().is_some()
            || state.theme_picker.get_untracked()
            || state.workspace.with_untracked(Option::is_none)
        {
            return;
        }
        let command = ev.meta_key() || ev.ctrl_key();
        if command && !ev.shift_key() && ev.key() == "p" {
            ev.prevent_default();
            state.quick_open.update(|open| *open = !*open);
        } else if command && ev.shift_key() && ev.key().eq_ignore_ascii_case("f") {
            ev.prevent_default();
            state.sidebar.set(SidebarView::Search);
        }
    });
    on_cleanup(move || handle.remove());
}

#[component]
fn ActivityBar() -> impl IntoView {
    let state = expect_context::<AppState>();
    let change_count = move || state.changes.with(Vec::len);
    let select = move |view: SidebarView| move |_| state.sidebar.set(view);
    view! {
        <nav class="activitybar">
            <button
                class="activity"
                class:active=move || state.sidebar.get() == SidebarView::Explorer
                title="Explorer"
                on:click=select(SidebarView::Explorer)
            >
                <i class="codicon codicon-files"></i>
            </button>
            <button
                class="activity"
                class:active=move || state.sidebar.get() == SidebarView::Search
                title="Search"
                on:click=select(SidebarView::Search)
            >
                <i class="codicon codicon-search"></i>
            </button>
            <button
                class="activity"
                class:active=move || state.sidebar.get() == SidebarView::SourceControl
                title="Source Control"
                on:click=select(SidebarView::SourceControl)
            >
                <i class="codicon codicon-source-control"></i>
                <Show when=move || { change_count() > 0 }>
                    <span class="activity-badge">{change_count}</span>
                </Show>
            </button>
            <div class="activity-spacer"></div>
            {(!WEB_ONLY).then(|| view! {
                <button
                    class="activity"
                    class:active=move || state.panel_open.get() && state.panel_tab.get() == PanelTab::Terminal
                    title="Terminal"
                    on:click=move |_| toggle_panel(state, PanelTab::Terminal)
                >
                    <i class="codicon codicon-terminal"></i>
                </button>
            })}
            <button
                class="activity"
                class:active=move || state.panel_open.get() && state.panel_tab.get() == PanelTab::Output
                title="Output (logs)"
                on:click=move |_| toggle_panel(state, PanelTab::Output)
            >
                <i class="codicon codicon-output"></i>
            </button>
            <button
                class="activity"
                class:active=move || state.theme_picker.get()
                title="Colour theme"
                on:click=move |_| state.theme_picker.update(|open| *open = !*open)
            >
                <i class="codicon codicon-symbol-color"></i>
            </button>
        </nav>
    }
}

#[component]
fn StatusBar() -> impl IntoView {
    let state = expect_context::<AppState>();

    let branch = move || {
        state.workspace.with(|ws| {
            ws.as_ref()
                .map(|ws| format!("{} @ {}", ws.branch, git::short(&ws.head_sha)))
        })
    };
    let sync_title = move || {
        if state.remote_ahead.get() {
            "The branch has new commits on GitHub. Click to pull them."
        } else {
            "Check GitHub for new commits"
        }
    };
    let changes = move || {
        let count = state.changes.with(Vec::len);
        match count {
            0 => "No changes".to_string(),
            1 => "1 change".to_string(),
            n => format!("{n} changes"),
        }
    };
    let rate = move || {
        state
            .rate
            .get()
            .map(|rate| format!("API {}/{}", rate.remaining, rate.limit))
    };
    let position = move || {
        state.active.with(Option::is_some).then(|| {
            let (line, column) = state.cursor.get();
            format!("Ln {line}, Col {column}")
        })
    };
    let helper_label = move || match state.helper.get() {
        HelperStatus::NotPaired => "Terminal: not set up",
        HelperStatus::Offline => "Terminal: disconnected",
        HelperStatus::Launching => "Terminal: connecting…",
        HelperStatus::Pairing(_) => "Terminal: awaiting approval",
        HelperStatus::SetupError(_) => "Terminal: connection needs attention",
        HelperStatus::ProjectError(_) => "Terminal: project unavailable",
        HelperStatus::Connected => "Terminal: connected",
        HelperStatus::Opening => "Terminal: preparing project…",
        HelperStatus::Attached { .. } => "Terminal: ready",
    };
    let unpushed = move || {
        state.folder_git.track();
        state.workspace.track();
        helper::folder_unpushed(state)
    };
    let theme_name = move || {
        ferrocode_core::theme::find(state.theme.get())
            .map(|theme| theme.name)
            .unwrap_or("Theme")
    };
    let user = move || match (state.user.get(), state.has_token.get()) {
        (Some(login), _) => login,
        (None, true) => "token saved".to_string(),
        (None, false) => "no token (read-only)".to_string(),
    };

    view! {
        <footer class="statusbar">
            <Show when=move || state.workspace.with(Option::is_some)>
                <span class="status-item">
                    <i class="codicon codicon-git-branch"></i>
                    {branch}
                </span>
                <button
                    class="status-item status-button"
                    class:attention=move || state.remote_ahead.get()
                    title=sync_title
                    disabled=move || state.busy.with(Option::is_some)
                    on:click=move |_| run(state, actions::sync(state))
                >
                    <i
                        class="codicon codicon-sync"
                        class:spin=move || state.busy.with(Option::is_some)
                    ></i>
                    {move || state.remote_ahead.get().then_some("Pull")}
                </button>
                <Show when=unpushed>
                    <span
                        class="status-item attention"
                        title="Commits were made in the terminal that GitHub does not have yet. Run `git push` in the terminal."
                    >
                        <i class="codicon codicon-arrow-up"></i>
                        "unpushed in terminal"
                    </span>
                </Show>
                <Show when=move || state.locked_out.get()>
                    <span
                        class="status-item attention"
                        title="Another tab of this browser is editing this repository. Take it over (reload this tab and choose Use here) or edit there."
                    >
                        <i class="codicon codicon-lock"></i>
                        "read-only (another tab)"
                    </span>
                </Show>
                <button
                    class="status-item status-button"
                    title="Show Source Control"
                    on:click=move |_| state.sidebar.set(SidebarView::SourceControl)
                >
                    <i class="codicon codicon-git-commit"></i>
                    {changes}
                </button>
            </Show>
            <span class="status-item status-busy">{move || state.busy.get()}</span>
            <div class="status-spacer"></div>
            <span class="status-item">{position}</span>
            <span class="status-item">{move || state.language.get()}</span>
            <span class="status-item" title="GitHub API requests left in this hour">{rate}</span>
            <span class="status-item">
                <i class="codicon codicon-account"></i>
                {user}
            </span>
            <button
                class="status-item status-button status-theme"
                title="Change the colour theme"
                on:click=move |_| state.theme_picker.set(true)
            >
                <i class="codicon codicon-symbol-color"></i>
                {theme_name}
            </button>
            {(!WEB_ONLY).then(|| view! {
                <button
                    class="status-item status-button"
                    title="Toggle the terminal"
                    on:click=move |_| toggle_panel(state, PanelTab::Terminal)
                >
                    <i class="codicon codicon-terminal"></i>
                    {helper_label}
                </button>
            })}
            <button
                class="status-item status-button"
                title="Toggle the Output panel"
                on:click=move |_| toggle_panel(state, PanelTab::Output)
            >
                <i class="codicon codicon-output"></i>
                "Output"
            </button>
        </footer>
    }
}

#[component]
fn ToastView() -> impl IntoView {
    let state = expect_context::<AppState>();
    view! {
        {move || {
            state
                .toast
                .get()
                .map(|toast| {
                    let class = match toast.kind {
                        ToastKind::Info => "toast toast-info",
                        ToastKind::Success => "toast toast-success",
                        ToastKind::Error => "toast toast-error",
                    };
                    let link = toast
                        .link
                        .map(|(label, url)| {
                            view! {
                                <a href=url target="_blank" rel="noreferrer">
                                    {label}
                                </a>
                            }
                        });
                    view! {
                        <div class=class role="status">
                            <span class="toast-text">{toast.text}</span>
                            {link}
                            <button
                                class="icon-btn"
                                title="Dismiss"
                                on:click=move |_| state.toast.set(None)
                            >
                                <i class="codicon codicon-close"></i>
                            </button>
                        </div>
                    }
                })
        }}
    }
}
