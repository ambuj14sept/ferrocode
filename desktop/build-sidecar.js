// Copies the helper's release build in beside the launcher, under the name
// Tauri's sidecar mechanism expects: ferrocoded-<target triple>.
//
//   node build-sidecar.js [triple ...]
//
// With no arguments, for this machine. The helper is built from the
// repository's own crate, so what is bundled is exactly what the
// repository builds.

const { execFileSync } = require('child_process');
const fs = require('fs');
const path = require('path');

const root = path.join(__dirname, '..');
const host = execFileSync('rustc', ['-vV'], { encoding: 'utf8' })
  .match(/host: (\S+)/)[1];
const triples = process.argv.length > 2 ? process.argv.slice(2) : [host];

for (const triple of triples) {
  const windows = triple.includes('windows');
  const name = windows ? 'ferrocoded.exe' : 'ferrocoded';
  execFileSync(
    'cargo',
    ['build', '--release', '--locked', '-p', 'ferrocode-helper', '--target', triple],
    { cwd: root, stdio: 'inherit' },
  );
  const into = path.join(__dirname, 'binaries');
  fs.mkdirSync(into, { recursive: true });
  const from = path.join(root, 'target', triple, 'release', name);
  const to = path.join(into, 'ferrocoded-' + triple + (windows ? '.exe' : ''));
  fs.copyFileSync(from, to);
  console.log(`binaries/ferrocoded-${triple} is ready`);
}
