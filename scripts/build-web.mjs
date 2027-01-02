// Run from the repository root. The default build requires a signed
// desktop release. --web-only omits the helper and installer links.
import { readdirSync, cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { basename, join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { execFileSync } from 'node:child_process';
import { config, manifestName, authenticate, webManifest } from './release.mjs';

const mode = process.argv[2];
if (process.argv.length > 3 || (mode !== undefined && !['--test', '--web-only'].includes(mode))) throw new Error('Unknown build mode');
const webOnly = mode === '--web-only';
const env = {...process.env, CARGO_TARGET_DIR:resolve('target/packaged-web')};
delete env.FERROCODE_WEB_ONLY;
if (webOnly) env.FERROCODE_WEB_ONLY = '1';
const tmp = mkdtempSync(join(tmpdir(), 'ferrocode-web-'));
const file = name => join(tmp, name);
const copy = (from, to) => cpSync(from, file(to), { recursive: true, filter: path => basename(path) !== 'target' });
const read = name => readFileSync(file(name), 'utf8');
const write = (name, value) => writeFileSync(file(name), value);
const run = (exe, args) => execFileSync(exe, args, { cwd: tmp, stdio: 'inherit',
  env });
try {
  for (const name of ['src','js','core','helper','native','Cargo.lock','Cargo.toml','index.html','style.css','Trunk.toml','release.json']) copy(name,name);
  let html = read('index.html');
  if (mode !== '--test') {
    const commit = process.env.RENDER_GIT_COMMIT;
    if (execFileSync('git',['rev-parse','HEAD'],{encoding:'utf8'}).trim() !== commit) throw new Error('Unexpected checkout');
    html = html.replace('<head>','<head><meta name="ferrocode-commit" content="' + commit + '">');
    if (webOnly) write('release.json', webManifest(commit));
  }
  if (mode === undefined) {
    const cfg = config({...process.env, SOURCE_SHA:process.env.RENDER_GIT_COMMIT});
    const get = async name => {
      const response = await fetch(cfg.base + name);
      if (!response.ok) throw new Error('Release asset unavailable ' + name);
      return Buffer.from(await response.arrayBuffer());
    };
    const [json, sums, sig] = await Promise.all([manifestName(cfg),'SHA256SUMS','SHA256SUMS.sig'].map(get));
    authenticate(cfg,json.toString(),sums.toString(),sig,process.env.RELEASE_PUBLIC_KEY);
    write('release.json',json);
  }
  // Only these exact versions are copied. No third-party install scripts.
  write('package.json','{"private":true}');
  run('npm',['install','--no-save','--no-audit','--no-fund','--ignore-scripts','--legacy-peer-deps',
    'monaco-editor@0.52.2','@vscode/codicons@0.0.36','@xterm/xterm@5.5.0','@xterm/addon-fit@0.10.0']);
  mkdirSync(file('vendor'));
  for (const [from,to] of [
    ['monaco-editor/min/vs','vs'],['@vscode/codicons/dist','icons'],
    ['@xterm/xterm/css/xterm.css','xterm.css'],['@xterm/xterm/lib/xterm.js','xterm.js'],
    ['@xterm/addon-fit/lib/addon-fit.js','fit.js'],
  ]) copy(file('node_modules/' + from), 'vendor/' + to);
  for (const pkg of ['monaco-editor','@vscode/codicons','@xterm/xterm','@xterm/addon-fit']) {
    const base = file('node_modules/' + pkg);
    const notices = readdirSync(base).filter(name => /^(license|licence|thirdpartynotices)/i.test(name));
    if (!notices.length) throw new Error('Missing license for ' + pkg);
    for (const name of notices) copy(join(base,name), 'vendor/' + pkg.split('/').pop() + '.' + name);
  }
  html = html.replace('https://cdn.jsdelivr.net/npm/@vscode/codicons@0.0.36/dist','/vendor/icons')
    .replace('https://cdn.jsdelivr.net/npm/@xterm/xterm@5.5.0/css','/vendor')
    .replace('<script src="https://cdn.jsdelivr.net/npm/monaco-editor@0.52.2/min/vs/loader.js">',
      '<link data-trunk rel="copy-dir" href="vendor" /><script src="/vendor/xterm.js"></script><script src="/vendor/fit.js"></script><script src="/vendor/vs/loader.js">');
  write('index.html',html);
  write('js/helper_bridge.js',read('js/helper_bridge.js')
    .replace(/^const XTERM(_FIT)? = .*$/gm,'')
    .replace('const [xterm, fit] = await Promise.all([import(XTERM), import(XTERM_FIT)]);',
      'const xterm = window, fit = window.FitAddon;'));
  write('js/monaco_bridge.js', read('js/monaco_bridge.js')
    .replace(/^const MONACO_BASE = .*$/m, "const MONACO_BASE = location.origin + '/vendor';"));
  for (const name of ['index.html','js/helper_bridge.js','js/monaco_bridge.js']) {
    if (read(name).includes('cdn.jsdelivr.net')) throw new Error('Unbundled dependency in ' + name);
  }
  run('trunk',['build','--release','--locked','--dist',resolve(process.env.WEB_DIST || 'dist')]);
} finally {
  rmSync(tmp,{recursive:true,force:true});
}
