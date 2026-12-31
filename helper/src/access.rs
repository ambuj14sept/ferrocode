//! Whether this machine lets the helper, and so the commands in its
//! terminal, read the folders it mounts, and how to say so when it does
//! not.
//!
//! macOS decides what a program may read by the application it was started
//! from, and it counts a mounted repository as a network volume. A helper
//! started from an application that is not allowed "Network Volumes" mounts
//! the folder without trouble; after that every read in it fails with
//! "Operation not permitted", and nothing says why.

use std::path::Path;

use tokio::sync::oneshot;

use crate::backend::GIT_POINTER;

/// "Operation not permitted" (`EPERM`). The folder server never answers a
/// read with it, so a read that fails this way was refused by the machine.
const NOT_PERMITTED: i32 = 1;

/// What reading in a mounted folder from this program came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reading {
    Allowed,
    /// The machine refused: every command in the terminal will be refused
    /// the same way.
    Refused,
    /// It failed for another reason, given in words.
    Failed(String),
}

fn outcome(result: std::io::Result<()>) -> Reading {
    match result {
        Ok(()) => Reading::Allowed,
        Err(error) if error.raw_os_error() == Some(NOT_PERMITTED) => Reading::Refused,
        Err(error) => Reading::Failed(error.to_string()),
    }
}

/// Lists the folder and reads the one file in it that is never downloaded.
fn read_some(folder: &Path) -> std::io::Result<()> {
    if let Some(entry) = std::fs::read_dir(folder)?.next() {
        entry?;
    }
    let pointer = folder.join(GIT_POINTER);
    // A plain working directory keeps its git as a directory; the
    // on-demand folder keeps it as a file pointing elsewhere.
    if pointer.is_dir() {
        return std::fs::read_dir(pointer).map(|_| ());
    }
    match std::fs::read(pointer) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Reads in `folder` the way a command in the terminal would, on a thread of
/// its own, and hands over what came of it.
///
/// The answer can take as long as a person takes to answer a question from
/// the system ("… would like to access files on a network volume"), so
/// nothing that has other work to do should wait for it without a limit.
pub fn try_reading(folder: &Path) -> oneshot::Receiver<Reading> {
    let (answer, outcome_of_it) = oneshot::channel();
    let folder = folder.to_path_buf();
    let started = std::thread::Builder::new()
        .name("folder-check".to_string())
        .spawn(move || {
            let _ = answer.send(outcome(read_some(&folder)));
        });
    if let Err(error) = started {
        // The sender went with the thread that never ran; whoever waits is
        // told that the check did not finish.
        log::warn!("could not start a thread to check the folder: {error}");
    }
    outcome_of_it
}

/// The application an executable belongs to, by the name it has in Finder:
/// `Visual Studio Code` for anything inside `Visual Studio Code.app`.
fn app_of(executable: &str) -> Option<&str> {
    executable
        .split('/')
        .find_map(|part| part.strip_suffix(".app").filter(|name| !name.is_empty()))
}

/// The application this program was started from: the nearest process above
/// it that is part of one. That is whose privacy settings apply to this
/// program and to everything it starts. `None` when there is none (started
/// at login, over ssh) or on a system without applications of this kind.
pub fn started_from() -> Option<String> {
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
    #[cfg(target_os = "macos")]
    {
        let mut pid = std::os::unix::process::parent_id();
        for _ in 0..16 {
            if pid <= 1 {
                return None;
            }
            let output = std::process::Command::new("/bin/ps")
                .args(["-o", "ppid=,comm=", "-p", &pid.to_string()])
                .output()
                .ok()?;
            let line = String::from_utf8_lossy(&output.stdout);
            let (parent, executable) = line.trim().split_once(char::is_whitespace)?;
            if let Some(app) = app_of(executable.trim()) {
                return Some(app.to_string());
            }
            pid = parent.parse().ok()?;
        }
        None
    }
}

/// What to tell people when reading was refused.
pub struct Refusal {
    /// For the log and for the editor: one paragraph.
    pub summary: String,
    /// For the terminal: the same in short lines, coloured.
    pub terminal: String,
}

/// Says that reading `folder` was refused, and what to do about it. `app` is
/// the application the helper was started from, if that is known.
pub fn refusal(app: Option<&str>, folder: &Path) -> Refusal {
    if !cfg!(target_os = "macos") {
        let summary = format!(
            "this machine is not letting the helper's programs read {} (\"Operation not \
             permitted\"), so commands in the terminal fail the same way",
            folder.display()
        );
        let terminal = "\r\n\x1b[33mThis machine is not letting the helper's programs read this \
                        folder,\r\nso commands here fail with \"Operation not permitted\".\x1b[0m\r\n"
            .to_string();
        return Refusal { summary, terminal };
    }
    let who = match app {
        Some(app) => format!("programs started from {app}"),
        None => "the helper's programs".to_string(),
    };
    let entry = app.unwrap_or("the app the helper was started from");
    let after = match app {
        Some(app) => format!("if it still fails, quit {app} and open it again"),
        None => "if it still fails, restart the helper".to_string(),
    };
    let setting = format!(
        "System Settings → Privacy & Security → Files & Folders → {entry} → Network Volumes"
    );
    Refusal {
        summary: format!(
            "macOS is not letting {who} read {}, which it counts as a network volume, so \
             commands in the terminal fail with \"Operation not permitted\". To allow it: \
             {setting}. Then run the command again ({after}).",
            folder.display()
        ),
        terminal: format!(
            "\r\n\x1b[33mmacOS is not letting {who} read this folder,\r\n\
             so commands here fail with \"Operation not permitted\". To allow it:\r\n  \
             {setting}\r\n\
             Then run the command again ({after}).\x1b[0m\r\n"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_by_the_machine_is_told_from_other_failures() {
        assert_eq!(outcome(Ok(())), Reading::Allowed);
        assert_eq!(
            outcome(Err(std::io::Error::from_raw_os_error(NOT_PERMITTED))),
            Reading::Refused
        );
        // "Permission denied" is what the folder server itself answers when
        // a file may not be written; it is not the machine refusing.
        assert!(matches!(
            outcome(Err(std::io::Error::from_raw_os_error(13))),
            Reading::Failed(_)
        ));
        assert!(matches!(
            outcome(Err(std::io::Error::from_raw_os_error(5))),
            Reading::Failed(_)
        ));
    }

    #[tokio::test]
    async fn a_folder_that_can_be_read_is_reported_as_allowed() {
        let dir = std::env::temp_dir().join(format!("ferrocode-access-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Without the pointer file, and with it.
        assert_eq!(try_reading(&dir).await, Ok(Reading::Allowed));
        std::fs::write(dir.join(GIT_POINTER), "gitdir: /somewhere\n").unwrap();
        assert_eq!(try_reading(&dir).await, Ok(Reading::Allowed));
        std::fs::remove_dir_all(&dir).unwrap();
        // A folder that is not there is a failure, not a refusal.
        assert!(matches!(try_reading(&dir).await, Ok(Reading::Failed(_))));
    }

    #[test]
    fn the_application_is_the_outermost_one_the_executable_is_inside() {
        assert_eq!(
            app_of(
                "/Applications/Visual Studio Code.app/Contents/Frameworks/Code Helper.app/Contents/MacOS/Code Helper"
            ),
            Some("Visual Studio Code")
        );
        assert_eq!(
            app_of("/Applications/iTerm.app/Contents/MacOS/iTerm2"),
            Some("iTerm")
        );
        assert_eq!(
            app_of("/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal"),
            Some("Terminal")
        );
        assert_eq!(app_of("/bin/zsh"), None);
        assert_eq!(app_of("-zsh"), None);
        assert_eq!(app_of("/odd/.app/thing"), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_refusal_says_which_setting_allows_it() {
        let folder = Path::new("/Users/someone/ferrocode/site");
        let told = refusal(Some("Visual Studio Code"), folder);
        for text in [&told.summary, &told.terminal] {
            assert!(text.contains("programs started from Visual Studio Code"));
            assert!(text.contains(
                "Privacy & Security → Files & Folders → Visual Studio Code → Network Volumes"
            ));
            assert!(text.contains("Operation not permitted"));
        }
        assert!(told.summary.contains("/Users/someone/ferrocode/site"));
        // In the terminal: short lines, each ended the way a terminal wants.
        assert!(told.terminal.lines().all(|line| line.chars().count() < 110));
        assert!(!told.terminal.replace("\r\n", "").contains('\n'));

        let unknown = refusal(None, folder);
        assert!(unknown.summary.contains("the helper's programs"));
        assert!(unknown
            .summary
            .contains("Files & Folders → the app the helper was started from → Network Volumes"));
    }
}
