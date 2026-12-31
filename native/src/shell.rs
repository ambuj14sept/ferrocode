//! Which shell a terminal runs: the user's own login shell on macOS and
//! Linux, with safe fallbacks; PowerShell on Windows, falling back to cmd.
//! The arguments fit the shell in question — a Unix login flag never
//! reaches Windows.

use std::path::PathBuf;

/// A shell, and how to start it.
#[derive(Debug, Clone)]
pub struct Shell {
    pub program: PathBuf,
    /// How the shell wants to be started in a terminal. Empty where the
    /// shell has nothing to say for itself (cmd).
    pub args: Vec<String>,
}

impl Shell {
    /// The shell to run in a terminal on this machine.
    pub fn pick() -> Result<Shell, String> {
        pick()
    }

    /// The last part of the shell's path: its name, in logs and to tell it
    /// from a program that replaced it.
    pub fn name(&self) -> String {
        self.program
            .to_string_lossy()
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_string()
    }
}

#[cfg(unix)]
fn pick() -> Result<Shell, String> {
    // The user's shell if it names a file, else what this system usually
    // runs, else /bin/sh, which is always there.
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(shell) = std::env::var_os("SHELL") {
        if !shell.is_empty() {
            candidates.push(PathBuf::from(shell));
        }
    }
    if cfg!(target_os = "macos") {
        candidates.push(PathBuf::from("/bin/zsh"));
    }
    candidates.push(PathBuf::from("/bin/bash"));
    candidates.push(PathBuf::from("/bin/sh"));
    let program = candidates
        .into_iter()
        .find(|program| program.is_file())
        .ok_or_else(|| {
            "no shell to run: tried $SHELL, /bin/zsh, /bin/bash and /bin/sh".to_string()
        })?;
    // A login shell, as a terminal expects: it reads the user's profile,
    // so the shell behaves like the user's own terminal.
    Ok(Shell {
        program,
        args: vec!["-l".to_string()],
    })
}

#[cfg(windows)]
fn pick() -> Result<Shell, String> {
    // PowerShell 7 where it is installed, else the Windows PowerShell that
    // is always there, else cmd. No Unix flags: these shells have none.
    let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
    let system_root = std::env::var_os("SystemRoot").map(PathBuf::from);
    let no_logo = || vec!["-NoLogo".to_string()];
    let mut candidates: Vec<(PathBuf, Vec<String>)> = Vec::new();
    if let Some(found) = on_path("pwsh.exe") {
        candidates.push((found, no_logo()));
    }
    if let Some(base) = &program_files {
        candidates.push((base.join(r"PowerShell\7\pwsh.exe"), no_logo()));
    }
    if let Some(found) = on_path("powershell.exe") {
        candidates.push((found, no_logo()));
    }
    if let Some(base) = &system_root {
        candidates.push((
            base.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
            no_logo(),
        ));
    }
    if let Some(base) = &system_root {
        candidates.push((base.join(r"System32\cmd.exe"), Vec::new()));
    }
    candidates
        .into_iter()
        .find(|(program, _)| program.is_file())
        .map(|(program, args)| Shell { program, args })
        .ok_or_else(|| "no shell to run: tried pwsh, powershell and cmd".to_string())
}

/// Looks for `program` on PATH the way Windows does: in every directory,
/// with every extension in PATHEXT.
#[cfg(windows)]
fn on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let extensions = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
    for dir in path.to_string_lossy().split(';') {
        if dir.is_empty() {
            continue;
        }
        let direct = PathBuf::from(dir).join(program);
        if direct.is_file() {
            return Some(direct);
        }
        for extension in extensions.split(';') {
            let with = PathBuf::from(dir).join(format!("{program}{extension}"));
            if with.is_file() {
                return Some(with);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_is_found_and_named() {
        let shell = Shell::pick().expect("some shell is always installed");
        assert!(shell.program.is_file(), "{}", shell.program.display());
        // A name worth showing: the program's own, without path or
        // extension fuss.
        let name = shell.name();
        assert!(!name.is_empty() && !name.contains('/') && !name.contains('\\'));
    }

    #[cfg(unix)]
    #[test]
    fn unix_shells_run_as_login_shells() {
        let shell = Shell::pick().unwrap();
        assert_eq!(shell.args, ["-l"], "the terminal runs a login shell");
    }

    #[cfg(windows)]
    #[test]
    fn windows_shells_get_no_unix_flags() {
        let shell = Shell::pick().unwrap();
        assert!(
            !shell.args.iter().any(|arg| arg == "-l"),
            "no Unix login flag reaches Windows"
        );
    }
}
