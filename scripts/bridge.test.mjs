// Browser API stand-ins exercise the real bridge with Web Crypto, no sockets.
import test from 'node:test';
import assert from 'node:assert/strict';
import { createHmac, randomBytes, webcrypto } from 'node:crypto';
import { readFileSync } from 'node:fs';

const source = readFileSync('js/helper_bridge.js','utf8');
const bridge = await import('data:text/javascript;base64,' + Buffer.from(source).toString('base64'));
globalThis.location = new URL('https://example.org/some/repo');
if (!globalThis.crypto) globalThis.crypto = webcrypto;
if (!globalThis.navigator) globalThis.navigator = {userAgent:'test'};
const store = new Map();
globalThis.localStorage = {setItem:(k,v)=>store.set(k,v),getItem:k=>store.get(k),removeItem:k=>store.delete(k)};
const credentials = new Map();
globalThis.indexedDB = {open() {
  const request = { result: { close(){}, transaction() {
    const tx = {objectStore:()=>({
      put(value,k) {credentials.set(k,value);return {};},
      get(k) {return {result:credentials.get(k)};},
      delete(k) {credentials.delete(k);return {};},
    })};
    queueMicrotask(()=>tx.oncomplete());
    return tx;
  }}};
  queueMicrotask(()=>request.onsuccess());
  return request;
}};

const secret = randomBytes(32);
let version = 4;
let prompted = 0;
let refuse = false;
const urls = [];
let liveSocket;
const mac = text => createHmac('sha256', secret).update(text).digest();
globalThis.WebSocket = class {
  constructor(url,protocol) {
    urls.push(url);
    if (url.endsWith('/pair')) {
      this.nonce = randomBytes(32).toString('hex');
      this.reply({protocol:version,nonce:this.nonce});
    } else {
      assert.match(protocol,/^ferrocode\.[0-9a-f]{64}$/);
      liveSocket = this;
      queueMicrotask(()=>this.onopen?.());
    }
  }
  reply(msg){queueMicrotask(()=>this.onmessage?.({data:JSON.stringify(msg)}));}
  send(data) {
    const msg = JSON.parse(data);
    if (msg.pair) {prompted++; this.reply({request:'abc123'});return;}
    if (msg.code) {
      assert.equal(msg.code,'12345678');
      this.reply({id:'a'.repeat(32),key:Array.from(secret)});
      return;
    }
    const context = [location.origin,this.nonce,msg.client,msg.purpose].join('\n');
    assert.deepEqual(Buffer.from(msg.proof),mac('browser\n'+context));
    const ticket = randomBytes(32).toString('hex');
    this.reply({ticket,proof:refuse ? [1,2] : Array.from(mac('helper\n'+context+'\n'+ticket))});
  }
  close() {queueMicrotask(()=>this.onclose?.());}
};

function connect() {
  return new Promise(resolve=>bridge.ws_connect(7717,4,()=>resolve('ready'),message=>{
    assert.equal(message,'approval:abc123');
    assert(!bridge.submit_code('bad'));
    assert(bridge.submit_code('12345678'));
    assert(!bridge.submit_code('12345678'));
  },(_,reason)=>resolve(reason)));
}
test('pair once, reconnect, and reject a helper with invalid proof or wrong protocol',async()=>{
  assert.equal(await connect(),'ready');
  assert.equal(bridge.saved_port(),7717);
  assert.equal(credentials.get(7717).key.extractable,false);
  assert.equal(await connect(),'ready');
  assert.equal(prompted,1);
  assert.deepEqual([...store.values()],['7717']);
  refuse = true;
  assert.equal(await connect(),'invalid');
  version = 3;
  assert.equal(await connect(),'version');
  assert(urls.every(url=>/^ws:\/\/127\.0\.0\.1:7717\/(ws|pair)$/.test(url)));
  assert.equal(urls.filter(url=>url.endsWith('/ws')).length,2);
  bridge.ws_close();
});

test('modal events stay ordered and a disconnect discards old terminal messages', async () => {
  version = 4;
  refuse = false;
  const delivered = [];
  if (!credentials.has(7717)) assert.equal(await connect(), 'ready');
  const emit = data => liveSocket.onmessage({data});
  await bridge.ws_connect(7717, 4, () => {}, data => {
    delivered.push('begin ' + data);
    if (data === 'confirm') {
      emit('output');
      emit('cancel');
    } else if (data === 'cancel') {
      emit('stale');
      bridge.ws_close();
    }
    delivered.push('end ' + data);
  }, () => assert.fail('unexpected disconnect'));
  emit('confirm');
  emit('also stale');
  assert.deepEqual(delivered, [
    'begin confirm', 'end confirm', 'begin output', 'end output', 'begin cancel', 'end cancel',
  ]);
});

test('an explicit revocation stops retries while a network loss stays retryable', async () => {
  version = 4;
  refuse = false;
  if (!credentials.has(7717)) assert.equal(await connect(), 'ready');
  const closed = [];
  for (const code of [1006, 4001]) {
    await bridge.ws_connect(7717, 4, () => {}, () => {}, (opened, reason) => {
      closed.push([opened, reason]);
    });
    liveSocket.onclose({code});
    await Promise.resolve();
  }
  assert.deepEqual(closed, [[true, 'offline'], [true, 'revoked']]);
});

test('late abort of a released tab lock cannot call an old WASM callback', async () => {
  const source = readFileSync('js/tabs_bridge.js', 'utf8');
  const tabs = await import('data:text/javascript;base64,' + Buffer.from(source).toString('base64'));
  const aborts = [];
  const lost = [];
  const locks = { request: (_name, _options, hold) => new Promise((_, reject) => {
    aborts.push(reject);
    // Simulate a delayed abort even if release has already run.
    void hold({});
  }) };
  Object.defineProperty(globalThis, 'navigator', { configurable: true, value: {locks} });
  assert.equal(await tabs.claim('site', () => lost.push('old')), 'held');
  tabs.release('site');
  assert.equal(await tabs.steal('site', () => lost.push('new')), 'held');
  aborts[0]();
  await Promise.resolve();
  assert.deepEqual(lost, []);
  aborts[1]();
  await Promise.resolve();
  assert.deepEqual(lost, ['new']);
});

async function installerMenu(origin, manifest, platform = 'macOS', architecture = 'arm', meta = {}) {
  globalThis.location = new URL(origin + '/#/demo/orbity@main');
  Object.defineProperty(globalThis, 'navigator', {configurable:true, value:{userAgentData:{
    platform, getHighEntropyValues: async () => ({architecture}),
  }}});
  globalThis.fetch = async url => {
    assert.equal(url.href, origin + '/release.json');
    return {ok:true, json:async()=>manifest};
  };
  globalThis.Option = class {constructor(text,value){Object.assign(this,{text,value});}};
  globalThis.document = {
    baseURI:location.href,
    querySelector(selector) { return {content:meta[selector]}; },
    createElement() {
      return {
        options:[], setAttribute(k,v){this[k]=v;}, removeAttribute(k){delete this[k];},
        add(option,index=this.options.length){this.options.splice(index,0,option);},
        set selectedIndex(i){this.value=this.options[i].value;},
      };
    },
  };
  const element = {replaceChildren(link,heading,select,notice){Object.assign(this,{link,heading,select,notice});}};
  await bridge.installers(element,4);
  return element;
}

test('installer links use the matching release, platform and editor origin',async()=>{
  const origin = 'https://editor.example';
  const assets = ['arm64','x64'].map(arch=>{
    const name = 'Ferrocode-macos-' + arch + '.dmg';
    return {os:'macos',arch,name,size:1234,sha256:'d'.repeat(64),
      url:'https://github.com/acme/ferrocode/releases/download/v0.1.0/' + name};
  });
  const manifest = {origin,protocol:4,version:'v0.1.0',assets};
  const arm = await installerMenu(origin,manifest);
  assert.equal(arm.link.href,assets[0].url);
  const intel = await installerMenu(origin,manifest,'macOS','x86');
  assert.equal(intel.link.href,assets[1].url);
  const unknown = await installerMenu(origin,manifest,'macOS',null);
  assert(!unknown.link.href);
  unknown.select.value = assets[0].url;
  unknown.select.onchange();
  assert.equal(unknown.link.href,assets[0].url);
  unknown.select.value = '';
  unknown.select.onchange();
  assert(!unknown.link.href && !unknown.link.title);
  for (const invalid of [{protocol:3},{origin:'https://other.example'},{version:'v0.2.0'},
    {assets:assets.map(f=>({...f,url:'https://example.org/other.dmg'}))}]) {
    assert(!(await installerMenu(origin,{...manifest,...invalid})).link);
  }
});

test('a local preview offers exact Mac ZIPs only on the two development origins',async()=>{
  const name = 'Ferrocode-preview-arm64.zip';
  const file = {os:'macos',arch:'arm64',name,size:1234,sha256:'d'.repeat(64),url:'/installers/'+name};
  const manifest = {preview:true,protocol:4,version:'0.1.0',assets:[file]};
  for(const origin of ['http://localhost:8080','http://127.0.0.1:8080']) {
    const menu = await installerMenu(origin,manifest);
    assert.equal(menu.link.href,origin + file.url);
    assert.match(menu.link.textContent,/local preview/);
    const invalid = {...manifest,assets:[{...file,url:'//other.example/download'}]};
    assert(!(await installerMenu(origin,invalid)).link);
  }
  assert(!(await installerMenu('https://editor.example',manifest)).link);
});

test('a background model refresh leaves keyboard input in the terminal', async () => {
  const source = readFileSync('js/monaco_bridge.js', 'utf8');
  const editor = await import('data:text/javascript;base64,' + Buffer.from(source).toString('base64'));
  const idle = () => {};
  let focused = 0;
  const model = { getLanguageId: () => 'rust', onDidChangeContent: idle, dispose: idle };
  const widget = {
    focus: () => focused++, setModel: idle, getModel: () => model,
    onDidChangeCursorPosition: idle, getModifiedEditor: () => widget,
  };
  const originalWindow = globalThis.window;
  const originalDocument = globalThis.document;
  try {
    globalThis.document = { addEventListener: idle, activeElement: null };
    globalThis.window = {
      addEventListener: idle,
      require: Object.assign((_, ready) => ready(), {config: idle}),
      monaco: {
        Uri: {from: value => value},
        editor: { create: () => widget, createDiffEditor: () => widget,
          getModel: () => null, createModel: () => model },
      },
    };
    await editor.init({}, {}, idle, idle, idle);
    editor.create_model('main.rs', 'old');
    editor.show_file('main.rs');
    assert.equal(focused, 1);
    document.activeElement = { closest: selector => selector === '.terminal-host' };
    editor.close_file('main.rs');
    editor.create_model('main.rs', 'new');
    assert.equal(editor.show_file('main.rs'), 'rust');
    assert.equal(focused, 1);
  } finally {
    globalThis.window = originalWindow;
    globalThis.document = originalDocument;
  }
});

test('beta downloads stay on the built commit and repository and disclose platform warnings', async () => {
  const {packages} = await import('./release.mjs');
  const origin = 'https://editor.example';
  const commit = 'a'.repeat(40);
  const version = 'beta-' + commit.slice(0,12);
  const base = 'https://github.com/example/editor/releases/download/' + version + '/';
  const meta = {'meta[name="ferrocode-commit"]':commit, 'meta[name="ferrocode-beta"]':base};
  const assets = packages.map(p => ({...p, size:123, sha256:'e'.repeat(64), url:base+p.name}));
  const manifest = {origin, protocol:4, version, commit, channel:'beta', assets};
  const menu = await installerMenu(origin,manifest,'macOS','arm',meta);
  assert.equal(menu.link.href, assets[0].url);
  assert.match(menu.link.textContent, /beta/);
  assert.match(menu.notice.textContent, /notarized/);
  const win = await installerMenu(origin,manifest,'Windows','x86',meta);
  assert.equal(win.link.href,assets[2].url);
  assert.match(win.notice.textContent,/SmartScreen/);
  const linux = await installerMenu(origin,manifest,'Linux','x86',meta);
  assert(!linux.link.href);
  linux.select.value = assets[4].url;
  linux.select.onchange();
  assert.equal(linux.link.href,assets[4].url);
  assert.match(linux.notice.textContent,/checksums/);
  for (const change of [{channel:undefined}, {version:'v0.1.0'}, {protocol:3}, {preview:true},
    {commit:'b'.repeat(40)}, {origin:'https://other.example'}, {assets:assets.slice(1)},
    {assets:assets.map(a => ({...a, url:a.url.replace('/example/', '/another/')}))}]) {
    assert(!(await installerMenu(origin,{...manifest,...change},'macOS','arm',meta)).link);
  }
  assert(!(await installerMenu(origin,manifest)).link);
});
