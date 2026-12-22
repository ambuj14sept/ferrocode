// Thin bridge between the Rust/WASM app and two browser facilities it uses
// to work with the native helper: a WebSocket, and xterm.js for the terminal.
//
// All logic lives in Rust (src/helper.rs). This file only wraps JavaScript
// APIs: it does not interpret any message.

const XTERM_VERSION = '5.5.0';
const XTERM = `https://cdn.jsdelivr.net/npm/@xterm/xterm@${XTERM_VERSION}/+esm`;
const XTERM_FIT = 'https://cdn.jsdelivr.net/npm/@xterm/addon-fit@0.10.0/+esm';

// ---- pairing -----------------------------------------------------------------

/**
 * If the page was opened with `#helper=<port>:<secret>` (the address the
 * helper prints), returns "<port>:<secret>" and removes it from the address
 * bar, so the secret does not linger in the visible URL or in bookmarks.
 */
export function take_pairing() {
  const match = /^#helper=(\d+:[0-9a-f]+)$/i.exec(window.location.hash);
  if (!match) return '';
  window.history.replaceState(null, '', window.location.pathname + window.location.search);
  return match[1];
}

// ---- the connection ------------------------------------------------------------

let socket = null;

/**
 * Opens the connection, replacing any earlier one. `onClose(wasOpen, reason)`
 * is called exactly once per call to this function.
 */
export function ws_connect(url, onOpen, onMessage, onClose) {
  ws_close();
  let ws;
  try {
    ws = new WebSocket(url);
  } catch (error) {
    setTimeout(() => onClose(false, String(error && error.message ? error.message : error)), 0);
    return;
  }
  socket = ws;
  let wasOpen = false;
  ws.onopen = () => {
    wasOpen = true;
    onOpen();
  };
  ws.onmessage = (event) => {
    if (typeof event.data === 'string') onMessage(event.data);
  };
  ws.onclose = (event) => {
    if (socket === ws) socket = null;
    onClose(wasOpen, event.reason || `code ${event.code}`);
  };
}

/** Sends one message. Returns false if there is no open connection. */
export function ws_send(text) {
  if (!socket || socket.readyState !== WebSocket.OPEN) return false;
  socket.send(text);
  return true;
}

/** Closes the connection without reporting it through `onClose`. */
export function ws_close() {
  if (!socket) return;
  const ws = socket;
  socket = null;
  ws.onopen = ws.onmessage = ws.onclose = null;
  try {
    ws.close();
  } catch (_) {
    /* already closed */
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
