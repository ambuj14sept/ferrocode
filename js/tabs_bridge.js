// Cross-tab coordination for "one tab edits a repository": the Web Locks
// API (https://developer.mozilla.org/en-US/docs/Web/API/Web_Locks_API)
// arbitrates which tab owns editing for a repository+branch. The lock is
// released automatically when a tab closes, and a tab that is stolen from
// hears about it through its request being aborted.
//
// All application logic lives in Rust (src/tabs.rs); this file only wraps
// the lock API.

// id -> the resolver that ends this tab's hold, and whom to tell on a loss.
const held = new Map();

function lockName(id) {
  return 'ferrocode:' + id;
}

/**
 * Tries to become the tab that edits `id`.
 *
 * Resolves "held" when this tab owns editing now (it keeps owning it until
 * release(), another tab steals it, or this tab closes), "taken" when
 * another tab owns it, or "solo" when the browser cannot coordinate tabs
 * (then nothing is held, and every tab edits as before).
 *
 * `onLost(id)` fires once if another tab takes over later.
 */
export function claim(id, onLost) {
  return request(id, onLost, { ifAvailable: true });
}

/** Takes editing over from whichever tab holds it. */
export function steal(id, onLost) {
  return request(id, onLost, { steal: true });
}

function request(id, onLost, options) {
  if (!navigator.locks) return Promise.resolve('solo');
  release(id);
  return new Promise((resolve) => {
    const entry = { release: null };
    navigator.locks.request(lockName(id), options, async (lock) => {
      if (!lock) {
        resolve('taken');
        return;
      }
      const holding = new Promise(done => { entry.release = done; });
      held.set(id, entry);
      resolve('held');
      await holding;
    }).catch(() => {
      // A late abort after release must never call a dropped Rust closure
      // or remove a newer claim for the same repository.
      if (!entry.release) {
        resolve('taken');
        return;
      }
      if (held.get(id) !== entry) return;
      release(id);
      onLost(id);
    });
  });
}

/** Gives up editing for `id`, if this tab had it. */
export function release(id) {
  const entry = held.get(id);
  if (entry) {
    held.delete(id);
    entry.release();
  }
}
