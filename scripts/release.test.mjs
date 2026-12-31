import test from 'node:test';
import assert from 'node:assert/strict';
import { generateKeyPairSync } from 'node:crypto';
import { mkdtempSync, rmSync, writeFileSync, unlinkSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { config, stable, packages, seal, validate, deploymentURL, deploy, manifestName } from './release.mjs';

test('only stable versions are accepted', () => {
  for (const tag of ['main','ferrocode-build-main','v1.2','v1.2.3-beta','v01.2.3']) assert(!stable(tag));
  assert(stable('v1.2.3'));
});
test('published bytes and deployment are pinned to the signed release, with no network calls', async () => {
  const dir = mkdtempSync(join(tmpdir(),'ferrocode-release-'));
  try {
    const {privateKey,publicKey} = generateKeyPairSync('ed25519');
    const cfg = config({GITHUB_REPOSITORY:'example/editor',SOURCE_SHA:'1'.repeat(40),FERROCODE_EDITOR_ORIGIN:'https://example.org'});
    const hook = 'https://api.render.com/deploy/srv-test?key=fake';
    const newer = '2'.repeat(40);
    let calls = 0;
    const fake = async url => {
      calls++;
      assert.equal(url.searchParams.get('ref'),cfg.commit);
      return {ok:false};
    };
    for (const file of packages) writeFileSync(join(dir,file.name),file.name);
    seal(dir,cfg,privateKey);
    validate(dir,cfg,publicKey);
    assert.equal(deploymentURL(hook,cfg.commit).searchParams.get('ref'),cfg.commit);
    await assert.rejects(deploy(dir,{...cfg,commit:newer},publicKey,hook,fake));
    await assert.rejects(deploy(dir,cfg,generateKeyPairSync('ed25519').publicKey,hook,fake));
    const requests = [];
    const simulate = async (url, opts) => {
      const endpoint = new URL(url);
      requests.push(endpoint);
      if (opts.method === 'POST') return {ok:true};
      const page = endpoint.pathname === '/release.json'
        ? readFileSync(join(dir,manifestName(cfg)), 'utf8')
        : '<meta name="ferrocode-commit" content="' + cfg.commit + '">';
      return {ok:true,text:async () => page};
    };
    await deploy(dir,cfg,publicKey,hook,simulate,async () => {});
    assert.equal(requests.length,3);
    assert.equal(requests[0].searchParams.get('ref'),cfg.commit);
    assert.equal(requests[1].origin,cfg.origin);
    assert.equal(requests[2].pathname,'/');
    const path = join(dir,packages[0].name);
    writeFileSync(path,'unexpected');
    await assert.rejects(deploy(dir,cfg,publicKey,hook,fake));
    unlinkSync(path);
    await assert.rejects(deploy(dir,cfg,publicKey,hook,fake));
    assert.equal(calls,0);
  } finally { rmSync(dir,{force:true,recursive:true}); }
});
