// End-to-end test of the terminal: the real app in headless Chrome, the real
// helper (`ferrocoded serve`) and a stand-in for GitHub backed by a real git
// repository (git_github.js), which, like a private repository, lets git in
// only with the token. Nothing leaves this machine except loading Monaco and
// xterm.js from their CDN.
//
//   trunk serve                               (project root, another terminal)
//   cargo build -p ferrocode-helper
//   cd e2e && npm install && npm run test:terminal
//
// macOS only (the helper mounts a folder, which needs no special rights
// there). Environment: APP_URL, CHROME_PATH, HELPER_BIN.

const puppeteer = require('puppeteer-core');
const { spawn, execFileSync } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const net = require('net');
const { readThemes, rgb } = require('./theme_table');

const APP = process.env.APP_URL || 'http://127.0.0.1:8080/';
const OUT = path.join(__dirname, 'out');
const CHROME =
  process.env.CHROME_PATH || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const HELPER = process.env.HELPER_BIN || path.join(__dirname, '..', 'target', 'debug', 'ferrocoded');

// The helper accepts the editor served by `trunk serve` by itself. To test an
// editor served anywhere else (APP_URL), it has to be told that address.
const ALLOW_PAGE = ['http://localhost:8080', 'http://127.0.0.1:8080'].includes(new URL(APP).origin)
  ? []
  : ['--allow-origin', APP];

const results = [];
const consoleLines = [];
function check(name, ok, detail = '') {
  results.push({ name, ok });
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${detail ? `  — ${detail}` : ''}`);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const freePort = () =>
  new Promise((resolve) => {
    const server = net.createServer();
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      server.close(() => resolve(port));
    });
  });
async function until(what, probe, timeout = 30000) {
  const deadline = Date.now() + timeout;
  for (;;) {
    const value = await probe();
    if (value) return value;
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
    await sleep(100);
  }
}

(async () => {
  fs.mkdirSync(OUT, { recursive: true });
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ferrocode-e2e-'));
  const bare = path.join(root, 'site.git');
  const gitEnv = { ...process.env, GIT_CONFIG_GLOBAL: '/dev/null', GIT_CONFIG_NOSYSTEM: '1' };
  const git = (dir, ...args) =>
    execFileSync('git', ['-c', 'user.name=Seed', '-c', 'user.email=seed@example.com', ...args], {
      cwd: dir,
      env: gitEnv,
      encoding: 'utf8',
    }).trim();

  // ---- a small Rust project, as a repository "on GitHub" ---------------------
  const seed = path.join(root, 'seed');
  fs.mkdirSync(path.join(seed, 'src'), { recursive: true });
  fs.writeFileSync(path.join(seed, 'Cargo.toml'), '[package]\nname = "demo"\nversion = "0.1.0"\nedition = "2021"\n');
  fs.writeFileSync(path.join(seed, 'src', 'main.rs'), 'fn main() {\n    println!("hello from demo");\n}\n');
  fs.writeFileSync(path.join(seed, 'README.md'), '# Demo\n');
  fs.writeFileSync(path.join(seed, '.gitignore'), '/target\n');
  git(seed, 'init', '--quiet', '--initial-branch=main');
  git(seed, 'add', '-A');
  git(seed, 'commit', '--quiet', '-m', 'first');
  git(root, 'clone', '--quiet', '--bare', seed, bare);
  git(bare, 'config', 'uploadpack.allowFilter', 'true');
  git(bare, 'config', 'uploadpack.allowAnySHA1InWant', 'true');
  const originHead = () => git(bare, 'rev-parse', 'refs/heads/main');
  const first = originHead();

  const apiPort = await freePort();
  const helperPort = await freePort();
  const TOKEN = 'test-token-123';
  const api = spawn(process.execPath, [path.join(__dirname, 'git_github.js')], {
    env: { ...process.env, PORT: String(apiPort), GIT_REPO: bare, GIT_TOKEN: TOKEN },
    stdio: 'ignore',
  });
  const helperLog = fs.openSync(path.join(OUT, 'terminal-helper.log'), 'w');
  const helper = spawn(
    HELPER,
    ['serve', '--port', String(helperPort), '--cache-dir', path.join(root, 'cache'), '--data-dir', path.join(root, 'data'), '--mount-root', path.join(root, 'mnt'), '--log-level', 'debug', ...ALLOW_PAGE],
    { env: { ...process.env, SHELL: '/bin/sh' }, stdio: ['pipe', 'pipe', helperLog] },
  );
  const API = `http://127.0.0.1:${apiPort}`;
  const pairBrowser = require('./pair')(helper, APP, helperPort);
  await until('the API to start', () => fetch(`${API}/repos/demo/site`).then((r) => r.ok, () => false));

  const browser = await puppeteer.launch({
    executablePath: CHROME,
    headless: 'new',
    args: ['--window-size=1440,900'],
    defaultViewport: { width: 1440, height: 900 },
  });
  const page = await browser.newPage();
  page.on('console', (msg) => consoleLines.push(`[${msg.type()}] ${msg.text()}`));
  page.on('pageerror', (err) => consoleLines.push(`[pageerror] ${err.message}`));
  let cancelNextClose = false;
  page.on('dialog', (dialog) => {
    if (!cancelNextClose) return dialog.accept();
    cancelNextClose = false;
    return dialog.dismiss();
  });

  const text = (sel) => page.$eval(sel, (el) => el.textContent.trim()).catch(() => null);
  const shot = (name) => page.screenshot({ path: path.join(OUT, name) });
  const rowNames = () =>
    page.$$eval('.sidebar .tree .row', (els) =>
      els.map((e) => e.querySelector('.row-name').textContent + (e.querySelector('.row-badge').textContent ? ` [${e.querySelector('.row-badge').textContent}]` : '')),
    );
  const clickRow = async (name) => {
    const handle = await page.evaluateHandle((name) => [...document.querySelectorAll('.sidebar .tree .row')].find((r) => r.querySelector('.row-name').textContent === name), name);
    await handle.asElement().click();
  };
  const modelValue = (p) =>
    page.evaluate((p) => {
      const m = window.monaco.editor.getModels().find((m) => m.uri.scheme === 'ferrocode' && m.uri.path === '/' + p);
      return m ? m.getValue() : null;
    }, p);
  const waitIdle = async () => {
    await sleep(150);
    await page.waitForFunction(() => !document.querySelector('.status-busy')?.textContent, { timeout: 20000 });
    await sleep(250);
  };
  // What the terminal shows (the rows on screen).
  const screen = () =>
    page.$eval('.terminal-host .xterm-rows', (el) => [...el.children].map((row) => row.textContent).join('\n')).catch(() => '');
  let commandCount = 0;
  // Types a command and returns what it printed, once the shell says it is done.
  const run = async (command, timeout = 30000) => {
    const n = ++commandCount;
    await page.click('.terminal-host .xterm');
    await page.keyboard.type(`clear; ${command}; echo "done-${n}"":$?"\n`);
    const shown = await until(`"${command}" to finish`, async () => {
      const now = await screen();
      return new RegExp(`done-${n}:\\d+`).test(now) ? now : null;
    }, timeout);
    // `clear` ran first, so the screen holds exactly this command's output.
    const end = shown.lastIndexOf(`done-${n}:`);
    return `${shown.slice(0, end).trim()}\n[exit ${/done-\d+:(\d+)/.exec(shown.slice(end))[1]}]`;
  };

  const openRepo = async (tab, name, welcome = false) => {
    await tab.click(welcome ? '.welcome .btn-primary' : '.titlebar button');
    await tab.waitForSelector('.dialog');
    const inputs = await tab.$$('.dialog input');
    await inputs[0].evaluate((el) => el.select());
    await inputs[0].type(`demo/${name}`);
    if (welcome) {
      await inputs[2].type(TOKEN);
      await tab.click('.dialog summary');
      await inputs[3].evaluate((el) => el.select());
      await inputs[3].type(API);
    }
    await tab.click('.dialog .btn-primary');
    await tab.waitForFunction(
      (name) => document.querySelector('.titlebar-title')?.textContent.includes(`demo/${name} `) &&
        document.querySelector('.statusbar')?.textContent.includes('Terminal: ready'),
      { timeout: 30000 }, name,
    );
  };
  const selected = (tab) => tab.$eval('.terminal-select', (el) => el.value).catch(() => '');
  const live = async (tab, count, wanted) => {
    await tab.waitForFunction((count, wanted) => {
      const menu = document.querySelector('.terminal-select');
      return menu?.value && menu.options.length === count + 1 && (!wanted || menu.value === wanted)
        && document.querySelector('.terminal-kill:enabled');
    }, { timeout: 30000 }, count, wanted);
    return selected(tab);
  };

  let failed = null;
  try {
    // ---- 1. pair through the address, open the repository -----------------------
    await pairBrowser(page);
    await page.waitForSelector('.welcome');
    check('the pairing secret is removed from the address bar', !(await page.evaluate(() => location.href)).includes('helper='));
    await until('the helper connection', async () => (await text('.statusbar')).includes('Terminal: connected'));
    check('the editor connects to the helper', true);

    await openRepo(page, 'site', true);
    await page.waitForSelector('.sidebar .tree .row', { timeout: 15000 });
    await page.waitForFunction(() => !!window.monaco, { timeout: 30000 });
    await until('the folder to be mounted', async () => (await text('.statusbar')).includes('Terminal: ready'));
    check('opening a repository mounts it through the helper', true);
    let gitHttp = await (await fetch(`${API}/__test/git`)).json();
    check('the helper fetched from the private repository with the token', gitHttp.served > 0, JSON.stringify(gitHttp));
    const secrets = fs.readFileSync(path.join(OUT, 'terminal-helper.log'), 'utf8');
    check('the token is not in the helper log', !secrets.includes(TOKEN) && !secrets.includes(Buffer.from(`x-access-token:${TOKEN}`).toString('base64')));

    // ---- 2. the terminal ------------------------------------------------------------
    await page.click('.statusbar .status-button[title="Toggle the terminal"]');
    await page.waitForSelector('.terminal-host .xterm-rows', { timeout: 30000 });
    await until('a shell prompt', async () => /[$#%] ?$/m.test((await screen()).trimEnd()));
    // (What is said when the machine refuses that is tested in refused.js.)
    check(
      'the helper finds that the folder can be read, and the terminal has nothing to say about it',
      fs.readFileSync(path.join(OUT, 'terminal-helper.log'), 'utf8').includes('can be read from here') && !(await screen()).includes('Network Volumes'),
    );
    const where = await text('.terminal-where');
    check('the terminal panel shows where the repository is mounted', where.endsWith('/mnt/demo/site'), where);
    await shot('t01-terminal.png');

    let out = await run('pwd && ls');
    check('the shell starts in the repository folder', out.includes('/mnt/demo/site') && out.includes('Cargo.toml') && out.includes('src'), out);
    // ---- 2b. the terminal is in the colour theme ------------------------------------
    const themes = readThemes();
    const termColors = () =>
      page.evaluate(() => {
        const host = document.querySelector('.terminal-host');
        const css = (el, property) => (el ? getComputedStyle(el)[property] : null);
        const span = (cls) => host.querySelector(`.xterm-rows span.${cls}`);
        return {
          background: css(host.querySelector('.xterm-viewport'), 'backgroundColor'),
          foreground: css(host.querySelector('.xterm-rows'), 'color'),
          red: css(span('xterm-fg-1'), 'color'),
          green: css(span('xterm-fg-2'), 'color'),
          blue: css(span('xterm-fg-4'), 'color'),
          dim: css(span('xterm-fg-8'), 'color'),
        };
      });
    const termIn = (theme) => ({
      background: rgb(theme.ui.dock_bg),
      foreground: rgb(theme.ui.editor_fg),
      red: rgb(theme.ansi[1]),
      green: rgb(theme.ansi[2]),
      blue: rgb(theme.ansi[4]),
      dim: rgb(theme.ansi[8]),
    });
    const choose = async (name) => {
      await page.click('.status-theme');
      await page.waitForSelector('.picker');
      await page.keyboard.type(name);
      await page.keyboard.press('Enter');
      await page.waitForFunction(() => !document.querySelector('.picker'), { timeout: 5000 });
      await sleep(250);
    };
    await run(`printf '\\033[31mred \\033[32mgreen \\033[34mblue \\033[90mdim\\033[0m plain\\n'`);
    let colors = await termColors();
    check(
      "the terminal is in the theme's colours: background, text and the colours programs print in",
      JSON.stringify(colors) === JSON.stringify(termIn(themes[0])),
      JSON.stringify(colors),
    );
    for (const id of ['dracula', 'github-light']) {
      const theme = themes.find((theme) => theme.id === id);
      await choose(theme.name);
      colors = await termColors();
      check(
        `choosing ${theme.name} recolours the open terminal, what it already shows included`,
        JSON.stringify(colors) === JSON.stringify(termIn(theme)),
        JSON.stringify(colors),
      );
      await shot(`t01-terminal-${id}.png`);
    }
    await choose('Aura Soft');
    check('the terminal still takes what is typed after a change of theme', (await run('echo typed-$((40 + 2))')).includes('typed-42'));

    out = await run('git status --porcelain | wc -l && git log -1 --format=%s');
    check('git works in the folder and sees a clean checkout', /^\s*0\s*\nfirst/.test(out), out);
    out = await run('echo "settings=[$(git config --global --list)]" && git config user.name && git config user.email');
    check('git ignores ~/.gitconfig and commits as the GitHub account', out.includes('settings=[]') && out.includes('Test User') && out.includes('4242+tester@users.noreply.github.com'), out);

    // ---- 3. editor → folder ----------------------------------------------------------
    await clickRow('src');
    await clickRow('main.rs');
    await page.waitForFunction(() => document.querySelector('.editor-host .view-lines')?.textContent.includes('println'), { timeout: 15000 });
    await page.click('.editor-host:not([style*="none"]) .view-lines');
    await page.keyboard.down('Meta');
    await page.keyboard.press('ArrowUp');
    await page.keyboard.up('Meta');
    await page.keyboard.type('// edited in the browser\n');
    await sleep(600);
    out = await run('head -1 src/main.rs && git status --porcelain');
    check('an edit in the editor is in the folder at once', out.includes('// edited in the browser') && out.includes(' M src/main.rs'), out);

    // ---- 4. folder → editor ----------------------------------------------------------
    await run('echo "written by a command" > notes.txt && echo "// appended by a command" >> src/main.rs');
    await until('the new file in the explorer', async () => (await rowNames()).includes("notes.txt [A]"));
    check('a file created in the terminal appears in the explorer', true, (await rowNames()).join(', '));
    const model = await until('the open file to update', async () => {
      const value = await modelValue('src/main.rs');
      return value && value.includes('// appended by a command') ? value : null;
    });
    check('a file changed in the terminal updates in the open editor', model.startsWith('// edited in the browser\n') && model.endsWith('// appended by a command\n'), JSON.stringify(model));

    // ---- 5. build with the installed toolchain and keep the binary ---------------------
    out = await run('cargo build 2>&1 | tail -2', 180000);
    check('cargo (the one installed on this computer) builds the project in the folder', out.includes('Finished'), out);
    out = await run('ls target 2>&1 | head -1; "$CARGO_TARGET_DIR/debug/demo"');
    check('build output stays out of the folder and the binary runs', out.includes('No such file') && out.includes('hello from demo'), out);
    out = await run('ferro store "$CARGO_TARGET_DIR/debug/demo"');
    check('`ferro store` keeps the binary', out.includes('stored demo') && out.includes('executable'), out);
    await page.click('.panel-tabs .panel-tab:nth-child(3)');
    await page.waitForSelector('.build-row');
    const build = await text('.build-row .build-main');
    check('the Builds tab lists it with what it is and where it came from', build.includes('demo') && build.includes('executable') && build.includes('demo/site @') && build.includes('uncommitted changes'), build);
    const downloads = path.join(root, 'downloads');
    fs.mkdirSync(downloads);
    const cdp = await page.createCDPSession();
    await cdp.send('Page.setDownloadBehavior', { behavior: 'allow', downloadPath: downloads });
    await page.click('.build-download');
    const downloaded = await until('the local download', () => {
      const name = fs.readdirSync(downloads).find(n => !n.endsWith('.crdownload'));
      return name && fs.readFileSync(path.join(downloads, name));
    });
    const built = fs.readFileSync(path.join(root, 'cache', 'targets', 'demo', 'site', 'debug', 'demo'));
    check('the stored binary downloads intact', downloaded.equals(built), `${downloaded.length} bytes`);
    await shot('t02-builds.png');

    // ---- 5b. publish it to a release of the repository ---------------------------------
    const publish = '.build-row [title^="Upload to a GitHub release"]';
    await page.click(publish);
    await page.waitForSelector('.build-row a.build-link', { timeout: 30000 });
    let released = await (await fetch(`${API}/__test/releases`)).json();
    const release = released.releases[0] || {};
    check(
      'Publish creates a pre-release tagged at the commit the build came from',
      released.releases.length === 1 && release.tag_name === `ferrocode-build-${first.slice(0, 7)}` && release.target_commitish === first && release.prerelease === true && /not committed/.test(release.body),
      JSON.stringify({ tag: release.tag_name, target: release.target_commitish, prerelease: release.prerelease, body: release.body }),
    );
    const link = await page.$eval('.build-row a.build-link', (a) => a.href);
    const fromRelease = Buffer.from(await (await fetch(link)).arrayBuffer());
    check('the published file is the stored binary, and the row links to it', fromRelease.equals(built) && link.includes(`/releases/download/${release.tag_name}/demo`), link);
    await page.click(publish);
    released = await until('the second upload', async () => {
      const now = await (await fetch(`${API}/__test/releases`)).json();
      return now.uploads === 2 ? now : null;
    });
    check(
      'publishing again replaces the file instead of failing',
      released.deleted === 1 && released.releases.length === 1 && released.releases[0].assets.length === 1 && released.refused === 0,
      JSON.stringify({ uploads: released.uploads, deleted: released.deleted, refused: released.refused }),
    );
    await page.click('.panel-tabs .panel-tab:nth-child(2)');

    // ---- 6. commit in the editor; the folder follows ------------------------------------
    await page.click('.activity[title="Source Control"]');
    await page.click('.commit-message');
    await page.keyboard.type('from the editor');
    await page.click('.commit-box .btn-primary');
    await waitIdle();
    const second = originHead();
    check('committing in the editor creates a real commit', second !== first && git(bare, 'log', '-1', '--format=%s', 'main') === 'from the editor', second);
    check('the commit holds the changes from both the editor and the terminal', git(bare, 'show', 'main:notes.txt') === 'written by a command' && git(bare, 'show', 'main:src/main.rs').startsWith('// edited in the browser') && git(bare, 'ls-tree', '-r', '--name-only', 'main').includes('Cargo.lock'));
    out = await until('the folder to move to the new commit', async () => {
      const shown = await run('git rev-parse HEAD && git status --porcelain | wc -l');
      return shown.includes(second) ? shown : null;
    });
    check('the folder follows to the new commit and is clean', /\n\s*0\s*\n/.test(out), out);

    // ---- 7. commit and push in the terminal; the editor follows --------------------------
    out = await run('echo "more" >> notes.txt && git commit --quiet -am "from the terminal" && git push --quiet origin main', 60000);
    check('git commit and git push work in the terminal', out.endsWith('[exit 0]'), out);
    gitHttp = await (await fetch(`${API}/__test/git`)).json();
    check('git in the terminal was refused without the token, then got it from the helper and pushed', gitHttp.refused > 0 && gitHttp.pushes > 0, JSON.stringify(gitHttp));
    out = await run(`env | grep -c "${TOKEN}"; git config --list | grep -c "${TOKEN}"; grep -c "${TOKEN}" "$(git rev-parse --git-dir)/config"`);
    check('the token is in neither the terminal environment nor any git setting', /^0\s*\n0\s*\n0\s*\n\[exit/.test(out), out);
    // The same server under another name is another address: no token for it.
    const before = await (await fetch(`${API}/__test/git`)).json();
    out = await run(`GIT_TERMINAL_PROMPT=0 git ls-remote http://localhost:${apiPort}/demo/site.git 2>&1 | tail -1`);
    const after = await (await fetch(`${API}/__test/git`)).json();
    const helperSaid = fs.readFileSync(path.join(OUT, 'terminal-helper.log'), 'utf8');
    check(
      'git is not given the token for any other address',
      after.refused > before.refused && after.served === before.served && helperSaid.includes(`the token is only given to http://127.0.0.1:${apiPort}`),
      out.split('\n')[0],
    );
    const third = originHead();
    check('the push reached the repository', third !== second && git(bare, 'log', '-1', '--format=%an <%ae> %s', 'main') === 'Test User <4242+tester@users.noreply.github.com> from the terminal', third);
    await until('the editor to follow the push', async () => (await text('.statusbar')).includes(third.slice(0, 7)));
    await waitIdle();
    const changes = await text('.statusbar .status-button[title="Show Source Control"]');
    check('the editor follows to the pushed commit with nothing left to commit', changes === 'No changes', changes);

    // ---- 8. reload: everything reconnects, and the shell was never gone ------------------------
    await run('KEPT=still-here; echo "before-$((6 * 7))"');
    await page.reload({ waitUntil: 'networkidle2' });
    await until('the folder after a reload', async () => (await text('.statusbar')).includes('Terminal: ready'));
    await page.click('.statusbar .status-button[title="Toggle the terminal"]');
    await page.waitForSelector('.terminal-host .xterm-rows', { timeout: 30000 });
    const replayed = await until('the terminal to show what it showed before', async () => {
      const now = await screen();
      return now.includes('before-42') && /[$#%] ?$/m.test(now.trimEnd()) ? now : null;
    });
    check('after a reload the terminal shows what it showed before', true, replayed.trim());
    out = await run('echo "kept=[$KEPT]" && git log -1 --format=%s && cat notes.txt');
    check('it is the same shell, in the same folder', out.includes('kept=[still-here]') && out.includes('from the terminal') && out.includes('more'), out);
    await shot('t03-after-reload.png');

    // ---- 9. a new shell on request ---------------------------------------------------------------
    await page.click('.terminal-toolbar [title="End this shell and start a new one"]');
    await until('a new shell', async () => {
      const now = await screen();
      return now.includes('ferro store <file>') && !now.includes('before-42') && /[$#%] ?$/m.test(now.trimEnd());
    });
    out = await run('echo "kept=[$KEPT]"');
    check('the restart button starts a fresh shell', out.includes('kept=[]'), out);

    // ---- 9b. separate browser storage, one helper and one live list ----
    const firstId = await live(page, 1);
    await run('WHERE=original');
    const otherContext = await browser.createBrowserContext();
    const other = await otherContext.newPage();
    other.on('pageerror', (err) => consoleLines.push(`[pageerror] ${err.message}`));
    other.on('dialog', (dialog) => dialog.accept());
    await pairBrowser(other);
    await other.waitForSelector('.welcome .btn-primary');
    await openRepo(other, 'site', true);
    await other.click('.statusbar .status-button[title="Toggle the terminal"]');
    await live(other, 1, firstId);
    await page.bringToFront();
    await page.click('.terminal-new');
    const secondId = await live(page, 2);
    await live(other, 2, firstId);
    check('both browsers see the new shell and keep independent selections', firstId !== secondId &&
      await other.$eval('.terminal-select', (menu, id) => [...menu.options].some((o) => o.value === id), secondId));
    out = await run('echo "var=[$WHERE]"; WHERE=second');
    check('the second shell has its own environment', out.includes('var=[]'), out);

    // Switch folders while the terminal is visible, then return to shell two.
    await openRepo(page, 'splitproxy');
    await live(page, 1);
    out = await run('pwd; echo "var=[$WHERE]"');
    check('opening a different repository switches the actual shell', out.includes('/mnt/demo/splitproxy') &&
      out.includes('var=[]') && (await text('.terminal-where')).endsWith('/mnt/demo/splitproxy'), out);
    await live(other, 2, firstId);
    await openRepo(page, 'site');
    await live(page, 2, secondId);
    out = await run('echo "var=[$WHERE]"');
    check('returning to the first repository restores the selected shell', out.includes('var=[second]'), out);

    await other.select('.terminal-select', secondId);
    await live(other, 2, secondId);
    await run('echo "joined-$((40 + 2))"');
    await other.waitForFunction(() => document.querySelector('.terminal-host .xterm-rows')?.textContent.includes('joined-42'));
    check('the second browser can join the shell and see live output', true);
    await page.click('.terminal-host .xterm');
    await page.keyboard.type('sleep 30\n');
    await sleep(500);
    cancelNextClose = true;
    await page.click('.terminal-kill');
    await until('the busy prompt to be cancelled', () => !cancelNextClose, 5000);
    await live(page, 2, secondId);
    check('cancelling a busy close keeps the same terminal', (await selected(other)) === secondId);
    await other.bringToFront();
    await other.click('.terminal-kill');
    for (const tab of [page, other]) {
      await tab.waitForSelector('.terminal-empty');
      await tab.waitForFunction((id) => {
        const menu = document.querySelector('.terminal-select');
        return menu && !menu.value && menu.options.length === 2 && menu.options[1].value === id;
      }, {}, firstId);
    }
    check('trash ends just the selected shell in both browsers without creating a replacement', true);
    await otherContext.close();
    await page.bringToFront();
    await page.select('.terminal-select', firstId);
    await live(page, 1, firstId);
    out = await run('echo "var=[$WHERE]"');
    check('the first shell survived', out.includes('var=[original]'), out);

    // ---- 10. more output than anyone can read ----------------------------------------------------
    const floodStarted = Date.now();
    out = await run('yes "all work and no play makes jack a dull boy" | head -c 60000000; echo "after-$((20 + 3))"', 120000);
    check('the terminal survives 60 MB of output and is usable right after', out.includes('after-23') && out.endsWith('[exit 0]'), `${((Date.now() - floodStarted) / 1000).toFixed(1)}s; ends: ${out.slice(-60).replace(/\n/g, ' | ')}`);
    out = await run('echo "alive-$((2 + 3))"');
    check('commands still run after the flood', out.includes('alive-5'), out);

    const errors = consoleLines.filter((line) => line.startsWith('[pageerror]') || (line.startsWith('[error]') && !line.includes('favicon')));
    check('no errors in the browser console', errors.length === 0, errors.slice(0, 3).join(' | '));
  } catch (error) {
    failed = error;
    console.log(`FAIL  the run stopped: ${error.message}`);
    await shot('t99-failure.png').catch(() => {});
    console.log('---- terminal ----\n' + (await screen()));
  } finally {
    fs.writeFileSync(path.join(OUT, 'terminal-console.log'), consoleLines.join('\n'));
    await browser.close();
    helper.kill('SIGTERM');
    await new Promise((resolve) => helper.on('exit', resolve));
    api.kill();
    for (const name of ['site', 'splitproxy']) {
      try {
        execFileSync('/sbin/umount', [path.join(root, 'mnt', 'demo', name)], { stdio: 'ignore' });
      } catch (_) {
        /* already unmounted, as it should be */
      }
    }
    fs.rmSync(root, { recursive: true, force: true });
  }

  const passed = results.filter((r) => r.ok).length;
  console.log(`\n${passed}/${results.length} checks passed${failed ? ' (stopped early)' : ''}`);
  process.exit(failed || passed !== results.length ? 1 : 0);
})();
