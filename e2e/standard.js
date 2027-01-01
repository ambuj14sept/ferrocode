// End-to-end test of the standard working directory: the same app in
// headless Chrome and the same real helper (`ferrocoded serve`) as
// terminal.js, but the repository's files are a plain Git working
// directory — nothing is mounted, no macOS folders, nothing to install
// beyond git itself. This is the portability promise: a terminal opens a
// shell over the whole repository, builds in place, commits and pushes.
//
//   trunk serve                               (project root, another terminal)
//   cargo build -p ferrocode-helper
//   cd e2e && npm install && npm run test:standard
//
// Runs on macOS and Linux alike: FERROCODE_STANDARD_FOLDERS tells the
// helper to use a working directory where it would otherwise mount.
// Environment: APP_URL, CHROME_PATH, HELPER_BIN.

const puppeteer = require('puppeteer-core');
const { spawn, execFileSync } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const net = require('net');

const APP = process.env.APP_URL || 'http://127.0.0.1:8080/';
const OUT = path.join(__dirname, 'out');
const CHROME =
  process.env.CHROME_PATH || (process.platform === 'darwin' ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
    : process.platform === 'win32' ? 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe' : '/usr/bin/google-chrome');
const HELPER = process.env.HELPER_BIN || path.join(__dirname, '..', 'target', 'debug', process.platform === 'win32' ? 'ferrocoded.exe' : 'ferrocoded');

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
  // Git for Windows rejects Node's device path for os.devNull. Keep the
  // seed and the HTTP remote on one empty config outside the repository.
  const config = path.join(root, 'empty.gitconfig');
  fs.writeFileSync(config, '', { flag: 'wx' });
  const gitEnv = { ...process.env, GIT_CONFIG_GLOBAL: config, GIT_CONFIG_NOSYSTEM: '1' };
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
    env: {
      ...process.env, PORT: String(apiPort), GIT_REPO: bare, GIT_TOKEN: TOKEN,
      FERROCODE_TEST_GIT_CONFIG: config,
    },
    stdio: 'ignore',
  });
  const helperLog = fs.openSync(path.join(OUT, 'standard-helper.log'), 'w');
  const helper = spawn(
    HELPER,
    ['serve', '--port', String(helperPort), '--cache-dir', path.join(root, 'cache'), '--data-dir', path.join(root, 'data'), '--log-level', 'debug', ...ALLOW_PAGE],
    {
      env: {
        ...process.env, FERROCODE_STANDARD_FOLDERS: '1',
        ...(process.platform === 'win32' ? {} : { SHELL: '/bin/sh' }),
      },
      stdio: ['pipe', 'pipe', helperLog],
    },
  );
  fs.closeSync(helperLog); // The child has its own copy.
  const API = `http://127.0.0.1:${apiPort}`;
  const pairBrowser = require('./pair')(helper, APP, helperPort);
  await until('the API to start', () => fetch(`${API}/repos/demo/site`).then((r) => r.ok, () => false));

  const browser = await puppeteer.launch({
    executablePath: CHROME,
    browser: process.env.BROWSER || 'chrome',
    headless: true,
    args: ['--window-size=1440,900'],
    defaultViewport: { width: 1440, height: 900 },
  });
  console.log('Browser under test', await browser.version());
  const page = await browser.newPage();
  page.on('console', (msg) => consoleLines.push(`[${msg.type()}] ${msg.text()}`));
  const trackErrors = tab => tab.on('pageerror', err => {
    const stage = results.at(-1)?.name || 'startup';
    consoleLines.push(`[pageerror] after ${stage}: ${err.message}\n${err.stack || ''}`);
  });
  trackErrors(page);
  page.acceptPrompt = dialog => dialog.accept();
  page.on('dialog', page.acceptPrompt);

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

  const logText = () => fs.readFileSync(path.join(OUT, 'standard-helper.log'), 'utf8');
  const redact = value => String(value)
    .replaceAll(Buffer.from('x-access-token:' + TOKEN).toString('base64'), '[redacted]')
    .replaceAll(TOKEN, '[redacted]');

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
    try {
      await tab.waitForFunction(name => {
        const error = document.querySelector('.dialog .notice-error')?.textContent;
        if (error) throw new Error(error);
        const status = document.querySelector('.statusbar')?.textContent || '';
        if (status.includes('Terminal: project unavailable')) throw new Error('Helper refused checkout');
        return document.querySelector('.titlebar-title')?.textContent.includes(`demo/${name} `) &&
          status.includes('Terminal: ready');
      }, { timeout: 30000 }, name);
    } catch (error) {
      const ui = await tab.evaluate(() => ({
        title: document.querySelector('.titlebar-title')?.textContent,
        terminal: document.querySelector('.statusbar [title="Toggle the terminal"]')?.textContent,
        error: document.querySelector('.dialog .notice-error, .toast-error .toast-text')?.textContent,
      })).catch(() => 'page unavailable');
      const git = await fetch(API + '/__test/git', { signal: AbortSignal.timeout(2500) })
        .then(r => r.json()).catch(() => 'test Git server unavailable');
      const helperLines = logText().split(/\r?\n/);
      const helperError = helperLines.filter(line => line.includes('could not open the repository')).at(-1);
      const steps = helperLines.filter(line => line.includes('checkout step: git ')).slice(-5);
      throw new Error(redact(`Opening demo/${name} failed (${error.message}) ` +
        JSON.stringify({ ui, git, helperError, steps })));
    }
  };

  let failed = null;
  try {
    // ---- 1. pair with a one-time code, open the repository -----------------------
    await pairBrowser(page);
    await page.waitForSelector('.welcome');
    await until('the helper connection', async () => (await text('.statusbar')).includes('Terminal: connected'));
    check('the editor connects to the helper', true);

    await openRepo(page, 'site', true);
    await page.waitForSelector('.sidebar .tree .row', { timeout: 15000 });
    await page.waitForFunction(() => !!window.monaco, { timeout: 30000 });
    check('opening a repository brings its files into the editor', true);
    let gitHttp = await (await fetch(`${API}/__test/git`)).json();
    check('the helper fetched from the private repository with the token', gitHttp.served > 0, JSON.stringify(gitHttp));

    // ---- 2. the folder is a plain Git working directory --------------------------
    check(
      'the repository is a Git working directory with every file (not a mount)',
      logText().includes('a Git working directory with every file') && !logText().includes('could not mount the on-demand folder'),
      logText().split('\n').filter((l) => l.includes('working directory')).slice(-1)[0] || '',
    );

    await page.click('.statusbar .status-button[title="Toggle the terminal"]');
    await page.waitForSelector('.terminal-host .xterm-rows', { timeout: 30000 });
    if (process.platform !== 'win32') await until('a shell prompt', async () => /[$#%] ?$/m.test((await screen()).trimEnd()));
    const where = (await text('.terminal-where')).replaceAll('\\', '/');
    check('the terminal panel shows where the working directory is', where.includes('workspaces') && where.endsWith('/demo/site'), where);
    await shot('s01-terminal.png');

    await require('./shared')({ browser, page, openRepo, pairBrowser, check, helper, trackErrors });
    if (process.platform === 'win32') {
      await page.click('.terminal-host .xterm');
      // Neither the expected commit nor the success marker occurs in the echo.
      await page.keyboard.type("git status --porcelain; if ($LASTEXITCODE -eq 0) { git rev-parse HEAD; echo ('project=' + (Test-Path Cargo.toml)) }");
      await page.keyboard.press('Enter');
      await until('Git and the project in PowerShell', async () => {
        const shown = await screen();
        return shown.includes(first) && shown.includes('project=True');
      });
      check('PowerShell runs Git at the expected commit in the project folder', true);
    } else {
    let out = await run('pwd && ls');
    check('the shell starts in the repository folder', out.includes('demo/site') && out.includes('Cargo.toml') && out.includes('src'), out);
    out = await run('cat README.md && git status --porcelain | wc -l && git log -1 --format=%s');
    check(
      'every file is there from the start: one never opened in the editor reads whole, and the checkout is clean',
      out.includes('# Demo') && /\n\s*0\s*\nfirst/.test(out),
      out,
    );
    out = await run('echo "settings=[$(git config --global --list)]" && git config user.name && git config user.email');
    check('git ignores ~/.gitconfig and commits as the GitHub account', out.includes('settings=[]') && out.includes('Test User') && out.includes('4242+tester@users.noreply.github.com'), out);

    // ---- 3. editor ↔ folder --------------------------------------------------------
    await clickRow('src');
    await clickRow('main.rs');
    await page.waitForFunction(() => document.querySelector('.editor-host .view-lines')?.textContent.includes('println'), { timeout: 15000 });
    await page.click('.editor-host:not([style*="none"]) .view-lines');
    const modifier = process.platform === 'darwin' ? 'Meta' : 'Control';
    await page.keyboard.down(modifier);
    await page.keyboard.press(process.platform === 'darwin' ? 'ArrowUp' : 'Home');
    await page.keyboard.up(modifier);
    await page.keyboard.type('// edited in the browser\n');
    await sleep(600);
    out = await run('head -1 src/main.rs && git status --porcelain');
    check('an edit in the editor is in the folder at once', out.includes('// edited in the browser') && out.includes(' M src/main.rs'), out);

    await run('echo "written by a command" > notes.txt && echo "// appended by a command" >> src/main.rs');
    await until('the new file in the explorer', async () => (await rowNames()).includes("notes.txt [A]"));
    check('a file created in the terminal appears in the explorer', true, (await rowNames()).join(', '));
    const model = await until('the open file to update', async () => {
      const value = await modelValue('src/main.rs');
      return value && value.includes('// appended by a command') ? value : null;
    });
    check('a file changed in the terminal updates in the open editor', model.startsWith('// edited in the browser\n') && model.endsWith('// appended by a command\n'), JSON.stringify(model));

    // ---- 4. build in place, with the toolchain this machine has -------------------
    out = await run('cargo build 2>&1 | tail -2', 180000);
    check('cargo builds the project inside the working directory', out.includes('Finished'), out);
    out = await run('ls target/debug/demo && ./target/debug/demo');
    check('the build output stays in the folder and the binary runs', out.includes('target/debug/demo') && out.includes('hello from demo'), out);
    out = await run('git status --porcelain -- target | wc -l');
    check('the build output is ignored, not a change', /^\s*0\s*\n\[exit 0\]/.test(out), out);

    // ---- 5. commit and push from the terminal; the editor follows ------------------
    out = await run('git add -A && git commit --quiet -m "from the terminal" && git push --quiet origin main', 60000);
    check('git commit and git push work in the terminal', out.endsWith('[exit 0]'), out);
    gitHttp = await (await fetch(`${API}/__test/git`)).json();
    check('git in the terminal was refused without the token, then got it from the helper and pushed', gitHttp.refused > 0 && gitHttp.pushes > 0, JSON.stringify(gitHttp));
    const second = originHead();
    check(
      'the push reached the repository with the folder identity',
      second !== first && git(bare, 'log', '-1', '--format=%an <%ae> %s', 'main') === 'Test User <4242+tester@users.noreply.github.com> from the terminal',
      second,
    );
    await until('the editor to follow the push', async () => (await text('.statusbar')).includes(second.slice(0, 7)));
    await waitIdle();
    const changes = await text('.statusbar .status-button[title="Show Source Control"]');
    check('the editor follows to the pushed commit with nothing left to commit', changes === 'No changes', changes);
    check('sync preserves terminal keyboard focus', await page.evaluate(() =>
      !!document.activeElement?.closest('.terminal-host')));
    out = await run(`env | grep -c "${TOKEN}"; git config --list | grep -c "${TOKEN}"; grep -c "${TOKEN}" "$(git rev-parse --git-dir)/config"`);
    check('the token is in neither the terminal environment nor any git setting', /^0\s*\n0\s*\n0\s*\n\[exit/.test(out), out);
    await shot('s02-after-push.png');

    // ---- 6. reload: the shell and the working directory persist --------------------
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
    out = await run('echo "kept=[$KEPT]" && git log -1 --format=%s');
    check('it is the same shell, over the same working directory', out.includes('kept=[still-here]') && out.includes('from the terminal'), out);

    }
    const secrets = logText();
    check('the token is not in the helper log', !secrets.includes(TOKEN) && !secrets.includes(Buffer.from(`x-access-token:${TOKEN}`).toString('base64')));
    const errors = consoleLines.filter((line) => line.startsWith('[pageerror]') || (line.startsWith('[error]') && !line.includes('favicon')));
    check('no errors in the browser console', errors.length === 0, errors.slice(0, 3).join(' | '));
  } catch (error) {
    failed = error;
    console.log(`FAIL  the run stopped: ${redact(error.message)}`);
    await shot('s99-failure.png').catch(() => {});
    console.log('---- terminal ----\n' + redact(await screen()));
  } finally {
    fs.writeFileSync(path.join(OUT, 'standard-console.log'), consoleLines.join('\n'));
    try {
      await browser.close();
    } finally {
      // On Windows SIGTERM immediately terminates the helper. Ask it to
      // drain its shells first, then wait for both children to release files.
      await Promise.all([helper, api].map(async child => {
        if (child.exitCode !== null || child.signalCode) return;
        const done = new Promise(resolve => child.once('exit', resolve));
        const fallback = setTimeout(() => child.kill('SIGKILL'), 15000);
        try {
          if (child === helper && child.stdin.writable) {
            child.stdin.once('error', () => child.kill());
            child.stdin.end('shutdown\n');
          } else {
            child.kill();
          }
          await done;
        } finally {
          clearTimeout(fallback);
        }
      }));
      fs.rmSync(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 150 });
    }
  }

  const passed = results.filter((r) => r.ok).length;
  console.log(`\n${passed}/${results.length} checks passed${failed ? ' (stopped early)' : ''}`);
  process.exit(failed || passed !== results.length ? 1 : 0);
})();
