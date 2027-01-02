import test from 'node:test';
import assert from 'node:assert/strict';
import {generateKeyPairSync} from 'node:crypto';
import {cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {betaConfig, config, deploy, editorArchive, manifestName, packages, seal, validate} from './release.mjs';
import {packEditor, renderBeta} from './beta.mjs';

const env = {SOURCE_SHA:'1234567890abcdef'.repeat(2)+'12345678', FERROCODE_EDITOR_ORIGIN:'https://editor.example',
  GITHUB_REPOSITORY:'example/ferrocode'};
const cfg = betaConfig(env);
const {privateKey, publicKey} = generateKeyPairSync('ed25519');
const render = {...env, RENDER_GIT_COMMIT:cfg.commit, FERROCODE_BETA_ENABLED:'1', BETA_PUBLIC_KEY:publicKey};
const hook = 'https://api.render.com/deploy/srv-beta?key=fixture';

function fixture(t, editorDist) {
  const root = mkdtempSync(join(tmpdir(),'ferrocode-beta-test-'));
  t.after(() => rmSync(root,{recursive:true,force:true}));
  const source = join(root,'editor');
  const assets = join(root,'assets');
  if (editorDist) {
    cpSync(editorDist, source, {recursive:true});
  } else {
    mkdirSync(join(source,'vendor/vs'),{recursive:true});
    for (const [file, data] of Object.entries({
      'vendor/vs/loader.js':'fixture', 'release.json':JSON.stringify({protocol:cfg.protocol,assets:[]}),
      'index.html':'<html><head></head></html>', 'editor.wasm':'fixture',
    })) writeFileSync(join(source,file),data);
  }
  packEditor(source, assets, cfg);
  for (const item of packages) writeFileSync(join(assets,item.name),'sample ' + item.name);
  seal(assets,cfg,privateKey);
  const request = async url => {
    assert(url.startsWith(cfg.base));
    return new Response(readFileSync(join(assets,url.slice(cfg.base.length))));
  };
  return {root, assets, request};
}

test('beta tags and stable tags cannot substitute for one another', () => {
  assert.equal(cfg.tag,'beta-1234567890ab');
  assert.equal(cfg.base,'https://github.com/example/ferrocode/releases/download/beta-1234567890ab/');
  assert.throws(() => config({...env,TAG:cfg.tag}));
  for (const origin of ['https://localhost', 'http://editor.example', 'https://editor.example/path']) {
    assert.throws(() => betaConfig({...env,FERROCODE_EDITOR_ORIGIN:origin}));
  }
  for (const TAG of ['beta-000000000000','web-v0.1.0','v0.1.0','beta-1234567890ab-extra']) {
    assert.throws(() => betaConfig({...env,TAG}));
  }
});

test('beta launch holds until enabled and deploys the exact authenticated editor', async t => {
  const {root, assets, request} = fixture(t, process.env.TEST_EDITOR_DIST);
  const holding = join(root,'holding');
  await renderBeta(holding,{},() => assert.fail('unexpected request'));
  assert.match(readFileSync(join(holding,'index.html'),'utf8'),/coming soon/);
  const site = join(root,'site');
  await renderBeta(site,render,request);
  const json = readFileSync(join(site,'release.json'),'utf8');
  assert.equal(json,readFileSync(join(assets,manifestName(cfg)),'utf8'));
  assert.equal(JSON.parse(json).assets.length,6);
  assert.equal(JSON.parse(json).channel,'beta');
  const html = readFileSync(join(site,'index.html'),'utf8');
  assert(html.includes(cfg.base) && html.includes(cfg.commit));
  const calls = [];
  await deploy(assets,cfg,publicKey,hook,async (url,opts) => {
    const u = new URL(url);
    calls.push(u);
    if (opts.method === 'POST') return {ok:true};
    return new Response(u.pathname === '/' ? html : json);
  },async () => {});
  assert.equal(calls.length,3);
  assert.equal(calls[0].searchParams.get('ref'),cfg.commit);
  assert.equal(calls[1].origin,cfg.origin);
});

test('beta rejects changed archives, installers, missing assets and mismatched origin before deployment',async t => {
  const {root, assets, request} = fixture(t);
  validate(assets,cfg,publicKey);
  let count = 0;
  const target = () => join(root,'rejected-' + ++count);
  for (const change of [{BETA_PUBLIC_KEY:generateKeyPairSync('ed25519').publicKey},
    {FERROCODE_EDITOR_ORIGIN:'https://wrong.example'}, {DISTRIBUTION_REPO:'other/repo'},
    {RENDER_GIT_COMMIT:'b'.repeat(40)}]) {
    await assert.rejects(renderBeta(target(),{...render,...change},request));
  }
  let posts = 0;
  for (const file of [editorArchive, 'SHA256SUMS.sig', manifestName(cfg), ...packages.map(p=>p.name)]) {
    const path = join(assets,file);
    const data = readFileSync(path);
    writeFileSync(path,Buffer.alloc(data.length));
    await assert.rejects(deploy(assets,cfg,publicKey,hook,async () => { posts++; }));
    if (file === editorArchive) await assert.rejects(renderBeta(target(),render,request),/checksum/);
    rmSync(path);
    assert.throws(() => validate(assets,cfg,publicKey));
    writeFileSync(path,data);
  }
  assert.equal(posts,0);
});
