// Exercise the same real helper with two independently paired browser profiles.
// Windows runners use PowerShell. Unix runners start /bin/sh.
module.exports = async function shared({ browser, page, openRepo, pairBrowser, check, helper, trackErrors }) {
  const windows = process.platform === 'win32';
  const toggle = '.statusbar [title="Toggle the terminal"]';
  const live = async (tab, count, id, previous) => {
    // The list update and this tab's attachment can arrive separately.
    const selected = await tab.waitForFunction((n, target, old) => {
      const menu = document.querySelector('.terminal-select:enabled');
      if (!menu?.value || menu.options.length !== n + 1 || menu.value === old) return false;
      if (target && menu.value !== target) return false;
      return document.querySelector('.terminal-kill:enabled') && menu.value;
    }, { timeout: 30000 }, count, id, previous);
    return selected.jsonValue();
  };
  const newShellReady = async tab => {
    // A live ConPTY can still be starting the interactive PowerShell prompt.
    if (windows) await tab.waitForFunction(() =>
      document.querySelector('.terminal-host .xterm-rows')?.textContent.trimEnd().endsWith('>'),
      { timeout: 30000 });
  };
  const has = (tab, marker) => tab.waitForFunction(text =>
    document.querySelector('.terminal-host .xterm-rows')?.textContent.includes(text),
    { timeout: 30000 }, marker);
  const type = async (tab, text) => {
    await tab.bringToFront();
    await tab.click('.terminal-host .xterm');
    await tab.keyboard.type(text);
    await tab.keyboard.press('Enter');
  };
  const first = await live(page, 1);
  await newShellReady(page);
  await type(page, windows ? "$env:FERRO_SLOT='one'; echo ('first-' + (7*6))" : 'FERRO_SLOT=one; echo first-$((7*6))');
  await has(page, 'first-42');
  const profile = await browser.createBrowserContext();
  const secondPage = await profile.newPage();
  trackErrors(secondPage);
  secondPage.on('dialog', d => d.accept());
  const request = await pairBrowser(secondPage);
  await openRepo(secondPage, 'site', true);
  await secondPage.click(toggle);
  await live(secondPage, 1, first);
  await page.bringToFront();
  await page.click('.terminal-new');
  const second = await live(page, 2, undefined, first);
  await newShellReady(page);
  await live(secondPage, 2, first);
  check('paired browsers keep independent selections', second !== first);
  await type(page, windows ? "echo ('second=[' + $env:FERRO_SLOT + ']'); $env:FERRO_SLOT='two'" :
    'echo "second=[$FERRO_SLOT]"; FERRO_SLOT=two');
  await has(page,'second=[]');
  await openRepo(page,'splitproxy');
  await live(page, 1);
  await newShellReady(page);
  await type(page, windows ? "echo ('folder=' + (Split-Path -Leaf (Get-Location).Path) + ' slot=[' + $env:FERRO_SLOT + ']')" :
    'echo "folder=$(pwd) slot=[$FERRO_SLOT]"');
  await has(page,'splitproxy slot=[]');
  await live(secondPage, 2, first);
  check('the actual working directory and environment change on repo switch', true);
  await openRepo(page, 'site');
  await live(page, 2, second);
  await secondPage.select('.terminal-select',second);
  await live(secondPage, 2, second);
  await type(page, windows ? "echo ('joined-' + $env:FERRO_SLOT)" : 'echo "joined-$FERRO_SLOT"');
  await has(secondPage,'joined-two');
  check('joining a shell shares live output',true);
  await type(page, windows ? "echo ('busy-' + (6*7)); Start-Sleep -Seconds 30" :
    "sh -c 'echo busy-$((6*7)); exec sleep 30'");
  await has(page, 'busy-42');
  const dialog = new Promise(resolve => page.once('dialog', async d => {await d.dismiss();resolve();}));
  // The caller uses a single named auto-accept handler for folder approvals.
  page.off('dialog',page.acceptPrompt);
  try {
    await page.click('.terminal-kill');
    await Promise.race([dialog,new Promise((_,reject)=>setTimeout(()=>reject(new Error('Busy prompt missing')),5000))]);
    await live(page, 2, second);
  } finally { page.on('dialog',page.acceptPrompt); }
  await secondPage.bringToFront();
  await secondPage.click('.terminal-kill');
  for (const tab of [page,secondPage]) {
    await tab.waitForFunction(id => {
      const m = document.querySelector('.terminal-select');
      return m && !m.value && m.options.length === 2 && m.options[1].value === id &&
        document.querySelector('.terminal-empty');
    }, {}, first);
  }
  check('cancel keeps the job, confirm removes just one shared terminal',true);
  await page.bringToFront();
  await page.select('.terminal-select',first);
  await live(page,1,first);
  await type(page, windows ? "echo ('survived-' + $env:FERRO_SLOT)" : 'echo "survived-$FERRO_SLOT"');
  await has(page,'survived-one');
  const id = pairBrowser.devices.find(d => d.id.startsWith(request))?.id;
  if (!id) throw new Error('Missing paired profile');
  await secondPage.bringToFront();
  helper.stdin.write('revoke ' + id + '\n');
  await secondPage.waitForFunction(
    () => document.querySelector('.terminal-help [role="alert"]')?.textContent.includes('no longer has access'),
    { polling: 'mutation', timeout: 30000 },
  );
  await page.bringToFront();
  await live(page,1,first);
  check('revocation disconnects only the chosen browser',true);
  await profile.close();
  await page.bringToFront();
};
