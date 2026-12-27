//! A real shell on this machine, attached to a pseudo-terminal, and what it
//! printed, kept for whoever is showing it.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use tokio::sync::watch;

// ---- what the shell printed ------------------------------------------------------

/// What a shell printed: the most recent part of it, how much there has been
/// in all, and whether the shell has ended.
///
/// Nobody is sent the output as it is printed. Whoever shows the terminal
/// follows it at their own pace (see [`Follower`]), so a program that prints
/// without end costs this much memory and no more, however slowly it is read.
pub struct Output {
    state: Mutex<OutputState>,
    /// Counts changes, for followers waiting for more.
    changed: watch::Sender<u64>,
    keep: usize,
}

struct OutputState {
    recent: VecDeque<u8>,
    /// How many bytes were printed in all; `recent` is the end of that.
    printed: u64,
    /// Set once the shell has ended, to its exit code if it had one.
    ended: Option<Option<i32>>,
}

/// What a follower is to be shown next.
#[derive(Debug, Default, PartialEq)]
pub struct Step {
    pub bytes: Vec<u8>,
    /// Some output before `bytes` was never shown to this follower: it was
    /// printed faster than the follower took it and is no longer kept.
    pub skipped: bool,
    /// The shell has ended (with this exit code, if it had one) and `bytes`
    /// is the last of its output.
    pub ended: Option<Option<i32>>,
}

impl Output {
    /// Keeps the last `keep` bytes.
    pub fn new(keep: usize) -> Arc<Output> {
        Arc::new(Output {
            state: Mutex::new(OutputState {
                recent: VecDeque::new(),
                printed: 0,
                ended: None,
            }),
            changed: watch::channel(0).0,
            keep,
        })
    }

    pub fn push(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        {
            let mut state = self.state.lock().unwrap();
            state.printed += bytes.len() as u64;
            state.recent.extend(bytes);
            if state.recent.len() > self.keep {
                let excess = state.recent.len() - self.keep;
                state.recent.drain(..excess);
                // Start at a line rather than in the middle of one (or of a
                // colour code).
                if let Some(line_end) = state
                    .recent
                    .iter()
                    .take(4096)
                    .position(|&byte| byte == b'\n')
                {
                    state.recent.drain(..=line_end);
                }
            }
        }
        self.changed.send_modify(|count| *count += 1);
    }

    /// Records that the shell has ended. Only the first call counts.
    pub fn end(&self, code: Option<i32>) {
        {
            let mut state = self.state.lock().unwrap();
            if state.ended.is_some() {
                return;
            }
            state.ended = Some(code);
        }
        self.changed.send_modify(|count| *count += 1);
    }

    pub fn has_ended(&self) -> bool {
        self.state.lock().unwrap().ended.is_some()
    }

    /// Observe the end without copying output or needing an attached page.
    pub async fn wait_for_end(&self) {
        let mut changes = self.changed.subscribe();
        while !self.has_ended() {
            if changes.changed().await.is_err() {
                break;
            }
        }
    }

    /// Follows the output from the oldest part that is still kept.
    pub fn follow(self: &Arc<Self>) -> Follower {
        Follower {
            seen: self.changed.subscribe(),
            output: Arc::clone(self),
            shown: 0,
            first: true,
        }
    }
}

/// One reader of an [`Output`], with its own place in it.
pub struct Follower {
    output: Arc<Output>,
    seen: watch::Receiver<u64>,
    /// How much of everything printed this follower has been given.
    shown: u64,
    first: bool,
}

impl Follower {
    /// What there is to show right now, if anything.
    fn take(&mut self) -> Option<Step> {
        let state = self.output.state.lock().unwrap();
        let kept_from = state.printed - state.recent.len() as u64;
        // Starting with the recent part is not skipping; falling behind is.
        let skipped = self.shown < kept_from && !self.first;
        let from = self.shown.max(kept_from);
        let bytes: Vec<u8> = state
            .recent
            .iter()
            .skip((from - kept_from) as usize)
            .copied()
            .collect();
        if bytes.is_empty() && state.ended.is_none() {
            return None;
        }
        self.shown = state.printed;
        self.first = false;
        Some(Step {
            bytes,
            skipped,
            ended: state.ended,
        })
    }

    /// Waits until there is something to show. Once a step says the shell
    /// has ended there is nothing more to wait for.
    pub async fn next(&mut self) -> Step {
        loop {
            // Marked as seen before looking, so that a change made while
            // looking is not slept through.
            self.seen.borrow_and_update();
            if let Some(step) = self.take() {
                return step;
            }
            if self.seen.changed().await.is_err() {
                return Step {
                    ended: Some(None),
                    ..Step::default()
                };
            }
        }
    }
}

// ---- the shell ----------------------------------------------------------------------

pub struct Terminal {
    input: std::sync::mpsc::Sender<Vec<u8>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    /// Set once the shell has ended and the system has let go of its process
    /// id, which may belong to some other program from then on.
    gone: Arc<AtomicBool>,
    /// The shell's own process id and name, to tell a command running in
    /// the terminal (see [`Terminal::running_command`]).
    shell_pid: Option<u32>,
    shell_name: String,
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows: rows.max(1),
        cols: cols.max(1),
        pixel_width: 0,
        pixel_height: 0,
    }
}

impl Terminal {
    /// Starts the user's login shell in `cwd`. `set` is added to the
    /// environment the helper itself runs in and `unset` removed from it.
    /// What the shell prints, and its end, go to `output`. `number` only
    /// tells terminals apart in the log.
    pub fn spawn(
        number: u64,
        cwd: &Path,
        set: &[(String, String)],
        unset: &[&str],
        cols: u16,
        rows: u16,
        output: Arc<Output>,
    ) -> Result<Terminal, String> {
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|shell| Path::new(shell).exists())
            .unwrap_or_else(|| "/bin/sh".to_string());
        let pair = native_pty_system()
            .openpty(size(cols, rows))
            .map_err(|e| format!("could not open a terminal: {e}"))?;
        let mut command = CommandBuilder::new(&shell);
        command.arg("-l");
        command.cwd(cwd);
        for name in unset {
            command.env_remove(name);
        }
        for (name, value) in set {
            command.env(name, value);
        }
        let mut child = pair
            .slave
            .spawn_command(command)
            .map_err(|e| format!("could not start {shell}: {e}"))?;
        // Only the shell may hold the terminal's other end, so that reading
        // ends when the shell does.
        drop(pair.slave);
        let pid = child.process_id();
        let killer = child.clone_killer();
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("could not read from the terminal: {e}"))?;
        let mut writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("could not write to the terminal: {e}"))?;
        log::info!(
            "shell {number}: started {shell} (pid {}) in {} at {cols}×{rows}",
            pid.unwrap_or(0),
            cwd.display()
        );

        let total = Arc::new(AtomicU64::new(0));
        // Dropped by the reader when the terminal has nothing more to give.
        let (reading, read_done) = std::sync::mpsc::channel::<()>();
        std::thread::Builder::new()
            .name(format!("term-{number}-out"))
            .spawn({
                let (output, total) = (Arc::clone(&output), Arc::clone(&total));
                move || {
                    let _reading = reading;
                    let mut buffer = [0u8; 16 * 1024];
                    loop {
                        match reader.read(&mut buffer) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                total.fetch_add(n as u64, Ordering::Relaxed);
                                output.push(&buffer[..n]);
                            }
                        }
                    }
                }
            })
            .map_err(|e| format!("could not start the terminal reader: {e}"))?;

        let gone = Arc::new(AtomicBool::new(false));
        std::thread::Builder::new()
            .name(format!("term-{number}-wait"))
            .spawn({
                let gone = Arc::clone(&gone);
                move || {
                    let started = std::time::Instant::now();
                    let code = child.wait().ok().map(|status| status.exit_code() as i32);
                    gone.store(true, Ordering::SeqCst);
                    // The last thing the shell printed may still be on its
                    // way. A program it left running in the background can
                    // keep the terminal open for as long as it likes, and
                    // is not waited for.
                    let _ = read_done.recv_timeout(Duration::from_millis(300));
                    log::info!(
                        "shell {number}: ended with {} after {:.0}s ({} bytes of output)",
                        code.map_or("no exit code".to_string(), |code| format!(
                            "exit code {code}"
                        )),
                        started.elapsed().as_secs_f64(),
                        total.load(Ordering::Relaxed)
                    );
                    output.end(code);
                }
            })
            .map_err(|e| format!("could not start the terminal watcher: {e}"))?;

        let (input, typed) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::Builder::new()
            .name(format!("term-{number}-in"))
            .spawn(move || {
                while let Ok(bytes) = typed.recv() {
                    if writer
                        .write_all(&bytes)
                        .and_then(|()| writer.flush())
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|e| format!("could not start the terminal writer: {e}"))?;

        Ok(Terminal {
            input,
            master: Mutex::new(pair.master),
            killer: Mutex::new(killer),
            gone,
            shell_pid: pid,
            shell_name: basename(&shell),
        })
    }

    /// Sends what the user typed.
    pub fn input(&self, data: &[u8]) {
        let _ = self.input.send(data.to_vec());
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        if let Err(error) = self.master.lock().unwrap().resize(size(cols, rows)) {
            log::warn!("could not resize the terminal: {error}");
        }
    }

    /// Hangs up on the shell, which ends it and the programs it is running.
    pub fn kill(&self) {
        // Never once the shell is gone: the signal would go to whichever
        // program has been given its process id since.
        if !self.gone.load(Ordering::SeqCst) {
            let _ = self.killer.lock().unwrap().kill();
        }
    }

    /// The command running in this terminal, if one is: a child of the
    /// shell, or a program the shell has become (`exec`), named by its
    /// program. A command left running in the background counts too: it
    /// also ends when the shell does.
    pub fn running_command(&self) -> Option<String> {
        let pid = self.shell_pid?;
        if self.gone.load(Ordering::SeqCst) {
            return None;
        }
        let Some(processes) = process_list() else {
            // When ps is unavailable, the PTY can still report that another
            // process group owns the foreground. Ask before hanging it up.
            #[cfg(unix)]
            if self
                .master
                .lock()
                .unwrap()
                .process_group_leader()
                .is_some_and(|group| group > 0 && group as u32 != pid)
            {
                return Some("foreground command".into());
            }
            return None;
        };
        // The shell itself: if another program has taken its place, that
        // program is what is running.
        for (other, _, name) in &processes {
            if *other == pid {
                let name = basename(name);
                if name != self.shell_name {
                    return Some(name);
                }
            }
        }
        // Otherwise, whatever the shell is running as a child.
        processes
            .iter()
            .find(|(_, parent, _)| *parent == pid)
            .map(|(_, _, name)| basename(name))
    }
}

/// The last part of a program's path: its name.
fn basename(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

/// Every process on the machine as `(id, parent id, program)`. Shells and
/// programs come and go between calls; what is gone is simply not in the
/// list any more.
fn process_list() -> Option<Vec<(u32, u32, String)>> {
    let output = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,comm="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    Some(
        text.lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let pid = fields.next()?.parse().ok()?;
                let parent = fields.next()?.parse().ok()?;
                let program = fields.next()?.to_string();
                Some((pid, parent, program))
            })
            .collect(),
    )
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(step: &Step) -> String {
        String::from_utf8_lossy(&step.bytes).into_owned()
    }

    #[tokio::test]
    async fn a_follower_is_shown_everything_once_and_then_the_end() {
        let output = Output::new(1024);
        output.push(b"welcome\r\n");
        let mut follower = output.follow();
        assert_eq!(text(&follower.next().await), "welcome\r\n");

        // Nothing new: it waits, and wakes when something is printed.
        let waiting = tokio::spawn(async move {
            let step = follower.next().await;
            (step, follower)
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiting.is_finished());
        output.push(b"one ");
        let (step, mut follower) = waiting.await.unwrap();
        assert_eq!(
            (text(&step), step.skipped, step.ended),
            ("one ".to_string(), false, None)
        );

        // Several pieces printed before it looks again arrive together.
        output.push(b"two ");
        output.push(b"three");
        output.end(Some(3));
        output.end(Some(99)); // only the first end counts
        let step = follower.next().await;
        assert_eq!(
            (text(&step), step.skipped, step.ended),
            ("two three".to_string(), false, Some(Some(3)))
        );
        assert!(output.has_ended());
    }

    #[tokio::test]
    async fn a_slow_follower_skips_ahead_and_memory_stays_bounded() {
        let output = Output::new(64);
        let mut early = output.follow();
        output.push(b"first line\n");
        assert_eq!(text(&early.next().await), "first line\n");

        // Far more than is kept, printed while nobody takes it.
        for number in 0..1000 {
            output.push(format!("line {number}\n").as_bytes());
        }
        assert!(output.state.lock().unwrap().recent.len() <= 64);

        // The follower that was there is told it missed some, and continues
        // at the start of a line.
        let step = early.next().await;
        assert!(step.skipped);
        let shown = text(&step);
        assert!(
            shown.starts_with("line 99") && shown.ends_with("line 999\n"),
            "{shown:?}"
        );

        // One that starts now simply begins with the recent part.
        let mut late = output.follow();
        let step = late.next().await;
        assert!(!step.skipped);
        assert_eq!(text(&step), shown);

        // Both are up to date again.
        output.push(b"more\n");
        assert_eq!(early.next().await, late.next().await);
    }

    #[tokio::test]
    async fn killing_a_busy_terminal_really_ends_its_shell() {
        let output = Output::new(4096);
        let shell = Terminal::spawn(
            100,
            &std::env::temp_dir(),
            &[],
            &[],
            80,
            24,
            Arc::clone(&output),
        )
        .unwrap();
        shell.input(b"sleep 15\n");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let command = shell.running_command();
                if matches!(command.as_deref(), Some("sleep" | "foreground command")) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("a foreground job must trigger the busy warning");
        shell.kill();
        // Only the child watcher marks this output as ended. This verifies
        // the process actually stopped, independent of the editor's view.
        tokio::time::timeout(Duration::from_secs(5), output.wait_for_end())
            .await
            .expect("the shell should exit before the sleep finishes");
        assert!(shell.gone.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_command_running_in_the_terminal_is_named() {
        let dir = std::env::temp_dir().join(format!("ferrocode-term-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let output = Output::new(4096);
        let terminal = Terminal::spawn(99, &dir, &[], &[], 80, 24, Arc::clone(&output)).unwrap();

        // Wait for the shell to show itself: its prompt (whatever it looks
        // like) is the first thing it prints, and it comes with readiness.
        let mut follower = output.follow();
        let step = follower.next().await;
        let screen = String::from_utf8_lossy(&step.bytes).into_owned();
        assert!(step.ended.is_none(), "the shell ended at once: {screen:?}");

        // The shell starts out running nothing.
        let mut idle = false;
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(100));
            if terminal.running_command().is_none() {
                idle = true;
                break;
            }
        }
        assert!(idle, "a fresh shell runs no command: {screen:?}");

        // A command that runs a while is named after its program.
        terminal.input(b"sleep 5\n");
        let mut named = None;
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(100));
            if let Some(command) = terminal.running_command() {
                named = Some(command);
                break;
            }
        }
        assert_eq!(
            named.as_deref(),
            Some("sleep"),
            "the shell printed: {screen:?}"
        );

        // Once the shell is gone, nothing is running in it any more.
        terminal.kill();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !output.has_ended() {
            assert!(std::time::Instant::now() < deadline, "the shell ended");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(terminal.running_command(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
