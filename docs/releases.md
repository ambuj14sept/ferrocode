# Ferrocode desktop and release guide

## Try the local version

1. Run the editor with `trunk serve` at `http://127.0.0.1:8080/`. The current test ZIPs accept this development site and `http://localhost:8080`. Use the same hostname when reconnecting.
2. Install Git. Open one companion app for the computer's processor. If using the developer CLI instead, run `cargo run --locked -p ferrocode-helper -- serve --standard-folders`. A second helper cannot share port 7717. Finish running jobs before choosing to stop an old one.
3. Choose **Terminal → Connect**. The desktop window, or the CLI's local output, shows the site, a request ID and an eight-digit code. Match the request ID before entering the code within 75 seconds. The browser may request local-network permission. Declining keeps editing available.
4. Approve the destination when opening a repository. Standard mode creates a complete working directory in application data. macOS offers an on-demand mount and may fall back to a full checkout. A denied request leaves browser edits intact. **Cancel setup** disconnects the tab and cancels standard-mode network waits. A checkout already updating files can finish. Confirm only websites trusted with a shell and GitHub credentials.
5. To remove one browser, choose **Revoke** next to its ID. The CLI accepts `revoke <full-device-id>` or `revoke all` on stdin. The browser can use **Re-pair** and then **Connect**. Re-pair clears that browser's saved key. Use the desktop or CLI to retire the old entry.
6. Closing the companion window hides it. Quitting ends jobs. Finish jobs and back up local changes and unpublished commits before upgrading or uninstalling. If the helper detects divergent history, use the folder in the error to reconcile it in Git. Do not delete the working directory.

Local test packages are ad hoc Mac builds. Use them for development only. Never disable Gatekeeper or system protections to open a test build. Signed, notarized downloads require the release steps below.

## Mac download preview

Use the local ZIPs only with disposable projects. They have ad hoc signatures, and the development editor loads Monaco and xterm.js from the CDN. Keep this site on loopback. The preview and Trunk both use port 8080, so run one at a time.

From the repository root, start the prepared preview with Node.

```sh
node e2e/serve-local.js --preview
```

1. Visit [the local editor](http://127.0.0.1:8080/). Choose **Terminal** and select Apple Silicon or Intel if the browser cannot identify the processor.
2. Click **Download local preview**, extract the ZIP and move the app to Applications. Launch the app if macOS permits it. If Gatekeeper refuses an ad hoc build, wait for a signed, notarized package for the installation test.
3. In the editor, choose **Open Ferrocode Helper**. Confirm the browser prompt and check that subsequent clicks focus the same companion. Follow the pairing steps above. The browser can ask the OS to open an installed app. Downloading a ZIP alone cannot install or run it.
4. Use the [clean-machine checklist](#clean-machine-acceptance-checklist) for the remaining checks. Stop the preview server with Ctrl+C when finished.

The generated files are `target/editor-preview/installers/Ferrocode-preview-arm64.zip` and `target/editor-preview/installers/Ferrocode-preview-x64.zip`. Check `shasum -a 256 target/editor-preview/installers/*.zip` against the adjacent site's `release.json`. The preview accepts those exact filenames only at the two development origins. Public builds require the matching release manifest and GitHub asset URLs.

To rebuild the preview on a Mac, install the desktop build prerequisites, both Apple Rust targets, the WebAssembly target and Trunk, then run `node scripts/preview-mac.mjs` without `FERROCODE_EDITOR_ORIGIN`. It builds both launchers and sidecars, packages them, extracts the ZIPs and checks the signatures, processors and URL scheme. Build outputs are ignored by Git. Rebuilding replaces the preview directory.

## Build and test

Run from the repository root. The helper, editor and desktop app must come from the same commit.

```sh
cargo test --locked -p ferrocode-core
cargo test --locked -p ferrocode-native
cargo test --locked -p ferrocode-helper --bin ferrocoded
cargo test --locked -p ferrocode-helper --test approval
cargo test --locked -p ferrocode-helper --test serve
cargo check --locked -p ferrocode --target wasm32-unknown-unknown
trunk build --release --locked
node --test scripts/*.test.mjs
npm ci --prefix e2e
node scripts/build-web.mjs --test
cargo build --locked -p ferrocode-helper
node e2e/browser-ci.js
npm ci --prefix desktop
node desktop/build-sidecar.js
cargo test --release --locked --manifest-path desktop/Cargo.toml
(cd desktop && npx --no-install tauri build --ci)
```

For a focused integration run without any listening ports, use `cargo test --locked -p ferrocode-helper --bin ferrocoded in_process`. This uses the production HTTP and WebSocket routes with in-memory streams, disposable local Git remotes and real shells. Run the separate network and browser tests for delivery over loopback and native permissions.

The first Trunk build checks the development site. The packaged web test stages a clean temporary copy, downloads fixed library versions from npm without running their install scripts and builds with local assets. Use Node 22 or newer, current stable Rust, Trunk and the WASM target. The packaged site expects the root of a dedicated origin. The development manifest has an empty installer list so it never directs a user to an unrelated release.

`TEST_BROWSER=firefox node e2e/browser-ci.js` selects Firefox. `CHROME_PATH` overrides the executable path for any browser. On macOS, run `node e2e/serve-local.js run address recents tabs search themes terminal refused` for the existing editor and NFS suites. All local web suites require listening on loopback. The desktop tests require the matching sidecar and Tauri's platform prerequisites. Linux needs GTK, WebKitGTK 4.1, librsvg and Ayatana AppIndicator. Windows needs MSVC, WebView2 and the NSIS build tools. Apple signing requires a Mac with Xcode.

## Test a branch on GitHub

A push to `ci/ferrocode-cross-platform` runs the `tests` workflow. Review its jobs on the repository’s Actions tab. No signing identities or Render hook are needed. Check your Actions allowance before starting the full matrix.

The desktop jobs build a DMG for each Mac CPU, an EXE for Windows x64 and DEBs for the three Ubuntu x64 versions. Browser jobs install these packages on fresh hosted runners. They open `ferrocode://open` twice through the system handler, check for one persistent helper process and then launch the installed helper on an isolated port for the two-profile tests. The browser jobs cover Chrome and Firefox, plus Edge on Windows. A green run still leaves the real HTTPS permission prompts, Safari and Windows 11 desktop verification on the [device checklist](#clean-machine-acceptance-checklist).

If a job fails, open the first failed step and check its log before rerunning. If all jobs pass, review a pull request into `main`. Keep the stable release tag for after signing and hosting setup.

## Configure once in the owner's accounts

No tags, releases, secrets or deployments are created by this guide. Protect stable tags, workflow changes and both GitHub environments with trusted reviewers. Signing jobs execute code from the tag. Approve them only after reviewing that commit.

| Location | Configuration |
| --- | --- |
| GitHub repository variables | `FERROCODE_EDITOR_ORIGIN` as the exact HTTPS origin without path or trailing slash, and `RELEASE_PUBLIC_KEY` as a PEM Ed25519 public key |
| GitHub environment `signing` | `RELEASE_PRIVATE_KEY` as the matching private PEM, `APPLE_CERTIFICATE` as base64 Developer ID Application P12, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_PASSWORD` as an app-specific password, `APPLE_TEAM_ID`, `WINDOWS_PFX` as base64 and `WINDOWS_PASSWORD` |
| GitHub environment `production` | `RENDER_DEPLOY_HOOK` copied from the Render static site's settings |
| Render static site | Link the same Git source and branch. Disable auto-deploys. Set `FERROCODE_EDITOR_ORIGIN`, `RELEASE_PUBLIC_KEY` and `DISTRIBUTION_REPO` to the public GitHub `owner/repo`. Render supplies `RENDER_GIT_COMMIT`. Set the publish directory to `dist`. |

Use a controlled signing service if a Windows certificate is hardware-backed. The supplied workflow expects an exportable PFX. It must fail if the identity cannot sign. Never store private signing keys in the repo or Render. Linux DEBs are authenticated by the signed checksum list. Windows uses Authenticode, and macOS uses Developer ID and notarization.

On Render, use a build environment with Git, Node, Rust and npm. A build command with Trunk installed on demand is

```sh
rustup target add wasm32-unknown-unknown && (command -v trunk || cargo install trunk --locked) && node scripts/build-web.mjs
```

Rewrite unmatched editor routes to `/index.html` with HTTP 200. Serve actual files first. Set `Cache-Control: no-cache` for `/index.html` and `/release.json`. Pin the HTTPS origin before signing. A new hostname needs new helper packages and fresh browser approval.

The automated deployment checks public GitHub visibility. If the source remains private, keep drafts private while testing. Use a separate public installer repository such as `owner/ferrocode-downloads`. Adapt the draft and validation jobs to publish and verify signed assets there and build with the same `DISTRIBUTION_REPO` everywhere before enabling that route. Never place a GitHub access token in links or the web build. This workflow deliberately stops on private sources until that publishing setup is in place.

## Release and rollback

1. Match versions in the root, helper and desktop Cargo manifests, both lockfiles and `desktop/tauri.conf.json`. Review CI and the device checklist. A protected stable `vMAJOR.MINOR.PATCH` tag runs the test workflow and then packages Apple Silicon, Intel, Windows x64 and Ubuntu 22.04, 24.04 and 26.04 x64. Ordinary branch pushes run tests only.
2. The draft job requires all six files. It generates `ferrocode-vMAJOR.MINOR.PATCH.json` with the tagged SHA, origin, protocol, URLs, byte counts and SHA-256 digests. `SHA256SUMS.sig` signs the list covering both manifest and packages. Verify a downloaded draft using the public key from a trusted source and `node scripts/release.mjs validate assets` with `TAG`, `SOURCE_SHA`, `GITHUB_REPOSITORY`, `FERROCODE_EDITOR_ORIGIN` and `RELEASE_PUBLIC_KEY` set. Keep test artifacts separate.
3. The owner publishes the verified draft. Only [GitHub's published release event](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#release) can invoke the deploy workflow. Prereleases and project build tags are excluded. It checks the current tag, successful release workflow, signature and every asset. A protected hook sends the verified SHA in [Render's ref parameter](https://render.com/docs/deploy-hooks#deploying-a-specific-git-commit). Render must have that commit in its linked history. Deployment completes only when both the live HTML and manifest match.
4. For rollback, keep the previous signed release and its downloads available. In Render, roll back to its known-good deployment or manually deploy its exact verified SHA. Confirm the HTML commit and `/release.json` match that release. If the protocol changed, finish jobs, install the matching signed companion and re-pair. Preserve project data and backups. No automatic binary updates occur.

## Clean-machine acceptance checklist

Record date, OS version, CPU, browser version, installer name and digest, source SHA and result for each test. Use disposable Git fixtures and test credentials.

- Test macOS Apple Silicon and Intel with Chrome, Firefox and Safari. Test Windows 11 x64 with Chrome, Edge and Firefox. Test Ubuntu Desktop 22.04, 24.04 and 26.04 x64 with Chrome and Firefox. Start without Rust or a Ferrocode checkout.
- Open the public HTTPS editor without the app. Try denied permission, missing Git, an occupied port, offline retry and a mismatched helper. Editing and routing must survive every failure.
- Install once and launch through **Open Ferrocode Helper** twice. Verify one launcher and one helper, optional login startup, tray hide and restore, and refusal of unexpected links or arguments.
- Exercise invalid, expired and reused codes. Pair two independent profiles. Approve one repo, create two shells and check independent selections and shared output. Switch Orbity to Splitproxy with the panel visible. Verify the actual directory and environment, return and reload.
- Start a long job, cancel trash, then confirm it. Both profiles should lose only the selected shell. Restart the survivor. Revoke one browser, including while downloading, and verify the other keeps working.
- Edit both ways, commit and push to a disposable origin, disconnect, reopen and check unpushed, staged, ignored and divergent work. Check branch switching, an unexpected helper exit, upgrade, rollback and uninstall with local data retained.

Implementation references include [Tauri deep links](https://v2.tauri.app/plugin/deep-linking/), [Tauri macOS signing](https://v2.tauri.app/distribute/sign/macos/), [Apple notarization](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution), [GitHub-hosted runners](https://docs.github.com/en/actions/reference/runners/github-hosted-runners), [WebSocket security](https://cheatsheetseries.owasp.org/cheatsheets/WebSocket_Security_Cheat_Sheet.html) and [Chrome local network access](https://developer.chrome.com/docs/modern-web-guidance/guides/security/local-network-access).

