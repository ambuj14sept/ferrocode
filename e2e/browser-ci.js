const {execFileSync} = require('node:child_process');
const os = require('node:os');
const name = process.env.TEST_BROWSER || 'chrome';
const paths = {
  linux:{chrome:'/usr/bin/google-chrome',firefox:'/usr/bin/firefox'},
  darwin:{chrome:'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',firefox:'/Applications/Firefox.app/Contents/MacOS/firefox'},
  win32:{chrome:'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',firefox:'C:\\Program Files\\Mozilla Firefox\\firefox.exe',edge:'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe'},
};
const CHROME_PATH = process.env.CHROME_PATH || paths[process.platform][name];
console.log(os.platform(), os.release(), os.arch(), name, CHROME_PATH);
execFileSync(process.execPath,[require.resolve('./serve-local'),'standard'],{
  env:{...process.env,CHROME_PATH,BROWSER:name === 'firefox' ? 'firefox' : 'chrome'},
  stdio:'inherit',
});
