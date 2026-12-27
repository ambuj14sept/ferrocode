// End-to-end test of the three searches: the fuzzy file finder (Cmd/Ctrl+P),
// the sidebar's search over file contents (Cmd/Ctrl+Shift+F), and the
// editor's own find (Cmd/Ctrl+F, which Monaco provides).
//
//   trunk serve            (in the project root, in another terminal)
//   cd e2e && npm install && npm run test:search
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
  await page.bringToFront();
  page.on('console', (msg) => consoleLines.push(`[${msg.type()}] ${msg.text()}`));
  page.on('pageerror', (err) => consoleLines.push(`[pageerror] ${err.message}`));

  const shot = (name) => page.screenshot({ path: path.join(OUT, name) });
  const text = (sel) => page.$eval(sel, (el) => el.textContent.trim()).catch(() => null);
  const quickRows = () =>
    page.$$eval('.quick-open-row', (els) =>
      els.map((el) => ({
        text: el.textContent,
        hit: el.querySelector('.quick-open-hit')?.textContent || '',
      })),
    );
  const status = () =>
    page.$eval('.search-status', (el) => el.textContent.trim()).catch(() => null);
  const matches = () => page.$$eval('.search-match', (els) => els.length).catch(() => 0);
  const waitDone = () =>
    page.waitForFunction(
      () => document.querySelector('.search-status')?.textContent.includes('match(es) in'),
      { timeout: 20000 },
    );
  const press = async (...keys) => {
    for (const key of keys.slice(0, -1)) await page.keyboard.down(key);
    await page.keyboard.press(keys[keys.length - 1]);
    for (const key of keys.slice(0, -1)) await page.keyboard.up(key);
  };

  try {
    // ---- open a repository -------------------------------------------
    await page.goto(APP, { waitUntil: 'networkidle2' });
    await page.waitForSelector('.welcome');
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
    await page.waitForFunction(() => window.monaco);

    // ---- 1. quick open: the fuzzy file finder --------------------------
    await press('Meta', 'p');
    await page.waitForSelector('.quick-open-box');
    check('Cmd+P opens the file finder', true);
    const listed = await quickRows();
    check(
      'every file of the repository is listed',
      listed.length === 7,
      listed.map((row) => row.text).join(', '),
    );

    await page.keyboard.type('main');
    await sleep(400);
    let rows = await quickRows();
    check('typing filters the list', rows.length === 1 && rows[0].text.includes('main.rs'), rows[0]?.text);
    check('what matched is highlighted', rows[0]?.hit === 'main', rows[0]?.hit);

    await page.keyboard.press('Enter');
    await sleep(600);
    check('Enter opens the file', (await page.$eval('.tab.active', (el) => el.textContent)).includes('main.rs'));
    check('the box closes on open', (await page.$('.quick-open-box')) === null);

    // Escape closes it without opening anything.
    await press('Meta', 'p');
    await page.keyboard.type('zzz');
    await sleep(300);
    check('a query with no fit says so', (await text('.quick-open-none')) === 'No file matches.');
    await page.keyboard.press('Escape');
    await sleep(300);
    check('Escape closes the box', (await page.$('.quick-open-box')) === null);

    // Clicking a row opens that file.
    await press('Meta', 'p');
    await page.keyboard.type('read');
    await sleep(300);
    await page.click('.quick-open-row');
    await sleep(600);
    check('a click opens the file', (await page.$eval('.tab.active', (el) => el.textContent)).includes('README.md'));

    // ---- 2. the sidebar's search over file contents --------------------
    await page.click('.activitybar .activity[title="Search"]');
    await page.waitForSelector('.search-controls input');
    check('the search panel opens focused', await page.$eval('.search-controls input', (el) => document.activeElement === el));

    await page.type('.search-controls input', 'hello');
    await page.keyboard.press('Enter');
    await waitDone();
    check('the status reports what was found', (await status()) === '1 match(es) in 1 file(s)', await status());
    check(
      'the match is listed under its file',
      (await page.$eval('.search-file-name', (el) => el.textContent)) === 'src/main.rs',
    );
    check(
      'with its line and text',
      (await page.$eval('.search-line', (el) => el.textContent)) === '2' &&
        (await page.$eval('.search-text', (el) => el.textContent)).includes('hello'),
    );

    await page.click('.search-match');
    await sleep(600);
    check('a click opens the file', (await page.$eval('.tab.active', (el) => el.textContent)).includes('main.rs'));
    check(
      'at the line the match is on',
      (await page.evaluate(() => window.monaco.editor.getEditors()[0].getPosition().lineNumber)) === 2,
    );

    // The case option.
    const input = await page.$('.search-controls input');
    await input.evaluate((el) => el.select());
    await input.type('HELLO');
    await page.keyboard.press('Enter');
    await waitDone();
    check('queries pay no mind to case by default', (await matches()) === 1);
    await page.click('.search-toggles button[title="Match case"]');
    await waitDone();
    check('with case on, upper case only matches upper case', (await matches()) === 0);
    await page.click('.search-toggles button[title="Match case"]');
    await waitDone();
    check('and with it off again, both do', (await matches()) === 1);

    // The whole-word option.
    await input.evaluate((el) => el.select());
    await input.type('a');
    await page.keyboard.press('Enter');
    await waitDone();
    check('loose words match everywhere', (await matches()) === 7, `${await matches()} matches`);
    await page.click('.search-toggles button[title="Whole word"]');
    await sleep(800);
    check('whole words match only whole words', (await matches()) === 3, `${await matches()} matches`);

    // The keyboard shortcut, from another view.
    await page.click('.activitybar .activity[title="Explorer"]');
    await press('Meta', 'Shift', 'f');
    await sleep(400);
    check('Cmd+Shift+F opens the search panel', (await page.$('.search-controls input')) !== null);

    // ---- 3. the editor's own find (Monaco) ------------------------------
    await page.click('.monaco-editor');
    await press('Meta', 'f');
    await page.waitForSelector('.monaco-editor .find-widget', { timeout: 5000 });
    const visible = await page.$eval('.monaco-editor .find-widget', (el) => getComputedStyle(el).visibility === 'visible');
    check('Cmd+F opens the editor\'s find', visible);
    await page.keyboard.type('println');
    await sleep(400);
    check(
      'the first match is selected',
      await page.evaluate(() => {
        const editor = window.monaco.editor.getEditors()[0];
        const selection = editor.getSelection();
        return (
          selection.startLineNumber === 2 &&
          selection.startColumn === 5 &&
          editor.getModel().getValueInRange(selection) === 'println'
        );
      }),
    );
    await page.keyboard.press('Escape');
    await sleep(300);
    check(
      'Escape closes it',
      await page.$eval('.monaco-editor .find-widget', (el) => !el.classList.contains('visible')),
    );

    const errors = consoleLines.filter((l) => l.startsWith('[pageerror]') || /panic/i.test(l));
    check('no page errors or panics', errors.length === 0, errors.slice(0, 3).join(' | '));
  } catch (error) {
    check(`test run aborted: ${error.message}`, false);
    await shot('99-failure.png').catch(() => {});
  } finally {
    fs.writeFileSync(path.join(OUT, 'console-search.log'), consoleLines.join('\n'));
    await browser.close();
    mock.kill();
  }

  const failed = results.filter((r) => !r.ok).length;
  console.log(`\n${results.length - failed}/${results.length} checks passed`);
  process.exit(failed ? 1 : 0);
})();
