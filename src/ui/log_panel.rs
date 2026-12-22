//! The Output panel: a live view of everything the app logs.

use leptos::html;
use leptos::prelude::*;
use log::Level;

use crate::state::AppState;
use crate::{editor, logging};

const LEVELS: [&str; 5] = ["error", "warn", "info", "debug", "trace"];

fn level_from_name(name: &str) -> Level {
    match name {
        "error" => Level::Error,
        "warn" => Level::Warn,
        "info" => Level::Info,
        "trace" => Level::Trace,
        _ => Level::Debug,
    }
}

#[component]
pub fn LogPanel() -> impl IntoView {
    let state = expect_context::<AppState>();
    // Which captured entries to display.
    let shown = RwSignal::new("debug".to_string());
    // Which entries get captured at all.
    let captured = RwSignal::new(logging::current_level().to_string());
    let list = NodeRef::<html::Div>::new();

    let entries = move || {
        state.log_tick.track();
        logging::snapshot(level_from_name(&shown.get()))
    };

    // Follow the newest entry.
    Effect::new(move |_| {
        state.log_tick.track();
        shown.track();
        if let Some(list) = list.get() {
            request_animation_frame(move || list.set_scroll_top(list.scroll_height()));
        }
    });

    let options = |selected: RwSignal<String>| {
        LEVELS
            .iter()
            .map(|level| {
                view! {
                    <option value=*level selected=move || selected.with(|s| s == level)>
                        {*level}
                    </option>
                }
            })
            .collect_view()
    };

    view! {
        <section class="log-panel">
            <div class="log-toolbar">
                <label>
                    "Show"
                    <select on:change=move |ev| shown.set(event_target_value(&ev))>
                        {options(shown)}
                    </select>
                </label>
                <label title="Lower levels are not recorded at all">
                    "Capture"
                    <select on:change=move |ev| {
                        let level = event_target_value(&ev);
                        logging::set_level(&level);
                        captured.set(level);
                    }>{options(captured)}</select>
                </label>
                <span class="status-spacer"></span>
                <button
                    class="icon-btn"
                    title="Download the log as a text file"
                    on:click=move |_| editor::download_text("ferrocode.log", &logging::export_text())
                >
                    <i class="codicon codicon-desktop-download"></i>
                </button>
                <button class="icon-btn" title="Clear" on:click=move |_| logging::clear()>
                    <i class="codicon codicon-clear-all"></i>
                </button>
            </div>
            <div class="log-list" node_ref=list>
                <For
                    each=entries
                    key=|entry| entry.seq
                    children=|entry| {
                        let class = match entry.level {
                            Level::Error => "log-line log-error",
                            Level::Warn => "log-line log-warn",
                            Level::Info => "log-line log-info",
                            Level::Debug => "log-line log-debug",
                            Level::Trace => "log-line log-trace",
                        };
                        view! {
                            <div class=class>
                                <span class="log-time">{entry.time}</span>
                                <span class="log-level">{entry.level.as_str()}</span>
                                <span class="log-target">{entry.target}</span>
                                <span class="log-message">{entry.message}</span>
                            </div>
                        }
                    }
                />
            </div>
        </section>
    }
}
