//! The list of colour themes. Moving through it — with the pointer or the
//! arrow keys — shows the whole window in the theme under the cursor; Enter
//! or a click keeps it, Escape or a click outside goes back to the theme
//! that was in use.

use ferrocode_core::theme::{self, Theme};
use leptos::prelude::*;
use web_sys::{ScrollIntoViewOptions, ScrollLogicalPosition};

use crate::state::AppState;

fn row_id(id: &str) -> String {
    format!("theme-{id}")
}

/// Brings a theme's row into the visible part of the list.
fn scroll_to(id: &str) {
    let row = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id(&row_id(id)));
    if let Some(row) = row {
        let options = ScrollIntoViewOptions::new();
        options.set_block(ScrollLogicalPosition::Nearest);
        row.scroll_into_view_with_scroll_into_view_options(&options);
    }
}

#[component]
pub fn ThemePicker() -> impl IntoView {
    let state = expect_context::<AppState>();
    // The theme to go back to if nothing is chosen.
    let before = state.theme.get_untracked();
    let query = RwSignal::new(String::new());
    let highlighted = RwSignal::new(before);
    let input = NodeRef::<leptos::html::Input>::new();
    let results = Memo::new(move |_| {
        query.with(|query| {
            theme::search(query)
                .into_iter()
                .map(|theme| theme.id)
                .collect::<Vec<_>>()
        })
    });

    // Shows the window in a theme without choosing it.
    let try_out = move |id: &'static str| {
        if highlighted.get_untracked() == id {
            return;
        }
        highlighted.set(id);
        if let Some(theme) = theme::find(id) {
            crate::theme::show(theme);
        }
    };
    let cancel = move || {
        if let Some(theme) = theme::find(before) {
            crate::theme::show(theme);
            log::debug!(
                "theme: the list was closed without choosing; still {}",
                theme.name
            );
        }
        state.theme_picker.set(false);
    };
    let keep = move |id: &'static str| {
        if let Some(theme) = theme::find(id) {
            crate::theme::choose(state, theme);
        }
        state.theme_picker.set(false);
    };
    let step = move |by: isize| {
        let ids = results.get_untracked();
        if ids.is_empty() {
            return;
        }
        let current = highlighted.get_untracked();
        let next = match ids.iter().position(|id| *id == current) {
            Some(at) => (at as isize + by).rem_euclid(ids.len() as isize) as usize,
            None if by > 0 => 0,
            None => ids.len() - 1,
        };
        try_out(ids[next]);
        scroll_to(ids[next]);
    };
    let on_key = move |ev: leptos::ev::KeyboardEvent| match ev.key().as_str() {
        "ArrowDown" => {
            ev.prevent_default();
            step(1);
        }
        "ArrowUp" => {
            ev.prevent_default();
            step(-1);
        }
        "Enter" => {
            ev.prevent_default();
            let ids = results.get_untracked();
            let current = highlighted.get_untracked();
            if ids.contains(&current) {
                keep(current);
            } else if let Some(first) = ids.first() {
                keep(first);
            }
        }
        "Escape" => {
            ev.prevent_default();
            cancel();
        }
        _ => {}
    };
    let on_input = move |ev: leptos::ev::Event| {
        let typed = event_target_value(&ev);
        let nothing_typed = typed.trim().is_empty();
        query.set(typed);
        // What was typed for comes first; with nothing typed, the theme in use.
        if nothing_typed {
            try_out(before);
            scroll_to(before);
        } else if let Some(first) = results.get_untracked().first() {
            try_out(first);
        }
    };

    Effect::new(move |_| {
        if let Some(input) = input.get() {
            let _ = input.focus();
            scroll_to(before);
        }
    });

    let row = move |theme: &'static Theme| {
        let id = theme.id;
        let swatches = theme.swatches();
        let dots = swatches[1..]
            .iter()
            .map(|color| view! { <i style=format!("background:{color}")></i> })
            .collect_view();
        view! {
            <div
                id=row_id(id)
                class="picker-row"
                class:highlighted=move || highlighted.get() == id
                role="option"
                aria-selected=move || (highlighted.get() == id).to_string()
                title=theme.source
                on:mousemove=move |_| try_out(id)
                on:click=move |_| keep(id)
            >
                <span class="picker-swatch" style=format!("background:{}", swatches[0])>
                    {dots}
                </span>
                <span class="picker-name">{theme.name}</span>
                {(id == before).then(|| view! { <span class="picker-mark">"in use"</span> })}
            </div>
        }
    };
    let list = move || {
        let found: Vec<&'static Theme> =
            results.get().into_iter().filter_map(theme::find).collect();
        if found.is_empty() {
            return view! { <div class="picker-empty">"No theme has that in its name."</div> }
                .into_any();
        }
        let group = |title: &'static str, dark: bool| {
            let rows: Vec<_> = found
                .iter()
                .filter(|theme| theme.dark == dark)
                .map(|theme| row(theme))
                .collect();
            (!rows.is_empty()).then(|| {
                view! {
                    <div class="picker-group">{title}</div>
                    {rows}
                }
            })
        };
        view! {
            {group("Dark", true)}
            {group("Light", false)}
        }
        .into_any()
    };
    let source = move || {
        theme::find(highlighted.get())
            .map(|theme| theme.source)
            .unwrap_or_default()
    };

    view! {
        <div class="picker-scrim" on:mousedown=move |_| cancel()>
            <div
                class="picker"
                role="dialog"
                aria-label="Colour theme"
                on:mousedown=|ev| ev.stop_propagation()
                on:keydown=on_key
            >
                <div class="picker-search">
                    <i class="codicon codicon-symbol-color"></i>
                    <input
                        node_ref=input
                        type="text"
                        placeholder="Colour theme: type a name, or dark or light"
                        spellcheck="false"
                        autocomplete="off"
                        prop:value=move || query.get()
                        on:input=on_input
                    />
                </div>
                // Pressing the pointer on the list must not take the typing
                // away from the filter, or the arrow keys would stop working.
                <div class="picker-list" role="listbox" on:mousedown=|ev| ev.prevent_default()>
                    {list}
                </div>
                <div class="picker-foot" on:mousedown=|ev| ev.prevent_default()>
                    <span class="picker-source">{source}</span>
                    <span class="picker-keys">"↑↓ try · Enter keep · Esc back"</span>
                </div>
            </div>
        </div>
    }
}
