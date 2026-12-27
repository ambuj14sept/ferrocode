//! Which tab edits the open repository.
//!
//! One tab per repository+branch: the Web Locks API (through
//! `js/tabs_bridge.js`) arbitrates across this browser's tabs. The tab that
//! holds a repository's lock is the editing one; a second tab opening the
//! same repository is asked whether to take over, and whichever tab loses
//! the lock becomes read-only. The lock is released when the tab closes, so
//! a read-only tab takes editing back the next time it is used.

use std::cell::RefCell;
use leptos::prelude::{GetUntracked, Set, WithUntracked};
use wasm_bindgen::prelude::*;

use crate::state::{AppState, ToastKind, Workspace};

#[wasm_bindgen(module = "/js/tabs_bridge.js")]
extern "C" {
    /// "held", "taken" (another tab owns editing) or "solo" (this browser
    /// cannot coordinate tabs).
    #[wasm_bindgen(js_name = "claim")]
    async fn bridge_claim(id: &str, on_lost: &Closure<dyn FnMut(String)>) -> JsValue;
    #[wasm_bindgen(js_name = "steal")]
    async fn bridge_steal(id: &str, on_lost: &Closure<dyn FnMut(String)>) -> JsValue;
    #[wasm_bindgen(js_name = "release")]
    fn bridge_release(id: &str);
}

thread_local! {
    /// The id this tab holds editing for, and the closure that hears a loss.
    /// Kept here so the closure outlives the `claim` call.
    static HELD: RefCell<Option<(String, Closure<dyn FnMut(String)>)>> =
        const { RefCell::new(None) };
    /// True while a read-only tab's quiet retry is in flight, so the retry
    /// paths (focus, interval) never stack on each other.
    static RETRY_PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The closure told when another tab takes over. Shared by claim and steal.
fn on_lost(state: AppState) -> Closure<dyn FnMut(String)> {
    Closure::new(move |lost: String| {
        log::info!("{lost} was taken over by another tab; this one is read-only now");
        state.locked_out.set(true);
        state.notify(
            ToastKind::Info,
            format!("{lost} is being edited in another tab. This tab is read-only; take over or reload to edit."),
        );
    })
}

/// Gives up editing for whatever repository this tab holds, if any.
pub fn release_held() {
    HELD.with(|held| {
        if let Some((id, _)) = held.borrow_mut().take() {
            bridge_release(&id);
        }
    });
}

/// True while `id` is the repository this tab has open.
fn still_open(state: &AppState, id: &str) -> bool {
    state
        .workspace
        .with_untracked(|ws| ws.as_ref().map(Workspace::id))
        .as_deref()
        .is_some_and(|open| open == id)
}

/// Tries to make this tab the editor of `id`, giving up any repository it
/// held before. With `ask`, a holder elsewhere opens the "Use here?" dialog;
/// without it (a read-only tab quietly retrying) losing is silent.
pub async fn claim(state: AppState, id: String, ask: bool) {
    release_held();
    let closure = on_lost(state);
    let answer = bridge_claim(&id, &closure).await.as_string().unwrap_or_default();
    // The repository may have moved on while the claim was in flight; a
    // lock for something this tab no longer has open is worth nothing.
    if !still_open(&state, &id) {
        if answer != "taken" && answer != "solo" {
            bridge_release(&id);
        }
        return;
    }
    match answer.as_str() {
        "solo" => {
            log::debug!("this browser cannot coordinate tabs; editing without a lock");
            state.locked_out.set(false);
        }
        "taken" => {
            if ask {
                log::info!("{} is being edited in another tab; asking whether to use it here", id);
                state.takeover_open.set(Some(id));
            }
            state.locked_out.set(true);
        }
        _ => {
            HELD.with(|held| *held.borrow_mut() = Some((id, closure)));
            if state.locked_out.get_untracked() {
                log::info!("editing is back in this tab");
                state.locked_out.set(false);
            }
        }
    }
}

/// A read-only tab's quiet retry: claims the repository it has open if the
/// other tab has let go of it. Never opens the dialog, and never stacks on
/// an in-flight retry.
pub async fn retry(state: AppState) {
    if RETRY_PENDING.with(|pending| pending.get()) {
        return;
    }
    if let Some(id) = state
        .workspace
        .with_untracked(|ws| ws.as_ref().map(Workspace::id))
    {
        RETRY_PENDING.with(|pending| pending.set(true));
        claim(state, id, false).await;
        RETRY_PENDING.with(|pending| pending.set(false));
    }
}

/// "Use here": takes editing over from the other tab, which is told it lost
/// and becomes read-only itself.
pub async fn take_over(state: AppState, id: String) {
    release_held();
    let closure = on_lost(state);
    let answer = bridge_steal(&id, &closure).await.as_string().unwrap_or_default();
    if answer == "solo" {
        log::debug!("this browser cannot coordinate tabs; editing without a lock");
        state.locked_out.set(false);
        return;
    }
    // "held" — or "taken", when the other tab took it back at the same
    // moment; either way this is the state to be in now.
    HELD.with(|held| *held.borrow_mut() = Some((id.clone(), closure)));
    state.locked_out.set(false);
    log::info!("editing {id} moved to this tab; the other one is read-only now");
    state.notify(
        ToastKind::Success,
        format!("Editing {id} moved to this tab. The other tab is read-only now."),
    );
}
