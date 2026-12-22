//! The user interface: a VS Code-style workbench built from Leptos components.

mod connect;
mod editor_area;
mod explorer;
mod log_panel;
mod panel;
mod source_control;
mod theme_picker;

use ferrocode_core::git;
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::state::{AppState, HelperStatus, PanelTab, Session, SidebarView, ToastKind};
use crate::{actions, github, helper, logging, storage, theme};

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
    helper::start(state);

    // Remember open tabs and expanded folders across reloads.
    Effect::new(move |_| {
        let session = Session {
            tabs: state.tabs.get(),
            active: state.active.get(),
            expanded: state.expanded.get(),
        };
        let ready = state.restored.get() && state.workspace.with(Option::is_some);
        if ready {
            storage::spawn("saving the session", async move {
                storage::save_session(&session).await
            });
        }
    });

    view! {
        <div class="app">
            <TitleBar/>
            <div class="workbench">
                <ActivityBar/>
                <Show when=move || state.workspace.with(Option::is_some)>
                    <aside class="sidebar">
                        {move || match state.sidebar.get() {
                            SidebarView::Explorer => view! { <explorer::Explorer/> }.into_any(),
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
            <button
                class="activity"
                class:active=move || state.panel_open.get() && state.panel_tab.get() == PanelTab::Terminal
                title="Terminal"
                on:click=move |_| toggle_panel(state, PanelTab::Terminal)
            >
                <i class="codicon codicon-terminal"></i>
            </button>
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
        HelperStatus::Offline => "Terminal: helper not running",
        HelperStatus::Connected => "Terminal: connected",
        HelperStatus::Opening => "Terminal: mounting…",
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
            <button
                class="status-item status-button"
                title="Toggle the terminal"
                on:click=move |_| toggle_panel(state, PanelTab::Terminal)
            >
                <i class="codicon codicon-terminal"></i>
                {helper_label}
            </button>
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
