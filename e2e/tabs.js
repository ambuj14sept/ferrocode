// End-to-end test of "one tab per repository+branch": a second tab opening
// the same repository is asked to take over ("Use here"), the tab that loses
// becomes read-only, and a read-only tab quietly takes editing back once the
// other tab is gone. Web Locks coordinate across the browser's tabs.
//
//   trunk serve            (in the project root, in another terminal)
//   cd e2e && npm install && npm run test:tabs
//
// Environment: APP_URL (default http://127.0.0.1:8080/), CHROME_PATH.

const puppeteer = require('puppeteer-core');
const { spawn } = require('child_process');
const fs = require('fs');
const path = require('path');

const APP = process.env.APP_URL || 'http://127.0.0.1:8080/';
const MOCK_PORT = process.env.MOCK_PORT || '8090';
const API = `http://127.0.0.1:${MOCK_PORT}`;
const OUT = path.join(__dirname, 'out');
const CHROME =
  process.env.CHROME_PATH || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';

const results = [];
const consoleLines = [];
function check(name, ok, detail = '') {
  results.push({ name, ok });
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${detail ? `  — ${detail}` : ''}`);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

(async () => {
  fs.mkdirSync(OUT, { recursive: true });
  // A fresh mock repository for every run.
  const mock = spawn(process.execPath, [path.join(__dirname, 'mock_github.js')], {
    env: { ...process.env, MOCK_PORT },
    stdio: 'ignore',
  });
  for (let attempt = 0; ; attempt++) {
    try {
      await fetch(`${API}/__test/state`);
      break;
    } catch {
      if (attempt > 50) throw new Error('the mock GitHub API did not start');
      await sleep(100);
    }
  }

  // A stale mock on this port answers the probe while ours dies silently
  // (its output is ignored); refuse to run against the wrong repository.
  if (mock.exitCode !== null) {
    throw new Error(`another mock GitHub API is already on port ${MOCK_PORT}; stop it first`);
  }

  const browser = await puppeteer.launch({
    executablePath: CHROME,
    headless: 'new',
    args: ['--window-size=1440,900'],
    defaultViewport: { width: 1440, height: 900 },
  });

  const watch = (p, tag) => {
    p.on('console', (msg) => consoleLines.push(`${tag}[${msg.type()}] ${msg.text()}`));
    p.on('pageerror', (err) => consoleLines.push(`${tag}[pageerror] ${err.message}`));
    p.on('dialog', (dialog) => dialog.accept());
  };
  const modelValue = (p, filePath) =>
    p.evaluate((filePath) => {
      const m = window.monaco.editor
        .getModels()
        .find((m) => m.uri.scheme === 'ferrocode' && m.uri.path === '/' + filePath);
      return m ? m.getValue() : null;
    }, filePath);
  const clickRow = (p, name) =>
    p
      .evaluateHandle(
        (name) => [...document.querySelectorAll('.sidebar .tree .row')].find((r) => r.querySelector('.row-name').textContent === name),
        name,
      )
      .then((h) => h.asElement().click());
  const typeInEditor = async (p, text) => {
    await p.click('.editor-host:not([style*="none"]) .view-lines');
    await p.keyboard.down('Meta');
    await p.keyboard.press('ArrowUp');
    await p.keyboard.up('Meta');
    await p.keyboard.type(text);
    await sleep(600); // debounce + storage
  };
  const openFile = async (p, folder, name) => {
    // The session (and expanded folders) is shared across this browser's
    // tabs, so the folder may already be open.
    const visible = await p.evaluate(
      (name) => [...document.querySelectorAll('.sidebar .tree .row')].some((r) => r.querySelector('.row-name').textContent === name),
      name,
    );
    if (!visible) await clickRow(p, folder);
    await clickRow(p, name);
    await p.waitForFunction(
      (name) => document.querySelector('.tab.active .tab-name')?.textContent === name,
      { timeout: 15000 },
      name,
    );
    await sleep(400);
  };
  const shot = (p, name) => p.screenshot({ path: path.join(OUT, name) });
  const takeoverDialog = '.dialog[aria-label="Repository open in another tab"]';

  try {
    // ---- 1. tab A opens the repository and edits it ----------------------
    const a = await browser.newPage();
    watch(a, 'A:');
    await a.goto(APP, { waitUntil: 'networkidle2' });
    await a.waitForSelector('.welcome');
    await a.click('.welcome .btn-primary');
    await a.waitForSelector('.dialog');
    const inputs = await a.$$('.dialog input');
    await inputs[0].type('demo/site');
    await inputs[2].type('test-token-123');
    await a.click('.dialog summary');
    await inputs[3].click();
    await inputs[3].evaluate((el) => el.select());
    await inputs[3].type(API);
    await a.click('.dialog .btn-primary');
    await a.waitForSelector('.sidebar .tree .row', { timeout: 15000 });
    await a.waitForFunction(() => !!window.monaco, { timeout: 30000 });
    await openFile(a, 'src', 'main.rs');
    await typeInEditor(a, '// tab A edits\n');
    check('the first tab can edit', (await modelValue(a, 'src/main.rs')).startsWith('// tab A edits'));
    await a.bringToFront();

    // ---- 2. tab B opens the same repository: it is asked ------------------
    const b = await browser.newPage();
    watch(b, 'B:');
    await b.goto(`${APP}#/demo/site@main`, { waitUntil: 'networkidle2' });
    await b.waitForSelector(takeoverDialog, { timeout: 15000 });
    check('a second tab opening the same repository is asked', true);
    check('the dialog names the repository',
      (await b.$eval(`${takeoverDialog} p`, (el) => el.textContent)).includes('demo/site@main'));

    // ---- 3. B stays read-only; A keeps editing ---------------------------
    await b.click(`${takeoverDialog} .btn-quiet:nth-of-type(2)`); // "Open read-only"
    await b.waitForFunction(() => !document.querySelector('.dialog'), { timeout: 10000 });
    await b.waitForFunction(() => !!window.monaco, { timeout: 30000 });
    await openFile(b, 'src', 'main.rs');
    const before = await modelValue(b, 'src/main.rs');
    await typeInEditor(b, '// tab B tries to edit\n');
    check('the read-only tab cannot edit', (await modelValue(b, 'src/main.rs')) === before);
    check('the read-only tab says so in the status bar',
      (await b.$eval('.statusbar', (el) => el.textContent)).includes('read-only (another tab)'));
    // Typing needs the page in the foreground: bring A back before it edits.
    await a.bringToFront();
    await typeInEditor(a, '// more from A\n');
    check('the first tab keeps editing', (await modelValue(a, 'src/main.rs')).includes('// more from A'));
    await shot(b, '01-read-only-tab.png');

    // ---- 4. B takes over ("Use here"); A becomes read-only ----------------
    await b.bringToFront();
    await b.reload({ waitUntil: 'networkidle2' });
    await b.waitForSelector(takeoverDialog, { timeout: 15000 });
    await b.click(`${takeoverDialog} .btn-primary`); // "Use here"
    await b.waitForFunction(() => !!window.monaco && window.monaco.editor.getModels().length > 0, { timeout: 30000 });
    await openFile(b, 'src', 'main.rs');
    await typeInEditor(b, '// tab B edits\n');
    check('the tab that takes over can edit', (await modelValue(b, 'src/main.rs')).includes('// tab B edits'));
    await a.bringToFront();
    await a.waitForFunction(() => document.querySelector('.toast')?.textContent.includes('another tab'), { timeout: 10000 });
    check('the tab that lost it is told', true);
    const aBefore = await modelValue(a, 'src/main.rs');
    await typeInEditor(a, '// A tries again\n');
    check('the tab that lost it cannot edit', (await modelValue(a, 'src/main.rs')) === aBefore);
    check('the lost tab says so in the status bar',
      (await a.$eval('.statusbar', (el) => el.textContent)).includes('read-only (another tab)'));
    await shot(a, '02-lost-tab.png');

    // ---- 5. B disappears; A quietly takes editing back --------------------
    await b.close();
    await a.bringToFront();
    await sleep(5000); // the background retry claims the lock again
    await typeInEditor(a, '// A is back\n');
    check('when the other tab closes, editing returns',
      (await modelValue(a, 'src/main.rs')).includes('// A is back'));
    check('the status bar no longer says read-only',
      !(await a.$eval('.statusbar', (el) => el.textContent)).includes('read-only (another tab)'));

    const errors = consoleLines.filter((l) => l.includes('[pageerror]') || /panic/i.test(l));
    check('no page errors or panics', errors.length === 0, errors.slice(0, 3).join(' | '));
  } catch (error) {
    check(`test run aborted: ${error.message}`, false);
    try {
      const pages = await browser.pages().catch(() => []);
      const last = pages[pages.length - 1];
      if (last) await shot(last, '99-failure.png');
    } catch {
      /* the browser or its pages may already be gone */
    }
  } finally {
    fs.writeFileSync(path.join(OUT, 'console-tabs.log'), consoleLines.join('\n'));
    await browser.close();
    mock.kill();
  }

  const failed = results.filter((r) => !r.ok).length;
  console.log(`\n${results.length - failed}/${results.length} checks passed`);
  process.exit(failed ? 1 : 0);
})();
