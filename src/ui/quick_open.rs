//! Quick open: the fuzzy file finder (Cmd/Ctrl+P). One box at the top of
//! the editor; typing filters the repository's files, ranked by how well
//! the query fits each path, and Enter opens the chosen one.

use ferrocode_core::changes;
use ferrocode_core::search;
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::state::AppState;
use crate::actions;

/// How many files are listed at once.
const LISTED: usize = 40;

/// One file in the list, with the characters the query matched.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    path: String,
    positions: Vec<usize>,
}

/// The pieces of `text` the query matched, for showing them.
fn segments(text: &str, positions: &[usize]) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    for (at, character) in text.chars().enumerate() {
        let matched = positions.contains(&at);
        match out.last_mut() {
            Some((run, was)) if *was == matched => run.push(character),
            _ => out.push((character.to_string(), matched)),
        }
    }
    out
}

#[component]
pub fn QuickOpen() -> impl IntoView {
    let state = expect_context::<AppState>();
    let query = RwSignal::new(String::new());
    let selected = RwSignal::new(0usize);
    let input = NodeRef::<html::Input>::new();

    // Every file of the open repository, including ones not committed yet.
    let paths = Memo::new(move |_| {
        state.changes.track();
        state.workspace.with(|ws| match ws {
            Some(ws) => {
                let base = &ws.base;
                state
                    .working
                    .with_untracked(|working| changes::live_paths(base, working))
            }
            None => Vec::new(),
        })
    });

    let rows = Memo::new(move |_| {
        let query = query.get().trim().to_string();
        let paths = paths.get();
        if query.is_empty() {
            // Nothing typed yet: the files as they are.
            return paths
                .iter()
                .take(LISTED)
                .map(|path| Row {
                    path: path.clone(),
                    positions: Vec::new(),
                })
                .collect::<Vec<_>>();
        }
        let mut found: Vec<(i64, Row)> = paths
            .iter()
            .filter_map(|path| {
                search::fuzzy(&query, path).map(|found| {
                    (
                        found.score,
                        Row {
                            path: path.clone(),
                            positions: found.positions,
                        },
                    )
                })
            })
            .collect();
        // The best fit first; of equal fits, the shorter and earlier path.
        found.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.path.cmp(&b.1.path))
                .then_with(|| a.1.path.len().cmp(&b.1.path.len()))
        });
        found
            .into_iter()
            .take(LISTED)
            .map(|(_, row)| row)
            .collect::<Vec<_>>()
    });

    // A new list starts at the top.
    Effect::new(move |_| {
        rows.track();
        selected.set(0);
    });

    // The box takes the keyboard as soon as it is up (an `autofocus`
    // attribute does not fire for an element added to the page later), and
    // each time it comes up it starts with nothing typed: a query left over
    // from last time would have to be selected to type over, and the
    // keyboard lands in the box before that can be relied on.
    Effect::new(move |_| {
        if state.quick_open.get() {
            if let Some(input) = input.get() {
                let _ = input.focus();
            }
        } else {
            query.set(String::new());
        }
    });

    let close = move || state.quick_open.set(false);
    let open = move |path: String| {
        close();
        spawn_local(actions::open_file(state, path, false));
    };
    let on_key = move |ev: leptos::ev::KeyboardEvent| {
        let count = rows.with_untracked(Vec::len);
        match ev.key().as_str() {
            "ArrowDown" => {
                ev.prevent_default();
                selected.update(|at| *at = (*at + 1).min(count.saturating_sub(1)));
            }
            "ArrowUp" => {
                ev.prevent_default();
                selected.update(|at| *at = at.saturating_sub(1));
            }
            "Enter" => {
                ev.prevent_default();
                let at = selected.get_untracked();
                if let Some(row) = rows.with_untracked(|rows| rows.get(at).cloned()) {
                    open(row.path);
                }
            }
            "Escape" => close(),
            _ => {}
        }
    };

    view! {
        <Show when=move || state.quick_open.get() && state.workspace.with(Option::is_some)>
            // Clicking anywhere else closes the box.
            <div class="quick-open" on:click=move |_| close()>
                <div
                    class="quick-open-box"
                    role="dialog"
                    aria-label="Go to file"
                    on:click=|ev| ev.stop_propagation()
                >
                    <input
                        class="input quick-open-input"
                        type="text"
                        placeholder="Go to file…"
                        node_ref=input
                        prop:value=move || query.get()
                        on:input=move |ev| query.set(event_target_value(&ev))
                        on:keydown=on_key
                    />
                    <div class="quick-open-list" role="listbox">
                        {move || {
                            let at = selected.get();
                            rows.get()
                                .into_iter()
                                .enumerate()
                                .map(|(number, row)| {
                                    let to_open = row.path.clone();
                                    let positions = row.positions;
                                    let (dir, name) = row
                                        .path
                                        .rsplit_once('/')
                                        .unwrap_or(("", row.path.as_str()));
                                    // What the query matched in the file's own
                                    // name (the positions are in the whole path).
                                    let in_name: Vec<usize> = positions
                                        .iter()
                                        .filter(|place| **place > dir.len())
                                        .map(|place| place - dir.len() - 1)
                                        .collect();
                                    let directory = dir.to_string();
                                    let chosen = number == at;
                                    view! {
                                        <div
                                            class="quick-open-row"
                                            class:selected=chosen
                                            role="option"
                                            on:click=move |_| open(to_open.clone())
                                            on:mouseenter=move |_| selected.set(number)
                                        >
                                            {segments(name, &in_name)
                                                .into_iter()
                                                .map(|(text, hit)| {
                                                    if hit {
                                                        view! {
                                                            <b class="quick-open-hit">{text}</b>
                                                        }
                                                        .into_any()
                                                    } else {
                                                        view! { <span>{text}</span> }.into_any()
                                                    }
                                                })
                                                .collect_view()}
                                            <span class="quick-open-dir">{directory}</span>
                                        </div>
                                    }
                                })
                                .collect_view()
                        }}
                        <Show when=move || rows.with(Vec::is_empty) && !query.with(|q| q.trim().is_empty())>
                            <div class="quick-open-none">"No file matches."</div>
                        </Show>
                    </div>
                </div>
            </div>
        </Show>
    }
}
