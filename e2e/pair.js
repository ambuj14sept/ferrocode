// Drive the same UI as a new browser. The local prompt is read from the
// isolated helper's private stdout, never from a URL, file or browser log.
const { createInterface } = require('node:readline');
const toggle = '.statusbar [title="Toggle the terminal"]';
module.exports = (helper, app, port) => {
  const prompts = new Map();
  createInterface({ input: helper.stdout }).on('line', line => {
    if (!line.startsWith('FERROCODE ')) return;
    const msg = JSON.parse(line.slice(10));
    if (msg.devices) pairBrowser.devices = msg.devices;
    if (msg.code && msg.origin === new URL(app).origin) prompts.set(msg.request, msg.code);
    if (msg.finished) prompts.delete(msg.finished);
  });
  const pairBrowser = async page => {
    await page.goto(app, { waitUntil: 'networkidle2' });
    await page.waitForSelector(toggle);
    await page.click(toggle);
    await page.click('.terminal-help summary');
    await page.$eval('.helper-port', (el, port) => {
      el.value = String(port);
      el.dispatchEvent(new Event('input', { bubbles: true }));
    }, port);
    await page.click('.helper-connect');
    await page.waitForSelector('.helper-code', { visible: true });
    const id = await page.$eval('.terminal-help-title', el => el.textContent.trim().slice(-6));
    for (let i = 0; !prompts.has(id) && i < 80; ++i) await new Promise(resolve => setTimeout(resolve, 50));
    if (!prompts.has(id)) throw new Error('No matching local approval request');
    await page.type('.helper-code', prompts.get(id));
    await page.click('.helper-approve');
    await page.waitForFunction(() => document.querySelector('.statusbar').textContent.includes('Terminal: connected'));
    await page.click(toggle);
    return id;
  };
  return pairBrowser;
};
