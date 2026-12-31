// On disposable hosted runners only, check the installed URI handler before
// handing the installed sidecar to browser tests with disposable data dirs.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {appendFileSync, readFileSync, realpathSync} from 'node:fs';
import {basename, join} from 'node:path';
import {setTimeout as sleep} from 'node:timers/promises';
import {pathToFileURL} from 'node:url';
import {createServer} from 'node:net';

const windows = process.platform === 'win32';
const mac = process.platform === 'darwin';
const launch = 'ferrocode://open';
const exec = (exe,args) => execFileSync(exe,args,{
  encoding:'utf8', timeout:20000, stdio:['ignore','pipe','inherit'],
}).trim();
const launchWith = (exe,args) => execFileSync(exe,args,{
  timeout:20000, stdio:'inherit',
});

export function inspectHelper(path) {
  const file = realpathSync(path);
  assert.equal(basename(file), windows ? 'ferrocoded.exe' : 'ferrocoded');
  assert(!/[\r\n]/.test(file));
  const usage = exec(file,['--help']);
  for (const command of ['ferrocoded serve','--standard-folders','ferro store']) {
    assert(usage.includes(command),'Missing command ' + command);
  }
  return file;
}

function openApp() {
  if (windows) launchWith('powershell.exe',['-NoProfile','-NonInteractive','-Command',[
    "$ErrorActionPreference = 'Stop'",
    "$start = New-Object System.Diagnostics.ProcessStartInfo",
    "$start.UseShellExecute = $true",
    "$start.FileName = '" + launch + "'",
    "$start.WorkingDirectory = $env:INSTALLED_BIN",
    "$app = [System.Diagnostics.Process]::Start($start)",
    "if ($app) { Write-Host 'URI launcher PID' $app.Id; if ($app.WaitForExit(1200)) { Write-Host 'URI launcher exited' $app.ExitCode; if ($app.ExitCode -ne 0) { throw 'URI launcher failed' } } }",
  ].join('; ')]);
  else if (mac) launchWith('/usr/bin/open',[launch]);
  else launchWith('gio',['open',launch]);
}

function helperPids() {
  if (windows) {
    return exec('powershell.exe',['-NoProfile','-NonInteractive','-Command',
      'Get-Process -Name ferrocoded -ErrorAction SilentlyContinue | ForEach-Object { $_.Id }; exit 0'])
      .split(/\s+/).filter(Boolean);
  }
  return exec('ps',['-axo','pid=,comm=']).split('\n').flatMap(line => {
    const fields = line.trim().match(/^(\d+)\s+(.+)$/);
    return fields && basename(fields[2]) === 'ferrocoded' ? [fields[1]] : [];
  });
}

async function ready() {
  try {
    const response = await fetch('http://127.0.0.1:7717/', {
      redirect:'error',signal:AbortSignal.timeout(1000),
    });
    return response.ok && (await response.text()) === 'ferrocode helper\n';
  } catch { return false; }
}

async function checkLaunch() {
  // Refuse to interfere with an existing server or desktop session.
  assert.deepEqual(helperPids(),[]);
  await new Promise((resolve,reject)=>{
    const probe = createServer().once('error',reject);
    probe.listen(7717,'127.0.0.1',()=>probe.close(resolve));
  });
  openApp();
  const deadline = Date.now() + 45000;
  while (!await ready()) {
    if (Date.now() >= deadline) {
      if (windows) {
        launchWith('powershell.exe',['-NoProfile','-NonInteractive','-Command',
          "Get-Process -Name ferrocode-desktop,ferrocoded,msedgewebview2 -ErrorAction SilentlyContinue | Select-Object Name,Id,Responding; exit 0"]);
      }
      assert.fail('Installed URI handler never started the helper on 127.0.0.1:7717');
    }
    await sleep(400);
  }
  const first = helperPids();
  assert.equal(first.length,1);
  openApp();
  await sleep(3000);
  assert(await ready(), 'Helper stopped after second launch');
  assert.deepEqual(helperPids(),first,'Second launch must reuse the same helper');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  assert.equal(process.env.GITHUB_ACTIONS,'true');
  assert.equal(process.env.CHECK_RUNNER,'github-hosted');
  const file = inspectHelper(join(process.env.INSTALLED_BIN,windows ? 'ferrocoded.exe' : 'ferrocoded'));
  const digest = createHash('sha256').update(readFileSync(process.env.INSTALLER_FILE)).digest('hex');
  console.log('Installer SHA-256',digest);
  await checkLaunch();
  console.log('Two launches reached a single installed helper on',process.platform,process.arch);
  appendFileSync(process.env.GITHUB_ENV,'HELPER_BIN=' + file + '\n');
  appendFileSync(process.env.GITHUB_STEP_SUMMARY,
    'Installed ' + basename(process.env.INSTALLER_FILE) + ' on ' + process.env.ImageOS +
    ' (' + process.arch + '). Two launches kept the same helper. SHA-256 ' + digest + '\n');
}
