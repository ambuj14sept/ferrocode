# Ferrocode | Implementation brief for GLM

Work in the existing Ferrocode repository. Implement the changes, run the tests, and report the evidence. This document is the implementation task. Start with milestone 0 and continue in order through milestone 6. Each milestone must leave the existing editor usable. If a platform or signing key is unavailable, finish all independent work, add a reproducible verification job, and mark that check pending.

## What the user should experience

Someone opens a GitHub repository in the web editor. Editing still works with no desktop app. Clicking **Terminal** offers **Download for this computer**, **Other platforms**, and **Open Ferrocode Helper**. The user installs the helper once, approves the browser, and gets a shell in the right project in the original tab. On return, reconnect to the running helper or offer one click to launch it again. No cloning Ferrocode, no Rust toolchain, no copied terminal command, and no cloud shell.

A new browser on the same machine pairs independently. It sees the same live terminal list for the same repository and branch. Each tab chooses a shell independently. Two tabs on one shell share input and output. Different repositories always stay isolated.

## Working rules

- The owner's local checkout is `~/Desktop/Repositories/ferrocode`. Inspect the **working tree** with `git status --short`, `git diff`, and `git diff --cached`. At handoff, the latest editor includes staged and unstaged work and untracked `core/src/terminal_view.rs`. A clone of the last commit alone is incomplete. If this file or the multi-terminal changes are missing, first locate the complete checkout.
- Preserve the index and all existing work. Do not reset, clean, stash, stage, commit, push, create tags, publish, deploy, change account settings, purchase services, or use real user credentials. Prepare local code, packages, workflows and documentation only. Use disposable local repositories and test credentials. Never kill the user's running helper or shells.
- Keep the existing Rust/Leptos WASM app, Monaco, xterm.js, Rust helper and shared core. Retain the developer CLI and macOS on-demand filesystem. The desktop app manages the existing helper. Do not duplicate the editor.
- Use small changes and keep formatting focused. Record each milestone in `docs/terminal-portability.md` with files changed, checks run, remaining failures and next steps. Never report an OS supported from a cross-compile alone.

## 0. Establish the baseline

Read `README.md`, the three Cargo manifests, `core/src/{protocol,terminal_view}.rs`, `src/{helper,state}.rs`, `src/ui/panel.rs`, `js/helper_bridge.js`, `helper/src/`, `helper/tests/serve.rs` and `e2e/terminal.js`. Verify the available targets and tools. Run the baseline before editing.

```sh
git status --short
cargo test --locked -p ferrocode-core
cargo test --locked -p ferrocode-helper --bin ferrocoded
cargo test --locked -p ferrocode-helper --test serve
cargo check --locked -p ferrocode --target wasm32-unknown-unknown
trunk build --release --locked
```

The previous local run had 56 core and 44 helper unit passes. Five mount tests could not bind local ports and one command-name check got a generic foreground task because process inspection was restricted. The actual browser and mounted integration tests remain unverified. Reproduce independently. Keep failures visible and retain the original assertions.

## 1. Make the native core portable

**First deliverable** — exercise a real shell in a temporary directory without Git, browser, helper server or NFS. Run this test on macOS, Ubuntu and Windows in a new CI matrix. Write a unique marker, read the actual working directory, resize, interrupt a child, restart and kill. Bound all waits and verify process exit. Avoid matching the command's own echo.

- In `helper/src/terminal.rs`, reuse `portable-pty`. Use a valid login shell on macOS and Ubuntu with safe defaults. Use Windows ConPTY with pwsh, Windows PowerShell, then cmd as available. Use shell-specific arguments. Avoid applying Unix login flags to Windows. Test Ctrl+C, Unicode, resizing, exit codes and cleanup of jobs started by the target shell. Warn before destructive closes if activity detection is uncertain.
- Move platform choices behind compile-time gates, including dependencies and test imports. Audit `mount.rs`, `fs.rs`, `access.rs`, `main.rs`, `server.rs`, `ipc.rs`, `gitstore.rs` and `workspace.rs`. Replace hardcoded Unix paths, random sources, PATH separators, symlinks and permissions with appropriate platform APIs.
- Keep private Unix sockets on macOS/Linux. On Windows use current-user-restricted local named pipes for internal communication. Keep `ferro store` and `ferrocoded credential` working from paths with spaces. Protect private data with per-user filesystem permissions. Test Git discovery from a GUI launch environment.
- Keep the web build independent of native dependencies. New CI jobs for pull requests run tests without release credentials. Backend-specific tests should run on their intended platforms and be reported separately.

## 2. Support real project directories on all three systems

Extract the workspace operations used by `workspace.rs`, `sync.rs` and `server.rs`. Cover open, working directory, edit, delete, revert, list local changes, observe changes, move HEAD safely and close. Keep shared terminal management outside the filesystem backend.

1. Keep the current macOS NFS backend for on-demand files. Preserve its cache and permission guidance. Offer standard mode if mounting fails. Never overwrite or migrate a dirty workspace silently.
2. Implement **standard mode** for all platforms, default on Ubuntu and Windows. Use a normal helper-managed Git working directory with no NFS, WSL, root helper, or extra filesystem driver. Keep it in per-user application data separate from disposable caches and mount points. Key it by canonical remote host including port, owner and repository. Keep one active branch per repository and the branch-change confirmation.
3. Only prepare a local copy once the user requests local access. Verify Git, show the destination, progress and cancellation. Fetch the requested revision, verify HEAD and reconcile browser edits before opening the shell. Reuse the folder safely. A checkout can download all files at the selected revision, so correct any unconditional “nothing is downloaded” UI text. No user needs to clone the project manually.
4. Detect file changes by watching the directory with reconciliation after reconnect, overflow and missed events. Preserve ignored files, build outputs, the existing text size limit, conflict backups and unpushed commits. Avoid feedback loops. Protect the workspace boundary against traversal through symlinks or Windows junctions. Handle unsupported names, case collisions, line endings and executable flags explicitly. Never run project tasks automatically.

**Pass condition** — from a clean account with Git installed, edit in both directions, run Git status, commit and push to a disposable origin, disconnect, reopen and verify changes and unpushed history. A cancelled setup must leave the original project intact.

## 3. Package a desktop companion

Use a small Tauri 2 launcher in `desktop/` with the existing `ferrocoded` executable bundled as a matching-architecture sidecar. Keep the current root Cargo default build. Use a local, minimal desktop UI for status, pairing, paired browsers, revoke and quit. Start the sidecar from trusted native code with fixed arguments. Never load the hosted editor as a privileged desktop webview.

- Register the exact URI `ferrocode://open` during installation. Accept only this action. Reject extra data, commands, paths, tokens, origins and arbitrary arguments. It may start or focus the companion only. Repeated clicks must reuse the running process.
- Run as the current user. Make launch at login opt-in. Handle port conflicts, child startup errors, crashes, stale locks, normal quit and uninstall. A browser disconnect must leave active jobs running. Ask before quitting with live jobs. Updates must wait for the user's consent.
- Package macOS Apple Silicon and Intel DMGs, Ubuntu Desktop x86-64 DEBs for 22.04, 24.04 and 26.04 LTS, and Windows 11 x64 per-user EXE installers. Test each advertised target. Leave additional architectures for later verification. Produce local test packages where possible. Document macOS Developer ID signing and notarization, Windows signing and Linux package verification. Never represent unsigned builds as verified production installers.

**Pass condition** — install without the Ferrocode source or Rust installed. Launch from the desktop and a browser. Two launches produce one companion and one helper. Closing the status window preserves the shell.

## 4. Pair browsers securely and finish the web experience

Update `core/src/protocol.rs`, `helper/src/server.rs`, `src/helper.rs`, `src/state.rs`, `src/ui/panel.rs`, `js/helper_bridge.js` and `style.css`. Keep the shared terminal registry and tab-local view logic.

- Start connection/setup from a user action for first use. A site may offer a download or request launch of an installed application. It cannot silently install a binary. Show the suggested OS, version, CPU choice, download size and a manual platform selector. If launch does not connect, show Retry, Open manually and Download. Do not infer “uninstalled” from a timeout.
- Distinguish unpaired, launching, pairing, ready, preparing project, permission denied, missing Git, incompatible version, disconnected and error states. Provide recovery actions. Keep existing browser edits and the repository route intact. Reconnect with bounded backoff and a manual retry. Cancel stale connections and pending shell opens after repository changes.
- Bind only to loopback. Keep exact Host and production Origin checks, with separate explicit development settings. A packaged build must never accept arbitrary web origins. Keep pairing separate from repository permission. Before authentication, allow only the minimal bounded handshake. Display the requesting origin in the native UI. Require local approval with a short-lived, rate-limited, single-use code tied to the requesting session. Use established platform or library mechanisms for credentials and secure reconnection. Issue per-browser revocable access. Revocation must close that browser's active connections.
- Remove reusable secrets from pairing links, socket URLs, artifact download URLs, process arguments, logs and telemetry. Protect downloads and all helper operations. Verify origin and session before sending credentials, repository information or terminal data. Keep Git credentials scoped to the appropriate remote. Bundle and pin the existing external editor/terminal scripts and fonts for the production origin. No third-party analytics in terminal sessions.
- The current protocol is 3. For incompatible changes, bump the shared version and test old editor/new helper and new editor/old helper. Offer Update or Re-pair. Never silently disable authentication, discard current work or start a shell on mismatch. Preserve developer CLI workflows and update the relevant tests.
- Keep browser-local terminal selection per repo and branch. Closing a view detaches. Trash ends only that shell for all viewers and leaves the view empty. Cancelled closes retain the same session. Restart waits for the exit acknowledgement. No shell may receive another repository's input, resize or kill messages.

**Pass condition** — a malformed link, rejected origin, reused code, expired code or revoked browser cannot access a shell or any build. A denied browser permission leaves the editor usable. Confirm behavior from a real HTTPS origin before claiming hosted compatibility.

## 5. Prove the complete user flow

Extend existing suites and make the browser harness platform-aware. Replace assumptions about `/bin/sh`, `/sbin/umount`, macOS keyboard shortcuts, paths, executable names and shell syntax. Keep macOS-specific tests intact. Use a local Git fixture and fake GitHub service. Use independent browser profiles for isolation tests, then check real browser pairs too.

1. Open Orbity in browser A and start two shells. Set a different variable in each. Pair browser B on the same computer. Both see the same two IDs. Switch B independently, then join the same shell and verify live output.
2. Leave the panel visible while A opens Splitproxy. Verify the actual path with `pwd`, `Get-Location` or `cd` in cmd. Verify variables are isolated. B stays on Orbity. Return A to Orbity and reload. Verify its chosen shell and retained output.
3. Cancel a busy trash action, then confirm it. Verify the process ended, both browsers lose only that shell, no replacement appears, and the remaining terminal still accepts commands. Verify restart, concurrent first opens, branch switch confirmation and stale events.
4. Test an absent helper, missing Git, refused access, occupied port, unsupported version, UI launch from an installed package, offline retry, revocation, unexpected helper exit, upgrade and rollback. Preserve project files and unpushed commits. Do not promise process persistence after the helper itself exits.
5. Verify Chrome and Firefox across all three systems, Safari on macOS and Edge on Windows. Record actual OS, CPU, browser, installer version and evidence for every passed combination. Identify anything needing a physical machine or a manual permission prompt.

Repeat milestone 0 commands, native package builds, and the new tests. Use the repo's existing e2e dependencies and a local test editor on a free port. Run each applicable suite in `e2e/`.

```sh
npm ci
npm test
npm run test:address
npm run test:recents
npm run test:tabs
npm run test:search
npm run test:themes
npm run test:terminal
npm run test:refused   # macOS-specific
```

## 6. Prepare GitHub Releases and Render automation

Write the workflows and setup instructions. Do not activate them, change Render or publish anything during implementation.

- Keep testing separate from production. A controlled version tag matching stable `vMAJOR.MINOR.PATCH` prepares a **draft** release from the exact tagged commit. Native jobs build, test, package and sign. Produce checksums and a versioned manifest with version, source SHA, protocol compatibility, OS, architecture, asset URL, size and digest. Fail closed on missing required packages, signatures or test gates. Keep unsigned test artifacts separate.
- The owner publishes the completed draft. A GitHub Actions `release` event with type `published` validates stable tag, commit, manifest, required assets and checks. Ignore prereleases and `ferrocode-build-*` project artifacts. Never deploy from an ordinary push. If the source is private, document a public installer distribution location with no embedded access tokens.
- Document disabling branch auto-deploys for the Render static site. Use a protected environment secret for the Render deploy hook and supply the exact verified commit SHA via its `ref` parameter. Pin the static editor's download links to the matching manifest. Verify deployment completion and the live version. Keep rollback to the previous compatible editor and downloads. Simulate releases with fixtures, including one missing asset and a newer unrelated commit on main. Verify zero real deploy calls.

## Final report required from GLM

Give the owner a short summary, changed files, exact build and test commands, paths to local installers, platform-by-platform pass/fail/untested results, and unresolved issues. Separate work completed locally from items requiring signing identities, real devices, GitHub or Render configuration. Supply a clean-machine validation checklist and rollback instructions. End with the next concrete step. Confirm whether the Git index and external accounts were left unchanged.

## Implementation references

For the launcher, follow Tauri's [bundled sidecars](https://v2.tauri.app/develop/sidecar/), [deep linking](https://v2.tauri.app/plugin/deep-linking/) and [single-instance handling](https://v2.tauri.app/plugin/single-instance/). For the native terminal, consult [Microsoft ConPTY](https://learn.microsoft.com/en-us/windows/console/creating-a-pseudoconsole-session) and [Git's checkout and filtering behavior](https://git-scm.com/docs/git-clone).

Check [OWASP WebSocket guidance](https://cheatsheetseries.owasp.org/cheatsheets/WebSocket_Security_Cheat_Sheet.html) and [Chrome local access permissions](https://developer.chrome.com/docs/modern-web-guidance/guides/security/local-network-access) while implementing pairing. For packaging and releases, use [Apple notarization guidance](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution), [GitHub release events](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#release) and [Render commit-specific deploy hooks](https://render.com/docs/deploy-hooks#deploying-a-specific-git-commit).

