// Throwaway: an ordinary first hour beside the saved trial of this system, and at the end what has crashed. When a
// step goes wrong, the version from before tries it too. The words after it say what it does, start.mjs calls it.
import { spawn, spawnSync } from 'node:child_process';
import { copyFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, readdirSync, realpathSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

const mac = process.platform === 'darwin';
const root = resolve(import.meta.dirname, '../..');
const what = process.argv.slice(2);
const env = { ...process.env, OINK_RELEASE_VERSION: '0.4.18-test', OINK_RELEASE_BUILD: mac ? '99' : '0', CARGO_TARGET_DIR: join(root, 'target') };
const python = mac ? 'python3' : 'python';
const saved = mac ? 'mac-give' : 'win-give';
const features = mac ? ['--features', 'oink-video/test-support'] : [];
const BEFORE = 'faa4811e4d8c890f3f8551f48b49af8e5f5644df';
const start = Number(process.env.HOUR_SINCE ?? Date.now());
const seconds = from => Math.round((Date.now() - from) / 1000);
const rest = ms => new Promise(done => setTimeout(done, ms));
const found = (name, facts) => console.log(JSON.stringify({ what: name, found: facts }));
const run = (command, args, options = {}) => spawnSync(command, args, { cwd: root, stdio: 'inherit', env, ...options });
const step = (cwd, command, ...args) => {
  const from = Date.now();
  const done = run(command, args, { cwd });
  console.log(`=== ${command} ${args.join(' ')}: ${done.status} after ${seconds(from)} s, ${seconds(start)} s in all`);
  return done.status === 0;
};
const sh = line => run('/bin/sh', ['-c', line]);
const shell = line => run('powershell', ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-Command', line]);
const list = folder => { try { return readdirSync(folder); } catch { return []; } };
const logs = folder => list(folder).flatMap(name => {
  const path = join(folder, name);
  // A link of the browser can point nowhere by now.
  try { return statSync(path).isDirectory() ? logs(path) : /^oink.*\.log$/.test(name) ? [path] : []; } catch { return []; }
});

if (what.includes('check')) {
  const installed = [
    ['tools/win-give/install.py'], ['tools/mac-give/install.py', '--check'],
    ['tools/hour/install.py', 'win'], ['tools/hour/install.py', 'mac', '--check'],
  ].every(args => step(root, python, ...args));
  const right = installed && step(root, 'cargo', 'check', '--locked', '-p', 'oink-agent', '--tests', '--features', 'oink-video/test-support');
  run('git', ['checkout', '-q', '--', 'crates']);
  run('git', ['clean', '-fdq', 'crates']);
  process.exit(right ? 0 : 1);
}

// What a person would grant in System Settings.
const grant = known => {
  const programs = [...new Set(known.flatMap(path => [path, realpathSync(path)]))];
  const approvals = join(homedir(), 'Library/Group Containers/group.com.apple.replayd/ScreenCaptureApprovals.plist');
  for (const program of programs) {
    for (const service of ['Accessibility', 'ScreenCapture', 'PostEvent', 'ListenEvent']) {
      sh(`sudo sqlite3 "/Library/Application Support/com.apple.TCC/TCC.db" "insert or replace into access (service, client, client_type, auth_value, auth_reason, auth_version) values ('kTCCService${service}', '${program}', 1, 2, 4, 1)"`);
    }
    sh(`defaults write '${approvals}' '${program}' -date '3024-09-21 12:40:36 +0000'`);
  }
};

const SHOT = `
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
`;

/** Says how many steps went wrong, or -1 when it did not get to its end. */
const hour = async (folder, version) => {
  console.log(`\n=== FIRST HOUR, ${version}`);
  // The windows of another trial are gone first, and so are its documents, or TextEdit brings them back.
  if (mac) {
    sh("killall TextEdit 'Google Chrome' Safari Stage 2>/dev/null; sleep 2; killall -9 TextEdit 2>/dev/null; defaults write com.apple.TextEdit ApplePersistenceIgnoreState -bool true");
    sh('defaults write com.apple.WindowManager GloballyEnabled -bool false; killall WindowManager; sleep 4');
  } else for (const program of ['notepad.exe', 'msedge.exe', 'mspaint.exe', 'wordpad.exe']) spawnSync('taskkill', ['/F', '/IM', program]);
  const others = list(tmpdir()).filter(name => /^(win-give|mac-give|hour-(new|before))-/.test(name)).map(name => join(tmpdir(), name));
  for (const other of others) for (const name of ['documents', 'home/documents']) try { rmSync(join(other, name), { recursive: true, force: true }); } catch {}
  if (!step(folder, python, 'tools/hour/install.py', mac ? 'mac' : 'win')) return -1;
  if (!step(folder, 'cargo', 'test', '--locked', '-p', 'oink-agent', '--lib', '--no-run', ...features)) return -1;
  // Windows gives a short form of this path, which its programs do not take. A Mac knows the programs by it.
  const made = mkdtempSync(join(tmpdir(), `hour-${version}-`));
  const out = mac ? made : realpathSync(made);
  const home = join(out, 'home');
  mkdirSync(home);
  const deps = join(root, 'target/debug/deps');
  const built = list(deps).filter(name => (mac ? /^oink_agent-[0-9a-f]+$/ : /^oink_agent-[0-9a-f]+\.exe$/).test(name))
    .map(name => join(deps, name)).sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs)[0];
  // A Mac knows the programs of the saved trial by their place, so these take the same one.
  const place = mac ? others.find(other => other.includes('mac-give-')) ?? out : out;
  const trial = mac ? join(place, 'trial') : join(root, `target/debug/first-hour-${version}.exe`);
  const agent = mac ? join(place, 'meldow-agent') : join(process.env.ProgramFiles, 'Meldow Test', 'meldow-agent.exe');
  // A new file each time: the system remembers the signature of the old one.
  const put = (from, to) => { rmSync(to, { force: true }); copyFileSync(from, to); };
  put(built, trial);
  const [look, ask, mode] = ['look', 'ask', 'mode'].map(name => join(place, name));
  if (mac) {
    for (const tool of [look, ask, mode]) rmSync(tool, { force: true });
    put(join(root, 'target/debug/meldow-agent'), agent); put(join(root, 'target/debug/meldow-backend'), `${agent}-app`); // the one the app starts
    const clang = (file, tool) => step(folder, 'clang', '-fobjc-arc', '-Wall', '-framework', 'Cocoa', file, '-o', tool);
    if (!clang('tools/mac-give/look.m', look) || !clang('tools/hour/hour.m', ask)) return -1;
    if (!step(folder, 'swiftc', '-O', 'tools/mac-give/mode.swift', '-o', mode)) return -1;
    for (const setting of [
      'com.apple.TextEdit RichText -int 0', 'com.apple.TextEdit NSShowAppCentricOpenPanelInsteadOfUntitledFile -bool false',
      'com.apple.TextEdit NSQuitAlwaysKeepsWindows -bool false', '-g NSAutomaticSpellingCorrectionEnabled -bool false',
      '-g NSAutomaticCapitalizationEnabled -bool false', '-g NSAutomaticInlinePredictionEnabled -bool false',
    ]) sh(`defaults write ${setting}`);
    sh(`'${mode}' 1920 1080`);
    grant([agent, `${agent}-app`, trial, look, ask]);
  }
  const written = join(out, 'backend.txt');
  const backend = spawn(mac ? `${agent}-app` : agent, mac ? [] : ['--home', home, 'run'], { stdio: ['ignore', openSync(written, 'a'), openSync(written, 'a')], env: { ...env, MELDOW_HOME: home }, windowsHide: true });
  const trialEnv = {
    ...env, TRIAL_AGENT: agent, TRIAL_HOME: home, TRIAL_OUT: out, TRIAL_MODE: mode, TRIAL_LOOK: look, TRIAL_ASK: ask, TRIAL_PLAYS: mac ? 'windows' : 'macos',
  };
  let ready = false;
  for (let n = 0; n < 40 && !ready; n++) {
    await rest(1000);
    ready = spawnSync(agent, ['--home', home, 'call', 'overview'], { env: trialEnv }).status === 0;
  }
  console.log(`=== the backend runs: ${ready}`);
  const shot = join(out, 'shot.ps1');
  writeFileSync(shot, SHOT);
  const picture = name => {
    const file = join(out, `${name}.jpg`);
    spawnSync('powershell', ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', shot, file], { windowsHide: true });
    writeFileSync(join(out, `${name}.done`), 'done');
    if (existsSync(file)) console.log(`PICTURE ${name} ${readFileSync(file).toString('base64')}`);
  };
  const test = `two_nodes_tests::${mac ? 'mac' : 'win'}_hour::first_hour`;
  const app = spawn(trial, ['--ignored', '--nocapture', '--test-threads', '1', test], { env: trialEnv, stdio: ['ignore', 'pipe', 'inherit'] });
  let said = '';
  app.stdout.on('data', part => { said += part; process.stdout.write(part); });
  let over = false;
  // The programs that it has opened keep its output open. So its end counts, and a moment for the last lines.
  app.on('exit', (code, signal) => { console.log(`=== the first hour ended with ${code} ${signal ?? ''}`); setTimeout(() => { over = true; }, 1000); });
  const taken = new Set();
  const until = Date.now() + 720_000;
  while (!over && Date.now() < until) {
    if (!mac) for (const name of list(out).filter(name => name.endsWith('.request') && !taken.has(name))) {
      taken.add(name);
      picture(name.slice(0, -'.request'.length));
    }
    await rest(50);
  }
  if (!over) { if (!mac) picture('hour-hung'); app.kill('SIGKILL'); }
  if (mac) backend.kill('SIGTERM');
  else spawnSync(agent, ['--home', home, 'stop'], { env: trialEnv, timeout: 30_000 });
  await rest(3000);
  if (!mac) backend.kill();
  console.log(`=== backend output\n${readFileSync(written, 'utf8').slice(-4000)}`);
  for (const file of logs(home)) {
    const lines = readFileSync(file, 'utf8').split('\n').filter(line => !/window video|update command rejected|launch server verified/.test(line));
    console.log(`=== log ${version} ${file.split(/[\\/]/).pop()}\n${lines.join('\n').slice(-120_000)}`);
  }
  const results = said.split('\n').filter(line => line.startsWith('{"found":') || line.startsWith('{"what":'))
    .map(line => { try { return JSON.parse(line); } catch { return {}; } }).filter(line => line.what?.startsWith('hour: '));
  const wrong = results.filter(line => line.found.right !== true);
  found(`first hour, ${version}`, { right: wrong.length === 0, steps: results.length, wrong: wrong.map(line => `${line.what} (round ${line.found.round ?? '-'})`) });
  return results.some(line => line.what === 'hour: the end') ? wrong.length : -1;
};

/** The same steps with the version that the person has tried last. */
const before = async () => {
  const folder = resolve(root, '../before');
  run('git', ['fetch', '-q', '--depth', '1', 'origin', BEFORE]);
  if (!step(root, 'git', 'worktree', 'add', '--detach', folder, 'FETCH_HEAD')) return;
  for (const tool of ['hour', saved]) cpSync(join(root, 'tools', tool), join(folder, 'tools', tool), { recursive: true });
  if (!step(folder, python, `tools/${saved}/install.py`)) return;
  if (!mac && !step(folder, 'cargo', 'build', '--locked', '-p', 'oink-winsvc', '--bin', 'meldow-service')) return;
  if (!step(folder, 'cargo', 'build', '--locked', '-p', 'oink-agent', '--bin', 'meldow-agent', ...(mac ? ['--bin', 'meldow-backend'] : []), ...features)) return;
  if (!mac) shell(`
    $dir = Join-Path $env:ProgramFiles 'Meldow Test'
    Stop-Service MeldowTestInput -Force; Start-Sleep 2
    Get-Process -Name 'meldow*' -ErrorAction SilentlyContinue | Stop-Process -Force; Start-Sleep 1
    foreach ($name in 'meldow-agent.exe', 'meldow.exe') { Copy-Item target\\debug\\meldow-agent.exe (Join-Path $dir $name) -Force }
    Copy-Item target\\debug\\meldow-service.exe $dir -Force
    Start-Service MeldowTestInput; Start-Sleep 2
    Write-Host "the version from before is in place, service: $((Get-Service MeldowTestInput).Status)"`);
  await hour(folder, 'before');
};

// Without the saved trial there is nothing yet.
if (!existsSync(join(root, `crates/oink-agent/src/two_nodes_tests/${saved.replace('-', '_')}.rs`))) {
  step(root, python, `tools/${saved}/install.py`);
  if (mac) sh("sudo xattr -dr com.apple.quarantine '/Applications/Google Chrome.app'");
  if (!step(root, 'cargo', 'build', '--locked', '-p', 'oink-agent', '--bin', 'meldow-agent', ...(mac ? ['--bin', 'meldow-backend'] : []), ...features)) process.exit(1);
}
if (what.includes('hour')) {
  const wrong = await hour(root, 'new');
  if (wrong !== 0 && what.includes('before')) await before();
}
/** The test with the random person has to fail when one of these lines of the product is broken. */
const breaks = () => {
  const file = join(root, 'crates/oink-routing/src/router/window_share.rs');
  const whole = readFileSync(file, 'utf8');
  for (const [name, old, other] of [
    ['nothing', '', ''],
    ['keys follow the pointer, not the focus', 'Some(_) => owed || (!elsewhere && (local || origin == v.peer)),', 'Some(_) => owed || v.active,'],
    ['keys stay down when the picture goes', 'self.release_key_ref(key);', 'let _ = key;'],
    ['a modifier that the picture lets go counts as a tap', 'self.mask_lone_modifiers();', ''],
    ['the picture takes clicks through a window that covers it', 'let inside = !viewer.surface.covered', 'let inside = true'],
  ]) {
    if (old && whole.split(old).length !== 2) { found(`break: ${name}`, { right: false, said: 'the line is not there' }); continue; }
    writeFileSync(file, old ? whole.replace(old, other) : whole);
    const from = Date.now();
    const done = spawnSync('cargo', ['test', '--locked', '-p', 'oink-routing', '--lib', '--', 'desk_tests::everyday'], { cwd: root, env, encoding: 'utf8', maxBuffer: 1 << 28 });
    const failed = [...done.stdout.matchAll(/^test (\S+) \.\.\. FAILED/gm)].map(match => match[1].split('::').pop());
    const ran = /^running [1-9]/m.test(done.stdout);
    found(`break: ${name}`, { right: ran && (failed.length > 0) === Boolean(old), ran, failed, seconds: seconds(from) });
    if (!ran) console.log(done.stderr.slice(-3000));
    const says = done.stdout.split('\n').filter(line => /seed|panicked/.test(line)).slice(0, 6);
    if (says.length) console.log(`   ${says.join('\n   ').slice(0, 2500)}`);
  }
  writeFileSync(file, whole);
};

if (what.includes('desk')) step(root, 'cargo', 'test', '--locked', '-p', 'oink-routing', '--lib', '--', 'desk_tests');
if (what.includes('breaks') && !mac) breaks();

console.log('\n=== PANICS AND CRASH REPORTS');
await rest(8000);
const homes = list(tmpdir()).filter(name => /^(win-give|mac-give|hour-(new|before))-/.test(name)).map(name => join(tmpdir(), name));
const files = homes.flatMap(logs);
let panics = 0;
for (const file of files) for (const line of readFileSync(file, 'utf8').split('\n')) {
  if (!line.includes('oink_panic')) continue;
  panics++;
  console.log(`   ${file.split(/[\\/]/).slice(-3).join('/')}: ${line.slice(0, 900)}`);
}
found('oink_panic lines', { right: panics === 0, lines: panics, logs: files.length });
if (mac) {
  const reports = ['/Library/Logs/DiagnosticReports', join(homedir(), 'Library/Logs/DiagnosticReports')]
    .flatMap(folder => list(folder).filter(name => name.endsWith('.ips')).map(name => join(folder, name)))
    .filter(path => statSync(path).mtimeMs > start);
  for (const path of reports) {
    let facts;
    try {
      const body = JSON.parse(readFileSync(path, 'utf8').split('\n').slice(1).join('\n'));
      const frames = body.threads?.[body.faultingThread]?.frames ?? [];
      facts = {
        right: false, process: body.procName, exception: body.exception, termination: body.termination, says: body.asi,
        frames: frames.slice(0, 25).map(frame => `${body.usedImages?.[frame.imageIndex]?.name ?? '?'} ${frame.symbol ?? frame.imageOffset}`),
      };
    } catch (error) { facts = { right: false, unread: `${error}` }; }
    found(`crash report ${path.split('/').pop()}`, facts);
  }
  found('crash reports', { right: reports.length === 0, count: reports.length });
} else {
  shell(`
    $since = (Get-Date).AddSeconds(-${seconds(start)})
    $all = @(Get-WinEvent -FilterHashtable @{LogName='Application'; Id=1000,1002; StartTime=$since} -ErrorAction SilentlyContinue |
      Where-Object { $_.ProviderName -in 'Application Error', 'Application Hang' })
    foreach ($e in $all) { Write-Host "   $($e.TimeCreated) $($e.ProviderName): $($e.Message -replace '\\s+', ' ')" }
    Write-Host ('{"what":"crashes and hangs in the event log","found":{"right":' + "$($all.Count -eq 0)".ToLower() + ',"count":' + $all.Count + '}}')`);
}
process.exit(1);
