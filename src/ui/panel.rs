//! The panel under the editor: Output (the log), Terminal and Builds.

use ferrocode_core::git;
use ferrocode_core::protocol::{Artifact, TermTarget};
use ferrocode_core::terminal_view::{CloseAction, TerminalView};
use leptos::html;
use leptos::prelude::*;

use super::log_panel;
use crate::helper;
use crate::state::{AppState, HelperStatus, PanelTab, ToastKind};

#[component]
pub fn BottomPanel() -> impl IntoView {
    let state = expect_context::<AppState>();
    let tab = state.panel_tab;
    let showing = move |which: PanelTab| state.panel_open.get() && tab.get() == which;
    let build_count = move || state.artifacts.with(Vec::len);

    view! {
        // Hidden rather than removed while closed, so a running terminal
        // keeps its screen.
        <section class="bottom-panel" class:hidden=move || !state.panel_open.get()>
            <div class="panel-tabs">
                <button
                    class="panel-tab"
                    class:active=move || tab.get() == PanelTab::Output
                    on:click=move |_| tab.set(PanelTab::Output)
                >
                    "Output"
                </button>
                <button
                    class="panel-tab"
                    class:active=move || tab.get() == PanelTab::Terminal
                    on:click=move |_| tab.set(PanelTab::Terminal)
                >
                    "Terminal"
                </button>
                <button
                    class="panel-tab"
                    class:active=move || tab.get() == PanelTab::Builds
                    on:click=move |_| tab.set(PanelTab::Builds)
                >
                    "Builds"
                    <Show when=move || { build_count() > 0 }>
                        <span class="panel-tab-count">{build_count}</span>
                    </Show>
                </button>
                <span class="status-spacer"></span>
                <button
                    class="icon-btn"
                    title="Close the panel"
                    on:click=move |_| state.panel_open.set(false)
                >
                    <i class="codicon codicon-close"></i>
                </button>
            </div>
            <Show when=move || showing(PanelTab::Output)>
                <log_panel::LogPanel/>
            </Show>
            <div class="panel-page" class:hidden=move || tab.get() != PanelTab::Terminal>
                <TerminalPanel/>
            </div>
            <Show when=move || showing(PanelTab::Builds)>
                <BuildsPanel/>
            </Show>
        </section>
    }
}

#[component]
fn TerminalPanel() -> impl IntoView {
    let state = expect_context::<AppState>();
    let host = NodeRef::<html::Div>::new();
    let address = RwSignal::new(String::new());
    let pairing_error = RwSignal::new(None::<String>);

    let attached = move || {
        state
            .helper
            .with(|status| matches!(status, HelperStatus::Attached { .. }))
    };
    let visible = move || state.panel_open.get() && state.panel_tab.get() == PanelTab::Terminal;

    Effect::new(move |_| {
        if visible() && attached() && matches!(state.terminal.get(), TerminalView::Requested(_)) {
            if let Some(host) = host.get() {
                helper::show_terminal(state, host.into());
            }
        }
    });
    Effect::new(move |_| {
        if visible() && matches!(state.terminal.get(), TerminalView::Live { .. }) {
            request_animation_frame(move || helper::focus_terminal(state));
        }
    });

    let pending = move || state.terminal.get().pending();
    let can_close = move || {
        matches!(
            state.terminal.get(),
            TerminalView::Live { .. } | TerminalView::Exited(_)
        )
    };
    let empty = move || state.terminal.get() == TerminalView::Empty;
    let new_shell = move |_| helper::select_terminal(state, TermTarget::New);
    let summary = move || match state.helper.get() {
        HelperStatus::NotPaired => "Not connected to a helper".to_string(),
        HelperStatus::Offline => "The helper is not running".to_string(),
        HelperStatus::Connected => "Helper connected".to_string(),
        HelperStatus::Opening => "Mounting the repository…".to_string(),
        HelperStatus::Attached { folder } => folder,
    };
    let pair = move || match helper::pair(state, &address.get_untracked()) {
        Ok(()) => {
            pairing_error.set(None);
            address.set(String::new());
        }
        Err(error) => pairing_error.set(Some(error)),
    };

    let help = move || {
        match state.helper.get() {
        HelperStatus::NotPaired => view! {
            <div class="terminal-help">
                <p class="terminal-help-title">"A real terminal, on this computer"</p>
                <p>
                    "The terminal runs your own shell and tools, in a folder that shows this \
                     repository without cloning it. It needs the ferrocode helper running here:"
                </p>
                <pre>"cargo run --release -p ferrocode-helper -- serve"</pre>
                <p>"Then open the address it prints, or paste it here:"</p>
                <div class="terminal-pair">
                    <input
                        type="text"
                        placeholder="http://localhost:8080/#helper=…"
                        spellcheck="false"
                        prop:value=move || address.get()
                        on:input=move |ev| address.set(event_target_value(&ev))
                        on:keydown=move |ev| {
                            if ev.key() == "Enter" {
                                pair();
                            }
                        }
                    />
                    <button class="btn" on:click=move |_| pair()>
                        "Connect"
                    </button>
                </div>
                {move || pairing_error.get().map(|error| view! { <p class="form-error">{error}</p> })}
            </div>
        }
        .into_any(),
        HelperStatus::Offline => view! {
            <div class="terminal-help">
                <p class="terminal-help-title">"The helper is not running"</p>
                <p>"Start it on this computer; the editor reconnects by itself:"</p>
                <pre>"cargo run --release -p ferrocode-helper -- serve"</pre>
                <div class="terminal-pair">
                    <button class="btn" on:click=move |_| helper::reconnect(state)>
                        "Try now"
                    </button>
                    <button class="btn btn-quiet" on:click=move |_| helper::unpair(state)>
                        "Forget this helper"
                    </button>
                </div>
            </div>
        }
        .into_any(),
        HelperStatus::Connected => view! {
            <div class="terminal-help">
                <p class="terminal-help-title">"Helper connected"</p>
                <p>
                    {move || {
                        if state.workspace.with(Option::is_some) {
                            "The repository is not mounted. The Output tab says why."
                        } else {
                            "Open a repository to get a terminal in it."
                        }
                    }}
                </p>
                <Show when=move || state.workspace.with(Option::is_some)>
                    <div class="terminal-pair">
                        <button class="btn" on:click=move |_| helper::remount(state)>
                            "Mount it again"
                        </button>
                    </div>
                </Show>
            </div>
        }
        .into_any(),
        HelperStatus::Opening => view! {
            <div class="terminal-help">
                <p class="terminal-help-title">"Mounting the repository…"</p>
                <p>"Nothing is cloned: files are downloaded when a program reads them."</p>
            </div>
        }
        .into_any(),
        HelperStatus::Attached { .. } => ().into_any(),
    }
    };

    view! {
        <div class="terminal-panel">
            <div class="terminal-toolbar">
                <i class="codicon codicon-terminal"></i>
                <span class="terminal-where" title=summary>
                    <bdi dir="ltr">{summary}</bdi>
                </span>
                <span class="status-spacer"></span>
                <Show when=attached>
                    <select
                        class="terminal-select"
                        title="Switch terminal in this repository"
                        aria-label="Switch terminal"
                        disabled=pending
                        on:change=move |ev| {
                            if let Ok(number) = event_target_value(&ev).parse::<u64>() {
                                helper::select_terminal(state, TermTarget::Join(number));
                            }
                        }
                    >
                        <option value="" disabled=true prop:selected=move || state.terminal.get().shell().is_none()>
                            {move || match state.terminal.get() {
                                TerminalView::Exited(_) => "Exited",
                                TerminalView::Empty => "Select terminal",
                                _ => "Starting…",
                            }}
                        </option>
                        <For
                            each=move || state.shells.get()
                            key=|number| *number
                            children=move |number| view! {
                                <option
                                    value=number.to_string()
                                    prop:selected=move || state.terminal.get().shell() == Some(number)
                                >
                                    {format!("Terminal {number}")}
                                </option>
                            }
                        />
                    </select>
                    <button class="icon-btn terminal-new" title="New terminal" aria-label="New terminal"
                        disabled=pending on:click=new_shell>
                        <i class="codicon codicon-add"></i>
                    </button>
                    <button
                        class="icon-btn"
                        title="End this shell and start a new one"
                        aria-label="Restart terminal"
                        disabled=move || !can_close()
                        on:click=move |_| helper::close_terminal(state, CloseAction::Restart)
                    >
                        <i class="codicon codicon-debug-restart"></i>
                    </button>
                    <button class="icon-btn terminal-kill"
                        title="Kill this terminal in all connected browsers" aria-label="Kill terminal"
                        disabled=move || !can_close()
                        on:click=move |_| helper::close_terminal(state, CloseAction::Kill)>
                        <i class="codicon codicon-trash"></i>
                    </button>
                </Show>
            </div>
            {help}
            <Show when=move || attached() && empty()>
                <div class="terminal-empty">
                    <span>{move || if state.shells.with(Vec::is_empty) {
                        "No running terminals."
                    } else {
                        "Select a running terminal above or start a new one."
                    }}</span>
                    <button class="btn" on:click=new_shell>"New terminal"</button>
                </div>
            </Show>
            <div class="terminal-host" class:hidden=move || !attached() || empty() node_ref=host></div>
        </div>
    }
}

fn size_text(bytes: u64) -> String {
    match bytes {
        0..=1023 => format!("{bytes} B"),
        1024..=1_048_575 => format!("{:.1} KB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

fn when_text(seconds: u64) -> String {
    let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(seconds as f64 * 1000.0));
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        date.get_full_year(),
        date.get_month() + 1,
        date.get_date(),
        date.get_hours(),
        date.get_minutes()
    )
}

#[component]
fn BuildsPanel() -> impl IntoView {
    let state = expect_context::<AppState>();
    let connected = move || {
        state
            .helper
            .with(|status| !matches!(status, HelperStatus::NotPaired | HelperStatus::Offline))
    };

    let row = move |build: Artifact| {
        let source = format!(
            "{} @ {}{}",
            build.repo,
            git::short(&build.commit),
            if build.modified {
                " + uncommitted changes"
            } else {
                ""
            }
        );
        let download = helper::artifact_url(&build.id);
        let published = build.published_url.clone();
        let (publish_id, delete_id) = (build.id.clone(), build.id.clone());
        let name = build.name.clone();
        view! {
            <div class="build-row">
                <i class="codicon codicon-package"></i>
                <div class="build-main">
                    <span class="build-name">{build.name.clone()}</span>
                    <span class="build-meta">
                        {format!("{} · {} · {}", build.kind, size_text(build.size), when_text(build.created))}
                    </span>
                    <span class="build-meta" title=format!("branch {}, commit {}", build.branch, build.commit)>
                        {source}
                    </span>
                </div>
                {published
                    .map(|url| {
                        view! {
                            <a class="build-link" href=url target="_blank" rel="noreferrer">
                                "On GitHub"
                            </a>
                        }
                    })}
                {download
                    .map(|url| {
                        view! {
                            <a class="btn btn-quiet" href=url download=name title="Download to this browser">
                                <i class="codicon codicon-desktop-download"></i>
                                "Download"
                            </a>
                        }
                    })}
                <button
                    class="btn btn-quiet"
                    title="Upload to a GitHub release of the repository, tagged at the commit it was built from"
                    on:click=move |_| helper::publish_artifact(state, &publish_id)
                >
                    <i class="codicon codicon-cloud-upload"></i>
                    "Publish"
                </button>
                <button
                    class="icon-btn"
                    title="Delete this build from this computer"
                    on:click=move |_| {
                        helper::delete_artifact(&delete_id);
                        state.notify(ToastKind::Info, "Build deleted.");
                    }
                >
                    <i class="codicon codicon-trash"></i>
                </button>
            </div>
        }
    };

    view! {
        <div class="builds-panel">
            <Show
                when=move || state.artifacts.with(|items| !items.is_empty())
                fallback=move || {
                    view! {
                        <div class="terminal-help">
                            <p class="terminal-help-title">"No stored builds"</p>
                            <p>
                                {move || {
                                    if connected() {
                                        "Build the project in the terminal, then keep the result with:"
                                    } else {
                                        "Builds are kept by the helper on this computer. Connect it from \
                                         the Terminal tab, build there, then keep the result with:"
                                    }
                                }}
                            </p>
                            <pre>"ferro store <file>"</pre>
                            <p>
                                "Stored builds are listed here with the commit they were built from. \
                                 They can be downloaded or published to a GitHub release."
                            </p>
                        </div>
                    }
                }
            >
                <For each=move || state.artifacts.get() key=|build| (build.id.clone(), build.published_url.clone()) children=row/>
            </Show>
        </div>
    }
}
