# Ferrocode desktop and release guide

## Publish the terminal beta on Render

Use this path to ship the full editor with Terminal, Builds and downloadable helpers. The beta uses a free project key to sign release checksums. Windows installers lack a publisher signature. Mac apps use an [ad hoc signature](https://v2.tauri.app/distribute/sign/macos/) without Apple notarization. [Windows](https://learn.microsoft.com/windows/apps/package-and-deploy/smartscreen-reputation) and [macOS](https://support.apple.com/en-us/102445) may warn or block installation. Keep security protections enabled. The browser editor still works if installation is blocked.

### 1. Push and test

Push your changes to `main` and wait for the [tests workflow](https://github.com/ambuj14sept/ferrocode/actions/workflows/ci.yml) to pass. It uploads the full editor as `editor-test`. Beta packaging reuses that artifact and builds new helpers that trust only your public origin. If the artifact has expired, rerun the push workflow for the same commit.

### 2. Reserve the site address

Create a [Render Static Site](https://dashboard.render.com/) in your account. Connect GitHub and select `ambuj14sept/ferrocode`.

| Setting | Value |
| --- | --- |
| Branch | `main` |
| Root directory | Leave blank |
| Build command | `node scripts/beta.mjs render` |
| Publish directory | `dist-beta` |
| Auto-Deploy | **Off** |
| Environment | `NODE_VERSION=22` and `SKIP_INSTALL_DEPS=true`. Leave `FERROCODE_BETA_ENABLED` unset for the first build. |

[Creating a site starts a build](https://render.com/docs/static-sites). This one publishes a holding page. Confirm “Beta coming soon” and copy the HTTPS address without a trailing slash, for example `https://your-site.onrender.com`. Use that exact origin everywhere. Add a rewrite from `/*` to `/index.html` and a `Cache-Control` header of `no-cache` for `/index.html` and `/release.json`. Check that branch auto-deploys and automatic previews are off.

### 3. Create the project key and configure accounts

From the repository root, run this once on your Mac.

```sh
node scripts/create-beta-key.mjs
```

The script creates `~/.ferrocode-beta-keys/` with restricted permissions and refuses to replace an existing directory. Back up the keys securely. Copy complete PEM files including header and footer. Keep the private key and deploy hook out of chat, commits, public variables and Render build settings.

| Where | Setting | Value |
| --- | --- | --- |
| [GitHub Actions repository variables](https://github.com/ambuj14sept/ferrocode/settings/variables/actions) | `FERROCODE_EDITOR_ORIGIN` | Exact public site origin |
| Same repository variables | `BETA_PUBLIC_KEY` | Contents of `public.pem` |
| [GitHub Environments](https://github.com/ambuj14sept/ferrocode/settings/environments) → create `beta-signing` → environment secret | `BETA_PRIVATE_KEY` | Contents of `private.pem`. Restrict the environment to branch `main`. |
| GitHub Environments → create `beta-production` → environment secret | `RENDER_BETA_DEPLOY_HOOK` | Copy the Deploy Hook from the Render site settings. Restrict the environment to tags matching `beta-*`. |
| Render → Environment | `FERROCODE_EDITOR_ORIGIN` | Same exact public site origin |
| Render → Environment | `DISTRIBUTION_REPO` | `ambuj14sept/ferrocode` |
| Render → Environment | `BETA_PUBLIC_KEY` | Same `public.pem` |
| Render → Environment | `FERROCODE_BETA_ENABLED` | `1` |

On macOS, `pbcopy < ~/.ferrocode-beta-keys/public.pem` copies the public key. Use `pbcopy < ~/.ferrocode-beta-keys/private.pem` only when ready to paste into the GitHub environment secret. Clear the clipboard afterward with `pbcopy < /dev/null`.

Protect changes to `main`, workflows and beta tags. In Render choose [**Save only**](https://render.com/docs/configure-environment-variables) so the holding page stays live until publication. Render supplies `RENDER_GIT_COMMIT` automatically. No Apple or Windows credentials are used.

### 4. Release each tested commit

1. On GitHub, open [Prepare terminal beta](https://github.com/ambuj14sept/ferrocode/actions/workflows/beta.yml), choose **Run workflow** and select `main`. The workflow checks the exact commit's push tests and requires a public repository. It builds Apple Silicon and Intel DMGs, a Windows x64 EXE and Ubuntu x64 DEBs for 22.04, 24.04 and 26.04.
2. Wait for all jobs to finish. Open [Releases](https://github.com/ambuj14sept/ferrocode/releases). Review the draft for the right commit and site. Expect 10 uploaded files, comprising six installers, the editor archive, a JSON manifest, `SHA256SUMS` and `SHA256SUMS.sig`. Leave the generated `beta-<first 12 commit characters>` tag and **Set as a pre-release** enabled. Publish it yourself. There is one beta per commit.
3. Watch [Verified Render deployment](https://github.com/ambuj14sept/ferrocode/actions/workflows/deploy.yml) → **terminal-beta**. The [published release event](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#release) triggers checks of the tag, successful packaging run, project signature and all release files. The workflow [deploys that commit](https://render.com/docs/deploy-hooks#deploying-a-specific-git-commit). Render verifies the signed editor before extraction. The workflow checks the live HTML and manifest. Ordinary pushes and drafts leave the site alone.
4. Visit `/release.json` on the site and verify `channel` is `beta`, the SHA matches and there are six installers. Open **Terminal** in the editor. Select the correct installer, verify its SHA-256 against the release and install if permitted. Git must be available. Choose **Open Ferrocode Helper**, approve the browser prompt, compare the site and request ID in the desktop window, then enter the pairing code. A browser cannot silently install the app.
5. Test two repositories, two terminals, a second paired browser and the trash button. Repeat the [device checklist](#clean-machine-acceptance-checklist) on real machines. Windows and macOS may block a downloaded beta even when the CI install passed. Never disable protections to run it.

If a deployment fails, inspect the failing step and Render build log before retrying. Keep the previous verified release available for rollback. Use Render's rollback to restore its matching site, then check the live commit and helper compatibility. For a new website origin, rebuild the helpers on a new commit. The signed stable release and the optional browser-only build below use separate hooks and settings. Configure only one release path per site.

## Launch the web editor on Render

This optional release publishes the browser editor without Terminal, Builds, pairing or installer downloads. It needs no desktop signing certificates. Local development and the signed desktop release keep the helper. Use the owner's GitHub and Render accounts for these steps.

### Set up once

1. Push the changes to `main` and wait for the [tests workflow](https://github.com/ambuj14sept/ferrocode/actions/workflows/ci.yml) to pass on that exact commit. Copy its full SHA.
2. In the [Render dashboard](https://dashboard.render.com/), choose **New → Static Site**. Connect GitHub and select `ambuj14sept/ferrocode`. Use these settings.

   | Setting | Value |
   | --- | --- |
   | Branch | `main` |
   | Root directory | Leave blank |
   | Build command | `bash scripts/render-web.sh` |
   | Publish directory | `dist-web` |
   | Auto-Deploy | **Off** |
   | Environment | Set `SKIP_INSTALL_DEPS=true`. Leave `FERROCODE_WEB_ENABLED` unset for now. |

3. Choose **Deploy Static Site**. [Render starts an initial deploy](https://render.com/docs/static-sites). Confirm the public page says “The editor is coming soon.” Copy the exact HTTPS origin, for example `https://your-site.onrender.com`, without a trailing slash. Verify [Auto-Deploy is Off](https://render.com/docs/deploys#configuring-auto-deploys).
4. In Render, add a **Rewrite** from `/*` to `/index.html` for editor routes. Set the `Cache-Control` header to `no-cache` for `/index.html` and `/release.json`. Complete site settings before enabling the editor.
5. In [GitHub Actions settings](https://github.com/ambuj14sept/ferrocode/settings/variables/actions) under **Variables**, create the repository variable `FERROCODE_EDITOR_ORIGIN` with the public origin.
6. In [GitHub Environments](https://github.com/ambuj14sept/ferrocode/settings/environments) create `web-production`. Restrict deployments to selected tags matching `web-v*`. Protect tag creation and review workflow changes. In Render's site settings copy the **Deploy Hook** directly into the GitHub **environment secret** `RENDER_WEB_DEPLOY_HOOK`. Anyone with this link can trigger a build. Keep it out of code, logs and chat.
7. In Render → **Environment**, set `FERROCODE_WEB_ENABLED=1` and choose [**Save only**](https://render.com/docs/configure-environment-variables). This arms the next build. Leave `RENDER_GIT_COMMIT` to Render. Avoid manual deploys.

### Publish and verify

1. Go to [New release](https://github.com/ambuj14sept/ferrocode/releases/new). Create tag `web-v0.1.0` targeting the tested commit on `main`. Check that the branch still points to the tested SHA if selecting the branch. Leave **pre-release** unchecked and publish. Use a new tag such as `web-v0.1.1` for the next release.
2. Check [Verified Render deployment](https://github.com/ambuj14sept/ferrocode/actions/workflows/deploy.yml) → **web-only**. It checks the tag and latest push CI result for the same SHA and [requests that commit from Render](https://render.com/docs/deploy-hooks#deploying-a-specific-git-commit). Ordinary pushes run tests only. A first build can take longer while installing Trunk. If verification times out, check Render's build log and live version before retrying.
3. Visit `/release.json` on the site. Check that `mode` is `web-only`, `commit` is the tested SHA and `assets` is empty. Open a public repository in a private browser window, edit a file and verify Terminal and Builds are absent. To roll back, publish a fresh web tag targeting a previous known-good web commit with passing main CI.

### Add desktop downloads later

Use the [signed release setup](#configure-once-in-the-owners-accounts) when signing identities are ready. Before switching the same site, retire the web hook, change the Render build command and publish directory to the signed settings, and configure the separate production hook. Stable `vX.Y.Z` tags require signed installers. Never publish unsigned test installers as a web release.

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

