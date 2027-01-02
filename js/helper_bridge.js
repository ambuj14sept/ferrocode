// Thin bridge between the Rust/WASM app and two browser facilities it uses
// to work with the native helper: a WebSocket, and xterm.js for the terminal.
//
// Web Crypto and the browser credential store are kept on this side of WASM.

const XTERM_VERSION = '5.5.0';
const XTERM = `https://cdn.jsdelivr.net/npm/@xterm/xterm@${XTERM_VERSION}/+esm`;
const XTERM_FIT = 'https://cdn.jsdelivr.net/npm/@xterm/addon-fit@0.10.0/+esm';

// ---- browser approval and local connection ----------------------------------
// Store the non-extractable Web Crypto key in IndexedDB. Only the selected
// helper port is in localStorage. Closing a view invalidates its callbacks.
let socket = null;
let generation = 0;
let pending = null;
let enterCode = null;
let session = null;
const PORT_KEY = 'ferrocode.helper.port';
const utf8 = (text) => new TextEncoder().encode(text);
const browserLabel = () => /Edg\//.test(navigator.userAgent) ? 'Edge'
  : /Firefox\//.test(navigator.userAgent) ? 'Firefox'
  : /Chrome\//.test(navigator.userAgent) ? 'Chrome'
  : /Safari\//.test(navigator.userAgent) ? 'Safari' : 'Browser';

export function saved_port() {
  try {
    localStorage.removeItem('ferrocode.helper');
    if (/^#helper=/.test(location.hash)) history.replaceState(null, '', location.pathname + location.search);
    return Number(localStorage.getItem(PORT_KEY)) || 0;
  } catch { return 0; }
}

function credentials(port, change) {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open('ferrocode-pairing-v4', 1);
    request.onupgradeneeded = () => request.result.createObjectStore('browsers');
    request.onerror = () => reject(new Error('storage'));
    request.onsuccess = () => {
      const db = request.result;
      const tx = db.transaction('browsers', change === undefined ? 'readonly' : 'readwrite');
      const store = tx.objectStore('browsers');
      const op = change === undefined ? store.get(port) : change ? store.put(change, port) : store.delete(port);
      tx.oncomplete = () => { db.close(); resolve(op.result); };
      tx.onabort = () => { db.close(); reject(new Error('storage')); };
    };
  });
}

export function forget_port(port) {
  try { localStorage.removeItem(PORT_KEY); } catch {}
  credentials(port, null).catch(() => {});
}

export function launch_helper() {
  // Only on a direct click. The browser decides whether to allow the launch.
  const link = document.createElement('a');
  link.href = 'ferrocode://open';
  link.click();
}

export function submit_code(code) {
  if (!enterCode || !/^\d{8}$/.test(code)) return false;
  enterCode(code);
  enterCode = null;
  return true;
}

async function ticket(port, protocol, purpose, active, prompt) {
  const ws = new WebSocket('ws://127.0.0.1:' + port + '/pair');
  if (prompt) pending = ws;
  const read = (ms = 9000) => new Promise((resolve, reject) => {
    const timer = setTimeout(() => { reject(new Error('expired')); ws.close(); }, ms);
    ws.onclose = () => { clearTimeout(timer); reject(new Error('offline')); };
    ws.onmessage = ({ data }) => {
      clearTimeout(timer);
      try {
        const response = JSON.parse(data);
        if (response.error) reject(new Error(response.error));
        else resolve(response);
      } catch { reject(new Error('version')); }
    };
  });
  const send = (data) => {
    if (!active()) throw new Error('cancelled');
    ws.send(JSON.stringify(data));
  };
  try {
    const { nonce, protocol: version } = await read();
    if (version !== protocol || !/^[0-9a-f]{64}$/.test(nonce)) throw new Error('version');
    let saved = await credentials(port);
    if (!active()) throw new Error('cancelled');
    if (!saved) {
      if (!prompt) throw new Error('revoked');
      send({ protocol, pair: true, label: browserLabel() });
      const { request } = await read();
      if (!active()) throw new Error('cancelled');
      enterCode = code => send({ code });
      prompt('approval:' + request);
      const issued = await read(77000);
      const key = await crypto.subtle.importKey('raw', new Uint8Array(issued.key),
        { name: 'HMAC', hash: 'SHA-256' }, false, ['sign', 'verify']);
      if (!active()) throw new Error('cancelled');
      saved = { id: issued.id, key };
      await credentials(port, saved);
    }
    const client = Array.from(crypto.getRandomValues(new Uint8Array(16)), b => b.toString(16).padStart(2, '0')).join('');
    const context = [location.origin, nonce, client, purpose].join('\n');
    const proof = await crypto.subtle.sign('HMAC', saved.key, utf8('browser\n' + context));
    send({ protocol, id: saved.id, client, purpose, proof: Array.from(new Uint8Array(proof)) });
    const result = await read();
    const ok = await crypto.subtle.verify('HMAC', saved.key, new Uint8Array(result.proof),
      utf8('helper\n' + context + '\n' + result.ticket));
    if (!ok || !active()) throw new Error('invalid');
    return result.ticket;
  } finally {
    if (pending === ws) { enterCode = null; pending = null; }
    ws.close();
  }
}

export async function ws_connect(port, protocol, onOpen, onMessage, onClose) {
  ws_close();
  const epoch = generation;
  const active = () => epoch === generation;
  try {
    const auth = await ticket(port, protocol, 'ws', active, onMessage);
    if (!active()) return;
    const ws = new WebSocket('ws://127.0.0.1:' + port + '/ws', 'ferrocode.' + auth);
    socket = ws;
    let opened = false;
    ws.onopen = () => {
      if (!active()) return;
      opened = true;
      session = { port, protocol, active };
      try { localStorage.setItem(PORT_KEY, String(port)); } catch {}
      onOpen();
    };
    // A modal confirmation can pump a nested event loop in Firefox. Keep
    // delivery ordered without re-entering the same Rust FnMut callback.
    const messages = [];
    let delivering = false;
    ws.onmessage = ({data}) => {
      if (!active() || typeof data !== 'string') return;
      messages.push(data);
      if (delivering) return;
      delivering = true;
      try {
        for (let i = 0; i < messages.length && active(); i++) onMessage(messages[i]);
      } finally {
        messages.length = 0;
        delivering = false;
      }
    };
    ws.onclose = event => {
      if (!active()) return;
      ws_close();
      onClose(opened, event?.code === 4001 ? 'revoked' : 'offline');
    };
  } catch (error) {
    if (active()) onClose(false, error.message || 'offline');
  }
}

export function ws_send(text) {
  if (socket?.readyState !== WebSocket.OPEN) return false;
  socket.send(text);
  return true;
}

export function ws_close() {
  generation++;
  enterCode = session = null;
  pending?.close();
  socket?.close();
  pending = socket = null;
}

export async function download_build(id, name) {
  if (!session) throw new Error('disconnected');
  const { port, protocol, active } = session;
  const token = await ticket(port, protocol, 'download/' + id, active);
  const response = await fetch('http://127.0.0.1:' + port + '/artifacts/' + encodeURIComponent(id), {
    headers: { Authorization: 'Bearer ' + token }, redirect: 'error', credentials: 'omit', cache: 'no-store',
  });
  if (!response.ok || !active()) throw new Error('download');
  const link = document.createElement('a');
  const blob = await response.blob();
  if (!active()) throw new Error('disconnected');
  link.href = URL.createObjectURL(blob);
  link.download = name;
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 60000);
}

export async function installers(element, protocol) {
  try {
    const response = await fetch(new URL('release.json', document.baseURI), { cache: 'no-store', redirect: 'error' });
    if (!response.ok) throw new Error();
    const manifest = await response.json();
    if (manifest.protocol !== protocol) throw new Error();
    const preview = manifest.preview === true;
    const beta = manifest.channel === 'beta';
    const pinnedBase = document.querySelector?.('meta[name="ferrocode-beta"]')?.content;
    if (beta || pinnedBase) {
      const commit = document.querySelector('meta[name="ferrocode-commit"]')?.content;
      if (!beta || preview || !/^[a-f0-9]{40}$/.test(commit) || manifest.commit !== commit ||
          manifest.version !== 'beta-' + commit.slice(0, 12) || location.protocol !== 'https:' ||
          manifest.origin !== location.origin ||
          !/^https:\/\/github\.com\/[\w.-]+\/[\w.-]+\/releases\/download\/beta-[a-f0-9]{12}\/$/.test(pinnedBase) ||
          !pinnedBase.endsWith('/' + manifest.version + '/')) throw new Error();
    } else if (preview) {
      if (!['http://localhost:8080', 'http://127.0.0.1:8080'].includes(location.origin)) throw new Error();
    } else if (manifest.origin !== location.origin || !/^v\d+\.\d+\.\d+$/.test(manifest.version)) {
      throw new Error();
    }
    const platform = navigator.userAgentData?.platform || navigator.platform || '';
    const os = /^win/i.test(platform) ? 'windows' : /mac/i.test(platform) ? 'macos' : /linux/i.test(platform) ? 'ubuntu' : null;
    const cpu = await navigator.userAgentData?.getHighEntropyValues(['architecture']).catch(() => null);
    const select = document.createElement('select');
    select.setAttribute('aria-label', 'Other platforms');
    const link = document.createElement('a');
    link.className = 'btn btn-primary';
    const labels = {macos: 'macOS', ubuntu: 'Ubuntu', windows: 'Windows'};
    const assets = manifest.assets.filter(file => {
      if (!Object.hasOwn(labels, file.os) || !['arm64','x64'].includes(file.arch) ||
          !Number.isSafeInteger(file.size) || file.size <= 0 || !/^[a-f0-9]{64}$/.test(file.sha256)) return false;
      if (preview) {
        return file.os === 'macos' && file.name === 'Ferrocode-preview-' + file.arch + '.zip' &&
          file.url === '/installers/' + file.name;
      }
      if (beta && file.url !== pinnedBase + file.name) return false;
      const suffix = '/releases/download/' + manifest.version + '/' + file.name;
      return /^https:\/\/github\.com\/[\w.-]+\/[\w.-]+\/releases\/download\//.test(file.url) &&
        /^[\w.-]+\.(dmg|exe|deb)$/.test(file.name) && file.url.endsWith(suffix) &&
        new URL(file.url).pathname.split('/').length === 7;
    });
    if (!assets.length || (beta && (assets.length !== 6 || new Set(assets.map(a => a.url)).size !== 6))) {
      throw new Error();
    }
    for (const file of assets) {
      const arch = file.os === 'macos' ? (file.arch === 'arm64' ? 'Apple Silicon' : 'Intel') : 'x64';
      const label = [labels[file.os], file.distro, arch, '·', (file.size / 1048576).toFixed(1), 'MB'].filter(Boolean).join(' ');
      select.add(new Option(label, file.url));
    }
    const architecture = cpu?.architecture === 'arm' ? 'arm64' : cpu?.architecture === 'x86' ? 'x64' : null;
    const suggested = assets.find(a => a.os === os && os !== 'ubuntu' &&
      (os === 'macos' ? a.arch === architecture : !architecture || a.arch === architecture));
    if (suggested) select.value = suggested.url;
    else {
      const prompt = os === 'macos' ? 'Choose your Mac processor' : os === 'ubuntu' ? 'Choose your Ubuntu version' : 'Choose a platform';
      select.add(new Option(prompt, ''), 0);
      select.selectedIndex = 0;
    }
    const notice = document.createElement('span');
    notice.className = 'helper-beta-notice';
    notice.setAttribute('role', 'status');
    const choose = () => {
      const file = assets.find(a => a.url === select.value);
      link.textContent = beta ? 'Download beta helper' :
        (preview ? 'Download local preview ' : 'Download ') + manifest.version;
      if (beta) {
        const warning = file?.os === 'macos' ? 'Ad hoc signature only. Apple has not notarized this app. macOS may block it.' :
          file?.os === 'windows' ? 'No Windows publisher signature. SmartScreen may warn or block installation.' :
          file?.os === 'ubuntu' ? 'Check the signed release checksums before installing the Debian package.' :
          'Choose your system. macOS and Windows may block this early build.';
        notice.textContent = 'Beta · ' + warning + ' Keep security protections enabled.';
      }
      if (!file) {
        link.removeAttribute('href');
        link.removeAttribute('title');
        link.setAttribute('aria-disabled', 'true');
        return;
      }
      link.removeAttribute('aria-disabled');
      link.href = new URL(file.url, location.origin).href;
      link.title = 'SHA-256 ' + file.sha256;
    };
    select.onchange = choose;
    choose();
    const heading = document.createElement('span');
    heading.textContent = preview ? 'Development ZIP · Mac only' : 'Other platforms';
    element.replaceChildren(link, heading, select, ...(beta ? [notice] : []));
  } catch {
    element.textContent = 'No matching installer is published for this editor yet. You can connect an installed helper.';
  }
}


// ---- terminals -------------------------------------------------------------------

let Terminal = null;
let FitAddon = null;
const terminals = new Map(); // id -> { term, fit, observer, container }

// The terminal's colours, as xterm.js takes them. Rust sets them from the
// chosen theme (src/theme.rs) before any terminal is opened.
let theme = null;

/** Shows every terminal, and those opened later, in these colours (JSON). */
export function term_theme(json) {
  theme = JSON.parse(json);
  for (const { term } of terminals.values()) term.options.theme = theme;
  return terminals.size;
}

/** Loads xterm.js. Resolves with its version. */
export async function term_load() {
  if (!Terminal) {
    const [xterm, fit] = await Promise.all([import(XTERM), import(XTERM_FIT)]);
    Terminal = xterm.Terminal;
    FitAddon = fit.FitAddon;
  }
  return XTERM_VERSION;
}

function fitNow(entry) {
  const { fit, container } = entry;
  // A hidden panel has no size; fitting then would shrink the terminal to nothing.
  if (container.offsetWidth < 20 || container.offsetHeight < 20) return;
  try {
    fit.fit();
  } catch (_) {
    /* not laid out yet */
  }
}

/**
 * Creates a terminal inside `container`. `onData(id, text)` receives what
 * the user types; `onResize(id, cols, rows)` fires when its size changes.
 * Returns [cols, rows].
 */
export function term_open(id, container, onData, onResize) {
  term_close(id);
  container.textContent = '';
  const term = new Terminal({
    cursorBlink: true,
    fontFamily: '"JetBrains Mono", "SF Mono", Menlo, Consolas, monospace',
    fontSize: 13,
    scrollback: 10000,
    theme: theme || undefined,
  });
  const fit = new FitAddon();
  term.loadAddon(fit);
  term.open(container);
  const entry = { term, fit, container, observer: null };
  fitNow(entry);
  term.onData((data) => onData(id, data));
  term.onResize(({ cols, rows }) => onResize(id, cols, rows));
  entry.observer = new ResizeObserver(() => fitNow(entry));
  entry.observer.observe(container);
  terminals.set(id, entry);
  term.focus();
  return [term.cols, term.rows];
}

/** Writes the helper's output (base64 of raw bytes) to the terminal. */
export function term_write(id, base64) {
  const entry = terminals.get(id);
  if (!entry) return;
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  entry.term.write(bytes);
}

/** Writes a line of the app's own to the terminal. */
export function term_print(id, text) {
  const entry = terminals.get(id);
  if (entry) entry.term.write(text);
}

export function term_focus(id) {
  const entry = terminals.get(id);
  if (entry) entry.term.focus();
}

export function term_close(id) {
  const entry = terminals.get(id);
  if (!entry) return;
  terminals.delete(id);
  entry.observer.disconnect();
  entry.term.dispose();
  entry.container.textContent = '';
}

/** Everything currently in the terminal, as text (used by the tests). */
export function term_text(id) {
  const entry = terminals.get(id);
  if (!entry) return '';
  const buffer = entry.term.buffer.active;
  const lines = [];
  for (let y = 0; y < buffer.length; y++) {
    const line = buffer.getLine(y);
    if (line) lines.push(line.translateToString(true));
  }
  return lines.join('\n');
}
