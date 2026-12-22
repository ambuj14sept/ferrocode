// The built-in colour themes, read out of the Rust source
// (core/src/theme/builtin.rs), so that the browser tests compare what is on
// the page with the table itself rather than with a copy of it.

const fs = require('fs');
const path = require('path');

const FILE = path.join(__dirname, '..', 'core', 'src', 'theme', 'builtin.rs');

/** The `name: "value"` fields in a piece of Rust source. */
function fields(text) {
  const out = {};
  for (const match of text.matchAll(/\b(\w+): "((?:[^"\\]|\\.)*)"/g)) {
    out[match[1]] = match[2].replace(/\\(.)/g, '$1');
  }
  return out;
}

/**
 * Every theme, in the table's order:
 * `{ id, name, source, dark, ui: {…}, code: {…}, brackets: [3], ansi: [16] }`,
 * with the field names of `Ui` and `Code` in core/src/theme.rs.
 */
function readThemes() {
  const source = fs.readFileSync(FILE, 'utf8');
  const themes = [];
  for (const block of source.split(/\n {4}Theme \{\n/).slice(1)) {
    const part = (pattern, what) => {
      const match = pattern.exec(block);
      if (!match) throw new Error(`a theme in ${FILE} has no ${what}`);
      return match[1];
    };
    const head = fields(block.slice(0, block.indexOf('ui: Ui {')));
    const theme = {
      id: head.id,
      name: head.name,
      source: head.source,
      dark: /\bdark: true\b/.test(block),
      ui: fields(part(/ui: Ui \{([^}]*)\}/, 'interface colours')),
      code: fields(part(/code: Code \{([^}]*)\}/, 'code colours')),
      brackets: part(/brackets: \[([^\]]*)\]/, 'bracket colours').match(/#[0-9a-f]{6,8}/g),
      ansi: part(/ansi: \[([^\]]*)\]/, 'terminal colours').match(/#[0-9a-f]{6,8}/g),
    };
    if (!theme.id || !theme.name || theme.ansi.length !== 16 || !theme.ui.editor_bg || !theme.code.keyword) {
      throw new Error(`could not read the theme "${theme.id}" from ${FILE}`);
    }
    themes.push(theme);
  }
  if (themes.length < 2) throw new Error(`found ${themes.length} themes in ${FILE}`);
  return themes;
}

/** `#rrggbb` the way a browser reports a computed colour. */
function rgb(hex) {
  const n = parseInt(hex.slice(1, 7), 16);
  return `rgb(${n >> 16}, ${(n >> 8) & 255}, ${n & 255})`;
}

/**
 * Whether a computed colour (`rgb(…)` or `rgba(…)`) is the table's `#rrggbb`
 * or `#rrggbbaa`. Browsers round the alpha they report, so it may differ by
 * a hundredth.
 */
function sameColor(computed, hex) {
  const match = /^rgba?\((\d+), (\d+), (\d+)(?:, ([\d.]+))?\)$/.exec(computed || '');
  if (!match) return false;
  const n = parseInt(hex.slice(1, 7), 16);
  const alpha = hex.length === 9 ? parseInt(hex.slice(7, 9), 16) / 255 : 1;
  return (
    Number(match[1]) === n >> 16 &&
    Number(match[2]) === ((n >> 8) & 255) &&
    Number(match[3]) === (n & 255) &&
    Math.abs((match[4] === undefined ? 1 : Number(match[4])) - alpha) <= 0.011
  );
}

module.exports = { readThemes, rgb, sameColor };
