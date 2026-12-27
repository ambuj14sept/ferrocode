//! Rust bindings for `js/monaco_bridge.js`.

use wasm_bindgen::prelude::*;

#[wasm_bindgen(module = "/js/monaco_bridge.js")]
extern "C" {
    /// Loads Monaco and creates the editors. Resolves with the Monaco version.
    #[wasm_bindgen(catch)]
    pub async fn init(
        container: &web_sys::HtmlElement,
        diff_container: &web_sys::HtmlElement,
        on_change: &Closure<dyn FnMut(String, String)>,
        on_cursor: &Closure<dyn FnMut(u32, u32)>,
        on_save: &Closure<dyn FnMut()>,
    ) -> Result<JsValue, JsValue>;

    /// Shows the editors in a theme (`json` is what Monaco's `defineTheme`
    /// takes). False while Monaco has not loaded; it is used once it has.
    pub fn set_theme(name: &str, json: &str) -> bool;
    pub fn has_model(path: &str) -> bool;
    pub fn create_model(path: &str, content: &str);
    /// Shows the file in the plain editor and returns its language id.
    pub fn show_file(path: &str) -> String;
    /// Shows the file against `original` in the diff editor and returns its language id.
    pub fn show_diff(path: &str, original: &str, deleted: bool) -> String;
    /// Replaces a file's content without it counting as a user edit.
    pub fn set_content(path: &str, content: &str);
    pub fn close_file(path: &str);
    pub fn close_all();
    /// Makes the editors read-only (another tab is editing) or editable again.
    pub fn set_read_only(read_only: bool);
    /// Moves the cursor to a line of the file shown, and shows it there.
    pub fn reveal_line(path: &str, line: u32);
    /// Delivers change notifications that are still being debounced.
    pub fn flush();
    pub fn download_text(filename: &str, text: &str);
}
