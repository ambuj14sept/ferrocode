// End-to-end test of the welcome screen's recent repositories: what it
// lists (repository, branch, when last opened, uncommitted-change count),
// Enter opening the most recent one, and "Forget" — which confirms first
// when uncommitted changes are stored, and removes everything when it goes
// ahead.
//
//   trunk serve            (in the project root, in another terminal)
//   cd e2e && npm install && npm run test:recents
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
  page.on('console', (msg) => consoleLines.push(`[${msg.type()}] ${msg.text()}`));
  page.on('pageerror', (err) => consoleLines.push(`[pageerror] ${err.message}`));
  // Native confirm dialogs: recorded, and answered the way the test wants.
  const dialogs = [];
  let answer = 'accept';
  page.on('dialog', async (dialog) => {
    dialogs.push({ type: dialog.type(), message: dialog.message() });
    await dialog[answer]();
  });

  const text = (sel) => page.$eval(sel, (el) => el.textContent.trim()).catch(() => null);
  const title = () => text('.titlebar-title');
  const shot = (name) => page.screenshot({ path: path.join(OUT, name) });
  const rows = () => page.$$eval('.welcome-recents .recent', (els) =>
    els.map((el) => ({
      name: el.querySelector('.recent-name').textContent,
      branch: el.querySelector('.recent-branch').textContent,
      when: el.querySelector('.recent-when').textContent,
      changes: el.querySelector('.recent-changes')?.textContent || '',
    })),
  );
  const closeRepository = async () => {
    await page.click('.panel-actions .icon-btn[title="Close this repository"]');
    await page.waitForSelector('.welcome');
    await page.waitForSelector('.welcome-recents .recent', { timeout: 15000 });
  };

  try {
    // ---- 1. open a repository, leave an edit behind, close it -----------
    await page.goto(APP, { waitUntil: 'networkidle2' });
    await page.waitForSelector('.welcome');
    check('with nothing opened the list is not shown', (await page.$('.welcome-recents')) === null);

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

    await page.evaluateHandle((name) => [...document.querySelectorAll('.sidebar .tree .row')].find((r) => r.querySelector('.row-name').textContent === name), 'src')
      .then((h) => h.asElement().click());
    await page.evaluateHandle((name) => [...document.querySelectorAll('.sidebar .tree .row')].find((r) => r.querySelector('.row-name').textContent === name), 'main.rs')
      .then((h) => h.asElement().click());
    await page.waitForFunction(() => document.querySelector('.editor-host .view-lines')?.textContent.includes('println'), { timeout: 15000 });
    await page.click('.editor-host:not([style*="none"]) .view-lines');
    await page.keyboard.down('Meta');
    await page.keyboard.press('ArrowUp');
    await page.keyboard.up('Meta');
    await page.keyboard.type('// an edit to remember\n');
    await sleep(500); // debounce + storage

    // ---- 2. the closed repository is listed with branch and change count --
    await closeRepository();
    let list = await rows();
    check('the closed repository is listed', list.length === 1 && list[0].name === 'demo/site', JSON.stringify(list));
    check('the list shows the branch', list[0].branch === 'main', list[0].branch);
    check('the list shows the uncommitted change', list[0].changes === '1 uncommitted change', list[0].changes);
    check('the list shows when it was opened', list[0].when.length > 0, list[0].when);
    await shot('01-recents.png');

    // ---- 3. a second repository joins the list, newest first -------------
    await page.goto(`${APP}#/demo/other@trunk`, { waitUntil: 'networkidle2' });
    await page.waitForFunction(() => document.querySelector('.titlebar-title')?.textContent.includes('demo/other'), { timeout: 15000 });
    await closeRepository();
    list = await rows();
    check('both repositories are listed, most recent first',
      list.length === 2 && list[0].name === 'demo/other' && list[1].name === 'demo/site',
      list.map((r) => r.name).join(', '));
    check('the repository without edits shows no change count', list[0].changes === '', list[0].changes);

    // ---- 4. Enter opens the most recent repository ------------------------
    await page.keyboard.press('Enter');
    await page.waitForSelector('.sidebar .tree .row', { timeout: 15000 });
    check('Enter opens the most recent repository', (await title()) === 'demo/other — trunk');
    await closeRepository();

    // ---- 5. forgetting a repository with changes confirms first -----------
    answer = 'dismiss';
    await page.click('.welcome-recents .recent:nth-child(2) .recent-forget');
    await sleep(400);
    check('forgetting with changes asks first', dialogs.length === 1 && dialogs[0].type === 'confirm' && dialogs[0].message.includes('1 uncommitted change'), JSON.stringify(dialogs));
    list = await rows();
    check('answering no keeps the repository (and its edits)', list.length === 2 && list[1].name === 'demo/site', list.map((r) => r.name).join(', '));

    answer = 'accept';
    await page.click('.welcome-recents .recent:nth-child(2) .recent-forget');
    await page.waitForFunction(() => document.querySelectorAll('.welcome-recents .recent').length === 1, { timeout: 15000 });
    check('answering yes removes the repository', (await rows()).every((r) => r.name !== 'demo/site'));

    // Its edits are really gone: the address opens it fresh from GitHub.
    await page.goto(`${APP}#/demo/site@main`, { waitUntil: 'networkidle2' });
    await page.waitForSelector('.sidebar .tree .row', { timeout: 15000 });
    await sleep(500);
    check('a forgotten repository reopens clean, without its edits', (await title()) === 'demo/site — main' && (await page.$('.activity-badge')) === null);
    await closeRepository();

    // ---- 6. forgetting a repository without changes asks nothing ----------
    const dialogsBefore = dialogs.length;
    await page.click('.welcome-recents .recent:nth-child(1) .recent-forget');
    await page.waitForFunction(() => document.querySelectorAll('.welcome-recents .recent').length === 1, { timeout: 15000 });
    check('forgetting without changes removes it without asking', (await rows()).every((r) => r.name !== 'demo/site') && dialogs.length === dialogsBefore, `${dialogs.length} dialog(s)`);

    await page.click('.welcome-recents .recent:nth-child(1) .recent-forget');
    await page.waitForFunction(() => !document.querySelector('.welcome-recents'), { timeout: 15000 });
    check('with everything forgotten the list is not shown', (await page.$('.welcome-recents')) === null);

    const errors = consoleLines.filter((l) => l.startsWith('[pageerror]') || /panic/i.test(l));
    check('no page errors or panics', errors.length === 0, errors.slice(0, 3).join(' | '));
  } catch (error) {
    check(`test run aborted: ${error.message}`, false);
    await shot('99-failure.png').catch(() => {});
  } finally {
    fs.writeFileSync(path.join(OUT, 'console-recents.log'), consoleLines.join('\n'));
    await browser.close();
    mock.kill();
  }

  const failed = results.filter((r) => !r.ok).length;
  console.log(`\n${results.length - failed}/${results.length} checks passed`);
  process.exit(failed ? 1 : 0);
})();
