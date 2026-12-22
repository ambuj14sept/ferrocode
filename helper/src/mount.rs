//! Serving a folder on a local port and attaching it to a path on this
//! machine, and detaching it again.

use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use nfsserve::tcp::{NFSTcp, NFSTcpListener};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::fs::RepoFs;

pub fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0u8; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|e| format!("could not read random bytes: {e}"))?;
    Ok(bytes)
}

/// Random bytes as lowercase hex, for secrets.
pub fn random_hex<const N: usize>() -> Result<String, String> {
    Ok(random_bytes::<N>()?
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// True if something is mounted at `path`.
pub fn is_mount_point(path: &Path) -> bool {
    let (Ok(here), Some(Ok(above))) = (
        std::fs::metadata(path),
        path.parent().map(std::fs::metadata),
    ) else {
        return false;
    };
    here.dev() != above.dev()
}

async fn run(program: &str, args: &[&str]) -> Result<(), String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .await
        .map_err(|e| format!("could not run {program}: {e}"))?;
    log::debug!("{program} {} → {}", args.join(" "), output.status);
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{program} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// Mounts the helper's own server (on `port`, export `export`) at `folder`.
async fn mount(port: u16, export: &str, folder: &Path, attr_cache_secs: u32) -> Result<(), String> {
    let folder = folder.to_string_lossy();
    let source = format!("127.0.0.1:{export}");
    let common = format!(
        "vers=3,tcp,rsize=1048576,wsize=1048576,actimeo={attr_cache_secs},port={port},mountport={port}"
    );
    if cfg!(target_os = "macos") {
        // nobrowse: keep the folder out of Finder's sidebar and off the desktop.
        let options = format!("{common},nolocks,nobrowse");
        run("/sbin/mount_nfs", &["-o", &options, &source, &folder]).await
    } else {
        let options = format!("{common},nolock,noacl");
        run("mount", &["-t", "nfs", "-o", &options, &source, &folder])
            .await
            .map_err(|e| format!("{e} (on Linux, mounting needs root)"))
    }
}

pub async fn unmount(folder: &Path) -> Result<(), String> {
    let path = folder.to_string_lossy();
    let program = if cfg!(target_os = "macos") {
        "/sbin/umount"
    } else {
        "umount"
    };
    // Whatever was working in the folder may still be on its way out of it
    // (the shell that was just told to end, a program finishing a write).
    let mut refusal = String::new();
    for attempt in 0..6 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        match run(program, &[&path]).await {
            Ok(()) => return Ok(()),
            Err(error) => {
                let busy = error.to_lowercase().contains("busy");
                refusal = error;
                if !busy {
                    break;
                }
            }
        }
    }
    if cfg!(target_os = "macos") {
        log::warn!("{refusal}; forcing the unmount");
        run("/usr/sbin/diskutil", &["unmount", "force", &path]).await
    } else {
        Err(refusal)
    }
}

/// Makes `folder` ready to be mounted on: it exists, nothing stale is
/// mounted there and it is empty. Returns its real path and who owns it.
pub async fn prepare_folder(folder: &Path) -> Result<(PathBuf, (u32, u32)), String> {
    std::fs::create_dir_all(folder)
        .map_err(|e| format!("could not create {}: {e}", folder.display()))?;
    let real = folder
        .canonicalize()
        .map_err(|e| format!("could not resolve {}: {e}", folder.display()))?;
    if is_mount_point(&real) {
        log::warn!(
            "{} is still mounted from an earlier run; unmounting it",
            real.display()
        );
        unmount(&real).await?;
    }
    if std::fs::read_dir(&real)
        .map_err(|e| e.to_string())?
        .next()
        .is_some()
    {
        return Err(format!(
            "{} is not empty; mount onto an empty folder",
            real.display()
        ));
    }
    let owner = std::fs::metadata(&real)
        .map(|meta| (meta.uid(), meta.gid()))
        .map_err(|e| e.to_string())?;
    Ok((real, owner))
}

/// A folder that is being served and is mounted.
pub struct Mounted {
    pub folder: PathBuf,
    pub port: u16,
    server: JoinHandle<()>,
}

/// Starts serving `fs` on a random local port and mounts it at `folder`.
///
/// The receiver yields `false` when the system detaches from the server,
/// which is what an unmount from outside the helper looks like.
pub async fn serve_and_mount(
    fs: RepoFs,
    folder: &Path,
    attr_cache_secs: u32,
) -> Result<(Mounted, mpsc::Receiver<bool>), String> {
    // The export name doubles as a password for mounting.
    let export = random_hex::<16>()?;
    let mut listener = NFSTcpListener::bind("127.0.0.1:0", fs)
        .await
        .map_err(|e| format!("could not open a local port: {e}"))?;
    listener.with_export_name(&export);
    let port = listener.get_listen_port();
    let (signal_tx, signals) = mpsc::channel(8);
    listener.set_mount_listener(signal_tx);
    let server = tokio::spawn(async move {
        if let Err(error) = listener.handle_forever().await {
            log::error!("the folder server stopped: {error}");
        }
    });
    if let Err(error) = mount(port, &format!("/{export}"), folder, attr_cache_secs).await {
        server.abort();
        return Err(error);
    }
    Ok((
        Mounted {
            folder: folder.to_path_buf(),
            port,
            server,
        },
        signals,
    ))
}

impl Mounted {
    pub async fn unmount(self) -> Result<(), String> {
        let result = unmount(&self.folder).await;
        self.server.abort();
        result
    }

    /// Stops serving without unmounting, for when the folder was already
    /// unmounted from outside.
    pub fn stop(self) {
        self.server.abort();
    }
}
