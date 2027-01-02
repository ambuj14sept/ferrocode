// Run with WEB_DIST=dist-web node e2e/serve-local.js webonly.
const assert = require('node:assert/strict');
const puppeteer = require('puppeteer-core');

async function checkWebEditor() {
  const browser = await puppeteer.launch({
    executablePath: process.env.CHROME_PATH || '/usr/bin/google-chrome',
    headless: true,
  });
  try {
    const page = await browser.newPage();
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.evaluateOnNewDocument(() => {
      // Simulate a returning user with a saved port, without touching a real helper.
      localStorage.setItem('ferrocode.helper.port', '7717');
      window.socketAttempts = 0;
      window.WebSocket = new Proxy(window.WebSocket, {
        construct() {
          window.socketAttempts++;
          throw new Error('Unexpected WebSocket in web-only mode');
        },
      });
    });
    await page.goto(process.env.APP_URL, {waitUntil: 'networkidle0'});
    await page.waitForSelector('[title="Toggle the Output panel"]');
    const tabs = await page.$$eval('.panel-tab', nodes => nodes.map(n => n.textContent.trim()));
    assert.deepEqual(tabs, ['Output']);
    assert.equal(await page.$('[title="Terminal"], [title="Toggle the terminal"], .terminal-host'), null);
    assert.equal(await page.evaluate(() => window.socketAttempts), 0);
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
}

checkWebEditor().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
