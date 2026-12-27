// End-to-end test of the address bar naming each tab's repository
// (`…/#/owner/repo@branch`): reload, duplicate, bookmark, Back and Forward
// all stay on — or return to — that repository, and uncommitted edits are
// untouched by any of it.
//
//   trunk serve            (in the project root, in another terminal)
//   cd e2e && npm install && npm run test:address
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
  const page = await browser.newPage();
  const watch = (p, tag) => {
    p.on('console', (msg) => consoleLines.push(`${tag}[${msg.type()}] ${msg.text()}`));
    p.on('pageerror', (err) => consoleLines.push(`${tag}[pageerror] ${err.message}`));
    p.on('dialog', (dialog) => dialog.accept());
  };
  watch(page, '');

  const text = (sel) => page.$eval(sel, (el) => el.textContent.trim()).catch(() => null);
  const hash = () => page.evaluate(() => location.hash);
  const title = () => text('.titlebar-title');
  const rowNames = () => page.$$eval('.sidebar .tree .row', (els) => els.map((e) => e.querySelector('.row-name').textContent));
  const clickRow = async (name) => {
    const handle = await page.evaluateHandle((name) => [...document.querySelectorAll('.sidebar .tree .row')].find((r) => r.querySelector('.row-name').textContent === name), name);
    await handle.asElement().click();
  };
  const modelValue = (p) => page.evaluate((p) => {
    const m = window.monaco.editor.getModels().find((m) => m.uri.scheme === 'ferrocode' && m.uri.path === '/' + p);
    return m ? m.getValue() : null;
  }, p);
  const typeInEditor = async (textToType) => {
    await page.click('.editor-host:not([style*="none"]) .view-lines');
    await page.keyboard.down('Meta');
    await page.keyboard.press('ArrowUp');
    await page.keyboard.up('Meta');
    await page.keyboard.type(textToType);
    await sleep(500); // debounce + storage
  };
  const shot = (name) => page.screenshot({ path: path.join(OUT, name) });
  // Back and Forward only change the hash, so the load event puppeteer waits
  // for may never fire; kick the move off, then poll the page instead.
  const history = async (move, expect) => {
    move().catch(() => {});
    await sleep(300);
    await page.waitForFunction(expect, { timeout: 15000 });
    await sleep(400);
  };
  const connect = async () => {
    await page.click('.welcome .btn-primary');
    await page.waitForSelector('.dialog');
    const inputs = await page.$$('.dialog input');
    await inputs[0].type('demo/site');
    await inputs[2].type('test-token-123');
    await page.click('.dialog summary');
    await inputs[3].click();
    await inputs[3].evaluate((el) => el.select());
    await inputs[3].type(API);
    await page.click('.dialog .btn-primary');
    await page.waitForSelector('.sidebar .tree .row', { timeout: 15000 });
  };

  try {
    // ---- 1. the welcome screen names no repository -------------------------
    await page.goto(APP, { waitUntil: 'networkidle2' });
    await page.waitForSelector('.welcome');
    check('the welcome screen has an empty address', (await hash()) === '', await hash());
    await shot('01-welcome.png');

    // ---- 2. opening a repository puts it in the address --------------------
    await connect();
    check('the address names the repository and branch', (await hash()) === '#/demo/site@main', await hash());
    check('the repository is open', (await title()) === 'demo/site — main');

    // ---- 3. an uncommitted edit --------------------------------------------
    await clickRow('src');
    await clickRow('main.rs');
    await page.waitForFunction(() => document.querySelector('.editor-host .view-lines')?.textContent.includes('println'), { timeout: 15000 });
    await typeInEditor('// typed before navigating\n');
    const edited = await modelValue('src/main.rs');
    check('the edit is in the editor', edited.startsWith('// typed before navigating\nfn main()'));

    // ---- 4. reload keeps the repository, the tab and the edit --------------
    await page.reload({ waitUntil: 'networkidle2' });
    await page.waitForFunction(() => !!window.monaco && window.monaco.editor.getModels().length > 0, { timeout: 30000 });
    await sleep(600);
    check('after reload the address still names it', (await hash()) === '#/demo/site@main');
    check('after reload the repository is restored', (await title()) === 'demo/site — main');
    check('after reload the tab is restored', (await text('.tab.active .tab-name')) === 'main.rs');
    check('after reload the edit is untouched', (await modelValue('src/main.rs')) === edited);

    // ---- 5. duplicating the tab (same address) opens the same repository ---
    const twin = await browser.newPage();
    watch(twin, 'twin:');
    await twin.goto(page.url(), { waitUntil: 'networkidle2' });
    await twin.waitForSelector('.sidebar .tree .row', { timeout: 15000 });
    check('a duplicated tab opens the same repository', (await twin.$eval('.titlebar-title', (el) => el.textContent.trim())) === 'demo/site — main');
    check('a duplicated tab sees the edit from browser storage', (await twin.evaluate((p) => {
      const m = window.monaco.editor.getModels().find((m) => m.uri.scheme === 'ferrocode' && m.uri.path === '/' + p);
      return m ? m.getValue() : null;
    }, 'src/main.rs')) === edited);
    await twin.close();

    // ---- 6. a bookmarked address opens the repository in a fresh browser ---
    // (a browser that has never opened it: nothing in storage, GitHub has it)
    const context = await browser.createBrowserContext();
    const fresh = await context.newPage();
    watch(fresh, 'fresh:');
    await fresh.goto(APP, { waitUntil: 'networkidle2' });
    await fresh.waitForSelector('.welcome');
    // The browser knows which GitHub to talk to (and a token), as it would
    // after ever having opened anything; it just has no workspace stored.
    await fresh.evaluate((api) => {
      localStorage.setItem('ferrocode.api_base', api);
      localStorage.setItem('ferrocode.token', 'test-token-123');
    }, API);
    await fresh.goto(`${APP}#/demo/site@main`, { waitUntil: 'networkidle2' });
    await fresh.waitForSelector('.sidebar .tree .row', { timeout: 15000 });
    check('a bookmarked address opens the repository in a fresh browser', (await fresh.$eval('.titlebar-title', (el) => el.textContent.trim())) === 'demo/site — main');
    check('a fresh browser starts without the stored edit', (await fresh.$('.activity-badge')) === null);
    await context.close();

    // ---- 7. Back leaves the repository, Forward returns to it --------------
    await history(() => page.goBack(), () => !!document.querySelector('.welcome'));
    check('Back returns to the welcome screen', (await hash()) === '' && !(await page.$('.sidebar .tree .row')), await hash());
    await history(() => page.goForward(), () => !!document.querySelector('.sidebar .tree .row'));
    check('Forward reopens the repository', (await title()) === 'demo/site — main');
    check('the edit survived the round trip', (await modelValue('src/main.rs')) === edited);

    // ---- 8. closing the repository clears the address ----------------------
    await page.click('.panel-actions .icon-btn[title="Close this repository"]');
    await page.waitForSelector('.welcome');
    check('closing leaves a clean address', (await hash()) === '', await hash());
    await history(() => page.goBack(), () => !!document.querySelector('.sidebar .tree .row'));
    check('Back after closing reopens the repository', (await title()) === 'demo/site — main');
    check('the edit is still stored', (await modelValue('src/main.rs')) === edited);

    // ---- 9. two repositories: Back and Forward switch between them ---------
    // (goto with only a different hash is a same-document navigation, like
    // typing over the address: the old repository stays visible while the
    // new one loads, so wait for the title, not for rows)
    await page.goto(`${APP}#/demo/other@trunk`, { waitUntil: 'networkidle2' });
    await page.waitForFunction(() => document.querySelector('.titlebar-title')?.textContent.includes('demo/other'), { timeout: 15000 });
    check('a second repository opens from its address', (await title()) === 'demo/other — trunk');
    check('it is a different repository', (await rowNames()).includes('main.py'), (await rowNames()).join(', '));
    await history(() => page.goBack(), () => document.querySelector('.titlebar-title')?.textContent.includes('demo/site'));
    check('Back switches to the first repository', (await title()) === 'demo/site — main');
    check('the first repository still has its edit', (await modelValue('src/main.rs')) === edited);
    await history(() => page.goForward(), () => document.querySelector('.titlebar-title')?.textContent.includes('demo/other'));
    check('Forward switches back to the second repository', (await title()) === 'demo/other — trunk');
    await shot('02-two-repositories.png');

    const errors = consoleLines.filter((l) => l.includes('[pageerror]') || /panic/i.test(l));
    check('no page errors or panics', errors.length === 0, errors.slice(0, 3).join(' | '));
  } catch (error) {
    check(`test run aborted: ${error.message}`, false);
    await shot('99-failure.png').catch(() => {});
  } finally {
    fs.writeFileSync(path.join(OUT, 'console-address.log'), consoleLines.join('\n'));
    await browser.close();
    mock.kill();
  }

  const failed = results.filter((r) => !r.ok).length;
  console.log(`\n${results.length - failed}/${results.length} checks passed`);
  process.exit(failed ? 1 : 0);
})();
