// Local development only. These ad hoc ZIPs never enter the release workflow.
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import assert from 'node:assert/strict';

process.chdir(fileURLToPath(new URL('..',import.meta.url)));
assert.equal(process.platform,'darwin','Run on a Mac with both Apple Rust targets');
assert(!process.env.FERROCODE_EDITOR_ORIGIN, 'A local preview requires the development helper');
const run = (cmd,...args) => execFileSync(cmd,args,{stdio:'inherit'});
const config = JSON.parse(readFileSync('desktop/tauri.conf.json','utf8'));
const targets = [['aarch64','arm64'],['x86_64','x64']];
const triple = arch => arch + '-apple-darwin';
const output = resolve('target/editor-preview');
const assets = [];
const protocol = Number(readFileSync('core/src/protocol.rs','utf8').match(/PROTOCOL_VERSION: u32 = (\d+);/)[1]);
run(process.execPath,'desktop/build-sidecar.js',...targets.map(([arch])=>triple(arch)));
run('trunk','build','--release','--locked','--dist',output);
mkdirSync(join(output,'installers'),{recursive:true});

for (const [rust,arch] of targets) {
  const target = triple(rust);
  const host = arch === process.arch;
  const build = ['build','--release','--locked','--manifest-path','desktop/Cargo.toml'];
  if (!host) build.push('--target',target);
  run('cargo',...build);
  const scratch = mkdtempSync(join(tmpdir(),'ferrocode-preview-'));
  try {
    const app = join(scratch,config.productName + '.app');
    const mac = join(app,'Contents/MacOS');
    const resources = join(app,'Contents/Resources');
    const plist = join(app,'Contents/Info.plist');
    const exe = 'ferrocode-desktop';
    mkdirSync(mac,{recursive:true});
    mkdirSync(resources,{recursive:true});
    copyFileSync('desktop/icons/icon.icns',join(resources,'icon.icns'));
    copyFileSync(join('desktop/target',host ? '' : target,'release',exe),join(mac,exe));
    copyFileSync('desktop/binaries/ferrocoded-' + target,join(mac,'ferrocoded'));
    const metadata = {
      CFBundleIdentifier:config.identifier, CFBundleDisplayName:config.productName,
      CFBundleName:config.productName, CFBundleExecutable:exe, CFBundleIconFile:'icon.icns',
      CFBundleVersion:config.version, CFBundleShortVersionString:config.version,
      CFBundlePackageType:'APPL', CFBundleInfoDictionaryVersion:'6.0', NSHighResolutionCapable:true,
      CFBundleURLTypes:[{CFBundleURLName:config.identifier,CFBundleTypeRole:'Editor',
        CFBundleURLSchemes:config.plugins['deep-link'].desktop.schemes}],
    };
    execFileSync('plutil',['-convert','xml1','-o',plist,'-'],{input:JSON.stringify(metadata)});
    run('codesign','--force','--sign','-',join(mac,'ferrocoded'));
    run('codesign','--force','--sign','-',app);
    const name = 'Ferrocode-preview-' + arch + '.zip';
    const file = join(output,'installers',name);
    run('ditto','-c','-k','--keepParent',app,file);
    const extracted = join(scratch,'check');
    run('ditto','-x','-k',file,extracted);
    const check = join(extracted,config.productName + '.app');
    run('codesign','--verify','--deep','--strict',check);
    for (const binary of [exe,'ferrocoded']) {
      run('lipo',join(check,'Contents/MacOS',binary),'-verify_arch',rust === 'aarch64' ? 'arm64' : rust);
    }
    const scheme = execFileSync('plutil',['-extract','CFBundleURLTypes.0.CFBundleURLSchemes.0',
      'raw',join(check,'Contents/Info.plist')],{encoding:'utf8'}).trim();
    assert.equal(scheme,'ferrocode');
    const data = readFileSync(file);
    const sha256 = createHash('sha256').update(data).digest('hex');
    assets.push({os:'macos',arch,name,url:'/installers/'+name,size:data.length,sha256});
    console.log(sha256,file);
  } finally {
    rmSync(scratch,{recursive:true,force:true});
  }
}
writeFileSync(join(output,'release.json'),JSON.stringify({preview:true,protocol,version:config.version,assets},null,2)+'\n');
console.log('Local developer build ready. Run node e2e/serve-local.js --preview');
