// Thin bridge between the Rust/WASM app and the Monaco editor.
//
// All application logic lives in Rust. This file only wraps the parts of
// Monaco's JavaScript API the app drives: creating the editor, keeping one
// text model per open file, and switching between the plain and diff views.

const MONACO_VERSION = '0.52.2';
const MONACO_BASE = `https://cdn.jsdelivr.net/npm/monaco-editor@${MONACO_VERSION}/min`;

// How long to wait after the last keystroke before telling Rust the content
// changed. Rust hashes and stores the whole file on every notification.
const CHANGE_DEBOUNCE_MS = 150;

let monaco = null;
let editor = null;
let diffEditor = null;
let diffOriginal = null; // throwaway model for the left side of the diff
let diffDeletedModel = null; // throwaway empty model when showing a deleted file

const models = new Map(); // path -> ITextModel
const viewStates = new Map(); // path -> saved cursor / scroll position
const pending = new Map(); // path -> debounce timer id

// The colour theme chosen in Rust (src/theme.rs): its name and Monaco's
// description of it. Set before Monaco has loaded as well as after.
let theme = null;

let currentPath = null;
let suppressChanges = false;
// True while another tab of this browser is editing the open repository:
// every editor is switched to read-only (src/tabs.rs).
let appReadOnly = false;
let onChange = () => {};
let onCursor = () => {};

function fireChange(path) {
  pending.delete(path);
  const model = models.get(path);
  if (model && !model.isDisposed()) {
    onChange(path, model.getValue());
  }
}

/** Delivers any change notifications still waiting on the debounce timer. */
export function flush() {
  for (const [path, timer] of [...pending]) {
    clearTimeout(timer);
    fireChange(path);
  }
}

function rememberViewState() {
  if (editor && currentPath && editor.getModel() === models.get(currentPath)) {
    viewStates.set(currentPath, editor.saveViewState());
  }
}

function disposeDiffModels() {
  if (diffEditor) diffEditor.setModel(null);
  if (diffOriginal) {
    diffOriginal.dispose();
    diffOriginal = null;
  }
  if (diffDeletedModel) {
    diffDeletedModel.dispose();
    diffDeletedModel = null;
  }
}

/**
 * Loads Monaco and creates the editor and the diff editor.
 * Resolves with the Monaco version once both are ready.
 */
export function init(container, diffContainer, changeCallback, cursorCallback, saveCallback) {
  onChange = changeCallback;
  onCursor = cursorCallback;

  return new Promise((resolve, reject) => {
    if (typeof window.require !== 'function') {
      reject(new Error('The Monaco loader script did not load (offline, or the CDN is blocked).'));
      return;
    }

    // Monaco's language services run in web workers. A worker script must be
    // same-origin, so hand the browser a tiny same-origin stub that pulls the
    // real worker in from the CDN.
    window.MonacoEnvironment = {
      getWorkerUrl() {
        const source = `
          self.MonacoEnvironment = { baseUrl: '${MONACO_BASE}/' };
          importScripts('${MONACO_BASE}/vs/base/worker/workerMain.js');`;
        return `data:text/javascript;charset=utf-8,${encodeURIComponent(source)}`;
      },
    };

    window.require.config({ paths: { vs: `${MONACO_BASE}/vs` } });
    window.require(
      ['vs/editor/editor.main'],
      () => {
        monaco = window.monaco;

        if (theme) monaco.editor.defineTheme(theme.name, theme.data);
        const shared = {
          theme: theme ? theme.name : 'vs-dark',
          automaticLayout: true,
          fontSize: 13,
          fontFamily: "'JetBrains Mono', 'SF Mono', Menlo, Consolas, monospace",
          scrollBeyondLastLine: false,
          renderWhitespace: 'selection',
        };

        editor = monaco.editor.create(container, {
          ...shared,
          model: null,
          minimap: { enabled: true },
          smoothScrolling: true,
          bracketPairColorization: { enabled: true },
        });
        editor.onDidChangeCursorPosition((event) => {
          onCursor(event.position.lineNumber, event.position.column);
        });

        diffEditor = monaco.editor.createDiffEditor(diffContainer, {
          ...shared,
          originalEditable: false,
          renderSideBySide: true,
        });
        diffEditor.getModifiedEditor().onDidChangeCursorPosition((event) => {
          onCursor(event.position.lineNumber, event.position.column);
        });

        // Ctrl/Cmd+S: there is no file to save to, but pressing it should
        // never open the browser's "save page" dialog, and it is a natural
        // moment to make sure the latest keystrokes reached storage.
        window.addEventListener('keydown', (event) => {
          if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') {
            event.preventDefault();
            flush();
            saveCallback();
          }
        });
        // Do not leave keystrokes sitting in the debounce timer when the tab
        // is hidden or closed.
        window.addEventListener('pagehide', flush);
        document.addEventListener('visibilitychange', () => {
          if (document.visibilityState === 'hidden') flush();
        });

        resolve(MONACO_VERSION);
      },
      (error) => reject(error instanceof Error ? error : new Error(String(error))),
    );
  });
}

/**
 * Shows the editors in a theme: `json` is what `monaco.editor.defineTheme`
 * takes (built in core/src/theme.rs). Returns false while Monaco has not
 * loaded yet; the theme is then used as soon as it has.
 */
export function set_theme(name, json) {
  theme = { name, data: JSON.parse(json) };
  if (!monaco) return false;
  monaco.editor.defineTheme(name, theme.data);
  monaco.editor.setTheme(name);
  return true;
}

export function has_model(path) {
  const model = models.get(path);
  return !!model && !model.isDisposed();
}

/** Creates the text model for a file. The language is inferred from the path. */
export function create_model(path, content) {
  if (has_model(path)) return;
  const uri = monaco.Uri.from({ scheme: 'ferrocode', path: `/${path}` });
  const stale = monaco.editor.getModel(uri);
  if (stale) stale.dispose();

  const model = monaco.editor.createModel(content, undefined, uri);
  model.onDidChangeContent(() => {
    if (suppressChanges) return;
    clearTimeout(pending.get(path));
    pending.set(path, setTimeout(() => fireChange(path), CHANGE_DEBOUNCE_MS));
  });
  models.set(path, model);
}

/** Shows a file in the plain editor. Returns its language id. */
export function show_file(path) {
  const model = models.get(path);
  if (!model) return '';
  rememberViewState();
  disposeDiffModels();
  editor.setModel(model);
  const state = viewStates.get(path);
  if (state) editor.restoreViewState(state);
  currentPath = path;
  // A push can refresh this model while the next shell command is being
  // typed. Only take focus if the terminal isn't receiving input.
  if (!document.activeElement?.closest('.terminal-host')) editor.focus();
  return model.getLanguageId();
}

/**
 * Shows a file in the diff editor: `original` on the left, the live file on
 * the right (still editable). For a deleted file the right side is empty.
 * Returns the language id.
 */
export function show_diff(path, original, deleted) {
  rememberViewState();
  disposeDiffModels();

  const live = models.get(path);
  const language = live ? live.getLanguageId() : undefined;
  const originalUri = monaco.Uri.from({ scheme: 'ferrocode-base', path: `/${path}` });
  const stale = monaco.editor.getModel(originalUri);
  if (stale) stale.dispose();
  diffOriginal = monaco.editor.createModel(original, language, originalUri);

  let modified = live;
  if (deleted || !live) {
    diffDeletedModel = monaco.editor.createModel('', diffOriginal.getLanguageId());
    modified = diffDeletedModel;
  }
  diffEditor.setModel({ original: diffOriginal, modified });
  diffEditor.getModifiedEditor().updateOptions({ readOnly: appReadOnly || modified === diffDeletedModel });
  currentPath = path;
  return diffOriginal.getLanguageId();
}

/** Replaces a file's content without reporting it back to Rust as an edit. */
export function set_content(path, content) {
  const model = models.get(path);
  if (!model) return;
  clearTimeout(pending.get(path));
  pending.delete(path);
  suppressChanges = true;
  try {
    model.setValue(content);
  } finally {
    suppressChanges = false;
  }
}

export function close_file(path) {
  clearTimeout(pending.get(path));
  pending.delete(path);
  viewStates.delete(path);
  const model = models.get(path);
  if (!model) return;
  if (currentPath === path) {
    disposeDiffModels();
    if (editor.getModel() === model) editor.setModel(null);
    currentPath = null;
  }
  model.dispose();
  models.delete(path);
}

export function close_all() {
  for (const path of [...models.keys()]) close_file(path);
  disposeDiffModels();
  if (editor) editor.setModel(null);
  currentPath = null;
}

/** Makes the editors read-only (another tab is editing this repository). */
export function set_read_only(readOnly) {
  appReadOnly = !!readOnly;
  if (editor) editor.updateOptions({ readOnly: appReadOnly });
  if (diffEditor) {
    diffEditor
      .getModifiedEditor()
      .updateOptions({ readOnly: appReadOnly || diffDeletedModel !== null });
  }
}

/** Moves the cursor to a line of the file shown, and shows it there. */
export function reveal_line(path, line) {
  if (!editor || currentPath !== path) return;
  const number = Math.max(1, line);
  editor.setPosition({ lineNumber: number, column: 1 });
  editor.revealLineInCenter(number);
  editor.focus();
}

/** Saves `text` as a file through the browser's download mechanism. */
export function download_text(filename, text) {
  const url = URL.createObjectURL(new Blob([text], { type: 'text/plain' }));
  const link = document.createElement('a');
  link.href = url;
  link.download = filename;
  document.body.appendChild(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}
