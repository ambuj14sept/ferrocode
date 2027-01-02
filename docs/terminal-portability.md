# Terminal portability — milestone log

Running record of the work to make Ferrocode's native helper run on macOS,
Ubuntu and Windows, per `plan.md`. Each milestone notes what changed, what
was checked, what still fails and why, and the next step. A platform is
never called supported from a cross-compile alone.

## Milestone 0 — baseline (commit `0cc261a`)

The tree at handoff: the multi-repo helper sessions, one-tab-per-repo
arbitration, search, and the shared multi-terminal registry (protocol 3),
with `core/src/terminal_view.rs` in place. Nothing portable yet: the helper
builds only on macOS (Unix sockets, NFS mounting, `std::os::unix` calls, a
`$SHELL`/`/bin/sh` shell pick). No `desktop/`, no CI, no `docs/`.

Baseline commands, run on this machine (macOS, aarch64, Apple Silicon):

| Command | Result |
|---|---|
| `git status --short` | clean after commit `0cc261a` (only untracked `plan.md`) |
| `cargo test --locked -p ferrocode-core` | **56 passed**, 0 failed |
| `cargo test --locked -p ferrocode-helper --bin ferrocoded` | **45 passed, 5 failed** |
| `cargo test --locked -p ferrocode-helper --test serve` | blocked locally (see below) |
| `cargo check --locked -p ferrocode --target wasm32-unknown-unknown` | clean |
| `trunk build --release --locked` | success |

The 5 failing unit tests are `tests::mounted::*`. They are not portability
failures: this machine runs the tests from Visual Studio Code, and macOS's
privacy settings (TCC) deny processes it spawned reads of the NFS "network
volumes" the tests mount, so every read returns "Operation not permitted".
The helper reports exactly that. The same tests and the serve integration
suite pass when run from a plain Terminal (or after granting VS Code
Network Volumes access); they are macOS-only suites either way. This
sandbox cannot re-verify them — flagged as **pending user-side runs**, not
as code failures.

Tooling facts: `rustup` has only `aarch64-apple-darwin` and
`wasm32-unknown-unknown` installed; Linux and Windows targets will be added
for cross-checks. No `.github/workflows` exists yet.

Next: milestone 1 — the portable native core (per-OS shell selection, the
standalone shell test, Windows named-pipe IPC, cfg-gated platform choices,
and a CI matrix).

## Milestone 1 — the portable native core

**What changed.** The parts of the helper that can work the same on every
platform moved into a new crate, `ferrocode-native` (workspace member; the
root `cargo build` still builds only the browser app):

- `native/src/terminal.rs` — the terminal, moved from `helper/src/`, now
  starting the shell that `native/src/shell.rs` picks for the platform:
  the user's `$SHELL` (validated), then `/bin/zsh` on macOS, `/bin/bash`,
  `/bin/sh` on macOS and Linux — as a login shell (`-l`, Unix only); on
  Windows pwsh, then Windows PowerShell, then cmd, found on PATH with
  PATHEXT or in their usual places, with `-NoLogo` and never a Unix flag.
  `running_command` (the `ps` walk) stays Unix; on Windows it honestly
  reports nothing yet, so close flows must keep asking (milestone 2).
- `native/src/ipc.rs` — the helper's channel, moved from `helper/src/`:
  a 0600 Unix socket on macOS and Linux, and on Windows a named pipe whose
  DACL is replaced with owner-only access (the "owner rights" SID
  S-1-3-4), because pipes are otherwise readable by other local accounts
  and credential answers pass here. The pipe name is a hash of the socket
  path — short, no spaces, no length limit — so `ferro store` and
  `ferrocoded credential` keep working from paths with spaces.
- `native/src/random.rs` — random bytes via `getrandom` (was
  `/dev/urandom` inside `mount.rs`; `mount::random_hex` and friends remain
  as re-exports, so callers are unchanged).
- `.github/workflows/ci.yml` — the PR/push matrix: `web` (core tests, wasm
  check, trunk build), `native` (macOS, Ubuntu, Windows), `helper` (macOS,
  Ubuntu), `serve` (macOS). Actions pinned to exact commits, read-only
  permissions, no credentials of any kind.

The helper (`ferrocoded`) itself is unchanged in behavior and now depends
on the crate; its repository backend stays macOS/Unix-only until milestone
2 puts a standard backend behind it.

**First deliverable.** `a_shell_works_without_git_helper_or_mounts`
(`native/src/terminal.rs`): a real shell in a temporary directory with no
git, no helper server and no mounted folder — writes a unique marker,
reads the working directory back, resizes (Unix: `stty size` reports
"40 120"), interrupts a child with Ctrl+C and keeps the shell, passes
Unicode through, leaves with exit code 7, restarts, and is killed with a
child running. Every wait is bounded; nothing is concluded from a
command's own echo.

**Checks run (macOS, this machine).**

| Check | Result |
|---|---|
| `cargo test --locked -p ferrocode-native` | **8 passed**: the deliverable above, the IPC round-trip (from a path with spaces), shell picking, output following, busy-terminal kill, command naming |
| `cargo check -p ferrocode-native --target x86_64-unknown-linux-gnu` | clean |
| `cargo check -p ferrocode-native --target x86_64-pc-windows-msvc` | clean — the named-pipe and DACL code compiles |
| `cargo check -p ferrocode-helper` (macOS) | clean |
| `cargo test --locked -p ferrocode-helper --bin ferrocoded` | 41 passed, 5 failed — the same `tests::mounted::*` TCC failures as the baseline, unchanged |
| `cargo test --locked -p ferrocode-core` | 56 passed |
| `cargo check --locked -p ferrocode --target wasm32-unknown-unknown` + `trunk build --release --locked` | clean — the web app is untouched |

**Not proven here (pending).**

- Windows at *runtime*: everything Windows compiles, but no Windows
  machine is at hand. The CI `native` job runs the whole suite on
  `windows-latest` — the first push proves it.
- The helper on Linux: the local cross-check stops at `ring`'s C build
  (rustls needs a Linux cross-compiler this Mac does not have). The CI
  `helper` job on `ubuntu-latest` compiles and runs it natively.
- CI itself has never run (nothing pushed). Actions are pinned; the jobs
  carry no secrets.
- Git discovery from a GUI launch: deferred to milestone 2 — on macOS git
  is at `/usr/bin/git` (found even from Finder launches), and it starts to
  matter on Windows exactly when the standard backend runs git there.

**Next.** Milestone 2: extract the workspace operations behind a backend
trait, keep the macOS NFS backend on it, and add the standard
plain-Git-working-directory backend that Ubuntu and Windows will use.

## Milestone 2 — the standard working directory

**What is there now.** The repository-files layer is behind a trait, and
beside the macOS on-demand folder there is a second backend that needs
nothing but git: a plain working directory, every file present from the
start, in per-user application data.

- `helper/src/backend.rs` — `RepoBackend`: the operations the editor and
  the terminal need (open's parameters, edits, reverts, what a file is
  now, what git ignores, moving to a commit, closing), `Feeds` (what the
  folder says), and where a working directory lives:
  `<data_dir>/workspaces/<host_port>/<owner>/<repo>`. The port's `:` is
  written with an underscore — a `:` in the path stops cargo (and other
  tools) from working inside the folder.
- `helper/src/workspace.rs` — the NFS backend, unchanged behind the
  trait. macOS keeps it as the default.
- `helper/src/standard.rs` — the standard backend. `git fetch` of the
  commit the editor has, then `checkout -B` for a fresh folder or
  `reset --keep` for one that exists: the commit's files come in, local
  changes to untouched files stay, and a file changed on both sides is
  refused rather than silently overwritten. It is never made where
  something else lives (a directory that is not ours is refused; so is
  one holding a different remote), and a cancelled setup takes the
  half-made folder away again. A `notify` watcher tells the editor what
  commands change; the watch path is canonicalized first, because macOS
  reports events with the `/private` prefix that `/var` and `/tmp`
  stand for. Pushes from the terminal ask the helper for the GitHub
  token (`credential.helper = !'ferrocoded' credential`, as the on-demand
  folder has it). Build output stays in the folder, where the
  repository's ignore rules already cover it; the on-demand folder keeps
  redirecting it out of the mount.
- `--data-dir` says where the working directories live (default
  `~/Library/Application Support/ferrocode` on macOS, XDG data on
  Linux), made `0700`.
- Which backend: macOS tries the on-demand folder and falls back to a
  working directory when mounting fails; everywhere else goes straight
  to the working directory. `--standard-folders` (or the
  `FEROCODE_STANDARD_FOLDERS` environment variable) asks for working
  directories outright.
- `access::read_some` now reads a `.git` that is a directory (the
  standard layout) as well as the gitfile pointer the on-demand folder
  uses, so the readability check says "can be read" instead of failing.

**The pass condition, tested.** `e2e/standard.js` (npm run
test:standard) — the real app in headless Chrome, the real helper with
`--standard-folders`, and the git-backed GitHub stand-in — **23/23**:
every file is there from the start (one never opened in the editor reads
whole), cargo builds the project inside the working directory and the
binary runs from it, changes flow both ways between the editor and a
shell (the watcher), commit and push from the terminal get the token
from the helper after git is refused without it, the token is in neither
the terminal's environment nor any git setting nor the helper's log, the
editor follows the pushed commit, and the shell survives a reload.

**Unit tests.** Five new `tests::standard::*`, against local `file://`
remotes: the edit/state/revert flows, commits and remote-tracking moves
(the ref is moved directly — git's transport is not what is under test,
and this machine's endpoint monitor flags pushes to remotes it does not
know), reopening keeps local work, nothing is made where something else
lives, and a cancelled setup leaves nothing behind.

**Checks run (macOS, this machine).**

| Check | Result |
|---|---|
| `npm run test:standard` (e2e, after `cargo build -p ferrocode-helper` + `trunk serve`) | **23/23** — the pass condition above |
| `cargo test -p ferrocode-helper --bin ferrocoded` | 46 passed, 5 failed — the standard tests all pass; the 5 failures are the same `tests::mounted::*` TCC failures as the baseline |
| `cargo test -p ferrocode-core` | 56 passed |
| `cargo test -p ferrocode-native` | 8 passed |
| `cargo check -p ferrocode-helper` (macOS) | clean |

**Not proven here (pending).**

- The helper on Linux and Windows: the local Linux cross-check still
  stops at `ring`'s C build (no cross-compiler on this Mac), and there
  is no Windows machine at hand. The CI `helper` job (ubuntu) compiles
  and tests it natively; the `native` job covers the shared core on
  Windows.
- `e2e/standard.js` on Linux: it is written for it (`SHELL=/bin/sh`,
  no mount), but has only run on macOS so far. The CI `serve` job
  should run it.
- CI itself has never run (nothing pushed).
- One oddity, recorded as found: with the helper spawned from the e2e
  harness on this machine, `FEROCODE_STANDARD_FOLDERS` set in the
  spawn's environment did not reach the process (the kernel's view of
  its environment showed it; the process's own did not — never fully
  explained). The `--standard-folders` flag is the tested path; the
  environment variable remains as a secondary.

**Next.** Milestone 3: the Tauri desktop companion, pairing with the
same helper.

## Milestone 3 — the desktop companion

**What is there now.** A small Tauri 2 launcher in `desktop/` that runs
the helper as a sidecar and shows what it is doing — its own workspace,
so the repository's default build is untouched.

- The window is a local static page (nothing hosted is loaded into it):
  the helper's state, its own words, the addresses an editor pairs
  through, a reset of pairing, an opt-in start-at-login, and an honest
  quit. Closing the window hides it; the helper and its shells keep
  running.
- The sidecar is started from native code with fixed arguments
  (`serve`), watched, and restarted on request. A port conflict shows
  as the helper's own bind error with a way to start it again.
- The bundle registers `ferrocode://open` to show the window. Windows also
  accepts `ferrocode://open/`. Both forms reject command paths, query
  strings, fragments and extra launch arguments.
- A second launch focuses the first: two launches leave one companion
  and one helper. However the companion leaves — its Quit button, Cmd+Q,
  a logout — the helper it started goes with it (verified: an
  AppleScript quit left no processes).
- Quitting asks first while the helper runs, because it ends every
  shell it is running.
- Before the companion could bundle it, the helper itself had to become
  compilable where there is no NFS: `nfsserve` and the on-demand-folder
  modules (`mount`, `fs`, `workspace`, the mounted tests) are behind
  `#[cfg(unix)]`; the cache and data directories resolve `LOCALAPPDATA`
  on Windows; the `ferro` link beside the helper is a copy where
  symlinks need privileges; the pairing secret's permissions are set
  where the platform can say so. The shared types (`OpenParams`,
  `ReadAhead`, `LocalChange`, `IndexEntry`, `GIT_POINTER`) moved to the
  portable side (`backend.rs`, `gitstore.rs`) so the standard backend
  and its server compile anywhere.

**Packages, built and checked on this machine.**

| Package | Where | Checked |
|---|---|---|
| `Ferrocode.app` + `Ferrocode_0.1.0_aarch64.dmg` (4.6 MiB) | `desktop/target/release/bundle/` | `hdiutil verify` VALID; launched: one companion + one helper; second launch reuses both; deep links as above; quit leaves nothing |
| `Ferrocode.app` + `Ferrocode_0.1.0_x64.dmg` (4.7 MiB) | `desktop/target/x86_64-apple-darwin/release/bundle/` | built (sidecar cross-compiled for Intel); not launched — this machine is Apple Silicon |

Both are **unsigned test builds**: they are not notarized and must not
be handed out as production installers. (`desktop/package.json` has the
build steps; `node build-sidecar.js [triple…]` brings the helper in.)

**Checks run (macOS, this machine).**

| Check | Result |
|---|---|
| `npx tauri build` (aarch64 and x86_64) | both bundle the app and DMG |
| Launch / second launch / deep links / quit of the packaged app | one companion and one helper throughout; refused links change nothing; quit ends both |
| `cargo test -p ferrocode-helper` (after the cfg-gating) | 46 passed, 5 failed — the same TCC-blocked `mounted::` five as before, nothing new |
| `cargo test -p ferrocode-core` / `-p ferrocode-native` | 56 / 8 passed |
| `node e2e/standard.js` (after the cfg-gating) | 23/23 |

**Not proven here (pending).**

- The desktop CI job (macOS DMG, Ubuntu 22.04/24.04 DEB, Windows EXE;
  `desktop` job in `.github/workflows/ci.yml`) — CI has never run.
  Building the companion on Linux and Windows is also the helper's
  first native compile there.
- Ubuntu 26.04 LTS DEB: GitHub offers no runner image for it yet.
- Signing: macOS Developer ID and notarization, Windows signing, Linux
  package verification — none applied; the milestone-6 workflow writes
  them down instead.
- The window-close-preserves-shell flow and pairing a browser through
  the packaged companion: the code paths are the ones verified above,
  but the visual click-through is the owner's to confirm.

**Next.** Milestone 4: pairing browsers securely — approval codes
instead of a reusable secret, per-browser revocable access, and the
web-side connection states.

## 29 December 2026 — protocol 4 and distribution work

This entry supersedes the earlier milestone status. See [desktop setup, releases and the clean-machine checklist](releases.md) for commands and rollback. Base commit `0cc261a` plus the existing local work. The Git index remained unchanged throughout. No account, repository remote, tag or deployment was modified.

### Milestones 1–3

- `native/src/{terminal,shell,ipc}.rs` now compile the Windows tests without references to Unix functions. The Windows client and server derive the same pipe name. Every instance is created with owner-only access. The Windows shell test handles PowerShell location and UTF-16 output. On macOS the foreground task can be named from the PTY even when process listing is unavailable.
- `helper/src/{backend,artifacts,main,server,standard,sync}.rs` and `helper/src/tests.rs` now protect local history, reject unsupported filenames and case collisions, check nested links, recover from unavailable watchers using polling, and reconcile missed events. Standard folders use Git fast-forwards. Local-ahead or divergent history produces a conflict with the folder location. Staged work is preserved. The unpushed-commit reproducer now passes. Git path discovery, platform PATH handling, the Windows artifact ID generator and `FERROCODE_STANDARD_FOLDERS` were fixed.
- `desktop/src/main.rs` and `desktop/ui/` now use typed launch events, track a single child across restarts, show outstanding requests, list browser IDs, revoke individual browsers or all browsers, and request graceful shutdown before the exit fallback. `desktop/build-sidecar.js` preserves the Windows executable suffix. The NSIS installer is per-user.

### Milestone 4

- `core/src/protocol.rs`, `helper/src/pairing.rs` and `helper/src/server.rs` implement protocol 4, bounded pre-authentication frames, rate limits, a request-specific code with a 75-second timeout, and scoped one-use connection and download tickets. Revocation removes stored access and signals live streams. Reconnecting clients and the helper check HMAC proofs using Web Crypto and ring. Keep the helper's per-user data private. Paired credentials on the helper are filesystem-protected, not stored in an OS keychain.
- `src/helper.rs`, `src/state.rs`, `src/ui/`, `js/helper_bridge.js`, `style.css` and `index.html` provide connection states, manual recovery, local launch, installer choices, code entry, IndexedDB key persistence, per-project confirmation and authenticated artifact downloads. The local preview has no production download links. The editor asks before sending the repository's access token and edits. Cancel before fetching at that prompt or choose **Cancel setup** during preparation. Disconnecting cancels standard-mode Git network waits. A checkout already updating files is allowed to finish.
- `scripts/build-web.mjs` packages pinned editor libraries for the production origin. Direct Trunk development builds still require the CDN. Browser permission prompts and old helpers that cannot negotiate protocol 4 require a real browser check. An old helper without the new endpoint may appear unreachable.

### Milestone 5

Updated `helper/tests/serve.rs`, added `helper/tests/{approval.rs,common/mod.rs}`, and migrated `e2e/{terminal,standard,refused,smoke_github}.js` from reusable links. `e2e/{pair,shared,serve-local,browser-ci}.js` provide the new approval driver, two-profile tests, a local static server and platform selection. The Windows browser branch exercises PowerShell and shared terminal behavior. The longer build, edit and push sequence currently runs on Unix. A physical Windows machine is needed to check cmd fallback, job cleanup and those additional workflows.

| Local check | Result on Apple Silicon macOS |
| --- | --- |
| Core, native, helper, desktop unit tests | 56/56, 7/8, 52/57, 1/1. All six remaining failures were socket permission errors, including five mount tests and one IPC test. |
| Rust integration suites | 9 blocked by denied loopback binds before the connection tests could run. |
| Node tests | 3/3 with Web Crypto, browser API stand-ins and generated fixture signing keys. |
| WebAssembly and Trunk release | Passed. Development site preserved at `target/editor-test-v4/`. |
| Native test targets | `cargo check --locked --tests -p ferrocode-native --target x86_64-pc-windows-msvc` and the same command for `x86_64-unknown-linux-gnu` passed. No target binaries executed. |
| Full Linux and Windows helper cross-check | Blocked in ring by missing Linux cross-compiler and Windows C headers. Native CI jobs added. |
| Browser and packaged web | `npm ci --offline --ignore-scripts` passed for an isolated copy of the E2E dependencies. The local HTTP server was denied a loopback bind. npm registry access for packaged editor libraries was denied. No live browser matrix results. |
| Packages | Both Mac CPU builds compiled. Tauri CLI could not start its macOS file watcher. Cargo built the launchers with the custom protocol feature. Local app bundles used the prior bundle metadata and icon, new executable pairs and ad hoc signatures. No new DMGs, Windows EXEs or Ubuntu DEBs verified. |

Local Mac builds were made with `node desktop/build-sidecar.js aarch64-apple-darwin x86_64-apple-darwin`, `cargo build --locked --release --manifest-path desktop/Cargo.toml` and the same Cargo command with `--target x86_64-apple-darwin`. After extracting each ZIP, `codesign --verify --deep --strict`, architecture checks and the scheme registration check passed. These packages were not installed, launched, Developer ID signed or notarized.

- `desktop/target/test-v4/Ferrocode-test-aarch64.zip` • SHA-256 `f59dfff9e52d312abc32ef0a11cb33a5098b3ce12a7e9d6d9102e294be4af489`
- `desktop/target/test-v4/Ferrocode-test-x86_64.zip` • SHA-256 `b022794d3f7ac277b6349eaad5890c26ba6ead4d29a0b53ed5473bc60c213bee`

### Milestone 6

`.github/workflows/{ci,release,deploy}.yml` and `scripts/{release,build-web}.mjs` separate testing from signing and deployment. All three workflow YAML files parsed locally. `scripts/{bridge,release}.test.mjs` exercise the browser handshake, invalid helper proof, protocol mismatch, stable tags, wrong keys, altered files, missing files and a newer unrelated commit. No real deploy hook was called.

Next run the local browser suite on a machine that allows loopback, then exercise the packaged installers on clean systems. Configure the owner's origin and signing identities only after reviewing the workflows. The GitHub and Render jobs have not run. No public compatibility or release readiness is claimed.

## Local verification on 1 January 2027

Test machine was macOS 26.6.2 (25G83), Apple Silicon, Rust 1.99.0, Node 26.8.2 and Trunk 0.22.3. The following checks used the working tree over `0cc261a`. Prior package hashes above refer to earlier builds.

### Terminal, filesystem and pairing changes

- `native/src/terminal.rs` now lets the process waiter own termination and reaping. A separate Windows Job Object per shell cleans up its children on job closure. `helper/src/server.rs` waits for the shell to exit before acknowledging trash or restart, distinguishes forced and natural exits for every viewer, and reserves the listening port before modifying the CLI cache.
- `helper/src/backend.rs` normalizes hosts and ports. `helper/src/standard.rs` keeps new sync records in `.git/ferrocode` to avoid colliding with a sibling repository ending in `.state`. It keeps an existing ledger in place. Both native notifications and polling register the same canonical path they use to interpret events. The new edit test first reproduced a missed change under macOS's `/var` alias and passed with this fix.
- `helper/src/server/in_process.rs` drives the actual Axum handlers, WebSocket upgrades, pairing and download routes over memory streams. `helper/tests/common/wire.rs` shares the proof exchange with the network tests. `helper/src/pairing.rs` sends native notifications to a private test receiver in these fixtures. `helper/tests/approval.rs` also checks an occupied port on hosts that permit listening.
- The four in-memory tests cover expired approval and rejection of late codes, wrong versions and origins, invalid codes, one-use tickets, per-browser revocation, authenticated downloads, simultaneous first opens, multiple shells, real working directories, stale commands, output replay, busy cancellation, confirmed kill, surviving shells and branch confirmation. The Git fixture exercises two-way edits, commit and push to a disposable local origin, reconnect and preservation of unpublished work.
- `js/helper_bridge.js` validates the matching release, origin and installer path, supports an explicit local Mac preview and suppresses stale downloads after disconnect. `scripts/preview-mac.mjs` builds the previews from both current executable pairs and the app configuration. `e2e/serve-local.js --preview` serves the resulting editor and ZIPs on loopback. See [the preview instructions](releases.md#mac-download-preview).

### Results

| Check | Observed result |
| --- | --- |
| `cargo test --locked -p ferrocode-core` | 56 passed |
| `cargo test --locked -p ferrocode-native` | 7 passed. The Unix socket test could not bind. The five terminal tests passed three consecutive focused runs after making the command-name test wait for shell startup and exec. |
| `cargo test --locked -p ferrocode-helper --bin ferrocoded` | 58 passed, including all four in-memory tests. Five macOS mount tests could not open a local port. |
| `cargo test --locked -p ferrocode-helper --test approval --test serve --no-fail-fast` | All nine tests stopped at loopback binding with EPERM. The actual process-level handshake and occupied-port check remain pending. |
| `cargo test --release --manifest-path desktop/Cargo.toml --locked` | 1 passed for the launch scheme and rejection of additional URL data. |
| `node --test scripts/*.test.mjs` | 5 passed using browser stand-ins and signed fixture releases. Zero live deploy calls. |
| `cargo check --locked -p ferrocode --target wasm32-unknown-unknown` and `trunk build --release --locked --dist target/editor-preview` | Passed. Node validated the built WASM module. The bundled bridge matched its source. |
| `cargo check --locked --tests -p ferrocode-native --target x86_64-pc-windows-msvc` and `--target x86_64-unknown-linux-gnu` | Both passed. No Windows or Linux binary ran. Full helper checks stopped in ring because Windows C headers and the Linux cross-compiler are absent. |
| `node scripts/build-web.mjs --test` and `node e2e/browser-ci.js` | npm registry access was denied and the local cache lacked the pinned dependencies. Both the browser suite and preview server were denied local sockets. Chrome also exited on startup. No browser or HTTPS result claimed. |

For a focused rerun use `cargo test --locked -p ferrocode-helper --bin ferrocoded in_process`. Full test commands and the [device checklist](releases.md#clean-machine-acceptance-checklist) remain in the release guide. CI retains the network and platform tests.

### Packages and release status

Tauri CLI file watching and disk-image creation were blocked on this host. The local Mac preview uses Cargo, ad hoc signing and ZIP packaging. Each extracted bundle is checked with `codesign --verify --deep --strict`, `lipo -verify_arch` for both executables and `plutil` for the scheme. Neither Mac application was installed or launched. Windows EXE, Ubuntu DEB, Mac DMG, signing, notarization, public hosting and the real browser matrix remain pending. GitHub and Render were left inactive. See [release and rollback](releases.md#release-and-rollback).

Local preview v0.1.0 built with `node scripts/preview-mac.mjs`. The size and digest of each ZIP matched the generated manifest. Rebuilding can change ZIP timestamps and digests.

| File | SHA-256 |
| --- | --- |
| `target/editor-preview/installers/Ferrocode-preview-arm64.zip` | `45de53a142f4304e59c209e4cfbb5170bb4a5325d07760e85420cad8b85a9ae6` |
| `target/editor-preview/installers/Ferrocode-preview-x64.zip` | `91ddb329b8db66aa30272a65d9eeb8e1b7e5bc5f36f4ac3dd91b82455c772d39` |

## Follow-up to [Actions run 53048212964](https://github.com/ambuj14sept/ferrocode/actions/runs/53048212964)

The push at `ee9cf1f` passed 13 jobs and failed 14. All six desktop packages built. The Mac and Windows browser jobs stopped before opening a browser. All three Ubuntu Firefox jobs passed 27 of 28 checks, then reported a WebAssembly callback error.

- `native/src/terminal.rs` answers ConPTY's initial cursor request before sending queued input. The test checks that later requests still reach the terminal.
- `helper/src/server.rs` keeps the helper running if the OS cannot register Ctrl+C. The Windows approval test exercises a console-less sidecar. The installed launcher check in `scripts/installed-helper.mjs` invokes the system URI handler from the installation directory and reports early exits. Both launches must still reach one live helper.
- `.github/workflows/ci.yml` and `scripts/preview-mac.mjs` pass the executable to lipo before the architecture list. The serve fixtures send the requested commit's tree, check the initial Git head and compare the shell directory with the folder returned by the helper.
- Mounted searches use the live filesystem through `helper/src/{backend,workspace,fs,server}.rs` so that directory caching cannot hide new edits. Initial base file times precede Git's index, including on a fresh commit. Standard folders still use the disk walker.
- `js/{helper,tabs}_bridge.js` serializes nested message delivery and ignores late lock aborts after release. The two-profile browser suite records the failing stage and stack. The Firefox and Windows launch logs from the original run did not establish the exact causes, so these fixes need confirmation on hosted runners.

Local verification passed 56 core, 59 helper, 8 native, 1 desktop and 7 JavaScript tests. The release web build, WASM check, native test compilation for Linux and Windows, workflow YAML and Bash checks passed. The revised lipo command verified both executables in existing Intel and Apple Silicon builds.

The sandbox refused socket creation for five mount tests, eight serve tests, one approval test, one IPC test and the browser harness. Full helper cross-checks stopped in ring because Windows headers and the Linux cross-compiler were unavailable. Push a new commit to a test-enabled branch for the full matrix. Re-running the old run would test the old source.

## Follow-up to [Actions run 53052784069](https://github.com/ambuj14sept/ferrocode/actions/runs/53052784069)

At `910c79e`, 19 of 27 jobs passed. All six packages built and the Windows helper tests passed. Eight jobs still failed. The following changes need a fresh run.

- The Windows terminal test waits for a loopback ping reply before Ctrl+C and for the shell prompt before typing again.
- Three Windows browser jobs stopped at launcher exit code 2. The desktop app now accepts a single trailing slash on Windows. The logs did not show the rejected argument, so the next run must confirm whether this resolves startup.
- The macOS serve test now recognizes the expected refusal when a repository tries to delete or publish another repository's build. An in-memory test checks that the original build survives.
- For the three Firefox failures, background Git status checks now avoid optional index locks, model refreshes preserve terminal focus, and the helper sends a dedicated WebSocket close code to the revoked browser. The two-profile test checks that the other browser stays connected.

Local verification passed 56 core, 61 helper, 8 native, 1 desktop and 9 JavaScript tests. The release web build, WASM check, browser script syntax checks and native test compilation for Windows and Linux passed. The approval and serve test binaries compiled. This environment blocks local sockets, so the 15 socket-dependent tests and live browser runs still need hosted verification.

## Follow-up to [Actions run 53127888553](https://github.com/ambuj14sept/ferrocode/actions/runs/53127888553)

At `f1d2652`, 23 of 27 jobs passed. All native and helper jobs, the web build, six installers and the ten Ubuntu and macOS browser jobs passed. Windows now passes Ctrl+C recovery and all three Windows jobs launched the installed app twice with one helper.

- The macOS serve suite passed seven of eight tests. The build-isolation test read the empty list queued when the editor first attached. In `helper/tests/serve.rs`, both build tests now consume the initial snapshot, the store notification and the explicit list response in order. They compare the complete record and still check access refusals and deletion.
- All three Windows browser jobs stopped at `git init` before pairing. Git rejected the Windows device path supplied by Node. In `e2e/standard.js` and `e2e/git_github.js`, the seed repository and test HTTP remote now use the same empty global configuration file inside the temporary test directory.

The revised serve suite compiled. A temporary in-memory WebSocket replay reproduced the zero-build assertion on the pushed test and passed with the local change. Five in-process helper tests and nine Node tests passed. A local smoke test exercised the seed, clone and authenticated Git backend for both repository names with isolated configuration. It used the Mac's Git binary. A new push is needed to verify the live macOS mount suite and Windows browser sessions on GitHub.

## Follow-up to [Actions run 53131012446](https://github.com/ambuj14sept/ferrocode/actions/runs/53131012446)

Commit `e799dd8` passed 24 of 27 jobs, including all eight macOS serve tests and every Ubuntu and macOS browser job. Windows Chrome, Edge and Firefox launched the installed application twice, seeded Git and connected to the helper. Each then timed out waiting for the first repository to open. The logs lacked the editor and helper errors, so the cause remains unconfirmed.

- `e2e/git_github.js` runs Git in the disposable bare repository and the HTTP backend in its parent, using relative Git paths. It reports the HTTP status and failed command exit code.
- `e2e/standard.js` no longer sets a Unix shell on Windows. Opening a repository now reports dialog, helper and Git status on failure and redacts the fixture token.

Local checks passed both script syntax checks and nine Node tests. Temporary local probes exercised authenticated Git requests, pack transfer and checkout for both fixture names using macOS Git, plus simulated UI errors and redaction. Push a new commit to confirm the Windows checkout and two-profile tests on hosted runners.

## Follow-up to [Actions run 53133535808](https://github.com/ambuj14sept/ferrocode/actions/runs/53133535808)

Commit `bf6d52b` passed 24 of 27 jobs. The three Windows browsers paired, displayed `demo/site — main` and remained at `Terminal: preparing project…` for 30 seconds. The test Git server received zero Git requests. The logs do not identify the blocked operation.

- `helper/src/gitstore.rs` gives background Git processes closed standard input by default. Commands that explicitly send data to Git still use a dedicated pipe. `helper/src/standard.rs` applies the same isolation to the Git version probe. Background Git runs without a console on Windows, including status checks. Interactive terminals keep their own input.
- `helper/tests/approval.rs` opens a disposable repository in the real helper while its control pipe stays open. It checks the file and commit, sends a revocation through that pipe and expects WebSocket close code 4001.
- `e2e/shared.js` waits for the selected terminal to change, a PowerShell prompt in each new Windows shell and output from the busy command before testing cancellation. `e2e/standard.js` checks the actual commit and project file in PowerShell, reports the last five Git operations on checkout failure and waits for test processes to exit before removing temporary files.

A temporary harness used in-memory WebSockets and rejected noninteractive Git processes that inherited an input pipe. The version probe in `bf6d52b` failed that check. All four trials with the fix completed checkout and revocation while the control pipe remained open. The five in-process helper tests also passed three consecutive focused runs.

Local verification passed 62 helper, 56 core, 8 native, 1 desktop and 9 JavaScript tests, plus the WASM check and release web build. Separate local probes covered authenticated fixture downloads and checkout, simulated browser state transitions, redaction and test process cleanup. Cargo checked helper and native tests for Windows MSVC and Linux x86-64 using freestanding Clang for the C dependency. Both helper binary checks passed with warnings. These were compile checks only.

The sandbox denied loopback binding and Chrome closed during startup. The process and mount suites compiled. The 15 socket-dependent tests and live browsers still require a hosted run. Confirm that all three Windows jobs reach the PowerShell commit check in the next run.

## Browser-only releases after the cross-platform CI pass

[Run 53139028850](https://github.com/ambuj14sept/ferrocode/actions/runs/53139028850) passed all 27 jobs on `c0995a1`, including the macOS, Ubuntu and Windows browser matrix. This result predates the optional [web-only Render workflow](releases.md#launch-the-web-editor-on-render). The signed desktop release and clean-machine acceptance checks remain separate.

Both editor variants compiled locally with Trunk. The 10 JavaScript tests passed. Simulated release checks rejected stale tags and commits, missing or failed CI results, desktop tags and prereleases. The initial holding page and commit-stamped web package passed an offline build using stand-ins for npm assets. Local npm downloads failed with `EPERM`, and Chrome closed before the browser check started. The next GitHub push must verify the real npm assets and Chrome startup. No Render call, installer signing or publication took place.

## Optional terminal beta

The [terminal beta](releases.md#publish-the-terminal-beta-on-render) reuses the full editor from a green main push, builds the six helpers with an exact public origin and signs the editor archive and installer checksums with a separate Ed25519 project key. Beta publishing requires an owner-reviewed GitHub prerelease. The stable installer workflow retains its platform certificate requirements.

Local checks passed 14 JavaScript tests. A simulated workflow verified all ten release files and rejected a stale tag and failed packaging. The full editor compiled with local stand-ins for npm assets. An isolated Intel Mac build compiled the helper with a test HTTPS origin and the desktop executable. Tauri's file watcher could not start here. A local app assembled with the rebuilt executables passed ad hoc signature and URL scheme checks. Fresh DMGs, the Windows installer, Ubuntu packages, Chrome startup, live deployment and downloaded installer acceptance still need hosted or device verification. No release or deployment was created.

## Follow-up to [beta run 53237553838](https://github.com/ambuj14sept/ferrocode/actions/runs/53237553838)

On `db85736`, the source job, Windows and three Ubuntu packages passed. Intel macOS produced the DMG and Tauri removed the temporary app before the workflow checked it. The Apple Silicon job was cancelled. The draft job was skipped.

Beta and stable packaging now check the app inside the read-only disk image, including executable permissions, architectures, URL scheme and signature. The stable path also checks Gatekeeper and the stapled ticket. Both Mac desktop jobs run the beta check during ordinary CI.

The two existing local DMGs passed checksum verification. Local disk mounting failed with “Device not configured”, so the verification tests used signed preview apps with simulated mounts. Both architectures passed. A missing helper, modified binary and wrong architecture were rejected. All 14 JavaScript tests passed. Real mounts and new packages still require the next hosted run.
