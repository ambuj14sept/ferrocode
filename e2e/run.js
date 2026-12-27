// End-to-end test: drives the real app in headless Chrome against a mock
// GitHub API (mock_github.js) and checks what actually landed in the mock
// repository.
//
//   trunk serve            (in the project root, in another terminal)
//   cd e2e && npm install && npm test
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
const state = async () => (await fetch(`${API}/__test/state`)).json();
const externalPush = async (body) =>
  (await fetch(`${API}/__test/push`, { method: 'POST', body: JSON.stringify(body) })).json();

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
  page.on('dialog', (dialog) => dialog.accept());

  const text = (sel) => page.$eval(sel, (el) => el.textContent.trim()).catch(() => null);
  const count = (sel) => page.$$eval(sel, (els) => els.length);
  const rowNames = () => page.$$eval('.sidebar .tree .row', (els) => els.map((e) => e.querySelector('.row-name').textContent + (e.querySelector('.row-badge').textContent ? ` [${e.querySelector('.row-badge').textContent}]` : '')));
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
  const openScm = () => page.click('.activity[title="Source Control"]');
  const openExplorer = () => page.click('.activity[title="Explorer"]');
  const commit = async (message, newBranch) => {
    await openScm();
    await page.click('.commit-message');
    await page.keyboard.type(message);
    if (newBranch) {
      await page.click('.commit-box .checkbox input');
      await page.click('.commit-box input[type="text"]');
      await page.keyboard.type(newBranch);
    }
    await page.click('.commit-box .btn-primary');
  };
  const waitIdle = async () => {
    await sleep(150);
    await page.waitForFunction(() => !document.querySelector('.status-busy')?.textContent, { timeout: 15000 });
    await sleep(250);
  };
  const shot = (name) => page.screenshot({ path: path.join(OUT, name) });

  try {
    // ---- 1. welcome screen, open repository ---------------------------------
    await page.goto(APP, { waitUntil: 'networkidle2' });
    await page.waitForSelector('.welcome');
    check('welcome screen is shown with no workspace', true);
    await shot('01-welcome.png');

    await page.click('.welcome .btn-primary');
    await page.waitForSelector('.dialog');
    const inputs = await page.$$('.dialog input');
    await inputs[0].type('demo/site');
    await inputs[2].type('test-token-123');
    await page.click('.dialog summary');
    await inputs[3].click();
    await inputs[3].evaluate((el) => el.select());
    await inputs[3].type(API);
    await shot('02-dialog.png');
    await page.click('.dialog .btn-primary');
    await page.waitForSelector('.sidebar .tree .row', { timeout: 15000 });
    await page.waitForFunction(() => !!window.monaco, { timeout: 30000 });
    let rows = await rowNames();
    check('explorer lists top-level folders first, then files', JSON.stringify(rows) === JSON.stringify(['assets', 'scripts', 'src', 'LICENSE', 'README.md']), rows.join(', '));
    check('title shows repo and branch', (await text('.titlebar-title')) === 'demo/site — main');
    check('status bar shows the token owner', (await text('.statusbar')).includes('tester'));

    // ---- 2. open a file, edit it ---------------------------------------------
    await clickRow('src');
    await clickRow('main.rs');
    await page.waitForFunction(() => document.querySelector('.editor-host .view-lines')?.textContent.includes('println'), { timeout: 15000 });
    check('file content loads into Monaco', (await modelValue('src/main.rs')) === 'fn main() {\n    println!("hello");\n}\n');
    check('language detected from the file name', (await text('.statusbar')).includes('rust'));

    await typeInEditor('// edited in the browser\n');
    const edited = await modelValue('src/main.rs');
    check('typing changes the model', edited.startsWith('// edited in the browser\nfn main()'), JSON.stringify(edited.slice(0, 40)));
    check('tab shows M', (await text('.tab.active .tab-badge')) === 'M');
    check('activity badge shows 1 change', (await text('.activity-badge')) === '1');
    let s = await state();
    check('nothing has reached the remote yet', s.files.main['src/main.rs'].text.startsWith('fn main()'));

    // ---- 3. reload: the edit survives in browser storage -------------------------
    await page.reload({ waitUntil: 'networkidle2' });
    await page.waitForFunction(() => !!window.monaco && window.monaco.editor.getModels().length > 0, { timeout: 30000 });
    await sleep(500);
    check('after reload the workspace is restored', (await text('.titlebar-title')) === 'demo/site — main');
    check('after reload the tab is restored', (await text('.tab.active .tab-name')) === 'main.rs');
    check('after reload the edit is still there', (await modelValue('src/main.rs')) === edited);
    check('after reload the file is still marked M', (await text('.tab.active .tab-badge')) === 'M');

    // ---- 4. typing the original back clears the change ---------------------------
    await clickRow('lib.rs');
    await page.waitForFunction(() => document.querySelector('.tab.active .tab-name')?.textContent === 'lib.rs');
    await sleep(400);
    await typeInEditor('x');
    check('second file becomes modified', (await text('.activity-badge')) === '2');
    await page.keyboard.press('Backspace');
    await sleep(500);
    check('undoing the edit by hand clears the change', (await text('.activity-badge')) === '1');

    // ---- 5. new file, delete file, binary file -----------------------------------
    await page.click('.panel-actions .icon-btn[title="New file"]');
    await page.type('.new-file input', 'docs/notes.md');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.querySelector('.tab.active .tab-name')?.textContent === 'notes.md');
    await sleep(400);
    await typeInEditor('# Notes\n\nWritten in the browser.\n');
    check('new file is marked A', (await text('.tab.active .tab-badge')) === 'A');

    await page.click('.panel-actions .icon-btn[title="New file"]');
    await page.type('.new-file input', 'src/main.rs');
    await page.keyboard.press('Enter');
    check('creating an existing path is refused', ((await text('.field-error')) || '').includes('already exists'));
    await page.keyboard.press('Escape');

    const licenseRow = await page.evaluateHandle(() => [...document.querySelectorAll('.sidebar .tree .row')].find((r) => r.querySelector('.row-name').textContent === 'LICENSE'));
    await licenseRow.asElement().hover();
    await (await licenseRow.asElement().$('.row-action')).click();
    await sleep(300);
    rows = await rowNames();
    check('deleted file leaves the explorer', !rows.some((r) => r.startsWith('LICENSE')), rows.join(', '));

    await clickRow('assets');
    await clickRow('logo.png');
    await page.waitForSelector('.overlay-message');
    check('binary file shows a message instead of garbage', (await text('.overlay-message')).includes('binary file'));

    await openScm();
    await sleep(200);
    rows = await rowNames();
    check('source control lists A, M, D', JSON.stringify(rows) === JSON.stringify(['LICENSE [D]', 'notes.md [A]', 'main.rs [M]']), rows.join(', '));
    await clickRow('main.rs');
    await page.waitForFunction(() => document.querySelector('.editor-host:not([style*="none"]) .monaco-diff-editor'), { timeout: 10000 });
    await sleep(600);
    check('clicking a change opens the diff editor', true);
    const column = await page.evaluate(() => {
      const el = document.querySelector('.monaco-diff-editor .gutter');
      return el ? getComputedStyle(el).outlineStyle : 'no column';
    });
    check('the column between the two sides has no box drawn round it', column === 'none', column);
    // The added line is tinted, and lightly enough for the comment on it to be read.
    const added = await page.evaluate(() => {
      const css = (selector, property) => {
        const el = document.querySelector(`.editor-host:not([style*="none"]) .modified-in-monaco-diff-editor ${selector}`);
        return el ? getComputedStyle(el)[property] : null;
      };
      return { line: css('.line-insert', 'backgroundColor'), text: css('.char-insert', 'backgroundColor') };
    });
    const alpha = (color) => Number((/^rgba\(\d+, \d+, \d+, ([\d.]+)\)$/.exec(color || '') || [])[1]);
    check(
      'an added line is tinted lightly, the added text on it a little more',
      alpha(added.line) > 0.03 && alpha(added.line) < alpha(added.text) && alpha(added.text) <= 0.2,
      JSON.stringify(added),
    );
    await shot('03-diff.png');

    // ---- 6. commit & push ---------------------------------------------------------
    const before = await state();
    await commit('Edit from the browser');
    await page.waitForSelector('.toast-success', { timeout: 15000 });
    await waitIdle();
    s = await state();
    const head = s.commits.find((c) => c.sha === s.heads.main);
    check('branch moved to a new commit', s.heads.main !== before.heads.main);
    check('commit parent is the previous head (no force)', head.parents.length === 1 && head.parents[0] === before.heads.main);
    check('commit message is what was typed', head.message === 'Edit from the browser');
    check('modified file content reached the remote', s.files.main['src/main.rs'].text === edited);
    check('added file reached the remote', s.files.main['docs/notes.md']?.text === '# Notes\n\nWritten in the browser.\n');
    check('deleted file is gone from the remote', !('LICENSE' in s.files.main));
    check('untouched files are intact', s.files.main['src/lib.rs'].text.startsWith('pub fn add') && s.files.main['scripts/build.sh'].mode === '100755' && s.files.main['assets/logo.png'].text === '<binary>');
    check('no changes left after the commit', (await count('.sidebar .tree .row')) === 0 && (await page.$('.activity-badge')) === null);
    check('status bar shows the new head', (await text('.statusbar')).includes(s.heads.main.slice(0, 7)));
    await shot('04-committed.png');

    // reload: nothing reappears
    await page.reload({ waitUntil: 'networkidle2' });
    await page.waitForFunction(() => !!window.monaco, { timeout: 30000 });
    await sleep(800);
    check('after reload there are still no pending changes', (await page.$('.activity-badge')) === null);

    // ---- 7. remote moved, no overlap: pull then commit ------------------------------
    await openExplorer();
    await clickRow('README.md');
    await page.waitForFunction(() => document.querySelector('.tab.active .tab-name')?.textContent === 'README.md');
    await sleep(500);
    await typeInEditor('Mine first.\n');
    const ext1 = await externalPush({ path: 'src/lib.rs', content: '// changed by someone else\n', message: 'External lib change' });
    await commit('README tweak');
    await page.waitForSelector('.toast-success', { timeout: 15000 });
    await waitIdle();
    s = await state();
    let h = s.commits.find((c) => c.sha === s.heads.main);
    check('commit lands on top of the other person\'s commit', h.parents[0] === ext1.sha);
    check('their change is preserved', s.files.main['src/lib.rs'].text === '// changed by someone else\n');
    check('my change is included', s.files.main['README.md'].text.startsWith('Mine first.\n# Demo site'));

    // ---- 8. remote changed the same file: conflict blocks the commit ------------------
    await page.click('.tab.active'); // back to plain editor for README
    await sleep(300);
    await typeInEditor('Mine second.\n');
    const ext2 = await externalPush({ path: 'README.md', content: '# Rewritten by someone else\n', message: 'External README change' });
    await commit('Conflicting README');
    await page.waitForSelector('.commit-box .notice-error', { timeout: 15000 });
    await waitIdle();
    s = await state();
    check('conflicting commit is refused; remote untouched', s.heads.main === ext2.sha);
    rows = await rowNames();
    check('the file is flagged as a conflict', rows.includes('README.md [!]'), rows.join(', '));
    await shot('05-conflict.png');

    const conflictRow = await page.$('.sidebar .tree .row.conflict');
    await conflictRow.hover();
    await (await conflictRow.$('.row-action[title^="Keep my version"]')).click();
    await sleep(300);
    rows = await rowNames();
    check('"keep mine" clears the conflict flag', rows.includes('README.md [M]'), rows.join(', '));
    await page.click('.commit-box .btn-primary'); // message is still in the box
    await page.waitForSelector('.toast-success', { timeout: 15000 });
    await waitIdle();
    s = await state();
    h = s.commits.find((c) => c.sha === s.heads.main);
    check('after resolving, the commit goes on top of theirs', h.parents[0] === ext2.sha && h.message === 'Conflicting README');
    check('resolved content is mine', s.files.main['README.md'].text.startsWith('Mine second.\nMine first.\n'));

    // ---- 9. push to a new branch ------------------------------------------------------
    const mainBefore = s.heads.main;
    await openExplorer();
    await clickRow('src');
    await sleep(200);
    rows = await rowNames();
    if (!rows.includes('lib.rs')) await clickRow('src');
    await clickRow('lib.rs');
    await page.waitForFunction(() => document.querySelector('.tab.active .tab-name')?.textContent === 'lib.rs');
    await sleep(500);
    check('pulled file shows the other person\'s content', (await modelValue('src/lib.rs')) === '// changed by someone else\n');
    await typeInEditor('// branch work\n');
    await commit('Work on a branch', 'feature/browser-edit');
    await page.waitForSelector('.toast-success', { timeout: 15000 });
    await waitIdle();
    s = await state();
    check('new branch was created at the new commit', !!s.heads['feature/browser-edit'] && s.heads['feature/browser-edit'] !== mainBefore);
    check('main was not moved', s.heads.main === mainBefore);
    check('new branch has the change', s.files['feature/browser-edit']['src/lib.rs'].text.startsWith('// branch work\n'));
    check('workspace switched to the new branch', (await text('.titlebar-title')) === 'demo/site — feature/browser-edit');

    // ---- 10. the log panel ------------------------------------------------------------
    await page.click('.statusbar .status-button[title="Toggle the Output panel"]');
    await page.waitForSelector('.log-panel .log-line');
    const logCount = await count('.log-panel .log-line');
    const logText = await page.$eval('.log-list', (el) => el.textContent);
    check('output panel shows the log', logCount > 30, `${logCount} lines`);
    check('log covers the commit pipeline', /commit \[1\/5\]/.test(logText) && /commit \[5\/5\]/.test(logText));
    check('log covers API calls with timing and rate limit', /← 201 POST .*\/git\/blobs in \d+ms, rate limit \d+\/5000/.test(logText));
    check('the token never appears in the log', !logText.includes('test-token-123') && !consoleLines.join('\n').includes('test-token-123'));
    await shot('06-logs.png');

    const errors = consoleLines.filter((l) => l.startsWith('[pageerror]') || /panic/i.test(l));
    check('no page errors or panics', errors.length === 0, errors.slice(0, 3).join(' | '));
  } catch (error) {
    check(`test run aborted: ${error.message}`, false);
    await shot('99-failure.png').catch(() => {});
  } finally {
    fs.writeFileSync(path.join(OUT, 'console.log'), consoleLines.join('\n'));
    await browser.close();
    mock.kill();
  }

  const failed = results.filter((r) => !r.ok).length;
  console.log(`\n${results.length - failed}/${results.length} checks passed`);
  process.exit(failed ? 1 : 0);
})();
