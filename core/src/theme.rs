//! Colour themes: the built-in table, and what is worked out from an entry
//! of it — the stylesheet's variables, the editor's theme and the terminal's
//! colours. Pure data and arithmetic, so all of it is tested natively.

mod builtin;

use std::collections::BTreeMap;

use serde::Serialize;

/// The theme used until the user picks one.
pub const DEFAULT: &str = "aura";

/// One theme. Every colour is `#rrggbb`, or `#rrggbbaa` where the field
/// says it may be see-through.
#[derive(Debug)]
pub struct Theme {
    /// Kept in the browser's storage; never changes once published.
    pub id: &'static str,
    pub name: &'static str,
    /// Where the colours come from.
    pub source: &'static str,
    pub dark: bool,
    pub ui: Ui,
    pub code: Code,
    /// Colours of bracket pairs, outermost first.
    pub brackets: [&'static str; 3],
    /// The terminal's colours: black, red, green, yellow, blue, magenta,
    /// cyan, white, then the bright version of each.
    pub ansi: [&'static str; 16],
}

/// Colours of the interface.
#[derive(Debug)]
pub struct Ui {
    /// The editor, and the text in it.
    pub editor_bg: &'static str,
    pub editor_fg: &'static str,
    pub sidebar_bg: &'static str,
    pub activity_bg: &'static str,
    pub title_bg: &'static str,
    /// The strip of tabs, and the tab of the file on screen.
    pub tabs_bg: &'static str,
    pub tab_active_bg: &'static str,
    /// The panel under the editor (terminal, output, builds).
    pub dock_bg: &'static str,
    pub status_bg: &'static str,
    pub status_fg: &'static str,
    /// What floats above the rest: messages, the theme list.
    pub raised_bg: &'static str,
    pub input_bg: &'static str,
    pub input_border: &'static str,
    /// The line between parts of the window.
    pub border: &'static str,
    pub text: &'static str,
    pub text_strong: &'static str,
    pub muted: &'static str,
    /// Filled buttons, with the label written on them.
    pub accent: &'static str,
    pub accent_hover: &'static str,
    pub accent_ink: &'static str,
    /// The ring around what the keyboard is on.
    pub focus: &'static str,
    /// The line marking the active tab, and its label.
    pub indicator: &'static str,
    pub tab_active_fg: &'static str,
    /// The active icon of the activity bar, and the line beside it.
    pub activity_fg: &'static str,
    pub activity_border: &'static str,
    /// Counts, with the number written on them.
    pub badge: &'static str,
    pub badge_ink: &'static str,
    /// The selected row of a list (may be see-through) and its text.
    pub selected: &'static str,
    pub selected_fg: &'static str,
    /// Under the pointer (may be see-through).
    pub hover: &'static str,
    /// Selected text and the cursor's line in the editor (may be see-through).
    pub selection: &'static str,
    pub line: &'static str,
    pub line_number: &'static str,
    pub line_number_active: &'static str,
    pub cursor: &'static str,
    /// Indentation guides (may be see-through).
    pub guide: &'static str,
    pub guide_active: &'static str,
    /// A file's state against the commit.
    pub added: &'static str,
    pub modified: &'static str,
    pub deleted: &'static str,
    pub conflict: &'static str,
    pub error: &'static str,
    pub warning: &'static str,
    pub info: &'static str,
    pub link: &'static str,
}

/// Colours of code.
#[derive(Debug)]
pub struct Code {
    pub comment: &'static str,
    pub keyword: &'static str,
    pub string: &'static str,
    pub number: &'static str,
    /// `true`, `null` and the like.
    pub constant: &'static str,
    pub type_name: &'static str,
    pub function: &'static str,
    pub variable: &'static str,
    /// Keys of JSON and YAML, names of properties.
    pub property: &'static str,
    pub tag: &'static str,
    pub attribute: &'static str,
    pub operator: &'static str,
    pub punctuation: &'static str,
    pub regexp: &'static str,
    /// `\n` and the like inside a string.
    pub escape: &'static str,
    /// Headings and links of Markdown.
    pub heading: &'static str,
    pub link: &'static str,
    pub italic_comments: bool,
    pub italic_keywords: bool,
}

/// Every built-in theme, the default first.
pub fn all() -> &'static [Theme] {
    builtin::THEMES
}

pub fn find(id: &str) -> Option<&'static Theme> {
    all().iter().find(|theme| theme.id == id)
}

pub fn default_theme() -> &'static Theme {
    find(DEFAULT).unwrap_or(&all()[0])
}

/// The themes that fit what was typed into the list of themes: every word
/// has to be in the theme's name, or be `dark` or `light` and say which kind
/// it is. Case does not matter; nothing typed finds them all.
pub fn search(query: &str) -> Vec<&'static Theme> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    all()
        .iter()
        .filter(|theme| {
            let name = theme.name.to_lowercase();
            words.iter().all(|word| {
                name.contains(word.as_str()) || theme.color_scheme().starts_with(word.as_str())
            })
        })
        .collect()
}

// ---- colour arithmetic ----------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    /// 255 is opaque.
    pub a: u8,
}

impl Color {
    /// Reads `#rrggbb` or `#rrggbbaa`.
    pub fn parse(text: &str) -> Option<Color> {
        let hex = text.strip_prefix('#')?;
        if !(hex.len() == 6 || hex.len() == 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let byte = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).ok();
        Some(Color {
            r: byte(0)?,
            g: byte(2)?,
            b: byte(4)?,
            a: if hex.len() == 8 { byte(6)? } else { 255 },
        })
    }

    pub fn hex(self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        }
    }

    pub fn is_solid(self) -> bool {
        self.a == 255
    }

    /// This colour as it looks painted over the opaque `under`.
    pub fn over(self, under: Color) -> Color {
        let alpha = f64::from(self.a) / 255.0;
        let mix = |top: u8, bottom: u8| {
            (f64::from(top) * alpha + f64::from(bottom) * (1.0 - alpha)).round() as u8
        };
        Color {
            r: mix(self.r, under.r),
            g: mix(self.g, under.g),
            b: mix(self.b, under.b),
            a: 255,
        }
    }

    /// The same colour let through by `alpha` in 255 (on top of how
    /// see-through it already is).
    pub fn faded(self, alpha: u8) -> Color {
        Color {
            a: ((u16::from(self.a) * u16::from(alpha) + 127) / 255) as u8,
            ..self
        }
    }

    /// Relative luminance, as WCAG defines it (0 black, 1 white).
    pub fn luminance(self) -> f64 {
        let channel = |value: u8| {
            let v = f64::from(value) / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(self.r) + 0.7152 * channel(self.g) + 0.0722 * channel(self.b)
    }
}

/// How well two opaque colours can be told apart, as WCAG defines it: from
/// 1 (the same) to 21 (black on white).
pub fn contrast(a: Color, b: Color) -> f64 {
    let (a, b) = (a.luminance(), b.luminance());
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `color`, which is one of the table's, let through by `alpha` in 255.
fn faded(color: &str, alpha: u8) -> String {
    Color::parse(color)
        .map(|c| c.faded(alpha).hex())
        .unwrap_or_else(|| color.to_string())
}

// ---- the page ---------------------------------------------------------------------

impl Theme {
    /// The stylesheet's variables for this theme, in a fixed order. Only
    /// these names are used by `style.css`.
    pub fn css_vars(&self) -> Vec<(&'static str, String)> {
        let ui = &self.ui;
        let code = &self.code;
        let (shadow, scrim) = if self.dark {
            ("#00000080", "#0000008c")
        } else {
            ("#00000029", "#00000052")
        };
        [
            ("--bg", ui.editor_bg),
            ("--code", ui.editor_fg),
            ("--panel", ui.sidebar_bg),
            ("--activity", ui.activity_bg),
            ("--titlebar", ui.title_bg),
            ("--tabs", ui.tabs_bg),
            ("--tab-active", ui.tab_active_bg),
            ("--tab-active-ink", ui.tab_active_fg),
            ("--dock", ui.dock_bg),
            ("--status", ui.status_bg),
            ("--status-ink", ui.status_fg),
            ("--raised", ui.raised_bg),
            ("--input", ui.input_bg),
            ("--input-border", ui.input_border),
            ("--border", ui.border),
            ("--text", ui.text),
            ("--text-strong", ui.text_strong),
            ("--muted", ui.muted),
            ("--accent", ui.accent),
            ("--accent-strong", ui.accent_hover),
            ("--accent-ink", ui.accent_ink),
            ("--focus", ui.focus),
            ("--indicator", ui.indicator),
            ("--activity-ink", ui.activity_fg),
            ("--activity-indicator", ui.activity_border),
            ("--badge", ui.badge),
            ("--badge-ink", ui.badge_ink),
            ("--selected", ui.selected),
            ("--selected-ink", ui.selected_fg),
            ("--hover", ui.hover),
            ("--added", ui.added),
            ("--modified", ui.modified),
            ("--deleted", ui.deleted),
            ("--conflict", ui.conflict),
            ("--error", ui.error),
            ("--warning", ui.warning),
            ("--info", ui.info),
            ("--link", ui.link),
            ("--shadow", shadow),
            ("--scrim", scrim),
            ("--syntax-comment", code.comment),
            ("--syntax-keyword", code.keyword),
            ("--syntax-string", code.string),
            ("--syntax-function", code.function),
            ("--syntax-type", code.type_name),
            ("--syntax-number", code.number),
        ]
        .into_iter()
        .map(|(name, value)| (name, value.to_string()))
        .collect()
    }

    /// `dark` or `light`: what the browser draws its own parts (scroll bars,
    /// form controls) for.
    pub fn color_scheme(&self) -> &'static str {
        if self.dark {
            "dark"
        } else {
            "light"
        }
    }

    /// The variables as the text of a `style` attribute.
    pub fn css_text(&self) -> String {
        let mut text = String::new();
        for (name, value) in self.css_vars() {
            text.push_str(name);
            text.push(':');
            text.push_str(&value);
            text.push(';');
        }
        text.push_str("color-scheme:");
        text.push_str(self.color_scheme());
        text
    }

    /// A few of the theme's colours that differ from each other, to show
    /// beside its name: the background first, then colours of code.
    pub fn swatches(&self) -> Vec<&'static str> {
        let code = &self.code;
        let mut out = vec![self.ui.editor_bg];
        for color in [
            code.keyword,
            code.string,
            code.function,
            code.type_name,
            code.number,
            code.constant,
            self.ui.accent,
            code.tag,
            code.property,
        ] {
            if out.len() < 6 && !out.contains(&color) && color != self.ui.editor_fg {
                out.push(color);
            }
        }
        out
    }
}

// ---- the editor ---------------------------------------------------------------------

/// A theme in the form Monaco's `defineTheme` takes.
#[derive(Debug, Serialize)]
pub struct EditorTheme {
    /// `vs-dark` or `vs`: what Monaco falls back on for anything not named.
    pub base: &'static str,
    pub inherit: bool,
    pub rules: Vec<TokenRule>,
    pub colors: BTreeMap<&'static str, String>,
}

/// The look of one kind of token. Monaco matches by prefix: the rule for
/// `string` also covers `string.quoted.js` unless a longer rule says otherwise.
#[derive(Debug, Serialize)]
pub struct TokenRule {
    pub token: &'static str,
    /// Six hex digits, without `#`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub foreground: Option<String>,
    #[serde(rename = "fontStyle", skip_serializing_if = "Option::is_none")]
    pub font_style: Option<&'static str>,
}

impl Theme {
    pub fn editor(&self) -> EditorTheme {
        let ui = &self.ui;
        let code = &self.code;
        let italic = |on: bool| on.then_some("italic");

        // Monaco's own grammars name tokens more coarsely than a theme's
        // source does; this is every name they use that a colour is known for.
        let rule =
            |token: &'static str, color: &'static str, style: Option<&'static str>| TokenRule {
                token,
                foreground: Some(color.trim_start_matches('#').chars().take(6).collect()),
                font_style: style,
            };
        let style_only = |token: &'static str, style: &'static str| TokenRule {
            token,
            foreground: None,
            font_style: Some(style),
        };
        let rules = vec![
            rule("", ui.editor_fg, None),
            rule("invalid", ui.error, None),
            style_only("emphasis", "italic"),
            style_only("strong", "bold"),
            rule("comment", code.comment, italic(code.italic_comments)),
            rule("keyword", code.keyword, italic(code.italic_keywords)),
            rule("storage", code.keyword, italic(code.italic_keywords)),
            // Types that are keywords of the language (`i32`, `usize`).
            rule("keyword.type", code.type_name, None),
            // `true`, `false` and `null` in JSON.
            rule("keyword.json", code.constant, None),
            // Headings and list marks in Markdown.
            rule("keyword.md", code.heading, Some("bold")),
            rule("string", code.string, None),
            rule("string.escape", code.escape, None),
            rule("string.escape.invalid", ui.error, None),
            rule("string.key.json", code.property, None),
            rule("string.value.json", code.string, None),
            rule("string.link", code.link, Some("underline")),
            rule("regexp", code.regexp, None),
            rule("regexp.escape", code.escape, None),
            rule("number", code.number, None),
            rule("constant", code.constant, None),
            rule("type", code.type_name, None),
            // Keys in YAML.
            rule("type.yaml", code.property, None),
            rule("namespace", code.type_name, None),
            rule("function", code.function, None),
            rule("predefined", code.function, None),
            rule("annotation", code.function, None),
            rule("variable", code.variable, None),
            rule("variable.predefined", code.constant, None),
            // Inline code and code blocks in Markdown.
            rule("variable.md", code.string, None),
            rule("variable.source.md", code.string, None),
            rule("key", code.property, None),
            rule("tag", code.tag, None),
            rule("metatag", code.tag, None),
            rule("metatag.content.html", code.string, None),
            rule("attribute.name", code.attribute, None),
            rule("attribute.value", code.string, None),
            rule("attribute.value.number", code.number, None),
            rule("attribute.value.unit", code.number, None),
            rule("attribute.value.hex", code.number, None),
            rule("operator", code.operator, None),
            rule("operators", code.operator, None),
            rule("delimiter", code.punctuation, None),
        ];

        let clear = "#00000000".to_string();
        let own = |color: &'static str| color.to_string();
        let inserted = self.diff_tints(ui.added);
        let removed = self.diff_tints(ui.deleted);
        let colors = BTreeMap::from([
            ("foreground", own(ui.text)),
            ("descriptionForeground", own(ui.muted)),
            ("errorForeground", own(ui.error)),
            ("focusBorder", own(ui.focus)),
            ("icon.foreground", own(ui.text)),
            ("textLink.foreground", own(ui.link)),
            (
                "widget.shadow",
                own(if self.dark { "#00000080" } else { "#00000029" }),
            ),
            ("editor.background", own(ui.editor_bg)),
            ("editor.foreground", own(ui.editor_fg)),
            ("editorCursor.foreground", own(ui.cursor)),
            ("editor.lineHighlightBackground", own(ui.line)),
            ("editor.lineHighlightBorder", clear.clone()),
            ("editorLineNumber.foreground", own(ui.line_number)),
            (
                "editorLineNumber.activeForeground",
                own(ui.line_number_active),
            ),
            ("editor.selectionBackground", own(ui.selection)),
            (
                "editor.inactiveSelectionBackground",
                faded(ui.selection, 160),
            ),
            (
                "editor.selectionHighlightBackground",
                faded(ui.selection, 128),
            ),
            ("editor.wordHighlightBackground", faded(ui.selection, 128)),
            (
                "editor.wordHighlightStrongBackground",
                faded(ui.selection, 176),
            ),
            ("editor.findMatchBackground", faded(ui.warning, 120)),
            ("editor.findMatchHighlightBackground", faded(ui.warning, 56)),
            ("editor.rangeHighlightBackground", faded(ui.selection, 96)),
            ("editor.foldBackground", faded(ui.selection, 96)),
            ("editorBracketMatch.background", faded(ui.selection, 200)),
            ("editorBracketMatch.border", own(ui.muted)),
            ("editorBracketHighlight.foreground1", own(self.brackets[0])),
            ("editorBracketHighlight.foreground2", own(self.brackets[1])),
            ("editorBracketHighlight.foreground3", own(self.brackets[2])),
            (
                "editorBracketHighlight.unexpectedBracket.foreground",
                own(ui.error),
            ),
            ("editorIndentGuide.background1", own(ui.guide)),
            ("editorIndentGuide.activeBackground1", own(ui.guide_active)),
            ("editorWhitespace.foreground", own(ui.guide_active)),
            ("editorRuler.foreground", own(ui.guide)),
            ("editorCodeLens.foreground", own(ui.muted)),
            ("editorLink.activeForeground", own(ui.link)),
            ("editorError.foreground", own(ui.error)),
            ("editorWarning.foreground", own(ui.warning)),
            ("editorInfo.foreground", own(ui.info)),
            ("editorGutter.background", own(ui.editor_bg)),
            ("editorGutter.addedBackground", own(ui.added)),
            ("editorGutter.modifiedBackground", own(ui.modified)),
            ("editorGutter.deletedBackground", own(ui.deleted)),
            ("editorOverviewRuler.border", clear.clone()),
            ("editorStickyScroll.background", own(ui.editor_bg)),
            ("editorStickyScrollHover.background", own(ui.raised_bg)),
            ("minimap.background", own(ui.editor_bg)),
            ("minimapSlider.background", faded(ui.text, 26)),
            ("minimapSlider.hoverBackground", faded(ui.text, 40)),
            ("minimapSlider.activeBackground", faded(ui.text, 56)),
            ("scrollbar.shadow", clear.clone()),
            ("scrollbarSlider.background", faded(ui.text, 38)),
            ("scrollbarSlider.hoverBackground", faded(ui.text, 64)),
            ("scrollbarSlider.activeBackground", faded(ui.text, 90)),
            ("diffEditor.insertedLineBackground", inserted.0),
            ("diffEditor.insertedTextBackground", inserted.1),
            ("diffEditor.removedLineBackground", removed.0),
            ("diffEditor.removedTextBackground", removed.1),
            ("diffEditor.diagonalFill", own(ui.border)),
            ("diffEditor.border", own(ui.border)),
            ("editorWidget.background", own(ui.raised_bg)),
            ("editorWidget.foreground", own(ui.text)),
            ("editorWidget.border", own(ui.border)),
            ("editorHoverWidget.background", own(ui.raised_bg)),
            ("editorHoverWidget.border", own(ui.border)),
            ("editorSuggestWidget.background", own(ui.raised_bg)),
            ("editorSuggestWidget.border", own(ui.border)),
            ("editorSuggestWidget.foreground", own(ui.text)),
            ("editorSuggestWidget.selectedBackground", own(ui.selected)),
            (
                "editorSuggestWidget.selectedForeground",
                own(ui.selected_fg),
            ),
            ("editorSuggestWidget.highlightForeground", own(ui.link)),
            ("input.background", own(ui.input_bg)),
            ("input.foreground", own(ui.text_strong)),
            ("input.border", own(ui.input_border)),
            ("inputOption.activeBorder", own(ui.focus)),
            ("inputOption.activeBackground", faded(ui.focus, 72)),
            ("dropdown.background", own(ui.raised_bg)),
            ("dropdown.foreground", own(ui.text)),
            ("dropdown.border", own(ui.border)),
            ("list.hoverBackground", own(ui.hover)),
            ("list.focusBackground", own(ui.selected)),
            ("list.activeSelectionBackground", own(ui.selected)),
            ("list.activeSelectionForeground", own(ui.selected_fg)),
            ("list.inactiveSelectionBackground", own(ui.selected)),
            ("list.highlightForeground", own(ui.link)),
            ("menu.background", own(ui.raised_bg)),
            ("menu.foreground", own(ui.text)),
            ("menu.selectionBackground", own(ui.selected)),
            ("menu.selectionForeground", own(ui.selected_fg)),
            ("menu.separatorBackground", own(ui.border)),
            ("menu.border", own(ui.border)),
        ]);

        EditorTheme {
            base: if self.dark { "vs-dark" } else { "vs" },
            inherit: true,
            rules,
            colors,
        }
    }

    /// The backgrounds the view of changes gives a changed line and, over
    /// that, the changed text in it: `hue` (the colour for added or for
    /// deleted) let through as much as still leaves the code on it readable.
    /// Comments are the dimmest code, so they decide; a bright hue on a dark
    /// background has to be let through less than a dull one.
    fn diff_tints(&self, hue: &'static str) -> (String, String) {
        let parts = (
            Color::parse(hue),
            Color::parse(self.ui.editor_bg),
            Color::parse(self.code.comment),
            Color::parse(self.ui.editor_fg),
        );
        let (Some(hue), Some(bg), Some(comment), Some(text)) = parts else {
            let (line, text) = DIFF_TINTS[DIFF_TINTS.len() - 1];
            return (faded(hue, line), faded(hue, text));
        };
        let floors = diff_floors(contrast(comment, bg), contrast(text, bg));
        let band = |(line, changed): (u8, u8)| hue.faded(changed).over(hue.faded(line).over(bg));
        let (line, changed) = DIFF_TINTS
            .into_iter()
            .find(|step| {
                let band = band(*step);
                contrast(comment, band) >= floors.0 && contrast(text, band) >= floors.1
            })
            .unwrap_or(DIFF_TINTS[DIFF_TINTS.len() - 1]);
        (hue.faded(line).hex(), hue.faded(changed).hex())
    }
}

/// How much of the colour for added or deleted the view of changes may let
/// through, in 255: for the whole line, and for the changed text over it.
/// The first is close to what VS Code does; the last can still be seen.
const DIFF_TINTS: [(u8, u8); 6] = [(38, 51), (31, 41), (25, 33), (20, 26), (15, 20), (11, 15)];

/// The least contrast a comment and other code keep on a changed line, given
/// what the theme gives them on an unchanged one.
fn diff_floors(comment_on_plain: f64, text_on_plain: f64) -> (f64, f64) {
    (
        (comment_on_plain * 0.75).min(2.5),
        (text_on_plain * 0.85).min(4.5),
    )
}

// ---- the terminal ---------------------------------------------------------------------

/// A theme in the form xterm.js takes.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalTheme {
    pub background: &'static str,
    pub foreground: &'static str,
    pub cursor: &'static str,
    /// What is under the block cursor.
    pub cursor_accent: &'static str,
    pub selection_background: &'static str,
    pub selection_inactive_background: String,
    pub black: &'static str,
    pub red: &'static str,
    pub green: &'static str,
    pub yellow: &'static str,
    pub blue: &'static str,
    pub magenta: &'static str,
    pub cyan: &'static str,
    pub white: &'static str,
    pub bright_black: &'static str,
    pub bright_red: &'static str,
    pub bright_green: &'static str,
    pub bright_yellow: &'static str,
    pub bright_blue: &'static str,
    pub bright_magenta: &'static str,
    pub bright_cyan: &'static str,
    pub bright_white: &'static str,
}

impl Theme {
    pub fn terminal(&self) -> TerminalTheme {
        let ui = &self.ui;
        let ansi = &self.ansi;
        TerminalTheme {
            background: ui.dock_bg,
            foreground: ui.editor_fg,
            cursor: ui.cursor,
            cursor_accent: ui.dock_bg,
            selection_background: ui.selection,
            selection_inactive_background: faded(ui.selection, 160),
            black: ansi[0],
            red: ansi[1],
            green: ansi[2],
            yellow: ansi[3],
            blue: ansi[4],
            magenta: ansi[5],
            cyan: ansi[6],
            white: ansi[7],
            bright_black: ansi[8],
            bright_red: ansi[9],
            bright_green: ansi[10],
            bright_yellow: ansi[11],
            bright_blue: ansi[12],
            bright_magenta: ansi[13],
            bright_cyan: ansi[14],
            bright_white: ansi[15],
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    fn color(text: &str) -> Color {
        Color::parse(text).unwrap_or_else(|| panic!("{text:?} is not a colour"))
    }

    /// Every colour of the interface, by the name of its field.
    fn ui_colors(ui: &Ui) -> Vec<(&'static str, &'static str)> {
        vec![
            ("editor_bg", ui.editor_bg),
            ("editor_fg", ui.editor_fg),
            ("sidebar_bg", ui.sidebar_bg),
            ("activity_bg", ui.activity_bg),
            ("title_bg", ui.title_bg),
            ("tabs_bg", ui.tabs_bg),
            ("tab_active_bg", ui.tab_active_bg),
            ("dock_bg", ui.dock_bg),
            ("status_bg", ui.status_bg),
            ("status_fg", ui.status_fg),
            ("raised_bg", ui.raised_bg),
            ("input_bg", ui.input_bg),
            ("input_border", ui.input_border),
            ("border", ui.border),
            ("text", ui.text),
            ("text_strong", ui.text_strong),
            ("muted", ui.muted),
            ("accent", ui.accent),
            ("accent_hover", ui.accent_hover),
            ("accent_ink", ui.accent_ink),
            ("focus", ui.focus),
            ("indicator", ui.indicator),
            ("tab_active_fg", ui.tab_active_fg),
            ("activity_fg", ui.activity_fg),
            ("activity_border", ui.activity_border),
            ("badge", ui.badge),
            ("badge_ink", ui.badge_ink),
            ("selected", ui.selected),
            ("selected_fg", ui.selected_fg),
            ("hover", ui.hover),
            ("selection", ui.selection),
            ("line", ui.line),
            ("line_number", ui.line_number),
            ("line_number_active", ui.line_number_active),
            ("cursor", ui.cursor),
            ("guide", ui.guide),
            ("guide_active", ui.guide_active),
            ("added", ui.added),
            ("modified", ui.modified),
            ("deleted", ui.deleted),
            ("conflict", ui.conflict),
            ("error", ui.error),
            ("warning", ui.warning),
            ("info", ui.info),
            ("link", ui.link),
        ]
    }

    fn code_colors(code: &Code) -> Vec<(&'static str, &'static str)> {
        vec![
            ("comment", code.comment),
            ("keyword", code.keyword),
            ("string", code.string),
            ("number", code.number),
            ("constant", code.constant),
            ("type_name", code.type_name),
            ("function", code.function),
            ("variable", code.variable),
            ("property", code.property),
            ("tag", code.tag),
            ("attribute", code.attribute),
            ("operator", code.operator),
            ("punctuation", code.punctuation),
            ("regexp", code.regexp),
            ("escape", code.escape),
            ("heading", code.heading),
            ("link", code.link),
        ]
    }

    /// The colours that may be see-through; every other one is painted as is.
    const MAY_BE_CLEAR: &[&str] = &[
        "selected",
        "hover",
        "selection",
        "line",
        "guide",
        "guide_active",
    ];

    #[test]
    fn colours_are_read_written_and_compared() {
        assert_eq!(
            Color::parse("#A277ff"),
            Some(Color {
                r: 0xa2,
                g: 0x77,
                b: 0xff,
                a: 255
            })
        );
        assert_eq!(color("#3d375e7f").a, 0x7f);
        for wrong in [
            "a277ff", "#a277f", "#a277ffa", "#gggggg", "#+1+2+3", "", "#", "red",
        ] {
            assert_eq!(Color::parse(wrong), None, "{wrong:?}");
        }
        assert_eq!(color("#A277FF").hex(), "#a277ff");
        assert_eq!(color("#3d375e7f").hex(), "#3d375e7f");

        let (black, white) = (color("#000000"), color("#ffffff"));
        assert!((contrast(black, white) - 21.0).abs() < 1e-9);
        assert!((contrast(white, black) - 21.0).abs() < 1e-9);
        assert!((contrast(white, white) - 1.0).abs() < 1e-9);
        // A value everyone quotes: #767676 is the lightest grey that reaches 4.5:1 on white.
        let grey = contrast(color("#767676"), white);
        assert!((4.5..4.6).contains(&grey), "{grey}");

        // Half-clear white over black is mid grey; an opaque colour covers what is under it.
        assert_eq!(color("#ffffff80").over(black), color("#808080"));
        assert_eq!(color("#a277ff").over(black), color("#a277ff"));
        assert_eq!(color("#a277ff").faded(128).hex(), "#a277ff80");
        assert_eq!(color("#a277ff80").faded(128).a, 64);
        assert_eq!(faded("#a277ff", 255), "#a277ff");
    }

    #[test]
    fn the_table_is_well_formed() {
        let themes = all();
        assert!(themes.len() >= 20, "only {} themes", themes.len());
        assert_eq!(themes[0].id, DEFAULT, "the default theme comes first");
        assert_eq!(default_theme().id, DEFAULT);
        assert!(find("no-such-theme").is_none());

        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        for theme in themes {
            let id = theme.id;
            assert!(
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    && !id.starts_with('-')
                    && !id.ends_with('-'),
                "{id:?} is not a plain lower-case id"
            );
            assert!(ids.insert(id), "{id} appears twice");
            assert!(
                names.insert(theme.name),
                "the name {:?} appears twice",
                theme.name
            );
            assert!(
                !theme.name.trim().is_empty() && !theme.source.trim().is_empty(),
                "{id}"
            );
            assert!(std::ptr::eq(find(id).unwrap(), theme));

            for (field, value) in ui_colors(&theme.ui) {
                let parsed = Color::parse(value)
                    .unwrap_or_else(|| panic!("{id}: ui.{field} = {value:?} is not a colour"));
                assert_eq!(
                    value,
                    parsed.hex(),
                    "{id}: ui.{field} is not written in lower case"
                );
                assert!(
                    parsed.is_solid() || MAY_BE_CLEAR.contains(&field),
                    "{id}: ui.{field} = {value} must be opaque"
                );
                assert!(
                    parsed.a >= 8,
                    "{id}: ui.{field} = {value} cannot be seen at all"
                );
            }
            for (field, value) in code_colors(&theme.code) {
                let parsed = Color::parse(value)
                    .unwrap_or_else(|| panic!("{id}: code.{field} = {value:?} is not a colour"));
                assert!(
                    parsed.is_solid(),
                    "{id}: code.{field} = {value} must be opaque"
                );
            }
            for value in theme.brackets.iter().chain(theme.ansi.iter()) {
                assert!(
                    Color::parse(value).is_some_and(Color::is_solid),
                    "{id}: {value:?} must be an opaque colour"
                );
            }
        }
        assert!(
            themes.iter().any(|theme| !theme.dark),
            "there is no light theme"
        );
    }

    /// The rules the table's header describes. A theme that breaks one would
    /// have text somewhere that cannot be read.
    #[test]
    fn the_interface_can_be_read_in_every_theme() {
        let mut failures = Vec::new();
        for theme in all() {
            let ui = &theme.ui;
            let id = theme.id;
            let mut need = |what: &str, fg: &str, bg: Color, floor: f64| {
                let ratio = contrast(color(fg).over(bg), bg);
                if ratio < floor {
                    failures.push(format!(
                        "{id}: {what} {fg} on {} is {ratio:.2}:1, needs {floor}:1",
                        bg.hex()
                    ));
                }
            };

            let surfaces = [
                ui.editor_bg,
                ui.sidebar_bg,
                ui.activity_bg,
                ui.title_bg,
                ui.tabs_bg,
                ui.dock_bg,
                ui.raised_bg,
            ];
            for bg in surfaces.map(color) {
                need("text", ui.text, bg, 4.5);
                need("strong text", ui.text_strong, bg, 4.5);
                need("muted text", ui.muted, bg, 3.5);
            }
            need("status bar text", ui.status_fg, color(ui.status_bg), 4.5);
            need("button label", ui.accent_ink, color(ui.accent), 4.0);
            need(
                "button label under the pointer",
                ui.accent_ink,
                color(ui.accent_hover),
                4.0,
            );
            need("count", ui.badge_ink, color(ui.badge), 4.0);
            // A selected row is in the sidebar or in the list of themes.
            for under in [ui.sidebar_bg, ui.raised_bg].map(color) {
                need(
                    "selected row",
                    ui.selected_fg,
                    color(ui.selected).over(under),
                    4.0,
                );
            }
            // What the status bar draws attention with.
            need("status bar notice", ui.warning, color(ui.status_bg), 3.0);
            need("active tab", ui.tab_active_fg, color(ui.tab_active_bg), 4.0);
            need("active icon", ui.activity_fg, color(ui.activity_bg), 4.0);
            need("text in an input", ui.text_strong, color(ui.input_bg), 4.5);
            for bg in [ui.sidebar_bg, ui.editor_bg].map(color) {
                need("focus ring", ui.focus, bg, 3.0);
                for (what, fg) in [
                    ("added", ui.added),
                    ("modified", ui.modified),
                    ("deleted", ui.deleted),
                    ("conflict", ui.conflict),
                    ("error", ui.error),
                    ("warning", ui.warning),
                    ("info", ui.info),
                    ("link", ui.link),
                ] {
                    need(what, fg, bg, 3.0);
                }
            }
            // The line marking the active tab and icon must stand out from what it is drawn on.
            need(
                "active tab line",
                ui.indicator,
                color(ui.tab_active_bg),
                2.0,
            );
            need(
                "active icon line",
                ui.activity_border,
                color(ui.activity_bg),
                2.0,
            );
            // Code is the theme's own business, but it has to be there.
            need("code", ui.editor_fg, color(ui.editor_bg), 4.0);
            need("cursor", ui.cursor, color(ui.editor_bg), 2.0);
            // Shells write dim text in bright black; the rest of the palette is the theme's.
            need("dim terminal text", theme.ansi[8], color(ui.dock_bg), 2.5);
            need("terminal text", ui.editor_fg, color(ui.dock_bg), 4.0);
        }
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn dark_themes_are_dark_and_light_ones_light() {
        for theme in all() {
            let background = color(theme.ui.editor_bg).luminance();
            let text = color(theme.ui.editor_fg).luminance();
            assert_eq!(
                theme.dark,
                background < text,
                "{}: is marked {} but its text is {} than its background",
                theme.id,
                theme.color_scheme(),
                if text > background {
                    "lighter"
                } else {
                    "darker"
                }
            );
        }
    }

    #[test]
    fn every_theme_sets_the_same_variables() {
        let names = |theme: &Theme| -> Vec<&'static str> {
            theme.css_vars().into_iter().map(|(name, _)| name).collect()
        };
        let expected = names(default_theme());
        let unique: BTreeSet<_> = expected.iter().collect();
        assert_eq!(unique.len(), expected.len(), "a variable is set twice");
        for theme in all() {
            assert_eq!(names(theme), expected, "{}", theme.id);
            for (name, value) in theme.css_vars() {
                assert!(name.starts_with("--"), "{name}");
                assert!(
                    Color::parse(&value).is_some(),
                    "{}: {name} = {value:?}",
                    theme.id
                );
            }
            let text = theme.css_text();
            assert!(text.starts_with("--bg:"), "{text}");
            assert!(
                text.ends_with(&format!("color-scheme:{}", theme.color_scheme())),
                "{text}"
            );
            assert!(!text.contains(' ') && !text.contains('\n'), "{text}");
        }
    }

    /// The page is drawn from `style.css` before the app has loaded, so the
    /// stylesheet's own values have to be the default theme's.
    #[test]
    fn the_stylesheet_starts_as_the_default_theme() {
        let css = include_str!("../../style.css");
        let start = css.find(":root {").expect("style.css has a :root block");
        let block = &css[start..];
        let block = &block[..block.find('}').expect("the :root block is closed")];
        let mut found = BTreeMap::new();
        for line in block.lines() {
            let line = line.trim().trim_end_matches(';');
            if let Some((name, value)) = line.split_once(':') {
                found.insert(name.trim().to_string(), value.trim().to_string());
            }
        }
        let theme = default_theme();
        for (name, value) in theme.css_vars() {
            assert_eq!(
                found.get(name).map(String::as_str),
                Some(value.as_str()),
                "style.css gives {name} another value than the {} theme",
                theme.name
            );
        }
        assert_eq!(
            found.get("color-scheme").map(String::as_str),
            Some(theme.color_scheme())
        );

        // And the stylesheet uses no variable that the themes do not set.
        let set: BTreeSet<String> = found.keys().cloned().collect();
        let mut rest = css;
        while let Some(at) = rest.find("var(--") {
            let name: String = rest[at + 4..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect();
            assert!(
                set.contains(&name),
                "style.css uses {name}, which is never set"
            );
            rest = &rest[at + 4..];
        }
    }

    #[test]
    fn the_editor_theme_names_everything_the_editor_draws() {
        for theme in all() {
            let editor = theme.editor();
            assert_eq!(editor.base, if theme.dark { "vs-dark" } else { "vs" });
            assert!(editor.inherit);

            let mut tokens = BTreeSet::new();
            for rule in &editor.rules {
                assert!(
                    tokens.insert(rule.token),
                    "{}: two rules for {:?}",
                    theme.id,
                    rule.token
                );
                if let Some(foreground) = &rule.foreground {
                    assert!(
                        foreground.len() == 6 && foreground.bytes().all(|b| b.is_ascii_hexdigit()),
                        "{}: {:?} has the colour {foreground:?}",
                        theme.id,
                        rule.token
                    );
                }
                assert!(rule.foreground.is_some() || rule.font_style.is_some());
            }
            for token in [
                "",
                "comment",
                "keyword",
                "string",
                "number",
                "type",
                "tag",
                "delimiter",
                "operator",
                "attribute.name",
                "string.key.json",
                "keyword.md",
                "invalid",
            ] {
                assert!(
                    tokens.contains(token),
                    "{}: no rule for {token:?}",
                    theme.id
                );
            }
            let of = |token: &str| {
                editor
                    .rules
                    .iter()
                    .find(|rule| rule.token == token)
                    .and_then(|rule| rule.foreground.clone())
                    .unwrap()
            };
            assert_eq!(format!("#{}", of("")), theme.ui.editor_fg);
            assert_eq!(format!("#{}", of("keyword")), theme.code.keyword);
            assert_eq!(format!("#{}", of("string")), theme.code.string);
            let comment = editor
                .rules
                .iter()
                .find(|rule| rule.token == "comment")
                .unwrap();
            assert_eq!(comment.font_style.is_some(), theme.code.italic_comments);

            for (name, value) in &editor.colors {
                assert!(
                    Color::parse(value).is_some(),
                    "{}: {name} = {value:?}",
                    theme.id
                );
            }
            assert_eq!(editor.colors["editor.background"], theme.ui.editor_bg);
            assert_eq!(editor.colors["editor.foreground"], theme.ui.editor_fg);
            assert_eq!(editor.colors["editorCursor.foreground"], theme.ui.cursor);
            assert_eq!(
                editor.colors["editor.selectionBackground"],
                theme.ui.selection
            );
            assert_eq!(
                editor.colors["editorBracketHighlight.foreground1"],
                theme.brackets[0]
            );

            // What Monaco is given is exactly this, as JSON.
            let json = serde_json::to_value(&editor).unwrap();
            assert_eq!(json["base"], editor.base);
            assert_eq!(json["inherit"], true);
            assert_eq!(json["rules"][0]["token"], "");
            assert!(json["rules"][0].get("fontStyle").is_none());
            assert_eq!(json["colors"]["editor.background"], theme.ui.editor_bg);
        }
    }

    #[test]
    fn the_terminal_theme_names_all_sixteen_colours() {
        for theme in all() {
            let json = serde_json::to_value(theme.terminal()).unwrap();
            let object = json.as_object().unwrap();
            for key in [
                "background",
                "foreground",
                "cursor",
                "cursorAccent",
                "selectionBackground",
                "selectionInactiveBackground",
                "black",
                "red",
                "green",
                "yellow",
                "blue",
                "magenta",
                "cyan",
                "white",
                "brightBlack",
                "brightRed",
                "brightGreen",
                "brightYellow",
                "brightBlue",
                "brightMagenta",
                "brightCyan",
                "brightWhite",
            ] {
                let value = object.get(key).and_then(|v| v.as_str());
                assert!(
                    value.is_some_and(|v| Color::parse(v).is_some()),
                    "{}: {key} = {value:?}",
                    theme.id
                );
            }
            assert_eq!(object.len(), 22);
            assert_eq!(json["background"], theme.ui.dock_bg);
            assert_eq!(json["red"], theme.ansi[1]);
            assert_eq!(json["brightWhite"], theme.ansi[15]);
        }
    }

    #[test]
    fn the_colours_shown_beside_a_name_differ() {
        for theme in all() {
            let swatches = theme.swatches();
            assert_eq!(swatches[0], theme.ui.editor_bg);
            assert!(
                (4..=6).contains(&swatches.len()),
                "{}: {swatches:?}",
                theme.id
            );
            let unique: BTreeSet<_> = swatches.iter().collect();
            assert_eq!(unique.len(), swatches.len(), "{}: {swatches:?}", theme.id);
        }
    }

    /// A changed line is tinted, and the code on it can still be read.
    #[test]
    fn changed_lines_can_be_read_in_the_view_of_changes() {
        let mut problems = Vec::new();
        let mut weakest = 0;
        for theme in all() {
            let editor = theme.editor();
            let bg = color(theme.ui.editor_bg);
            let comment = color(theme.code.comment);
            let text = color(theme.ui.editor_fg);
            let floors = diff_floors(contrast(comment, bg), contrast(text, bg));
            for (what, hue) in [("inserted", theme.ui.added), ("removed", theme.ui.deleted)] {
                let line =
                    color(&editor.colors[format!("diffEditor.{what}LineBackground").as_str()]);
                let changed =
                    color(&editor.colors[format!("diffEditor.{what}TextBackground").as_str()]);
                assert!(
                    !line.is_solid() && !changed.is_solid(),
                    "{}: the text must show through",
                    theme.id
                );
                assert_eq!((line.r, line.g, line.b), {
                    let hue = color(hue);
                    (hue.r, hue.g, hue.b)
                });
                assert!(
                    changed.a > line.a,
                    "{}: changed text stands out on its line",
                    theme.id
                );
                let line_only = line.over(bg);
                let band = changed.over(line_only);
                let is_weakest = (line.a, changed.a) == {
                    let hue = color(hue);
                    let (l, c) = DIFF_TINTS[DIFF_TINTS.len() - 1];
                    (hue.faded(l).a, hue.faded(c).a)
                };
                weakest += usize::from(is_weakest);
                if !is_weakest && contrast(comment, band) < floors.0 {
                    problems.push(format!(
                        "{}: a comment on a line that was {what} is {:.2}:1, needs {:.2}:1",
                        theme.id,
                        contrast(comment, band),
                        floors.0
                    ));
                }
                if !is_weakest && contrast(text, band) < floors.1 {
                    problems.push(format!(
                        "{}: code on a line that was {what} is {:.2}:1, needs {:.2}:1",
                        theme.id,
                        contrast(text, band),
                        floors.1
                    ));
                }
                // The tint has to be seen: on the line, and more so on the changed text.
                if contrast(line_only, bg) < 1.04 || contrast(band, bg) < 1.12 {
                    problems.push(format!(
                        "{}: a line that was {what} is hard to tell from an unchanged one ({:.2}:1, changed text {:.2}:1)",
                        theme.id,
                        contrast(line_only, bg),
                        contrast(band, bg)
                    ));
                }
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
        // The weakest tint is a last resort, not the rule.
        assert!(
            weakest <= all().len() / 4,
            "{weakest} tints of {} are the weakest",
            all().len() * 2
        );

        // Aura's mint is bright, so it is let through less than VS Code would.
        let aura = default_theme().editor();
        let line = color(&aura.colors["diffEditor.insertedLineBackground"]);
        assert!(line.a < DIFF_TINTS[0].0, "{line:?}");
    }

    #[test]
    fn the_list_of_themes_is_searched_by_name_and_kind() {
        let names = |query: &str| -> Vec<&'static str> {
            search(query).into_iter().map(|theme| theme.name).collect()
        };
        assert_eq!(search("").len(), all().len());
        assert_eq!(search("   ").len(), all().len());
        assert_eq!(names("aura"), ["Aura", "Aura Dark", "Aura Soft Dark"]);
        assert_eq!(names("AURA soft"), ["Aura Soft Dark"]);
        assert_eq!(names("soft aura"), ["Aura Soft Dark"]);
        assert_eq!(names("drac"), ["Dracula"]);
        assert_eq!(
            names("github"),
            ["GitHub Dark", "GitHub Dark Dimmed", "GitHub Light"]
        );
        assert!(names("no such theme").is_empty());

        // `light` and `dark` say which kind, whether or not the name does.
        let light = search("light");
        assert!(!light.is_empty() && light.iter().all(|theme| !theme.dark));
        assert_eq!(
            light.len(),
            all().iter().filter(|theme| !theme.dark).count()
        );
        assert!(names("light").contains(&"Catppuccin Latte"));
        let dark = search("dark");
        assert!(dark.iter().all(|theme| theme.dark));
        assert!(names("dark").contains(&"Dracula"));
        assert_eq!(names("github li"), ["GitHub Light"]);
        // The order is the table's: the default first, then dark themes, then light ones.
        let all_names = names("");
        assert_eq!(all_names[0], "Aura");
        let first_light = all().iter().position(|theme| !theme.dark).unwrap();
        assert!(
            all()[first_light..].iter().all(|theme| !theme.dark),
            "light themes come last"
        );
    }

    /// The default is the Aura the user asked for: opencode's colours.
    #[test]
    fn the_default_is_aura_as_opencode_has_it() {
        let theme = default_theme();
        assert_eq!(theme.name, "Aura");
        assert!(theme.dark);
        // opencode's aura.json: darkBg, darkBgPanel, darkBorder, darkFgMuted, darkFg, purple.
        assert_eq!(theme.ui.editor_bg, "#0f0f0f");
        assert_eq!(theme.ui.sidebar_bg, "#15141b");
        assert_eq!(theme.ui.border, "#2d2d2d");
        assert_eq!(theme.ui.muted, "#6d6d6d");
        assert_eq!(theme.ui.text_strong, "#edecee");
        assert_eq!(theme.ui.accent, "#a277ff");
        // Its syntax: keywords pink, strings mint, numbers green, comments grey.
        assert_eq!(theme.code.keyword, "#f694ff");
        assert_eq!(theme.code.string, "#61ffca");
        assert_eq!(theme.code.number, "#9dff65");
        assert_eq!(theme.code.comment, "#6d6d6d");
        // success, warning, error.
        assert_eq!(theme.ui.added, "#61ffca");
        assert_eq!(theme.ui.warning, "#ffca85");
        assert_eq!(theme.ui.error, "#ff6767");
    }
}
