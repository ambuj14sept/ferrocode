//! ferrocode: a code editor that runs entirely in the browser and commits
//! straight to GitHub, with no clone and no server of its own.

mod actions;
mod editor;
mod github;
mod helper;
mod logging;
mod route;
mod search;
mod state;
mod storage;
mod tabs;
mod theme;
mod ui;

fn main() {
    logging::init();
    leptos::mount::mount_to_body(ui::App);
}
