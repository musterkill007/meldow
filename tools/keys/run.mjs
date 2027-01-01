// Throwaway: the keyboard of a PC that a test plays, with windows of a real Mac desktop. It always ends with an error.
import { spawn, spawnSync } from 'node:child_process';
import { copyFileSync, mkdirSync, mkdtempSync, openSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
if (process.platform !== 'darwin') process.exit(1);
const root = resolve(import.meta.dirname, '../..');
const env = { ...process.env, OINK_RELEASE_VERSION: '0.4.18-test', OINK_RELEASE_BUILD: '99' };
const run = (command, args, options = {}) => spawnSync(command, args, { cwd: root, stdio: 'inherit', env, ...options });
const step = (command, args) => {
  const start = Date.now();
  const done = run(command, args);
  console.log(`=== ${command} ${args.join(' ')}: ${done.status} after ${Math.round((Date.now() - start) / 1000)} s`);
  if (done.status !== 0) process.exit(1);
};
const sh = line => run('/bin/sh', ['-c', line]);
const out = mkdtempSync(join(tmpdir(), 'keys-'));
const look = join(out, 'look');
const mode = join(out, 'mode');
// An application needs an identifier: Meldow shows the panel of no other program in the picture of a window.
const bundle = (name, flags = []) => {
  const app = join(out, `${name}.app`);
  const program = join(app, 'Contents/MacOS', name);
  mkdirSync(join(app, 'Contents/MacOS'), { recursive: true });
  writeFileSync(join(app, 'Contents/Info.plist'), `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleExecutable</key><string>${name}</string><key>CFBundleIdentifier</key><string>trial.${name.toLowerCase()}</string>
<key>CFBundleName</key><string>${name}</string><key>CFBundlePackageType</key><string>APPL</string>
<key>NSHighResolutionCapable</key><true/></dict></plist>`);
  step('clang', ['-fobjc-arc', '-Wall', ...flags, '-framework', 'Cocoa', `tools/keys/${name.toLowerCase()}.m`, '-o', program]);
  return [app, program];
};
// The quick parts first: a mistake in them shows before the long builds.
step('clang', ['-fobjc-arc', '-Wall', '-framework', 'Cocoa', 'tools/keys/look.m', '-o', look]);
const [, ear] = bundle('Ear');
const [fixed] = bundle('Fixed', ['-Wno-deprecated-declarations']);
step('swiftc', ['-O', 'tools/keys/mode.swift', '-o', mode]);
sh(`'${mode}' 1920 1080`);
step('python3', ['tools/keys/install.py']);
step('cargo', ['test', '--locked', '-p', 'oink-agent', '--lib', '--no-run', '--features', 'oink-video/test-support']);
step('cargo', ['build', '--locked', '-p', 'oink-agent', '--bin', 'meldow-agent', '--bin', 'meldow-backend', '--features', 'oink-video/test-support']);

const deps = join(root, 'target/debug/deps');
const built = readdirSync(deps).filter(name => /^oink_agent-[0-9a-f]+$/.test(name))
  .map(name => join(deps, name)).sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs)[0];
const trial = join(out, 'trial');
const agent = join(out, 'meldow-agent');
copyFileSync(built, trial);
copyFileSync(join(root, 'target/debug/meldow-agent'), agent); copyFileSync(join(root, 'target/debug/meldow-backend'), `${agent}-app`); // the one the app starts
const home = join(out, 'home');
mkdirSync(home);
console.log('=== the Mac');
sh('sw_vers; system_profiler SPDisplaysDataType | sed -n 1,30p; sysctl -n machdep.cpu.brand_string hw.ncpu');
for (const setting of [
  'com.apple.TextEdit RichText -int 0', 'com.apple.TextEdit NSShowAppCentricOpenPanelInsteadOfUntitledFile -bool false',
  'com.apple.TextEdit NSQuitAlwaysKeepsWindows -bool false', '-g NSAutomaticSpellingCorrectionEnabled -bool false',
  '-g NSAutomaticCapitalizationEnabled -bool false', '-g NSAutomaticInlinePredictionEnabled -bool false',
]) sh(`defaults write ${setting}`);
// The programs get what a person would grant in System Settings.
const approvals = join(homedir(), 'Library/Group Containers/group.com.apple.replayd/ScreenCaptureApprovals.plist');
for (const [program, type] of [[agent, 1], [`${agent}-app`, 1], [trial, 1], [look, 1], [ear, 1], ['trial.ear', 0]]) {
  for (const service of ['Accessibility', 'ScreenCapture', 'PostEvent', 'ListenEvent']) {
    sh(`sudo sqlite3 "/Library/Application Support/com.apple.TCC/TCC.db" "insert or replace into access (service, client, client_type, auth_value, auth_reason, auth_version) values ('kTCCService${service}', '${program}', ${type}, 2, 4, 1)"`);
  }
  sh(`defaults write '${approvals}' '${program}' -date '3024-09-21 12:40:36 +0000'`);
}
const written = join(out, 'backend.txt');
const backend = spawn(`${agent}-app`, [], { stdio: ['ignore', openSync(written, 'a'), openSync(written, 'a')], env: { ...env, MELDOW_HOME: home } });
const trialEnv = {
  ...env, TRIAL_AGENT: agent, TRIAL_HOME: home, TRIAL_MODE: mode, TRIAL_LOOK: look, TRIAL_EAR: ear, TRIAL_FIXED: fixed, TRIAL_PLAYS_WINDOWS: '1',
};
let ready = false;
for (let n = 0; n < 30 && !ready; n++) {
  await new Promise(done => setTimeout(done, 1000));
  ready = spawnSync(agent, ['--home', home, 'call', 'overview'], { env: trialEnv }).status === 0;
}
console.log(`=== the backend runs: ${ready}`);
const done = run(trial, ['--ignored', '--nocapture', '--test-threads', '1', 'two_nodes_tests::mac_give::windows_of_a_mac_go_away'],
  { env: trialEnv, timeout: 900_000 });
console.log(`=== the trial ended with ${done.status} ${done.signal ?? ''}`);
sh('killall Fixed TextEdit; ls -t ~/Library/Logs/DiagnosticReports 2>/dev/null | head -5');
backend.kill('SIGTERM');
await new Promise(done => setTimeout(done, 2000));
const list = folder => { try { return readdirSync(folder); } catch { return []; } };
const logs = folder => list(folder).flatMap(name => {
  const path = join(folder, name);
  try { return statSync(path).isDirectory() ? logs(path) : path.endsWith('.log') ? [path] : []; } catch { return []; }
});
console.log(`=== backend output\n${readFileSync(written, 'utf8').slice(-6000)}`);
for (const file of logs(home)) {
  const lines = readFileSync(file, 'utf8').split('\n').filter(line => !line.includes('window video'));
  console.log(`=== log ${file.split('/').pop()}\n${lines.join('\n').slice(-150_000)}`);
}
process.exit(1);
