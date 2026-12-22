//! The colour theme on screen: remembers which one the user chose and shows
//! it in the page, the editor and the terminal. The themes themselves, and
//! everything worked out from one, are in `ferrocode_core::theme`.

use std::cell::Cell;

use ferrocode_core::theme::{self, Theme};
use leptos::prelude::*;

use crate::state::AppState;
use crate::{editor, helper};

/// The id of the chosen theme.
const KEY: &str = "ferrocode.theme";
/// The chosen theme's stylesheet variables. `index.html` puts them on the
/// page before the app has loaded, so a reload does not flash the default
/// theme first.
const CSS_KEY: &str = "ferrocode.theme.css";

thread_local! {
    /// The id of the theme the window is in.
    static SHOWN: Cell<Option<&'static str>> = const { Cell::new(None) };
}

fn local_storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok()?
}

/// The theme chosen in this browser, or the default one.
pub fn stored() -> &'static Theme {
    let Some(id) = local_storage().and_then(|storage| storage.get_item(KEY).ok().flatten()) else {
        return theme::default_theme();
    };
    theme::find(&id).unwrap_or_else(|| {
        let fallback = theme::default_theme();
        log::warn!(
            "theme: this browser remembers \"{id}\", which this version does not have; using {}",
            fallback.name
        );
        fallback
    })
}

/// Shows `theme` everywhere, without remembering it (see `choose`). Nothing
/// is done if the window is in it already: the editor and the terminal keep
/// the theme they were last given, also for what they open later.
pub fn show(theme: &'static Theme) {
    if SHOWN.replace(Some(theme.id)) == Some(theme.id) {
        return;
    }
    let started = crate::logging::now_ms();
    let css = theme.css_text();
    let root = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.document_element());
    match root {
        Some(root) => {
            let _ = root.set_attribute("style", &css);
            let _ = root.set_attribute("data-theme", theme.id);
        }
        None => log::error!("theme: the page has no root element to colour"),
    }

    let in_editor = match serde_json::to_string(&theme.editor()) {
        Ok(json) => editor::set_theme(&format!("fc-{}", theme.id), &json),
        Err(error) => {
            log::error!(
                "theme: could not describe {} to the editor: {error}",
                theme.name
            );
            false
        }
    };
    let terminals = match serde_json::to_string(&theme.terminal()) {
        Ok(json) => helper::set_terminal_theme(&json),
        Err(error) => {
            log::error!(
                "theme: could not describe {} to the terminal: {error}",
                theme.name
            );
            0
        }
    };
    log::debug!(
        "theme: showing {} ({}): {} page variables, {}, {} terminal(s) recoloured, in {:.1} ms",
        theme.name,
        theme.color_scheme(),
        theme.css_vars().len(),
        if in_editor {
            "the editor recoloured"
        } else {
            "the editor will take it once it has loaded"
        },
        terminals,
        crate::logging::now_ms() - started
    );
}

/// Keeps what `index.html` needs to show `theme` on the next load.
fn remember(theme: &'static Theme) -> bool {
    let Some(storage) = local_storage() else {
        return false;
    };
    storage.set_item(KEY, theme.id).is_ok() && storage.set_item(CSS_KEY, &theme.css_text()).is_ok()
}

/// Shows `theme` and remembers it for the next visit.
pub fn choose(state: AppState, theme: &'static Theme) {
    show(theme);
    let before = state.theme.get_untracked();
    let before = theme::find(before).map_or(before, |theme| theme.name);
    state.theme.set(theme.id);
    if remember(theme) {
        log::info!(
            "theme: {} ({}) chosen (was {before}); remembered in this browser",
            theme.name,
            theme.color_scheme()
        );
    } else {
        log::warn!(
            "theme: {} chosen, but the browser's storage is unavailable, so it will not be remembered",
            theme.name
        );
    }
}

/// Shows the remembered theme, which the app's state starts with (see
/// `stored`). Called once when the app starts.
pub fn start(state: AppState) {
    let theme = theme::find(state.theme.get_untracked()).unwrap_or_else(theme::default_theme);
    show(theme);
    // Written again on every start, so that the copy `index.html` reads is
    // never from an older version of this theme.
    remember(theme);
    log::info!(
        "theme: {} ({}), one of {} built in; change it from the status bar",
        theme.name,
        theme.color_scheme(),
        theme::all().len()
    );
}
