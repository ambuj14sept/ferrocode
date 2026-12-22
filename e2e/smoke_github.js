// A check against github.com itself: open a real repository in the editor,
// look at a file, mount it through the helper, and run commands in the
// terminal with the tools installed on this computer.
//
//   trunk serve                               (project root, another terminal)
//   cargo build -p ferrocode-helper
//   cd e2e && npm run smoke -- owner/repo ['command' ...]
//
// Without commands it only reads: `git log`, `git status` and `git fetch`.
// Each command given is typed into the terminal and must exit with 0, e.g.
//
//   npm run smoke -- BurntSushi/ripgrep 'cargo build --offline --locked' \
//       'ferro store "$CARGO_TARGET_DIR/debug/rg"'
//
// Nothing is committed or pushed, and everything it downloads or builds goes
// to a temporary folder that is removed at the end.
//
// Set GITHUB_TOKEN to try a private repository; the token is typed into the
// editor's own dialog and goes nowhere else. Without one, GitHub allows 60
// API requests an hour (opening a repository takes about four).
//
// macOS only. Environment: APP_URL, CHROME_PATH, HELPER_BIN, GITHUB_TOKEN.

const puppeteer = require('puppeteer-core');
const { spawn, execFileSync } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const net = require('net');

const REPO = process.argv[2] || 'rust-lang/cfg-if';
const COMMANDS = process.argv.slice(3);
const TOKEN = process.env.GITHUB_TOKEN || '';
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
const indent = (text) => text.split('\n').map((line) => `        ${line}`).join('\n');

(async () => {
  if (!/^[\w.-]+\/[\w.-]+$/.test(REPO)) {
    console.log("usage: npm run smoke -- owner/repo ['command' ...]");
    process.exit(2);
  }
  fs.mkdirSync(OUT, { recursive: true });
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ferrocode-smoke-'));
  const folder = path.join(root, 'mnt', REPO.split('/')[1]);
  const port = await freePort();
  const helperLogFile = path.join(OUT, 'smoke-helper.log');
  const helperLog = fs.openSync(helperLogFile, 'w');
  const helper = spawn(
    HELPER,
    ['serve', '--port', String(port), '--cache-dir', path.join(root, 'cache'), '--mount-root', path.join(root, 'mnt'), '--log-level', 'debug', ...ALLOW_PAGE],
    { env: { ...process.env, SHELL: '/bin/sh' }, stdio: ['ignore', 'ignore', helperLog] },
  );
  const secretFile = path.join(root, 'cache', 'pairing-secret');
  const secret = await until('the helper to start', () => (fs.existsSync(secretFile) ? fs.readFileSync(secretFile, 'utf8').trim() : null));

  const browser = await puppeteer.launch({
    executablePath: CHROME,
    headless: 'new',
    args: ['--window-size=1440,900'],
    defaultViewport: { width: 1440, height: 900 },
  });
  const page = await browser.newPage();
  const text = (sel) => page.$eval(sel, (el) => el.textContent.trim()).catch(() => '');
  const shot = (name) => page.screenshot({ path: path.join(OUT, name) });
  const screen = () =>
    page.$eval('.terminal-host .xterm-rows', (el) => [...el.children].map((row) => row.textContent).join('\n')).catch(() => '');
  let commandCount = 0;
  // Types a command and returns what it left on the screen, once the shell
  // says it is done.
  const run = async (command, timeout = 120000) => {
    const n = ++commandCount;
    await page.click('.terminal-host .xterm');
    await page.keyboard.type(`clear; ${command}; echo "done-${n}"":$?"\n`);
    const shown = await until(`"${command}" to finish`, async () => {
      const now = await screen();
      return new RegExp(`done-${n}:\\d+`).test(now) ? now : null;
    }, timeout);
    const end = shown.lastIndexOf(`done-${n}:`);
    return `${shown.slice(0, end).trim()}\n[exit ${/done-\d+:(\d+)/.exec(shown.slice(end))[1]}]`;
  };

  let failed = null;
  const started = Date.now();
  const seconds = (since = started) => `${((Date.now() - since) / 1000).toFixed(1)}s`;
  try {
    // ---- the editor --------------------------------------------------------------
    await page.goto(`${APP}#helper=${port}:${secret}`, { waitUntil: 'networkidle2' });
    await page.waitForSelector('.welcome');
    await page.click('.welcome .btn-primary');
    await page.waitForSelector('.dialog');
    const inputs = await page.$$('.dialog input');
    await inputs[0].type(REPO);
    if (TOKEN) await inputs[2].type(TOKEN);
    await page.click('.dialog .btn-primary');
    await page.waitForSelector('.sidebar .tree .row', { timeout: 60000 });
    const head = /@ ([0-9a-f]{7})/.exec(await text('.statusbar'));
    const top = await page.$$eval('.sidebar .tree .row .row-name', (els) => els.map((e) => e.textContent));
    check(`${REPO} opens in the editor${TOKEN ? ' (with the token)' : ' (no token)'}`, Boolean(head), `${seconds()}; at ${head && head[1]}; ${top.length} entries at the top`);

    const readme = top.find((name) => /^readme(\.|$)/i.test(name));
    if (readme) {
      await page.waitForFunction(() => !!window.monaco, { timeout: 30000 });
      const row = await page.evaluateHandle(
        (name) => [...document.querySelectorAll('.sidebar .tree .row')].find((r) => r.querySelector('.row-name').textContent === name),
        readme,
      );
      await row.asElement().click();
      const content = await until(`${readme} to open`, () =>
        page.evaluate((name) => {
          const model = window.monaco.editor.getModels().find((m) => m.uri.scheme === 'ferrocode' && m.uri.path === `/${name}`);
          return model && model.getValue() ? model.getValue() : null;
        }, readme),
      );
      check('a file opens in the editor', content.length > 0, `${readme}: ${content.split('\n').length} lines, starting "${content.split('\n')[0].slice(0, 60)}"`);
      await sleep(400);
      await shot('smoke-editor.png');
    }

    // ---- the folder and the terminal -----------------------------------------------
    await until('the folder to be mounted', async () => (await text('.statusbar')).includes('Terminal: ready'), 120000);
    check('the helper shows it as a folder', fs.existsSync(folder), `${seconds()}; ${fs.readdirSync(folder).length} entries at the top`);

    await page.click('.statusbar .status-button[title="Toggle the terminal"]');
    await page.waitForSelector('.terminal-host .xterm-rows', { timeout: 30000 });
    await until('a shell prompt', async () => /[$#%] ?$/m.test((await screen()).trimEnd()));
    let out = await run('pwd');
    check('a shell runs in that folder', out.includes(`/mnt/${REPO.split('/')[1]}`), out.split('\n')[0]);
    out = await run('git log -1 --format="%h %s" --abbrev=7 && git status --porcelain | wc -l');
    check('git there is on the commit the editor shows, with nothing changed', out.startsWith(head[1]) && /\n\s*0\s*\n/.test(out), out.split('\n')[0]);
    out = await run('git fetch --quiet origin && echo "fetched"');
    check('git can reach GitHub from the terminal', out.includes('fetched') && out.endsWith('[exit 0]'), out.replace(/\n/g, ' | '));
    if (TOKEN) {
      out = await run(`git config user.name; env | grep -c "${TOKEN}"`);
      check('commits would be made as the GitHub account, and the token is not in the environment', /^.+\n0\n\[exit/.test(out), out.split('\n')[0]);
    }

    // ---- the commands asked for ------------------------------------------------------
    // A failing command must not hide behind what it is piped into.
    if (COMMANDS.length) await run('set -o pipefail 2>/dev/null; true');
    for (const command of COMMANDS) {
      const began = Date.now();
      out = await run(command, 20 * 60 * 1000);
      check(`$ ${command}`, out.endsWith('[exit 0]'), `${seconds(began)}\n${indent(out)}`);
    }
    await shot('smoke-terminal.png');

    await page.click('.panel-tabs .panel-tab:nth-child(3)');
    await sleep(400);
    const builds = await page.$$eval('.build-row .build-main', (rows) =>
      rows.map((row) => [...row.children].map((part) => part.textContent.trim()).join(' · ')),
    );
    if (builds.length) {
      console.log(`      kept builds:\n${indent(builds.join('\n'))}`);
      await shot('smoke-builds.png');
    }
    console.log(`      status bar: ${(await text('.statusbar')).replace(/\s+/g, ' ')}`);
  } catch (error) {
    failed = error;
    console.log(`FAIL  the run stopped: ${error.message}`);
    await shot('smoke-failure.png').catch(() => {});
    console.log('---- terminal ----\n' + (await screen()));
  } finally {
    await browser.close();
    helper.kill('SIGTERM');
    await new Promise((resolve) => helper.on('exit', resolve));
    try {
      execFileSync('/sbin/umount', [folder], { stdio: 'ignore' });
    } catch (_) {
      /* already unmounted, as it should be */
    }
    fs.rmSync(root, { recursive: true, force: true });
  }

  // What the helper did, from its own log.
  const helperText = fs.readFileSync(helperLogFile, 'utf8');
  check('the helper log has no errors', !/ ERROR /.test(helperText) && (!TOKEN || !helperText.includes(TOKEN)));
  const summary = helperText.split('\n').filter((line) => /workspace {3}(files read|first opens|downloads|changed here|on this device):/.test(line));
  if (summary.length) {
    console.log(`      what it took (from the helper's log):\n${indent(summary.map((line) => line.replace(/^.*workspace\s+/, '')).join('\n'))}`);
  }

  const passed = results.filter((r) => r.ok).length;
  console.log(`\n${passed}/${results.length} checks passed${failed ? ' (stopped early)' : ''}`);
  process.exit(failed || passed !== results.length ? 1 : 0);
})();
