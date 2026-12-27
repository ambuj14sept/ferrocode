// End-to-end test of what is said when the machine does not let the helper
// read the folder it mounted. macOS does that to a helper started from an
// application that is not allowed "Network Volumes": the folder is mounted,
// and then every command in the terminal fails with "Operation not
// permitted" (`cargo build`: "failed to read …/Cargo.toml").
//
// The refusal is reproduced with a restriction of the same kind, placed on
// the helper and on everything it starts (sandbox-exec): reading anything
// inside the mounted folder is refused.
//
//   trunk serve                               (project root, another terminal)
//   cargo build -p ferrocode-helper
//   cd e2e && npm install && npm run test:refused
//
// macOS only. Environment: APP_URL, CHROME_PATH, HELPER_BIN.

const puppeteer = require('puppeteer-core');
const { spawn, execFileSync } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const net = require('net');

const APP = process.env.APP_URL || 'http://127.0.0.1:8080/';
const OUT = path.join(__dirname, 'out');
const CHROME =
  process.env.CHROME_PATH || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const HELPER = process.env.HELPER_BIN || path.join(__dirname, '..', 'target', 'debug', 'ferrocoded');
const RESTRICT = '/usr/bin/sandbox-exec';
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

(async () => {
  if (!fs.existsSync(RESTRICT)) {
    console.log(`SKIP  ${RESTRICT} is not on this machine, so a refusal cannot be reproduced`);
    process.exit(0);
  }
  fs.mkdirSync(OUT, { recursive: true });
  // The restriction is on real paths, and the temporary folder is reached
  // through a link.
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'ferrocode-refused-')));
  const bare = path.join(root, 'site.git');
  const gitEnv = { ...process.env, GIT_CONFIG_GLOBAL: '/dev/null', GIT_CONFIG_NOSYSTEM: '1' };
  const git = (dir, ...args) =>
    execFileSync('git', ['-c', 'user.name=Seed', '-c', 'user.email=seed@example.com', ...args], {
      cwd: dir,
      env: gitEnv,
      encoding: 'utf8',
    }).trim();

  const seed = path.join(root, 'seed');
  fs.mkdirSync(path.join(seed, 'src'), { recursive: true });
  fs.writeFileSync(path.join(seed, 'Cargo.toml'), '[package]\nname = "demo"\nversion = "0.1.0"\nedition = "2021"\n');
  fs.writeFileSync(path.join(seed, 'src', 'main.rs'), 'fn main() {\n    println!("hello from demo");\n}\n');
  fs.writeFileSync(path.join(seed, 'README.md'), '# Demo\n');
  git(seed, 'init', '--quiet', '--initial-branch=main');
  git(seed, 'add', '-A');
  git(seed, 'commit', '--quiet', '-m', 'first');
  git(root, 'clone', '--quiet', '--bare', seed, bare);
  git(bare, 'config', 'uploadpack.allowFilter', 'true');
  git(bare, 'config', 'uploadpack.allowAnySHA1InWant', 'true');

  const apiPort = await freePort();
  const helperPort = await freePort();
  const api = spawn(process.execPath, [path.join(__dirname, 'git_github.js')], {
    env: { ...process.env, PORT: String(apiPort), GIT_REPO: bare },
    stdio: 'ignore',
  });
  // The folder itself can still be listed (the helper looks into it before
  // mounting); nothing inside it can be read.
  const folder = path.join(root, 'mnt', 'demo', 'site');
  const restriction = `(version 1)(allow default)(deny file-read-data (subpath "${folder}"))(allow file-read-data (literal "${folder}"))`;
  const logPath = path.join(OUT, 'refused-helper.log');
  const helperLog = fs.openSync(logPath, 'w');
  const helper = spawn(
    RESTRICT,
    ['-p', restriction, HELPER, 'serve', '--port', String(helperPort), '--cache-dir', path.join(root, 'cache'), '--mount-root', path.join(root, 'mnt'), '--log-level', 'debug', ...ALLOW_PAGE],
    { env: { ...process.env, SHELL: '/bin/sh' }, stdio: ['ignore', 'ignore', helperLog] },
  );
  const API = `http://127.0.0.1:${apiPort}`;
  const secretFile = path.join(root, 'cache', 'pairing-secret');
  const secret = await until('the helper to start', () => (fs.existsSync(secretFile) ? fs.readFileSync(secretFile, 'utf8').trim() : null));
  await until('the API to start', () => fetch(`${API}/repos/demo/site`).then((r) => r.ok, () => false));

  const browser = await puppeteer.launch({
    executablePath: CHROME,
    headless: 'new',
    args: ['--window-size=1440,900'],
    defaultViewport: { width: 1440, height: 900 },
  });
  const page = await browser.newPage();
  const text = (sel) => page.$eval(sel, (el) => el.textContent.trim()).catch(() => null);
  const screen = () =>
    page.$eval('.terminal-host .xterm-rows', (el) => [...el.children].map((row) => row.textContent).join('\n')).catch(() => '');
  const helperSaid = () => fs.readFileSync(logPath, 'utf8');

  let failed = null;
  try {
    await page.goto(`${APP}#helper=${helperPort}:${secret}`, { waitUntil: 'networkidle2' });
    await page.waitForSelector('.welcome');
    await until('the helper connection', async () => (await text('.statusbar')).includes('Terminal: connected'));
    await page.click('.welcome .btn-primary');
    await page.waitForSelector('.dialog');
    const inputs = await page.$$('.dialog input');
    await inputs[0].type('demo/site');
    await page.click('.dialog summary');
    await inputs[3].click();
    await inputs[3].evaluate((el) => el.select());
    await inputs[3].type(API);
    await page.click('.dialog .btn-primary');
    await page.waitForSelector('.sidebar .tree .row', { timeout: 15000 });
    await page.waitForFunction(() => !!window.monaco, { timeout: 30000 });
    await until('the folder to be mounted', async () => (await text('.statusbar')).includes('Terminal: ready'));
    // (Reading the folder can also be refused to the test itself, on a
    // machine whose own privacy settings block it; then this check is
    // simply not answered.)
    let listed = null;
    try {
      listed = fs.readdirSync(folder);
    } catch {
      /* this machine does not let the test read the folder either */
    }
    check('the folder is mounted all the same', listed !== null && listed.includes('Cargo.toml'));

    // ---- the editor is told, in words a person can act on ----------------------------
    const toast = await until('the editor to say that the folder cannot be read', () => text('.toast-error .toast-text'), 15000).catch(() => null);
    check(
      'the editor says the machine is not letting the folder be read, and which setting allows it',
      !!toast && toast.includes('reading the mounted folder') && toast.includes('Operation not permitted') && toast.includes('Files & Folders') && toast.includes('Network Volumes'),
      toast || 'no notice',
    );
    const said = helperSaid().split('\n').find((line) => line.includes('is not letting')) || '';
    check(
      'the helper log says the same, and whose setting it is',
      /macOS is not letting (programs started from .+|the helper's programs) read .+\/mnt\/demo\/site, which it counts as a network volume/.test(said) && said.includes('Network Volumes'),
      said.slice(0, 200) || 'nothing in the log',
    );
    await page.screenshot({ path: path.join(OUT, 'r01-notice.png') });

    // ---- the terminal says it above the first prompt ---------------------------------
    await page.click('.statusbar .status-button[title="Toggle the terminal"]');
    await page.waitForSelector('.terminal-host .xterm-rows', { timeout: 30000 });
    const first = await until('a shell prompt', async () => {
      const now = await screen();
      return /[$#%] ?$/m.test(now.trimEnd()) ? now : null;
    });
    const notice = first.indexOf('Network Volumes');
    check(
      'the terminal says so before the first prompt',
      notice >= 0 && first.includes('Operation not permitted') && first.includes('To allow it') && notice < first.trimEnd().length - 1,
      first.trim().split('\n').slice(0, 9).join(' ⏎ '),
    );
    await page.screenshot({ path: path.join(OUT, 'r02-terminal.png') });

    // ---- and this is the situation it is about ---------------------------------------
    await page.click('.terminal-host .xterm');
    await page.keyboard.type('clear; cat Cargo.toml; echo "done:$?"\n');
    const out = await until('cat to finish', async () => {
      const now = await screen();
      return /done:\d+/.test(now) ? now : null;
    });
    check('a command in the terminal is refused the same way', out.includes('Cargo.toml: Operation not permitted') && out.includes('done:1'), out.trim());

    // ---- the editor itself does not go through the folder -----------------------------
    const row = await page.evaluateHandle(() => [...document.querySelectorAll('.sidebar .tree .row')].find((r) => r.querySelector('.row-name').textContent === 'README.md'));
    await row.asElement().click();
    const shown = await until('README.md in the editor', () =>
      page.evaluate(() => {
        const model = window.monaco.editor.getModels().find((m) => m.uri.scheme === 'ferrocode' && m.uri.path === '/README.md');
        return model ? model.getValue() : null;
      }),
    ).catch(() => null);
    check('files still open in the editor', shown === '# Demo\n', JSON.stringify(shown));
  } catch (error) {
    failed = error;
    console.log(`FAIL  the run stopped: ${error.message}`);
    await page.screenshot({ path: path.join(OUT, 'r99-failure.png') }).catch(() => {});
    console.log('---- terminal ----\n' + (await screen()));
    console.log('---- helper log (end) ----\n' + helperSaid().split('\n').slice(-25).join('\n'));
  } finally {
    await browser.close();
    helper.kill('SIGTERM');
    await new Promise((resolve) => helper.on('exit', resolve));
    api.kill();
    try {
      execFileSync('/sbin/umount', [folder], { stdio: 'ignore' });
    } catch (_) {
      /* already unmounted, as it should be */
    }
    fs.rmSync(root, { recursive: true, force: true });
  }

  const passed = results.filter((r) => r.ok).length;
  console.log(`\n${passed}/${results.length} checks passed${failed ? ' (stopped early)' : ''}`);
  process.exit(failed || passed !== results.length ? 1 : 0);
})();
