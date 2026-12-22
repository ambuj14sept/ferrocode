//! Logging for the helper: every `log::…!` call goes to stderr as
//! `[seconds since start] LEVEL target message`.
//!
//! Same conventions as the browser app:
//! * `error` – something that was asked for failed
//! * `warn`  – it worked, but something needs attention
//! * `info`  – the steps of start-up, every download from GitHub, the summary
//! * `debug` – each file's first open (cache hit or miss), git commands, timings
//! * `trace` – every individual filesystem request

use std::io::Write;
use std::sync::OnceLock;
use std::time::Instant;

use log::{Level, LevelFilter, Log, Metadata, Record};

static START: OnceLock<Instant> = OnceLock::new();
/// Where log lines are also sent while an editor is connected.
static FORWARD: OnceLock<tokio::sync::broadcast::Sender<ferrocode_core::protocol::ServerMsg>> =
    OnceLock::new();

/// Shows the helper's log lines (up to debug) in connected editors too.
pub fn forward_to(sender: tokio::sync::broadcast::Sender<ferrocode_core::protocol::ServerMsg>) {
    let _ = FORWARD.set(sender);
}
static LOGGER: Logger = Logger;

/// Seconds since the helper started.
pub fn uptime() -> f64 {
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

struct Logger;

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        if metadata.level() > log::max_level() {
            return false;
        }
        // Libraries are only heard when something is wrong.
        metadata.target().starts_with("ferrocoded") || metadata.level() <= Level::Warn
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let target = record
            .target()
            .strip_prefix("ferrocoded::")
            .unwrap_or(record.target());
        let mut level = record.level();
        if ordinary_answer(record) {
            // The folder's own code has already said what happened, in words.
            if log::max_level() < LevelFilter::Debug {
                return;
            }
            level = Level::Debug;
        }
        let level = match level {
            Level::Error => "ERROR",
            Level::Warn => "WARN ",
            Level::Info => "INFO ",
            Level::Debug => "DEBUG",
            Level::Trace => "TRACE",
        };
        let mut err = std::io::stderr().lock();
        let _ = writeln!(
            err,
            "[{:>9.3}s] {level} {target:<8} {}",
            uptime(),
            record.args()
        );
        drop(err);
        if record.level() <= Level::Debug && record.target().starts_with("ferrocoded") {
            if let Some(forward) = FORWARD.get() {
                // Fails only when no editor is connected, which is fine.
                let _ = forward.send(ferrocode_core::protocol::ServerMsg::Log {
                    level: record.level().as_str().to_lowercase(),
                    target: target.to_string(),
                    message: record.args().to_string(),
                });
            }
        }
    }

    fn flush(&self) {}
}

/// True for what the file-serving library reports as an error although it
/// is an everyday answer to a program: "no such file", "that file is gone",
/// "it exists already". A build asks such questions all the time.
fn ordinary_answer(record: &Record) -> bool {
    if !record.target().starts_with("nfsserve") || record.level() != Level::Error {
        return false;
    }
    let message = record.args().to_string();
    [
        "NFS3ERR_STALE",
        "NFS3ERR_NOENT",
        "NFS3ERR_EXIST",
        "NFS3ERR_NOTEMPTY",
        "NFS3ERR_NOTDIR",
        "NFS3ERR_ISDIR",
    ]
    .iter()
    .any(|answer| message.trim_end().ends_with(answer))
        || message == "Directory does not exist"
        || message == "Cannot stat directory"
}

pub fn parse_level(name: &str) -> Result<LevelFilter, String> {
    match name {
        "error" => Ok(LevelFilter::Error),
        "warn" => Ok(LevelFilter::Warn),
        "info" => Ok(LevelFilter::Info),
        "debug" => Ok(LevelFilter::Debug),
        "trace" => Ok(LevelFilter::Trace),
        other => Err(format!(
            "unknown log level \"{other}\" (use error, warn, info, debug or trace)"
        )),
    }
}

pub fn init(level: LevelFilter) {
    uptime();
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(level);
}
