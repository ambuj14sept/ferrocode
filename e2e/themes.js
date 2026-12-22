// End-to-end test of the colour themes: drives the real app in headless
// Chrome (against the mock GitHub API) and compares what is on the page with
// the theme table in core/src/theme/builtin.rs, for every theme.
//
//   trunk serve            (in the project root, in another terminal)
//   cd e2e && npm install && npm run test:themes
//
// A screenshot of each theme is written to e2e/out/themes/, and a page
// showing them all side by side to e2e/out/themes/index.html.
//
// Environment: APP_URL (default http://127.0.0.1:8080/), CHROME_PATH.

const puppeteer = require('puppeteer-core');
const { spawn } = require('child_process');
const fs = require('fs');
const path = require('path');
const { readThemes, rgb, sameColor } = require('./theme_table');

const APP = process.env.APP_URL || 'http://127.0.0.1:8080/';
const MOCK_PORT = process.env.MOCK_PORT || '8092';
const API = `http://127.0.0.1:${MOCK_PORT}`;
const OUT = path.join(__dirname, 'out', 'themes');
const CHROME =
  process.env.CHROME_PATH || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';

const results = [];
const consoleLines = [];
function check(name, ok, detail = '') {
  results.push({ name, ok });
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${detail ? `  — ${detail}` : ''}`);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// A file with a comment, keywords, a type, numbers and a string in it.
const SAMPLE_PATH = 'src/sample.rs';
const SAMPLE = [
  '// Counts what a folder holds.',
  'pub fn count(dir: &str) -> usize {',
  '    let limit = 4096;',
  '    let name = "src/main.rs";',
  '    if dir.is_empty() {',
  '        return 0;',
  '    }',
  '    limit + name.len()',
  '}',
  '',
].join('\n');

(async () => {
  fs.mkdirSync(OUT, { recursive: true });
  const themes = readThemes();
  const byId = new Map(themes.map((theme) => [theme.id, theme]));
  const aura = themes[0];

  const mock = spawn(process.execPath, [path.join(__dirname, 'mock_github.js')], {
    env: { ...process.env, MOCK_PORT },
    stdio: 'ignore',
  });
  for (let attempt = 0; ; attempt++) {
    try {
      await fetch(`${API}/__test/state`);
      break;
    } catch (error) {
      if (attempt > 50) throw new Error('the mock GitHub API did not start');
      await sleep(100);
    }
  }
  await fetch(`${API}/__test/push`, {
    method: 'POST',
    body: JSON.stringify({ path: SAMPLE_PATH, content: SAMPLE, message: 'Add a sample' }),
  });

  const browser = await puppeteer.launch({
    executablePath: CHROME,
    headless: 'new',
    args: ['--window-size=1440,900'],
    defaultViewport: { width: 1440, height: 900 },
  });
  const page = await browser.newPage();
  page.on('console', (msg) => consoleLines.push(`[${msg.type()}] ${msg.text()}`));
  page.on('pageerror', (err) => consoleLines.push(`[pageerror] ${err.message}`));

  // ---- what is on the page ------------------------------------------------------
  const cssVar = (name) =>
    page.evaluate((name) => getComputedStyle(document.documentElement).getPropertyValue(name).trim(), name);
  const computed = (selector, property) =>
    page.evaluate(
      (selector, property) => {
        const el = document.querySelector(selector);
        return el ? getComputedStyle(el)[property] : null;
      },
      selector,
      property,
    );
  const stored = (key) => page.evaluate((key) => localStorage.getItem(key), key);
  const statusTheme = () => page.$eval('.status-theme', (el) => el.textContent.trim());
  // The colour of the first piece of code that reads exactly `text`.
  // (The editor writes spaces as no-break spaces.)
  const tokenColor = (text) =>
    page.evaluate((text) => {
      const spans = document.querySelectorAll('.editor-host:not([style*="none"]) .view-line span span');
      const span = [...spans].find((s) => s.textContent.replace(/\u00a0/g, ' ').trim() === text);
      return span ? getComputedStyle(span).color : null;
    }, text);
  const pickerOpen = () => page.$('.picker').then((el) => !!el);
  const openPicker = async () => {
    await page.click('.status-theme');
    await page.waitForSelector('.picker');
  };
  const highlighted = () =>
    page.evaluate(() => {
      const row = document.querySelector('.picker-row.highlighted');
      return row ? row.id.replace(/^theme-/, '') : null;
    });
  const rowIds = () =>
    page.$$eval('.picker-row', (rows) => rows.map((row) => row.id.replace(/^theme-/, '')));
  const type = async (text) => {
    await page.keyboard.type(text);
    await sleep(60);
  };
  // What the window looks like, against what the table says for `theme`.
  const mismatches = async (theme, { code = true } = {}) => {
    const wrong = [];
    const expect = (what, got, want) => {
      if (got !== want) wrong.push(`${what} is ${got}, not ${want}`);
    };
    expect('--bg', await cssVar('--bg'), theme.ui.editor_bg);
    expect('--panel', await cssVar('--panel'), theme.ui.sidebar_bg);
    expect('--accent', await cssVar('--accent'), theme.ui.accent);
    expect('the data-theme attribute', await page.$eval('html', (el) => el.dataset.theme), theme.id);
    expect('color-scheme', await computed('html', 'colorScheme'), theme.dark ? 'dark' : 'light');
    expect('the page background', await computed('body', 'backgroundColor'), rgb(theme.ui.editor_bg));
    expect('the text colour', await computed('body', 'color'), rgb(theme.ui.text));
    expect('the title bar', await computed('.titlebar', 'backgroundColor'), rgb(theme.ui.title_bg));
    expect('the activity bar', await computed('.activitybar', 'backgroundColor'), rgb(theme.ui.activity_bg));
    expect('the status bar', await computed('.statusbar', 'backgroundColor'), rgb(theme.ui.status_bg));
    expect('the status bar text', await computed('.statusbar', 'color'), rgb(theme.ui.status_fg));
    expect('the brand mark', await computed('.brand-mark', 'backgroundColor'), rgb(theme.ui.accent));
    expect('the brand mark text', await computed('.brand-mark', 'color'), rgb(theme.ui.accent_ink));
    if (code) {
      // The editor colours its text again a moment after its theme changes.
      await page
        .waitForFunction(
          (want) => {
            const spans = document.querySelectorAll('.editor-host:not([style*="none"]) .view-line span span');
            const span = [...spans].find((s) => s.textContent.trim() === 'pub');
            return span && getComputedStyle(span).color === want;
          },
          { timeout: 4000 },
          rgb(theme.code.keyword),
        )
        .catch(() => {});
      expect('the sidebar', await computed('.sidebar', 'backgroundColor'), rgb(theme.ui.sidebar_bg));
      expect('the tab strip', await computed('.tabs', 'backgroundColor'), rgb(theme.ui.tabs_bg));
      expect('the active tab', await computed('.tab.active', 'backgroundColor'), rgb(theme.ui.tab_active_bg));
      expect(
        'the editor background',
        await computed('.editor-host:not([style*="none"]) .monaco-editor-background', 'backgroundColor'),
        rgb(theme.ui.editor_bg),
      );
      const editor = '.editor-host:not([style*="none"]) .monaco-editor';
      expect(
        "the editor's own kind (dark or light)",
        await page.$eval(editor, (el) => (el.classList.contains('vs-dark') ? 'dark' : el.classList.contains('vs') ? 'light' : '?')),
        theme.dark ? 'dark' : 'light',
      );
      const like = async (what, selector, property, hex) => {
        const got = await computed(selector, property);
        if (!sameColor(got, hex)) wrong.push(`${what} is ${got}, not ${hex}`);
      };
      await like('a line number', `${editor} .line-numbers:not(.active-line-number)`, 'color', theme.ui.line_number);
      await like('the selected file in the explorer', '.sidebar .tree .row.active', 'backgroundColor', theme.ui.selected);
      await like("the selected file's name", '.sidebar .tree .row.active', 'color', theme.ui.selected_fg);
      expect('a comment', await tokenColor('// Counts what a folder holds.'), rgb(theme.code.comment));
      expect('the keyword `pub`', await tokenColor('pub'), rgb(theme.code.keyword));
      expect('the keyword `let`', await tokenColor('let'), rgb(theme.code.keyword));
      expect('the string', await tokenColor('"src/main.rs"'), rgb(theme.code.string));
      expect('the number', await tokenColor('4096'), rgb(theme.code.number));
      expect('the type `str`', await tokenColor('str'), rgb(theme.code.type_name));
    }
    return wrong;
  };
  const shows = async (label, theme, options) => {
    const wrong = await mismatches(theme, options);
    check(label, wrong.length === 0, wrong.slice(0, 4).join('; '));
  };

  try {
    // ---- 1. a first visit --------------------------------------------------------
    await page.goto(APP, { waitUntil: 'networkidle2' });
    await page.waitForSelector('.welcome');
    await shows('a first visit is in Aura, the default theme', aura, { code: false });
    check('nothing in the window is the old orange', !(await page.evaluate(() => {
      const orange = ['rgb(143, 63, 31)', 'rgb(200, 98, 58)', 'rgb(221, 116, 70)'];
      return [...document.querySelectorAll('body *')].some((el) => {
        const style = getComputedStyle(el);
        return orange.includes(style.backgroundColor) || orange.includes(style.color);
      });
    })));
    check('the status bar names the theme', (await statusTheme()) === 'Aura', await statusTheme());
    check(
      'the choice is kept for the next load, with what the page needs to show it',
      (await stored('ferrocode.theme')) === 'aura' &&
        (await stored('ferrocode.theme.css')).startsWith(`--bg:${aura.ui.editor_bg};`),
      `${await stored('ferrocode.theme')} | ${(await stored('ferrocode.theme.css')).slice(0, 40)}…`,
    );
    await page.screenshot({ path: path.join(OUT, '00-welcome.png') });

    // ---- 2. a repository, and code in the editor ----------------------------------
    await page.click('.welcome .btn-primary');
    await page.waitForSelector('.dialog');
    const inputs = await page.$$('.dialog input');
    await inputs[0].type('demo/site');
    await inputs[2].type('test-token-123');
    await page.click('.dialog summary');
    await inputs[3].click();
    await inputs[3].evaluate((el) => el.select());
    await inputs[3].type(API);
    await page.screenshot({ path: path.join(OUT, '01-dialog.png') });
    await page.click('.dialog .btn-primary');
    await page.waitForSelector('.sidebar .tree .row', { timeout: 15000 });
    await page.waitForFunction(() => !!window.monaco, { timeout: 30000 });
    const clickRow = async (name) => {
      const handle = await page.evaluateHandle(
        (name) =>
          [...document.querySelectorAll('.sidebar .tree .row')].find(
            (r) => r.querySelector('.row-name').textContent === name,
          ),
        name,
      );
      await handle.asElement().click();
    };
    await clickRow('src');
    await clickRow('sample.rs');
    await page.waitForFunction(
      () => [...document.querySelectorAll('.view-line')].some((line) => line.textContent.includes('limit')),
      { timeout: 15000 },
    );
    await sleep(400); // the editor colours a file a moment after showing it
    await shows('the editor and its code are in Aura too', aura);

    // ---- 3. the list of themes ------------------------------------------------------
    await openPicker();
    const listed = await rowIds();
    check(
      `the list has every theme (${themes.length}), in the table's order`,
      JSON.stringify(listed) === JSON.stringify(themes.map((theme) => theme.id)),
      `${listed.length} listed`,
    );
    const groups = await page.$$eval('.picker-group', (els) => els.map((el) => el.textContent));
    check('they are grouped into dark and light', JSON.stringify(groups) === JSON.stringify(['Dark', 'Light']), groups.join(', '));
    check('the theme in use is highlighted and marked', (await highlighted()) === 'aura' &&
      (await page.$eval('#theme-aura .picker-mark', (el) => el.textContent)) === 'in use');
    check('typing goes to the filter', await page.evaluate(() => document.activeElement === document.querySelector('.picker-search input')));
    const swatch = await page.$eval('#theme-dracula .picker-swatch', (el) => getComputedStyle(el).backgroundColor);
    check("each row shows its theme's own colours", swatch === rgb(byId.get('dracula').ui.editor_bg), swatch);
    const lefts = await page.$$eval('.picker-name', (els) => els.map((el) => Math.round(el.getBoundingClientRect().left)));
    check('the names line up, however many colours a theme shows', new Set(lefts).size === 1, [...new Set(lefts)].join(', '));
    await page.screenshot({ path: path.join(OUT, '02-list.png') });

    // ---- 4. trying themes with the keyboard, and going back ---------------------------
    await page.keyboard.press('ArrowDown');
    await sleep(150);
    const second = themes[1];
    check(`the down arrow moves to the next theme (${second.name})`, (await highlighted()) === second.id);
    await shows('the whole window is shown in it straight away', second);
    check('but it is not chosen yet', (await statusTheme()) === 'Aura' && (await stored('ferrocode.theme')) === 'aura');
    await page.keyboard.press('ArrowUp');
    await page.keyboard.press('ArrowUp');
    await sleep(150);
    const last = themes[themes.length - 1];
    check(`the up arrow wraps round to the last theme (${last.name})`, (await highlighted()) === last.id);
    await shows('a light theme is shown as readily', last);
    const inView = await page.evaluate(() => {
      const row = document.querySelector('.picker-row.highlighted').getBoundingClientRect();
      const list = document.querySelector('.picker-list').getBoundingClientRect();
      return row.top >= list.top - 1 && row.bottom <= list.bottom + 1;
    });
    check('the list scrolls to keep the highlighted theme in view', inView);
    await page.keyboard.press('Escape');
    await sleep(150);
    check('Escape closes the list', !(await pickerOpen()));
    await shows('and goes back to the theme that was in use', aura);
    check('nothing was remembered', (await stored('ferrocode.theme')) === 'aura' && (await statusTheme()) === 'Aura');

    // ---- 5. finding a theme by typing ---------------------------------------------------
    await openPicker();
    await type('light');
    const lightIds = await rowIds();
    const lights = themes.filter((theme) => !theme.dark).map((theme) => theme.id);
    check('typing "light" lists the light themes only', JSON.stringify(lightIds) === JSON.stringify(lights), `${lightIds.length} of ${lights.length}`);
    check('and shows the first of them', (await highlighted()) === lights[0]);
    await shows('in the window as well', byId.get(lights[0]));
    for (let i = 0; i < 5; i++) await page.keyboard.press('Backspace');
    await sleep(100);
    check('clearing the filter lists them all again, back in the theme in use', (await rowIds()).length === themes.length && (await highlighted()) === 'aura');
    await type('zzz');
    check('a name no theme has says so', (await rowIds()).length === 0 && (await page.$('.picker-empty')) !== null);
    for (let i = 0; i < 3; i++) await page.keyboard.press('Backspace');
    await type('DRAC');
    check('the filter does not mind case', JSON.stringify(await rowIds()) === JSON.stringify(['dracula']));
    await page.keyboard.press('Enter');
    await sleep(200);
    const dracula = byId.get('dracula');
    check('Enter keeps the theme and closes the list', !(await pickerOpen()) && (await statusTheme()) === 'Dracula', await statusTheme());
    await shows('the window is in Dracula', dracula);
    check(
      'and the choice is remembered',
      (await stored('ferrocode.theme')) === 'dracula' &&
        (await stored('ferrocode.theme.css')).startsWith(`--bg:${dracula.ui.editor_bg};`),
    );

    // ---- 6. the pointer ---------------------------------------------------------------------
    await openPicker();
    check('the list opens on the theme in use', (await highlighted()) === 'dracula');
    const tokyo = byId.get('tokyo-night');
    const row = await page.$('#theme-tokyo-night');
    await row.evaluate((el) => el.scrollIntoView({ block: 'center' }));
    const box = await row.boundingBox();
    await page.mouse.move(box.x + 40, box.y + box.height / 2);
    await page.mouse.move(box.x + 60, box.y + box.height / 2);
    await sleep(150);
    check('pointing at a theme highlights it', (await highlighted()) === 'tokyo-night');
    await shows('and shows the window in it', tokyo);
    const foot = await (await page.$('.picker-foot')).boundingBox();
    await page.mouse.click(foot.x + 200, foot.y + foot.height / 2); // on the foot of the list
    await sleep(100);
    check(
      'a click on the list itself leaves the typing in the filter',
      (await pickerOpen()) && (await page.evaluate(() => document.activeElement === document.querySelector('.picker-search input'))),
    );
    await page.mouse.click(8, 500); // beside the list
    await sleep(150);
    check('a click outside the list closes it', !(await pickerOpen()));
    await shows('and goes back to the theme in use', dracula);
    await openPicker();
    await (await page.$('#theme-tokyo-night')).evaluate((el) => el.scrollIntoView({ block: 'center' }));
    await page.click('#theme-tokyo-night');
    await sleep(200);
    check('a click on a theme keeps it', !(await pickerOpen()) && (await statusTheme()) === 'Tokyo Night' && (await stored('ferrocode.theme')) === 'tokyo-night');
    await shows('the window is in Tokyo Night', tokyo);
    await page.click('.activity[title="Colour theme"]');
    await page.waitForSelector('.picker');
    check('the activity bar opens the list too', await pickerOpen());
    await page.keyboard.press('Escape');
    await sleep(100);

    // ---- 7. a reload ---------------------------------------------------------------------------
    // With the app itself kept from loading, the page must already be in the theme.
    const bare = await browser.newPage();
    await bare.setRequestInterception(true);
    bare.on('request', (request) => {
      const url = request.url();
      if (/\.wasm(\?|$)/.test(url) || /ferrocode[^/]*\.js(\?|$)/.test(url)) request.abort();
      else request.continue();
    });
    await bare.goto(APP, { waitUntil: 'domcontentloaded' });
    await sleep(300);
    const before = await bare.evaluate(() => ({
      app: !!document.querySelector('.app'),
      bg: getComputedStyle(document.body).backgroundColor,
      scheme: getComputedStyle(document.documentElement).colorScheme,
    }));
    check(
      'before the app has loaded, the page is already in the chosen theme',
      !before.app && before.bg === rgb(tokyo.ui.editor_bg) && before.scheme === 'dark',
      JSON.stringify(before),
    );
    await bare.close();

    await page.reload({ waitUntil: 'networkidle2' });
    await page.waitForSelector('.sidebar .tree .row', { timeout: 15000 });
    await page.waitForFunction(
      () => [...document.querySelectorAll('.view-line')].some((line) => line.textContent.includes('limit')),
      { timeout: 30000 },
    );
    await sleep(500);
    check('after a reload the status bar names the same theme', (await statusTheme()) === 'Tokyo Night', await statusTheme());
    await shows('and the window, the editor and its code are in it', tokyo);

    // ---- 8. a theme this version does not have --------------------------------------------------
    await page.evaluate(() => {
      localStorage.setItem('ferrocode.theme', 'no-such-theme');
      localStorage.setItem('ferrocode.theme.css', 'not a stylesheet');
    });
    await page.reload({ waitUntil: 'networkidle2' });
    await page.waitForSelector('.sidebar .tree .row', { timeout: 15000 });
    await page.waitForFunction(
      () => [...document.querySelectorAll('.view-line')].some((line) => line.textContent.includes('limit')),
      { timeout: 30000 },
    );
    await sleep(500);
    await shows('a remembered theme that no longer exists falls back to Aura', aura);
    check('and what is remembered is put right', (await stored('ferrocode.theme')) === 'aura' && (await stored('ferrocode.theme.css')).startsWith(`--bg:${aura.ui.editor_bg};`));

    // ---- 9. every theme ----------------------------------------------------------------------------
    const failures = [];
    for (const theme of themes) {
      await openPicker();
      await (await page.$(`#theme-${theme.id}`)).evaluate((el) => el.scrollIntoView({ block: 'center' }));
      await page.click(`#theme-${theme.id}`);
      await page.waitForFunction(() => !document.querySelector('.picker'), { timeout: 5000 });
      await sleep(250);
      const wrong = await mismatches(theme);
      if ((await statusTheme()) !== theme.name) wrong.push(`the status bar says ${await statusTheme()}`);
      if ((await stored('ferrocode.theme')) !== theme.id) wrong.push('it was not remembered');
      if (wrong.length) failures.push(`${theme.name}: ${wrong.slice(0, 3).join('; ')}`);
      await page.mouse.move(700, 620); // off the status bar, so nothing is drawn hovered
      await page.screenshot({ path: path.join(OUT, `${theme.id}.png`) });
    }
    check(
      `each of the ${themes.length} themes, when chosen, is what the table says: window, editor and code`,
      failures.length === 0,
      failures.slice(0, 6).join(' | '),
    );

    // The other parts of the window, in the last theme and in the default one.
    const tour = async (theme, prefix) => {
      await openPicker();
      await (await page.$(`#theme-${theme.id}`)).evaluate((el) => el.scrollIntoView({ block: 'center' }));
      await page.click(`#theme-${theme.id}`);
      await page.waitForFunction(() => !document.querySelector('.picker'), { timeout: 5000 });
      await page.click('.editor-host:not([style*="none"]) .view-lines');
      await page.keyboard.type('// changed\n');
      await sleep(600);
      await page.click('.activity[title="Source Control"]');
      await page.click('.statusbar .status-button[title="Toggle the Output panel"]');
      await page.waitForSelector('.log-panel .log-line');
      await sleep(200);
      await page.screenshot({ path: path.join(OUT, `${prefix}-changes-and-log.png`) });
      await openPicker();
      await sleep(150);
      await page.screenshot({ path: path.join(OUT, `${prefix}-list.png`) });
      await page.keyboard.press('Escape');
      await page.click('.statusbar .status-button[title="Toggle the Output panel"]');
      await page.click('.activity[title="Explorer"]');
      await sleep(100);
    };
    await tour(themes.find((theme) => theme.id === 'github-light'), 'tour-light');
    await tour(aura, 'tour-aura');
    const logText = await page.evaluate(() => {
      document.querySelector('.statusbar .status-button[title="Toggle the Output panel"]').click();
      return new Promise((resolve) => setTimeout(() => resolve(document.querySelector('.log-list')?.textContent || ''), 300));
    });
    check(
      'the log says which theme was chosen',
      /theme: Aura \(dark\) chosen \(was GitHub Light\); remembered in this browser/.test(logText),
      (logText.match(/theme: [^;]*chosen[^;]*;[^.]{0,40}/g) || []).slice(-2).join(' | '),
    );

    const errors = consoleLines.filter((l) => l.startsWith('[pageerror]') || /panic/i.test(l));
    check('no page errors or panics', errors.length === 0, errors.slice(0, 3).join(' | '));

    // A page showing every theme's screenshot side by side.
    const cards = themes
      .map((theme) => `<figure><img src="${theme.id}.png" loading="lazy"><figcaption>${theme.name}</figcaption></figure>`)
      .join('\n');
    fs.writeFileSync(
      path.join(OUT, 'index.html'),
      `<!doctype html><meta charset="utf-8"><title>ferrocode themes</title><style>
body{margin:16px;background:#222;color:#ddd;font:13px system-ui;display:grid;grid-template-columns:repeat(auto-fill,minmax(460px,1fr));gap:16px}
figure{margin:0}img{width:100%;display:block;border-radius:4px}figcaption{padding:4px 2px}
</style>
${cards}
`,
    );
  } catch (error) {
    check(`test run aborted: ${error.message}`, false);
    await page.screenshot({ path: path.join(OUT, '99-failure.png') }).catch(() => {});
  } finally {
    fs.writeFileSync(path.join(OUT, 'console.log'), consoleLines.join('\n'));
    await browser.close();
    mock.kill();
  }

  const failed = results.filter((r) => !r.ok).length;
  console.log(`\n${results.length - failed}/${results.length} checks passed`);
  process.exit(failed ? 1 : 0);
})();
