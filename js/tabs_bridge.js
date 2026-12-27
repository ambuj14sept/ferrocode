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
  if (!navigator.locks) return Promise.resolve('solo');
  release(id);
  return new Promise((resolve) => {
    let settled = false;
    navigator.locks.request(lockName(id), { ifAvailable: true }, async (lock) => {
      if (!lock) {
        if (!settled) {
          settled = true;
          resolve('taken');
        }
        return;
      }
      if (!settled) {
        settled = true;
        resolve('held');
      }
      // Holding the lock is keeping this promise pending. The resolver is
      // kept for release(); the lock frees when this promise settles, or
      // when the request is aborted by a steal, or when the tab closes.
      await new Promise((release) => held.set(id, { release, onLost }));
      held.delete(id);
    }).catch(() => {
      // The request was aborted: another tab stole the lock from this tab.
      held.delete(id);
      if (!settled) {
        settled = true;
        resolve('taken');
      }
      try {
        onLost(id);
      } catch (error) {
        console.error('[ferrocode] on-lost callback failed', error);
      }
    });
  });
}

/**
 * Takes editing over from whichever tab holds it (that tab is told it lost).
 * Resolves "held", or "solo" when the browser cannot coordinate tabs.
 */
export function steal(id, onLost) {
  if (!navigator.locks) return Promise.resolve('solo');
  release(id);
  return new Promise((resolve) => {
    let settled = false;
    navigator.locks.request(lockName(id), { steal: true }, async (_lock) => {
      if (!settled) {
        settled = true;
        resolve('held');
      }
      await new Promise((release) => held.set(id, { release, onLost }));
      held.delete(id);
    }).catch(() => {
      held.delete(id);
      if (!settled) {
        settled = true;
        resolve('taken');
      }
      try {
        onLost(id);
      } catch (error) {
        console.error('[ferrocode] on-lost callback failed', error);
      }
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
