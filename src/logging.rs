//! Logging: every `log::…!` call goes to the browser console (colour-coded)
//! and into an in-memory ring buffer that the Output panel renders.
//!
//! Conventions used across the app:
//! * `error` – something the user asked for failed
//! * `warn`  – it worked, but something needs attention (conflict, rate limit)
//! * `info`  – user actions and the steps of long operations
//! * `debug` – API responses, storage operations, timings
//! * `trace` – per-keystroke editor events

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use leptos::prelude::*;
use log::{Level, LevelFilter, Log, Metadata, Record};
use wasm_bindgen::JsValue;

/// How many entries the Output panel keeps before dropping the oldest.
const MAX_ENTRIES: usize = 2000;
const LEVEL_KEY: &str = "ferrocode.log_level";

#[derive(Clone, Debug, PartialEq)]
pub struct LogEntry {
    pub seq: u64,
    /// Wall-clock time, `HH:MM:SS.mmm`.
    pub time: String,
    /// Milliseconds since the page loaded.
    pub elapsed_ms: f64,
    pub level: Level,
    pub target: String,
    pub message: String,
}

thread_local! {
    static BUFFER: RefCell<VecDeque<LogEntry>> = const { RefCell::new(VecDeque::new()) };
    static SEQ: Cell<u64> = const { Cell::new(0) };
    /// Bumped on every entry so the Output panel knows to re-render.
    static TICK: Cell<Option<RwSignal<u64>>> = const { Cell::new(None) };
}

struct Logger;
static LOGGER: Logger = Logger;

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let level = record.level();
        let target = short_target(record.target());
        let message = record.args().to_string();
        let time = wall_clock();

        write_to_console(level, &time, &target, &message);

        let seq = SEQ.with(|s| {
            s.set(s.get() + 1);
            s.get()
        });
        BUFFER.with(|buffer| {
            let mut buffer = buffer.borrow_mut();
            if buffer.len() == MAX_ENTRIES {
                buffer.pop_front();
            }
            buffer.push_back(LogEntry {
                seq,
                time,
                elapsed_ms: now_ms(),
                level,
                target,
                message,
            });
        });
        if let Some(tick) = TICK.with(Cell::get) {
            tick.try_update(|n| *n += 1);
        }
    }

    fn flush(&self) {}
}

/// Drops the crate name so targets read `github` rather than `ferrocode::github`.
fn short_target(target: &str) -> String {
    target
        .strip_prefix("ferrocode::")
        .unwrap_or(target)
        .to_string()
}

fn write_to_console(level: Level, time: &str, target: &str, message: &str) {
    let (badge, colour) = match level {
        Level::Error => ("ERROR", "#f14c4c"),
        Level::Warn => ("WARN ", "#cca700"),
        Level::Info => ("INFO ", "#3794ff"),
        Level::Debug => ("DEBUG", "#89d185"),
        Level::Trace => ("TRACE", "#8b8b8b"),
    };
    let line = JsValue::from_str(&format!("%c{badge}%c {time} %c{target}%c {message}"));
    let badge_style = JsValue::from_str(&format!(
        "background:{colour};color:#111;font-weight:700;padding:1px 5px;border-radius:3px"
    ));
    let dim = JsValue::from_str("color:#888");
    let target_style = JsValue::from_str("color:#c586c0;font-weight:600");
    let plain = JsValue::from_str("color:inherit");
    let args = js_sys::Array::of5(&line, &badge_style, &dim, &target_style, &plain);
    match level {
        Level::Error => web_sys::console::error(&args),
        Level::Warn => web_sys::console::warn(&args),
        Level::Info => web_sys::console::info(&args),
        Level::Debug | Level::Trace => web_sys::console::debug(&args),
    }
}

fn wall_clock() -> String {
    let now = js_sys::Date::new_0();
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        now.get_hours(),
        now.get_minutes(),
        now.get_seconds(),
        now.get_milliseconds()
    )
}

/// Milliseconds since the page loaded, with sub-millisecond resolution.
/// Use two readings to time an operation.
pub fn now_ms() -> f64 {
    web_sys::window()
        .and_then(|window| window.performance())
        .map(|performance| performance.now())
        .unwrap_or_else(js_sys::Date::now)
}

fn local_storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok()?
}

fn parse_level(name: &str) -> Option<LevelFilter> {
    match name {
        "error" => Some(LevelFilter::Error),
        "warn" => Some(LevelFilter::Warn),
        "info" => Some(LevelFilter::Info),
        "debug" => Some(LevelFilter::Debug),
        "trace" => Some(LevelFilter::Trace),
        _ => None,
    }
}

pub fn level_name(level: LevelFilter) -> &'static str {
    match level {
        LevelFilter::Off => "off",
        LevelFilter::Error => "error",
        LevelFilter::Warn => "warn",
        LevelFilter::Info => "info",
        LevelFilter::Debug => "debug",
        LevelFilter::Trace => "trace",
    }
}

/// Installs the logger and the panic hook. Call once, before anything else.
pub fn init() {
    let level = local_storage()
        .and_then(|storage| storage.get_item(LEVEL_KEY).ok().flatten())
        .and_then(|name| parse_level(&name))
        .unwrap_or(LevelFilter::Debug);

    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(level);
    }

    std::panic::set_hook(Box::new(|info| {
        log::error!("panic: {info}");
        console_error_panic_hook::hook(info);
    }));

    log::info!(
        "ferrocode {} starting; log level {} (change it in the Output panel)",
        env!("CARGO_PKG_VERSION"),
        level_name(level)
    );
}

/// Connects the logger to the signal the Output panel watches.
pub fn attach_signal(tick: RwSignal<u64>) {
    TICK.with(|cell| cell.set(Some(tick)));
}

/// Changes which levels are captured, and remembers the choice.
pub fn set_level(name: &str) {
    let Some(level) = parse_level(name) else {
        return;
    };
    log::set_max_level(level);
    if let Some(storage) = local_storage() {
        let _ = storage.set_item(LEVEL_KEY, name);
    }
    log::info!("log level set to {name}");
}

pub fn current_level() -> &'static str {
    level_name(log::max_level())
}

/// The captured entries at `min` severity or above, oldest first.
pub fn snapshot(min: Level) -> Vec<LogEntry> {
    BUFFER.with(|buffer| {
        buffer
            .borrow()
            .iter()
            .filter(|entry| entry.level <= min)
            .cloned()
            .collect()
    })
}

pub fn clear() {
    BUFFER.with(|buffer| buffer.borrow_mut().clear());
    if let Some(tick) = TICK.with(Cell::get) {
        tick.try_update(|n| *n += 1);
    }
}

/// Everything captured so far as plain text, for saving to a file.
pub fn export_text() -> String {
    BUFFER.with(|buffer| {
        buffer
            .borrow()
            .iter()
            .map(|entry| {
                format!(
                    "{} +{:>9.1}ms {:<5} [{}] {}\n",
                    entry.time, entry.elapsed_ms, entry.level, entry.target, entry.message
                )
            })
            .collect()
    })
}
