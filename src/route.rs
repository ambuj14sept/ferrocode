//! The repository named in this tab's address bar, and what happens when it
//! changes.
//!
//! The address is `…/#/owner/repo@branch` while a repository is open. The
//! hash is the only part of the address a page can rewrite, so reload,
//! duplicate, bookmark and Back all keep working on it. The helper's
//! one-time `#helper=…` pairing address is taken before the route is read
//! (see `js/helper_bridge.js`).

pub use ferrocode_core::route::Route;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

/// The route this tab's address names, if any.
pub fn current() -> Option<Route> {
    let hash = web_sys::window()?.location().hash().ok()?;
    Route::parse(&hash)
}

/// Puts `route` in the address bar as a new history entry, so Back returns
/// to whatever was there before.
pub fn push(route: &Route) {
    if let Some(location) = web_sys::window().map(|w| w.location()) {
        let _ = location.set_hash(&route.hash());
    }
}

/// Drops the repository from the address bar (a new history entry).
pub fn push_none() {
    if let Some(location) = web_sys::window().map(|w| w.location()) {
        let _ = location.set_hash("");
    }
}

/// Calls `handler` whenever the address changes, with the route it names
/// now — through Back, Forward, or this code rewriting it.
pub fn on_change(mut handler: impl FnMut(Option<Route>) + 'static) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let closure = Closure::new(move || handler(current()));
    let _ = window
        .add_event_listener_with_callback(
            "hashchange",
            closure.as_ref().unchecked_ref::<js_sys::Function>(),
        )
        .map(|()| closure.forget());
}
