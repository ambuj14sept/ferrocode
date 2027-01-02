// The beta channel signs the editor and all installers with a project key.
// It never reads platform certificates, stable release keys or stable hooks.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {createHash, createPublicKey} from 'node:crypto';
import {existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {authenticate, betaConfig, deploy, editorArchive, manifestName, seal, validate} from './release.mjs';

function marker(cfg) {
  return '<meta name="ferrocode-commit" content="' + cfg.commit + '">' +
    '<meta name="ferrocode-beta" content="' + cfg.base + '">';
}

export function packEditor(source, assets, cfg) {
  // Only use the full editor artifact from the verified push CI run.
  const htmlPath = join(source, 'index.html');
  const html = readFileSync(htmlPath, 'utf8');
  assert(html.includes('<head>') && !html.includes('name="ferrocode-'), 'Unexpected editor HTML');
  assert(existsSync(join(source, 'vendor/vs/loader.js')) && readdirSync(source).some(f => f.endsWith('.wasm')),
    'Missing editor dependencies');
  assert.equal(JSON.parse(readFileSync(join(source, 'release.json'))).protocol, cfg.protocol);
  writeFileSync(htmlPath, html.replace('<head>', '<head>' + marker(cfg)));
  mkdirSync(assets, {recursive:true});
  execFileSync('tar', ['-czf', resolve(assets, editorArchive), '-C', source, '.']);
}

export async function renderBeta(out, env, request) {
  mkdirSync(out, {recursive:true});
  assert.equal(readdirSync(out).length, 0, 'Expected an empty beta publish directory');
  if (env.FERROCODE_BETA_ENABLED !== '1') {
    writeFileSync(join(out, 'index.html'), '<!doctype html><title>Ferrocode</title><h1>Ferrocode</h1><p>Beta coming soon.</p>');
    return;
  }
  const cfg = betaConfig({...env, SOURCE_SHA:env.RENDER_GIT_COMMIT});
  const get = async name => {
    const response = await request(cfg.base + name, {signal:AbortSignal.timeout(120000)});
    assert(response.ok, 'Could not download ' + name);
    return Buffer.from(await response.arrayBuffer());
  };
  const [json, sums, sig] = await Promise.all([manifestName(cfg), 'SHA256SUMS', 'SHA256SUMS.sig'].map(get));
  const {editor} = authenticate(cfg, json.toString(), sums.toString(), sig, env.BETA_PUBLIC_KEY);
  const archive = await get(editorArchive);
  assert.equal(archive.length, editor.size, 'Incomplete editor archive');
  assert.equal(createHash('sha256').update(archive).digest('hex'), editor.sha256, 'Editor checksum mismatch');
  const tmp = mkdtempSync(join(tmpdir(), 'ferrocode-beta-'));
  try {
    const file = join(tmp, editorArchive);
    writeFileSync(file, archive);
    execFileSync('tar', ['-xzf', file, '-C', out]);
    assert(readFileSync(join(out,'index.html'),'utf8').includes(marker(cfg)), 'Wrong editor build');
    writeFileSync(join(out,'release.json'), json);
  } finally { rmSync(tmp, {recursive:true, force:true}); }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const env = process.env;
  const mode = process.argv[2];
  if (mode === 'render') {
    if (env.FERROCODE_BETA_ENABLED === '1') {
      assert.equal(execFileSync('git', ['rev-parse','HEAD'], {encoding:'utf8'}).trim(), env.RENDER_GIT_COMMIT,
        'Unexpected Render checkout');
    }
    await renderBeta('dist-beta', env, fetch);
  } else {
    const cfg = betaConfig(env);
    const key = env.BETA_PUBLIC_KEY;
    assert.equal(createPublicKey(key).asymmetricKeyType, 'ed25519', 'Expected an Ed25519 public key');
    switch (mode) {
      case 'tag': console.log(cfg.tag); break;
      case 'pack': packEditor('editor-test', 'assets', cfg); break;
      case 'seal':
        seal('assets', cfg, env.BETA_PRIVATE_KEY);
        validate('assets', cfg, key);
        break;
      case 'validate': validate('assets', cfg, key); break;
      case 'deploy':
        assert.equal(env.TAG, cfg.tag);
        await deploy('assets', cfg, key, env.RENDER_BETA_DEPLOY_HOOK, fetch);
        break;
      default: throw new Error('Unsupported beta operation');
    }
  }
}
