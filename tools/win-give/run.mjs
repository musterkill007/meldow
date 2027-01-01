// Throwaway: windows of a real Windows desktop go to a stand-in for a Mac. It always ends with an error.
import { spawn, spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
const root = resolve(import.meta.dirname, '../..');
const parts = readFileSync(join(import.meta.dirname, 'parts.txt'), 'utf8').trim();
const env = { ...process.env, OINK_RELEASE_VERSION: '0.4.18-test', OINK_RELEASE_BUILD: '0', TRIAL_PARTS: parts };
const run = (command, args, options = {}) => spawnSync(command, args, { cwd: root, stdio: 'inherit', env, ...options });
const step = (command, args) => {
  const start = Date.now();
  const done = run(command, args);
  console.log(`=== ${command} ${args.slice(0, 6).join(' ')}: ${done.status} after ${Math.round((Date.now() - start) / 1000)} s`);
  if (done.status !== 0) process.exit(1);
};
const windows = process.platform === 'win32';
const product = ['-p', 'oink-input', '-p', 'oink-routing', '-p', 'oink-agent'];
const lint = (...more) => step('cargo', ['clippy', '--locked', '--all-targets', ...product, ...more, '--', '-D', 'warnings']);
// Only the Windows machine has something to do here.
if (!windows) process.exit(1);
// The tests of the change by themselves and before everything else, so that a mistake shows early.
const checked = parts.includes('checks');
if (checked) {
  step('cargo', ['test', '--locked', '-p', 'oink-input', '--lib', '--', 'warp_base', 'windows::hook', 'windows::cursor']);
  step('cargo', ['test', '--locked', '-p', 'oink-routing', '--lib', '--', 'window_share', 'desk_tests']);
  step('cargo', ['test', '--locked', '-p', 'oink-agent', '--lib', '--', 'viewer']);
  // Without its repair the pointer has to stick at the border.
  const hook = join(root, 'crates/oink-input/src/windows/hook.rs');
  const repaired = readFileSync(hook, 'utf8');
  const before = repaired.replace('} else if local {', '} else if false {');
  writeFileSync(hook, before);
  const stuck = run('cargo', ['test', '--locked', '-p', 'oink-input', '--lib', '--', 'the_own_mouse_goes_on_from_where_the_router']);
  console.log(`=== without the repair (taken out: ${before !== repaired}) the test at the border ends with ${stuck.status}`);
  writeFileSync(hook, repaired);
}
const shell = line => run('powershell', ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-Command', line]);
const out = mkdtempSync(join(tmpdir(), 'win-give-'));
console.log('=== the PC');
shell("(Get-CimInstance Win32_OperatingSystem) | Format-List Caption,Version; Get-CimInstance Win32_VideoController | Format-List Name,CurrentHorizontalResolution,CurrentVerticalResolution; query session");
const prepare = (...args) => step('powershell', ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', 'tools/win-give/prepare.ps1', ...args]);
// Any program will do to learn whether the driver can be installed here, before the long build.
prepare('C:\\Windows\\System32\\whoami.exe', '-First');
if (parts.includes('driver-only')) process.exit(1);
step('python', ['tools/win-give/install.py']);
step('cargo', ['build', '--locked', '-p', 'oink-winsvc', '--bin', 'meldow-service']);
// The path of a step is as fast as in a package.
const fast = ['oink-foundation', 'oink-input', 'oink-routing', 'oink-agent']
  .flatMap(name => ['--config', `profile.dev.package.${name}.opt-level=2`]);
step('cargo', ['build', '--locked', '-p', 'oink-agent', '--bin', 'meldow-agent', ...fast]);
prepare(join(root, 'target/debug/meldow-agent.exe'));
step('cargo', ['test', '--locked', '-p', 'oink-agent', '--lib', '--no-run']);

const deps = join(root, 'target/debug/deps');
const built = readdirSync(deps).filter(name => /^oink_agent-[0-9a-f]+\.exe$/.test(name))
  .map(name => join(deps, name)).sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs)[0];
const trial = join(root, 'target/debug/trial.exe');
copyFileSync(built, trial);
const installed = join(process.env.ProgramFiles, 'Meldow Test');
const agent = join(installed, 'meldow-agent.exe');
const home = join(out, 'home');
mkdirSync(home);

const shot = join(out, 'shot.ps1');
writeFileSync(shot, `
Add-Type -AssemblyName System.Windows.Forms,System.Drawing
$s=[System.Windows.Forms.SystemInformation]::VirtualScreen
$b=New-Object System.Drawing.Bitmap $s.Width,$s.Height
$g=[System.Drawing.Graphics]::FromImage($b)
$g.CopyFromScreen($s.Location,[System.Drawing.Point]::Empty,$s.Size)
$p=[System.Windows.Forms.Cursor]::Position
$pen=New-Object System.Drawing.Pen ([System.Drawing.Color]::Red),3
$g.DrawEllipse($pen,$p.X-$s.X-9,$p.Y-$s.Y-9,18,18)
$k=[Math]::Min(1.0,1500/$s.Width)
$t=New-Object System.Drawing.Bitmap $b,([int]($s.Width*$k)),([int]($s.Height*$k))
$t.Save($args[0],[System.Drawing.Imaging.ImageFormat]::Jpeg)
`);
const picture = name => {
  const file = join(out, `${name}.jpg`);
  spawnSync('powershell', ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', shot, file], { windowsHide: true });
  writeFileSync(join(out, `${name}.done`), 'done');
  if (existsSync(file)) console.log(`PICTURE ${name} ${readFileSync(file).toString('base64')}`);
};
const trialEnv = { ...env, TRIAL_AGENT: agent, TRIAL_HOME: home, TRIAL_OUT: out };
const written = join(out, 'backend.txt');
// As in the product: the service of the installation starts the backend, under the name the display driver answers to.
const backend = spawn(agent, ['--home', home, 'run'],
  { stdio: ['ignore', openSync(written, 'a'), openSync(written, 'a')], env, windowsHide: true });
let ready = false;
for (let n = 0; n < 40 && !ready; n++) {
  await new Promise(done => setTimeout(done, 1000));
  ready = spawnSync(agent, ['--home', home, 'call', 'overview'], { env: trialEnv }).status === 0;
}
console.log(`=== the backend runs: ${ready}`);
shell("Get-Process -Name 'meldow*' | Format-Table -AutoSize Id,ProcessName,SessionId");
if (!ready) picture('no-backend');
const app = spawn(trial, ['--ignored', '--nocapture', '--test-threads', '1', 'two_nodes_tests::win_give::windows_of_a_pc'],
  { env: trialEnv, stdio: 'inherit' });
let over = false;
app.on('exit', code => { over = true; console.log(`=== the trial ended with ${code}`); });
const until = Date.now() + 1_200_000;
const taken = new Set();
while (!over && Date.now() < until) {
  for (const name of readdirSync(out).filter(name => name.endsWith('.request'))) {
    if (taken.has(name)) continue;
    taken.add(name);
    picture(name.slice(0, -'.request'.length));
  }
  await new Promise(done => setTimeout(done, 50));
}
if (!over) { picture('hung'); app.kill(); }
picture('last');
spawnSync(agent, ['--home', home, 'stop'], { env: trialEnv, timeout: 30_000 });
await new Promise(done => setTimeout(done, 3000));
console.log(`=== the backend has ended: ${backend.exitCode} ${backend.signalCode}`);
backend.kill();
const list = folder => { try { return readdirSync(folder); } catch { return []; } };
const logs = folder => list(folder).flatMap(name => {
  const path = join(folder, name);
  try { return statSync(path).isDirectory() ? logs(path) : path.endsWith('.log') ? [path] : []; } catch { return []; }
});
console.log(`=== backend output\n${readFileSync(written, 'utf8').slice(-6000)}`);
for (const file of logs(home)) {
  const lines = readFileSync(file, 'utf8').split('\n').filter(line => !line.includes('window video'));
  console.log(`=== sent ${file.split('\\').pop()}\n${lines.filter(line => /independent window sent|window drag|dragged/.test(line)).join('\n')}`);
  const told = lines.filter(line => !/update command rejected|launch server verified|trial steps at=/.test(line));
  const count = what => lines.filter(line => line.includes(what)).length;
  const steps = lines.flatMap(line => (/trial steps at=\d+ (.*)/.exec(line)?.[1] ?? '').trim().split(' ').filter(Boolean))
    .map(row => row.split(':').map(Number));
  console.log(`=== in ${file.split('\\').pop()}: ${count('kind: Hide')} times the pointer was to be hidden, ${count('ordinary cursor park failed')} times that failed; own steps while the pointer was where a viewer had put it: ${steps.length}, with an older place read back: ${steps.filter(row => row[2] !== 0).length}`);
  // Each step has its record here, the rest of the log only its end.
  console.log(`=== steps\n${lines.filter(line => line.includes('trial steps at=')).join('\n')}`);
  console.log(`=== log ${file.split('\\').pop()}\n${told.join('\n').slice(-1_500_000)}`);
}
if (checked) {
  // The trial itself is not linted.
  run('git', ['checkout', '--', 'crates']);
  rmSync(join(root, 'crates/oink-agent/src/two_nodes_tests/win_give.rs'), { force: true });
  lint('-p', 'oink-video');
}
process.exit(1);
