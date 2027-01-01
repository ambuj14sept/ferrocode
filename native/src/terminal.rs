//! A real shell on this machine, attached to a pseudo-terminal, and what it
//! printed, kept for whoever is showing it.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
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
    stop: std::sync::mpsc::SyncSender<()>,
    /// Set once the shell has ended and the system has let go of its process
    /// id, which may belong to some other program from then on.
    gone: Arc<AtomicBool>,
    /// The shell's own process id and name, to tell a command running in
    /// the terminal (see [`Terminal::running_command`]). Read on Unix
    /// only: that is where there is a way to look.
    #[cfg_attr(windows, allow(dead_code))]
    shell_pid: Option<u32>,
    #[cfg_attr(windows, allow(dead_code))]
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

// Each ConPTY gets its own non-inheritable job. Closing the last job
// handle cleans up the descendants of this shell, even on helper exit.
#[cfg(windows)]
fn shell_job(
    child: &dyn portable_pty::Child,
) -> std::io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    let process = child
        .as_raw_handle()
        .ok_or_else(|| std::io::Error::other("missing shell handle"))?;
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: create an unnamed job with default security and give ownership
    // to OwnedHandle exactly once. The child owns its live process handle
    // throughout the calls and the limits structure is the indicated size.
    unsafe {
        let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if raw.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(raw);
        if SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        ) == 0
            || AssignProcessToJobObject(raw, process) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(job)
    }
}

/// portable-pty creates ConPTY with INHERIT_CURSOR. A new shell can start
/// before a browser attaches, so answer its initial cursor query locally.
/// Keep later queries for xterm and never replay the handshake to followers.
#[cfg(any(windows, test))]
fn conpty_start(reader: &mut dyn Read, ready: std::sync::mpsc::Sender<bool>) -> Vec<u8> {
    const QUERY: &[u8] = b"\x1b[6n";
    let mut prefix = Vec::with_capacity(QUERY.len());
    for expected in QUERY {
        let mut byte = [0];
        if reader.read_exact(&mut byte).is_err() {
            break;
        }
        prefix.push(byte[0]);
        if byte[0] != *expected {
            break;
        }
    }
    let queried = prefix == QUERY;
    // If the writer has already stopped waiting, forward the query intact.
    if ready.send(queried).is_ok() && queried {
        prefix.clear();
    }
    prefix
}

#[cfg(any(windows, test))]
fn conpty_reply(
    writer: &mut dyn Write,
    ready: std::sync::mpsc::Receiver<bool>,
) -> std::io::Result<()> {
    // Some console versions start without a query. Never block input indefinitely.
    if let Ok(true) = ready.recv_timeout(Duration::from_secs(3)) {
        writer.write_all(b"\x1b[1;1R")?;
        writer.flush()?;
    }
    Ok(())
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
        let shell = crate::shell::Shell::pick()?;
        let pair = native_pty_system()
            .openpty(size(cols, rows))
            .map_err(|e| format!("could not open a terminal: {e}"))?;
        let mut command = CommandBuilder::new(&shell.program);
        for arg in &shell.args {
            command.arg(arg);
        }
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
            .map_err(|e| format!("could not start {}: {e}", shell.program.display()))?;
        // Only the shell may hold the terminal's other end, so that reading
        // ends when the shell does.
        drop(pair.slave);
        let pid = child.process_id();
        #[cfg(windows)]
        let job = shell_job(child.as_ref()).map_err(|error| {
            let _ = child.kill();
            let _ = child.wait();
            format!("could not create a private job for the terminal: {error}")
        })?;
        let (stop, stopping) = std::sync::mpsc::sync_channel(1);
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("could not read from the terminal: {e}"))?;
        let mut writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("could not write to the terminal: {e}"))?;
        log::info!(
            "shell {number}: started {} (pid {}) in {} at {cols}×{rows}",
            shell.program.display(),
            pid.unwrap_or(0),
            cwd.display()
        );

        let total = Arc::new(AtomicU64::new(0));
        // Dropped by the reader when the terminal has nothing more to give.
        let (reading, read_done) = std::sync::mpsc::channel::<()>();
        #[cfg(windows)]
        let (cursor, startup) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name(format!("term-{number}-out"))
            .spawn({
                let (output, total) = (Arc::clone(&output), Arc::clone(&total));
                move || {
                    let _reading = reading;
                    #[cfg(windows)]
                    {
                        let prefix = conpty_start(&mut reader, cursor);
                        if !prefix.is_empty() {
                            total.fetch_add(prefix.len() as u64, Ordering::Relaxed);
                            output.push(&prefix);
                        }
                    }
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
                    // Only this thread can reap or kill the child. The Unix
                    // Child::kill implementation also handles ignored SIGHUP.
                    let status = loop {
                        match child.try_wait() {
                            Ok(Some(status)) => break Ok(status),
                            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                                continue
                            }
                            Err(error) => break Err(error),
                            Ok(None) => {}
                        }
                        match stopping.recv_timeout(Duration::from_millis(100)) {
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                            Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                                if let Err(error) = child.kill() {
                                    log::warn!("shell {number}: could not stop the shell: {error}");
                                }
                                break child.wait();
                            }
                        }
                    };
                    #[cfg(windows)]
                    drop(job);
                    let code = status.ok().map(|status| status.exit_code() as i32);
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
                #[cfg(windows)]
                if conpty_reply(&mut writer, startup).is_err() {
                    return;
                }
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
            stop,
            gone,
            shell_pid: pid,
            shell_name: shell.name(),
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
        if !self.has_exited() {
            let _ = self.stop.try_send(());
        }
    }

    pub fn has_exited(&self) -> bool {
        self.gone.load(Ordering::SeqCst)
    }

    /// The command running in this terminal, if one is: a child of the
    /// shell, or a program the shell has become (`exec`), named by its
    /// program. A command left running in the background counts too: it
    /// also ends when the shell does.
    #[cfg(unix)]
    pub fn running_command(&self) -> Option<String> {
        let pid = self.shell_pid?;
        if self.gone.load(Ordering::SeqCst) {
            return None;
        }
        let Some(processes) = process_list() else {
            // When ps is unavailable, the PTY can still report that another
            // process group owns the foreground. Ask before hanging it up.
            if let Some(group) = self
                .master
                .lock()
                .unwrap()
                .process_group_leader()
                .filter(|group| *group > 0 && *group as u32 != pid)
            {
                #[cfg(target_os = "macos")]
                {
                    // Ask macOS about this PTY's foreground process only.
                    let mut buf = [0u8; 256];
                    // SAFETY: proc_name writes at most the supplied buffer size.
                    let n = unsafe {
                        libc::proc_name(group, buf.as_mut_ptr().cast(), buf.len() as u32)
                    };
                    if n > 0 {
                        return Some(
                            String::from_utf8_lossy(&buf[..n as usize])
                                .trim_end_matches('\0')
                                .into(),
                        );
                    }
                }
                #[cfg(not(target_os = "macos"))]
                let _ = group;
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

    /// On Windows, whether a command is running in the terminal is not
    /// known: there is no `ps` to walk, and the pseudo-terminal reports no
    /// foreground process group. This says nothing, which callers must
    /// not take for "no command is running" — the close flow asks first
    /// until there is a way to tell (with the standard-mode helper,
    /// milestone 2).
    #[cfg(windows)]
    pub fn running_command(&self) -> Option<String> {
        None
    }
}

/// The last part of a program's path: its name.
#[cfg_attr(windows, allow(dead_code))]
fn basename(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

/// Every process on the machine as `(id, parent id, program)`. Shells and
/// programs come and go between calls; what is gone is simply not in the
/// list any more.
#[cfg(unix)]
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

    #[test]
    fn conpty_answers_only_the_initial_cursor_request_before_queued_input() {
        for (mut stream, visible, reply) in [
            (
                &b"\x1b[6nprompt\x1b[6n"[..],
                &b"prompt\x1b[6n"[..],
                &b"\x1b[1;1R"[..],
            ),
            (b"\x1b[?25hprompt", b"\x1b[?25hprompt", b""),
            (b"prompt", b"prompt", b""),
            (b"\x1b[6", b"\x1b[6", b""),
        ] {
            let (cursor, startup) = std::sync::mpsc::channel();
            let mut forwarded = conpty_start(&mut stream, cursor);
            forwarded.extend_from_slice(stream);
            let mut input = Vec::new();
            conpty_reply(&mut input, startup).unwrap();
            input.extend_from_slice(b"pwd\r");
            assert_eq!(forwarded, visible);
            assert_eq!(input, [reply, b"pwd\r"].concat());
        }
    }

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

    #[cfg(unix)]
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

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_running_in_the_terminal_is_named() {
        let dir = std::env::temp_dir().join(format!("ferrocode-term-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let output = Output::new(4096);
        let terminal = Terminal::spawn(99, &dir, &[], &[], 80, 24, Arc::clone(&output)).unwrap();

        // Login profiles may print messages and launch other processes
        // before the prompt. Wait for our own command to finish first.
        let mut follower = output.follow();
        terminal.input(b"echo ready > ready.txt\n");
        wait_for_file(&dir.join("ready.txt"), "ready").await;
        let step = tokio::time::timeout(Duration::from_secs(5), follower.next())
            .await
            .expect("the shell shows itself");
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
            // A process between fork and exec can still be named after
            // the shell. Require the actual command within the same bound.
            named = terminal.running_command();
            if named.as_deref() == Some("sleep") {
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

    /// Milestone 1's first deliverable: a real shell works with nothing
    /// but a pseudo-terminal — no git, no helper server, no mounted
    /// folder — and it does on every platform. A unique marker is written,
    /// the working directory is read back, the terminal is resized, a
    /// child is interrupted with Ctrl+C, the shell is restarted and then
    /// killed. Every wait is bounded, and nothing is concluded from the
    /// echo of a typed command.
    #[tokio::test]
    async fn a_shell_works_without_git_helper_or_mounts() {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("ferrocode-shell-{}-{unique}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let spawn = |output: Arc<Output>| Terminal::spawn(unique, &dir, &[], &[], 80, 24, output);

        // ---- a shell runs, and where -----------------------------------
        let output = Output::new(64 * 1024);
        let shell = spawn(Arc::clone(&output)).expect("a shell starts");
        let mut follower = output.follow();
        let first = tokio::time::timeout(Duration::from_secs(10), follower.next())
            .await
            .expect("the shell shows itself")
            .ended;
        assert!(first.is_none(), "the shell ended at once");

        // A unique marker written to a file: the shell runs commands.
        type_line(&shell, &format!("echo marker-{unique} > one.txt"));
        wait_for_file(&dir.join("one.txt"), &format!("marker-{unique}")).await;

        // The working directory really is the temporary one. The command
        // that prints it (`pwd`, or `cd` on Windows) does not contain the
        // directory's unique name, so what comes back is not the echo.
        type_line(&shell, cwd_command());
        wait_for_text(
            &mut follower,
            &format!("ferrocode-shell-{}-{unique}", std::process::id()),
        )
        .await;

        // ---- resizing keeps it working ---------------------------------
        shell.resize(120, 40);
        // On Unix `stty size` reports the new size, and its own echo
        // cannot contain "40 120".
        if cfg!(unix) {
            type_line(&shell, "stty size");
            wait_for_text(&mut follower, "40 120").await;
        }
        type_line(&shell, &format!("echo resized-{unique} > two.txt"));
        wait_for_file(&dir.join("two.txt"), &format!("resized-{unique}")).await;

        // ---- Ctrl+C interrupts a child; the shell survives --------------
        #[cfg(windows)]
        {
            // The command echo cannot contain this prompt verbatim.
            let prompt = if shell.shell_name.eq_ignore_ascii_case("cmd.exe") {
                "prompt ferro-ready-42$G"
            } else {
                "function prompt { 'ferro-ready-' + (6*7) + '> ' }"
            };
            type_line(&shell, prompt);
            wait_for_text(&mut follower, "ferro-ready-42>").await;
        }
        type_line(&shell, long_child());
        #[cfg(unix)]
        wait_until_busy(&shell).await;
        #[cfg(windows)]
        wait_for_text(&mut follower, "TTL=").await;
        shell.input(b"\x03");
        // Windows flushes pending console input on Ctrl+C. Wait for the
        // shell to take input back from ping before typing the next command.
        #[cfg(windows)]
        wait_for_text(&mut follower, "ferro-ready-42>").await;
        type_line(&shell, &format!("echo interrupted-{unique} > three.txt"));
        wait_for_file(&dir.join("three.txt"), &format!("interrupted-{unique}")).await;

        // ---- Unicode passes through untouched ---------------------------
        // The marker keeps an ASCII tail, which every shell writes whatever
        // its codepage.
        type_line(
            &shell,
            &format!("echo \u{fc}n\u{ef}code-{unique} > four.txt"),
        );
        wait_for_file(&dir.join("four.txt"), &format!("code-{unique}")).await;

        // ---- `exit 7` ends the shell with that code ---------------------
        type_line(&shell, "exit 7");
        let code = loop {
            let step = tokio::time::timeout(Duration::from_secs(10), follower.next())
                .await
                .expect("the shell says something on its way out");
            if let Some(code) = step.ended {
                break code;
            }
        };
        assert_eq!(code, Some(7), "the shell left with exit code 7");

        // ---- restart: a fresh shell in the same place works -------------
        let output = Output::new(64 * 1024);
        let shell = spawn(Arc::clone(&output)).expect("a second shell starts");
        type_line(&shell, &format!("echo restarted-{unique} > five.txt"));
        wait_for_file(&dir.join("five.txt"), &format!("restarted-{unique}")).await;

        // ---- kill: the process really ends, child and all ---------------
        type_line(&shell, long_child());
        tokio::time::sleep(Duration::from_millis(1500)).await;
        shell.kill();
        tokio::time::timeout(Duration::from_secs(10), output.wait_for_end())
            .await
            .expect("killing ends the shell");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Types a line, as a person would.
    fn type_line(terminal: &Terminal, line: &str) {
        let end = if cfg!(windows) { "\r" } else { "\n" };
        terminal.input(format!("{line}{end}").as_bytes());
    }

    /// Waits, with a bound, until `path` holds `expected`.
    async fn wait_for_file(path: &Path, expected: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(bytes) = std::fs::read(path) {
                let text = if bytes.starts_with(&[0xff, 0xfe]) {
                    let units: Vec<_> = bytes[2..]
                        .chunks_exact(2)
                        .map(|u| u16::from_le_bytes([u[0], u[1]]))
                        .collect();
                    String::from_utf16_lossy(&units)
                } else {
                    String::from_utf8_lossy(&bytes).into_owned()
                };
                if text.contains(expected) {
                    return;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{} never held {expected:?}",
                path.display()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Waits, with a bound, until the terminal shows `expected` somewhere
    /// in what it prints.
    async fn wait_for_text(follower: &mut Follower, expected: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut seen = String::new();
        loop {
            let step = tokio::time::timeout_at(deadline, follower.next())
                .await
                .unwrap_or_else(|_| panic!("missing {expected:?} in terminal output {seen:?}"));
            seen.push_str(&text(&step));
            if seen.contains(expected) {
                return;
            }
            assert!(
                step.ended.is_none(),
                "shell exited before {expected:?}: {seen:?}"
            );
        }
    }

    /// Waits, with a bound, until the terminal reports a command running.
    #[cfg(unix)]
    async fn wait_until_busy(terminal: &Terminal) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if terminal.running_command().is_some() {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the child never started"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn cwd_command() -> &'static str {
        #[cfg(unix)]
        return "pwd";
        #[cfg(windows)]
        if crate::shell::Shell::pick()
            .unwrap()
            .name()
            .eq_ignore_ascii_case("cmd.exe")
        {
            "cd"
        } else {
            "(Get-Location).Path"
        }
    }

    /// A command that runs long enough to be interrupted, in this
    /// platform's shell.
    fn long_child() -> &'static str {
        if cfg!(unix) {
            "sleep 30"
        } else {
            "ping -n 30 127.0.0.1"
        }
    }
}
