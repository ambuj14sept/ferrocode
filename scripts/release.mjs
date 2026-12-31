// Release inputs are pinned to the event's tag and peeled Git commit.
// This module performs no network operations when imported by fixture tests.
import { createHash, sign, verify } from 'node:crypto';
import { readFileSync, writeFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import assert from 'node:assert/strict';

export const packages = [
  ['macos', 'arm64', '', 'dmg'], ['macos', 'x64', '', 'dmg'],
  ['windows', 'x64', '', 'exe'],
  ...['22.04', '24.04', '26.04'].map(v => ['ubuntu', 'x64', v, 'deb']),
].map(([os, arch, distro, ext]) => ({
  os, arch, distro, name: ['Ferrocode', os, distro, arch].filter(Boolean).join('-') + '.' + ext,
}));
const digest = bytes => createHash('sha256').update(bytes).digest('hex');
const read = name => readFileSync(name, 'utf8');
export const stable = tag => /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(tag);

export function config(env = process.env) {
  const tag = 'v' + JSON.parse(read('desktop/tauri.conf.json')).version;
  assert(stable(tag) && (!env.TAG || env.TAG === tag), 'Stable tag must match desktop version');
  for (const file of ['Cargo.toml','helper/Cargo.toml','desktop/Cargo.toml']) {
    assert.equal('v' + read(file).match(/^version = "([^"]+)"/m)[1], tag, file + ' version mismatch');
  }
  const commit = env.SOURCE_SHA;
  const repo = env.DISTRIBUTION_REPO || env.GITHUB_REPOSITORY;
  assert(/^[a-f0-9]{40}$/.test(commit), 'Exact commit required');
  assert(/^[\w.-]+\/[\w.-]+$/.test(repo), 'Missing public distribution repository');
  const protocol = Number(read('core/src/protocol.rs').match(/PROTOCOL_VERSION: u32 = (\d+);/)[1]);
  const origin = env.FERROCODE_EDITOR_ORIGIN;
  assert(origin && new URL(origin).origin === origin && origin.startsWith('https://'), 'Exact HTTPS origin required');
  return { tag, commit, protocol, origin, base: 'https://github.com/' + repo + '/releases/download/' + tag + '/' };
}

export function manifest(dir, cfg) {
  const {tag, commit, protocol, origin, base} = cfg;
  const assets = packages.map(item => {
    const data = readFileSync(join(dir, item.name));
    assert(data.length, 'Empty ' + item.name);
    return {...item, url: base + item.name, size: data.length, sha256: digest(data)};
  });
  return JSON.stringify({version:tag, commit, origin, protocol, assets}, null, 2) + '\n';
}

export const manifestName = cfg => 'ferrocode-' + cfg.tag + '.json';
function sums(json, cfg) {
  return digest(json) + '  ' + manifestName(cfg) + '\n' +
    JSON.parse(json).assets.map(a => a.sha256 + '  ' + a.name + '\n').join('');
}

export function seal(dir, cfg, privateKey) {
  const data = manifest(dir, cfg);
  const list = sums(data, cfg);
  writeFileSync(join(dir, manifestName(cfg)), data);
  writeFileSync(join(dir, 'SHA256SUMS'), list);
  writeFileSync(join(dir, 'SHA256SUMS.sig'), sign(null, Buffer.from(list), privateKey));
}

export function authenticate(cfg, json, list, signature, publicKey) {
  assert(verify(null, Buffer.from(list), publicKey, signature), 'Invalid release signature');
  assert.equal(list, sums(json, cfg), 'Manifest digest mismatch');
  const parsed = JSON.parse(json);
  assert.equal(parsed.version, cfg.tag);
  assert.equal(parsed.commit, cfg.commit);
  assert.equal(parsed.protocol, cfg.protocol);
  assert.equal(parsed.origin, cfg.origin);
  assert.equal(parsed.assets.length, packages.length);
  packages.forEach((item, i) => {
    const {url, size, sha256, ...info} = parsed.assets[i];
    assert.deepEqual(info,item);
    assert(Number.isSafeInteger(size) && size > 0 && /^[a-f0-9]{64}$/.test(sha256));
    assert.equal(url, cfg.base + item.name);
  });
  return parsed;
}

export function validate(dir, cfg, key) {
  const name = manifestName(cfg);
  const json = read(join(dir, name));
  authenticate(cfg, json, read(join(dir, 'SHA256SUMS')), readFileSync(join(dir, 'SHA256SUMS.sig')), key);
  assert.equal(json, manifest(dir, cfg), 'Published assets differ from the signed manifest');
  assert.deepEqual(readdirSync(dir).sort(), [...packages.map(a => a.name),name,'SHA256SUMS','SHA256SUMS.sig'].sort());
}

export function deploymentURL(hook, commit) {
  const u = new URL(hook);
  assert(u.origin === 'https://api.render.com' && u.pathname.startsWith('/deploy/') && u.searchParams.has('key'));
  assert(/^[a-f0-9]{40}$/.test(commit));
  u.searchParams.set('ref',commit);
  return u;
}

export async function deploy(dir,cfg,key,hook,request,
    pause = () => new Promise(resolve => setTimeout(resolve, 15000))) {
  validate(dir, cfg, key);
  const response = await request(deploymentURL(hook, cfg.commit), {method:'POST',redirect:'error'});
  assert(response.ok,'Render rejected deployment');
  for (let attempt = 0; attempt < 60; ++attempt) {
    await pause();
    try {
      const opts = {cache:'no-store', redirect:'error', signal:AbortSignal.timeout(10000)};
      const suffix = '?version=' + cfg.commit + '&check=' + attempt;
      const [file,html] = await Promise.all(['/release.json','/'].map(p => request(cfg.origin + p + suffix, opts)));
      if (file.ok && html.ok && await file.text() === read(join(dir, manifestName(cfg))) &&
          (await html.text()).includes('content="' + cfg.commit + '"')) return;
    } catch { /* The old site may still be live while the build finishes. */ }
  }
  throw new Error('Published editor did not report the expected release and commit');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [mode,dir] = process.argv.slice(2);
  const cfg = config();
  const key = process.env.RELEASE_PUBLIC_KEY;
  if (mode === 'seal') seal(dir,cfg,process.env.RELEASE_PRIVATE_KEY);
  if (mode === 'deploy') await deploy(dir,cfg,key,process.env.RENDER_DEPLOY_HOOK,fetch);
  else if (mode === 'check') console.log(cfg.tag, cfg.commit);
  else if (mode === 'seal' || mode === 'validate') validate(dir,cfg,key);
  else throw new Error('Unsupported operation');
}
