# ferrocode

A VS Code-style code editor that runs in the browser and commits straight to
GitHub. The editor is a static site. Browser-only editing talks directly
to the GitHub API and requires no local checkout.

An optional desktop helper runs terminals on your computer. Standard mode
prepares a complete Git working directory in per-user application data.
macOS also has an on-demand mount. You can keep editing without either.
See [desktop setup and release verification](docs/releases.md).

Written in Rust: the editor compiles to WebAssembly, the helper to a native
program. The editing surface is Monaco (the editor component of VS Code) and
the terminal is xterm.js.

## Run it

```sh
rustup target add wasm32-unknown-unknown   # once
cargo install trunk --locked               # once
trunk serve --open                         # the editor, at http://127.0.0.1:8080
```

To test the download and launch buttons on a Mac, use the
[local Mac preview](docs/releases.md#mac-download-preview) on port 8080.
For CLI development, start the helper in another terminal.

```sh
cargo run -p ferrocode-helper -- serve
```

Click **Terminal → Connect** and match the site and request ID shown locally.
Enter the eight-digit code in that browser within 75 seconds. Approve the
repository destination separately. After pairing, the browser remembers the
helper. Only authorize sites you trust to run commands on your computer.

This checkout uses protocol 4. Finish active commands before replacing an
older helper. Update both components together, reload and pair again.

**"Operation not permitted" in the terminal.** macOS counts a mounted
repository as a network volume and decides who may read one by the
application a program was started from. Start the helper from an application
that is not allowed to (the terminal inside an editor, say) and the folder is
mounted, but commands in it cannot read the files: `cargo build` stops at
"failed to read …/Cargo.toml: Operation not permitted". The helper notices,
and says so in its log, in the editor and above the terminal's first prompt,
naming the application.
To allow it: System Settings → Privacy & Security → Files & Folders → that
application → Network Volumes, then run the command again (quit and reopen
the application if it still fails). If the application is not listed there,
`tccutil reset SystemPolicyNetworkVolumes <its bundle id>` (for Visual Studio
Code, `com.microsoft.VSCode`) makes macOS ask again the next time. Starting
the helper from a terminal application that is already allowed works too.

### Hosting the editor

Use Trunk for local development. To ship the editor with Terminal and Builds
before publisher certificates are available, [publish the terminal beta](docs/releases.md#publish-the-terminal-beta-on-render).
The beta includes a project signature for release integrity. Windows and
macOS may block installation. Keep security protections enabled.

For publisher-signed installers, follow the
[stable release workflow](docs/releases.md#configure-once-in-the-owners-accounts).
The optional [browser-only build](docs/releases.md#launch-the-web-editor-on-render)
omits Terminal, Builds and installer downloads.
The full build hosts the editor, icons and terminal libraries together.
The companion accepts exactly the HTTPS origin configured at build time.
Local development binaries also support additional pages through
`--allow-origin`. Modern browsers can ask for local network access.

## Using it

1. **Open repository**: enter `owner/repo` or paste a GitHub URL. Public
   repositories open without a token, read-only.
2. To commit, or to open a private repository, add a
   [fine-grained access token](https://github.com/settings/personal-access-tokens/new)
   with **Contents: Read and write** on that repository.
3. Edit. Changes are stored in the browser as you type and survive a reload.
   The explorer and tabs mark files `M` / `A` / `D`.
4. **Source Control** (second icon): review diffs, type a message, **Commit &
   push**. Optionally push to a new branch instead.
5. **Colour theme**: click the theme's name in the status bar (see
   [Themes](#themes)).

With the helper running:

6. **Terminal** (status bar, or the terminal icon): your login shell, in a
   folder shown in the terminal toolbar. An
   edit in the editor is in that folder at once; a file a command changes
   shows up in the editor.
7. `git` works there: `status`, `diff`, `commit`, `push`, `pull`. Commits
   are made as your GitHub account, and your own `~/.gitconfig` is not used.
8. Build with whatever is installed. `cargo` writes to `$CARGO_TARGET_DIR`,
   inside the standard workspace or outside the on-demand mount. Keep a result with `ferro store <file>`; the
   **Builds** tab then lists it, to download, publish to a GitHub release,
   or delete.

### Terminals in more than one browser

Open the same repository and branch with the same GitHub credentials in
each paired browser. The terminal menu lists the shells for that repository.
Choose **+** to start a separate shell or select a terminal to join it.
Browsers on the same shell share input, commands and recent output. Each
tab can select a different shell.

Opening a different repository switches the panel to a shell in that
repository. Return to the first repository in that tab to resume the last
selected shell. A reload also restores the selection. If the shell is
gone, the editor joins the first live shell or starts one.

**Trash** ends the selected shell for everyone viewing it. The panel stays
empty until you choose another shell or create one. **Restart** ends that
shell and creates a fresh one for your tab. Both ask for confirmation when
the helper detects a running command.

Closing a browser tab leaves the shells running. By default the helper
unmounts a folder after ten minutes with no attached editor and no detected
running commands. Explicitly closing the repository in the last editor,
unmounting the folder or stopping the helper ends its shells.

## Themes

Click the theme's name in the status bar, or the palette icon at the bottom
of the activity bar. Type to filter (`dark` and `light` filter by kind). The
arrow keys and the pointer show the whole window in a theme before you choose
it: the interface, the code and the terminal. Enter or a click keeps it; Esc
or a click outside goes back. The choice is remembered in the browser and is
on screen before the app has loaded, so a reload does not flash another theme
first.

38 are built in. **Aura** is the default, with the colours and roles it has
in [opencode](https://github.com/sst/opencode).

| | |
|---|---|
| Dark (28) | Aura, Aura Dark, Aura Soft Dark, Dracula, One Dark Pro, Tokyo Night, Tokyo Night Storm, Catppuccin Mocha, Catppuccin Macchiato, GitHub Dark, GitHub Dark Dimmed, Night Owl, Nord, Gruvbox Dark, Monokai, Solarized Dark, Ayu Dark, Ayu Mirage, Rosé Pine, Rosé Pine Moon, Everforest Dark, Kanagawa, Vesper, Shades of Purple, Cobalt2, SynthWave '84, Vitesse Dark, Dark Modern |
| Light (10) | GitHub Light, Catppuccin Latte, Solarized Light, One Light, Tokyo Night Light, Rosé Pine Dawn, Ayu Light, Gruvbox Light, Everforest Light, Light Modern |

Each is its theme as published for VS Code (all MIT-licensed; names and
versions are at the top of `core/src/theme/builtin.rs`), reduced to the
colours this editor uses: 45 for the interface, 17 for code, 3 for brackets
and the terminal's 16. A colour is changed only where something could not be
read otherwise. The rules are listed in that file and checked for every theme
by `cargo test -p ferrocode-core`.

A theme is one entry in that table. Everything shown is worked out from it in
`core/src/theme.rs`: the stylesheet's variables, Monaco's theme (including
how strongly a changed line is tinted, so that comments on it stay readable)
and the terminal's colours. `style.css` has no colours of its own apart from
the default theme's variables. To add a theme, add an entry; the tests say
what is wrong with it.

## How the editor works

| Concern | Approach |
|---|---|
| Reading a repo | One `git/trees?recursive=1` call lists every file. Contents are fetched per file when opened, then cached in IndexedDB by blob SHA. |
| Local changes | Only files that differ from the repository are stored (IndexedDB, keyed by repo and branch). A file counts as changed when its git blob SHA differs from the tree's, so typing an edit and undoing it leaves no change. |
| Commit & push | GitHub Git Data API: read branch head → upload blobs → create tree on top of the current tree → create commit → move the branch ref. |
| Other people's commits | If the branch moved, it is pulled first. A file changed both locally and remotely is a conflict and blocks the commit until you keep your version or discard it. The ref update is never forced. |
| Auth | A personal access token in `localStorage`, sent to the GitHub API and, when one is paired, to the helper on this computer. (GitHub's OAuth login needs a server-side secret, so it cannot be done from a static page.) |

## How the macOS on-demand backend works

`ferrocoded serve` waits for the editor on `127.0.0.1`. When the editor opens
a repository, the helper shows it as a folder and starts a shell there when
asked.

| Concern | Approach |
|---|---|
| Showing the folder | The helper runs a small NFS server on a random local port and mounts it with the system's own `mount_nfs`. No kernel extension and no admin password on macOS. |
| Names and sizes | The editor passes the file list it already has, so listing folders and checking files downloads nothing. (`ferrocoded mount` asks GitHub once per commit and keeps the answer.) |
| File contents | Kept in a private git repository that starts with no file contents (a blobless partial clone). They are requested from GitHub by id over git's protocol, many per request, the first time something reads them. |
| What to download | When a file is opened, the widest folder around it that fits `--read-ahead-mb` (default 16) comes with it. A build therefore downloads what the compiler reads, in the order it reads it, in a few requests. |
| Next session | The paths that were read are recorded. The next time the repository is opened, the missing or changed ones are downloaded in one request before they are asked for. A path not read for five sessions is forgotten. |
| Changing files | A file is copied aside the first time it is written; the commit underneath is never modified. Changed files are kept in the cache and survive unmounting and restarts. |
| `git` in the folder | `.git` points at the private repository, and the helper writes git's index itself, so `git status` is immediate and downloads nothing. |
| Your git set-up | Every git process, including those you run in the terminal, runs with `~/.gitconfig` and the system config switched off. Name and e-mail come from your GitHub account. |
| The token | Git asks the helper for it (a credential helper talking over a private socket) and gets it only for the repository's own protocol and host. It is never written to disk, put on a command line or logged. |
| The terminal | Your login shell on a pseudo-terminal. The helper keeps its last 256 KB of output; each page follows that at its own pace. A program that prints without end therefore cannot use up memory or hold the shell up, and a page that falls behind skips ahead. |
| Builds | `ferro store` copies the file into the cache and records what it is (from its first bytes), the repository, branch and commit, and whether there were uncommitted changes. Publishing uploads it to a pre-release tagged `ferrocode-build-<first 7 characters of the commit>`. |

### Keeping the editor and the folder in step

- **Editor → folder.** Every edit, new file, deletion and discard is applied
  to the folder as it happens.
- **Folder → editor.** Changes made by commands are collected for 200 ms and
  then sent, if the file is text, at most 2 MB, and not ignored by git. Build
  output and binaries stay in the folder only.
- **When a page connects**, each file changed on either side is compared with
  what both last agreed on. Changed on one side: that side's version is used.
  Changed on both: the editor's version is used, and the folder's is saved
  under `conflicts/` in the cache instead of being lost.
- **Commits.** The folder always sits on a commit that GitHub has. Commit in
  the editor and the folder moves to the new commit; push or pull in the
  terminal and the editor follows. While the terminal has commits that are
  not pushed, the status bar says so and the editor will not commit to that
  branch (`git push` first), so the two cannot diverge.

### Who can reach the helper

- It listens on `127.0.0.1` only and rejects requests for any other host
  name.
- The helper checks the local host and exact browser origin. Each pairing
  gets a separate credential. A non-extractable browser key signs a fresh
  challenge for each connection and download. Tickets expire after 15 seconds
  and can be used once. Revoke a browser in the companion to close its sessions.
- Paths, names, commit ids and the repository address sent by the editor are
  checked before use.
- The folder's NFS server is on `127.0.0.1` too; its export name and file
  handles carry secrets generated for each run.

What this does not protect against: a program already running as you can read
your private files, and anything you run in the terminal runs as you. It is
your shell.

### Where things are kept

The on-demand backend uses a cache folder (`~/Library/Caches/ferrocode` on macOS,
or `--cache-dir`):

```
repos/<owner>/<repo>.git        the private git repository (downloaded contents)
work/<owner>/<repo>/<branch>/   files changed in the folder, and sync bookkeeping
targets/<owner>/<repo>/         CARGO_TARGET_DIR for the terminal
artifacts/                      builds kept with `ferro store`
file-lists/, read-records/      what each commit contains; what was read
```

Deleting the folder loses nothing that is on GitHub, but does lose uncommitted
changes made in the terminal that the editor does not hold (binaries, ignored
files) and stored builds.

### Without the editor

```sh
mkdir /tmp/rg
ferrocoded mount BurntSushi/ripgrep /tmp/rg       # Ctrl+C unmounts
cd /tmp/rg && CARGO_TARGET_DIR=/tmp/rg-target cargo build --locked
```

Set `GITHUB_TOKEN` for private repositories. `ferrocoded --help` lists the
options.

Measured on ripgrep (231 files, 3.2 MB; 96 of them read by `cargo build`):
starting takes about 4 s, the first build downloads everything it needs in one
request of about 2 s, and once files are on the device a build through the
folder takes the same time as a build from a clone. With `--read-ahead-mb 0`
the same build made 97 requests and took over four minutes on a slow
connection.

Also built this way, from the editor's terminal with what was installed:
`antirez/kilo` (`make`, 2 s) and `redis/redis` (1,963 files, 24 MB;
`make -j8` in under a minute, with 468 of the files read). A repository
smaller than `--read-ahead-mb` is downloaded more or less whole, since that
costs less than asking for it piece by piece.

## Layout

```
core/                 pure Rust shared by both sides; unit-tested natively
  git.rs              git blob hashing
  changes.rs          working set, status, conflicts, commit planning
  tree.rs             explorer rows, file filter, path validation
  repo_ref.rs         parsing owner/repo and GitHub URLs
  protocol.rs         the messages between editor and helper
  terminal_view.rs    terminal selection and close/restart state for each tab
  theme.rs            colour themes, and what the page, Monaco and the
                      terminal are told for one; theme/builtin.rs is the table
src/                  the editor (WebAssembly, Leptos)
  github.rs           REST client; logs every request
  storage.rs          IndexedDB + localStorage
  actions.rs          open, edit, pull, commit
  helper.rs           the connection to the helper; terminal and builds
  logging.rs          logger → console + Output panel
  theme.rs            showing a theme and remembering the choice
  editor.rs           bindings for js/monaco_bridge.js
  ui/                 components
js/                   the only JavaScript: thin wrappers over Monaco, and over
                      WebSocket and xterm.js
helper/               the native helper (ferrocoded)
  server.rs           what the editor talks to; sessions and terminals
  workspace.rs        one repository opened as a folder
  fs.rs               the folder: a commit plus the files changed on top of it
  gitstore.rs         the private git repository, isolated from your git config
  fetcher.rs          what to download and when; one download per file
  mount.rs            mounting and unmounting
  access.rs           whether the machine lets the folder be read, and what
                      to say when it does not
  sync.rs             folder → editor, and bringing both in line on connect
  terminal.rs         the shell and its output
  ipc.rs              `ferro store` and git's credential helper
  artifacts.rs        stored builds and publishing
e2e/                  headless-Chrome tests
```

## Logging

The editor logs through the `log` crate to two places: the browser console
(colour-coded) and the in-app **Output** panel (bottom-left icon, or "Output"
in the status bar), which can filter by level, clear, and download the log as
a file. The helper logs to its own terminal, with timestamps, and its lines
also appear in the Output panel of connected editors.

- `error` a requested action failed
- `warn` worked, but needs attention (conflict, low rate limit, truncated tree)
- `info` user actions and each step of long operations (`commit [3/5] …`,
  `publish [2/3] …`), every download the helper makes
- `debug` every API request and response (status, duration, rate limit,
  GitHub request id), storage operations, each file synced either way
- `trace` per-keystroke editor events

The capture level is chosen in the Output panel and remembered; the helper
takes `--log-level`. The token is never logged; only its length is.

## Tests

```sh
cargo test -p ferrocode-core            # 37 unit tests
cargo test -p ferrocode-helper          # 43 unit tests + 1 end-to-end; macOS, needs git

trunk serve                             # in one terminal
cd e2e && npm install
npm test                                # 52 browser checks against a mock GitHub API
npm run test:themes                     # 46 browser checks of the themes, all 38 of them
cargo build -p ferrocode-helper
npm run test:terminal                   # browser checks with the real helper
npm run test:refused                    # 6 more: the machine refuses to let the folder be read
npm run smoke -- owner/repo ['command' ...]   # optional: against github.com itself
```

- `npm test` drives the editor in headless Chrome against
  `e2e/mock_github.js`, an in-memory implementation of the GitHub endpoints
  the app uses. It covers opening, editing, persistence across reload,
  add/delete, commit, pull-then-commit, conflicts and pushing to a new
  branch, and asserts on what landed in the mock repository.
- `npm run test:themes` chooses every theme in the app and compares what is
  on the page with the table in `core/src/theme/builtin.rs`: the interface,
  the editor and the colours of a comment, keywords, a string, a number and
  a type in it. It also covers the list of themes (filter, arrow keys,
  pointer, Enter, Esc), that a reload comes up in the chosen theme before the
  app has loaded, and writes a screenshot of each theme to
  `e2e/out/themes/` (`index.html` there shows them side by side).
- `cargo test -p ferrocode-helper` includes a test that starts the real
  helper and drives it over its WebSocket the way the editor does: who may
  connect, a mounted folder, a shell, sync both ways, commit and push from
  the terminal, stored builds, a page reload, two pages on one shell, and a
  program printing 48 MB while the page is not reading.
- `npm run test:terminal` puts it all together: the editor in Chrome, the
  real helper, and `e2e/git_github.js`, a stand-in for GitHub backed by a real
  git repository that, like a private repository, lets git in only with the
  token. It builds a Rust project with the installed `cargo` in the mounted
  folder, stores and publishes the binary, and commits from both sides. It
  also checks that the terminal is in the theme's colours and is recoloured
  when the theme changes. Two separate Chrome profiles exercise the shared
  terminal list, a repository switch, joining a shell and killing it.
- `npm run test:refused` starts the helper under a restriction that refuses
  every read inside the mounted folder (`sandbox-exec`), which is what macOS
  does to a helper started from an application without "Network Volumes".
  It checks that the editor, the helper's log and the terminal each say why
  and which setting allows it, that a command in the terminal is indeed
  refused, and that the editor itself still opens files. The restriction
  also keeps the helper from finding out which application started it, so
  the wording that names the application is covered by unit tests only.
- `npm run smoke` is the only one that talks to GitHub. It opens a real
  repository (default `rust-lang/cfg-if`) and a file of it, mounts it and
  runs `git log`, `git status` and `git fetch` in the terminal: 7 checks.
  Each command given after the repository is typed into the terminal too and
  must succeed, which is how to try a build with what is installed:
  `npm run smoke -- BurntSushi/ripgrep 'cargo build --offline --locked'`.
  Nothing is committed or pushed. With `GITHUB_TOKEN` set it does the same
  for a private repository.

The others use the network only to load Monaco and xterm.js.

Every suite takes the editor's address from `APP_URL` (default
`http://127.0.0.1:8080/`), and the two that start the helper tell it to
accept that address. So what will be deployed can be tested as it will be
served, from a sub-path and without `trunk serve`:

```sh
trunk build --release --public-url /ferrocode/ --dist /tmp/site/ferrocode
python3 -m http.server 8081 --bind 127.0.0.1 --directory /tmp/site &
cd e2e && export APP_URL=http://127.0.0.1:8081/ferrocode/
npm test && npm run test:themes && npm run test:terminal
```

and the deployed site itself with `APP_URL=https://your.host/ferrocode/`.

## Limits and known gaps

- **GitHub only.** GitHub Enterprise Server works by setting the API address
  in the open dialog. GitLab and Bitbucket are not supported.
- **Platform testing is incomplete.** Standard folders are the default on
  Windows and Linux. See [the verification log](docs/terminal-portability.md)
  for the current test results.
- **Not yet run against github.com with a token.** Private repositories,
  pushing from the terminal and publishing a release are tested against the
  local stand-in only. Public repositories on github.com are covered by
  `npm run smoke`.
- **One mounted branch per repository.** Different repositories can be
  mounted at once. Switching a mounted repository to a different branch
  asks for confirmation and ends its shells in all browsers.
- Each repository has its own address. Within one browser, the editor asks
  before taking over editing from another tab on the same repository and
  branch. The terminal menu is shared by browsers paired to the same helper.
- **Text files up to 2 MB** in the editor. Binary and larger files are listed
  but not editable; commits preserve them untouched. In the folder they are
  ordinary files.
- **No rename or folder operations in the editor**; use the terminal, or
  create the new file and delete the old.
- **Code is coloured more coarsely than in VS Code.** Monaco's own grammars
  tell keywords, types, strings, numbers and comments apart, but in most
  languages not a function's name from any other name, so a theme shows fewer
  of its colours in code than it does there.
- **Themes were checked in Chrome only.** The stylesheet uses `color-mix()`,
  which needs Chrome 111, Firefox 113 or Safari 16.2.
- **Very large repositories:** GitHub truncates the recursive file list at
  about 100,000 entries; the explorer warns when that happens.
- **Conflicts are whole-file** (keep mine / discard mine); there is no
  three-way merge.
- **A hosted editor needs the browser's permission to reach the helper.**
  Chrome asks the user before a public page may connect to `127.0.0.1`
  (local network access), and other browsers have their own rules. This has
  not been tried from a public https address: the optimised build was tested
  served from a sub-path at another local address, which browsers do not
  restrict.
- Development builds served directly by Trunk still load editor libraries
  from the CDN. Use the packaged web build for distribution.
- Anonymous use is limited by GitHub to 60 API requests per hour.
