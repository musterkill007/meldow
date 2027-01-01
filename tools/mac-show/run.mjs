// Throwaway: windows of a computer that a test plays, on a real Mac desktop. It always ends with an error.
import { spawn, spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, statSync, symlinkSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
if (process.platform !== 'darwin') process.exit(1);
const root = resolve(import.meta.dirname, '../..');
const parts = readFileSync(join(import.meta.dirname, 'parts.txt'), 'utf8').trim();
// The version from before the choice of a monitor, for the same trial once more.
const BEFORE = 'faa4811e4d8c890f3f8551f48b49af8e5f5644df';
const env = { ...process.env, OINK_RELEASE_VERSION: '0.4.20-test', OINK_RELEASE_BUILD: '99', TRIAL_PARTS: parts };
const run = (command, args, options = {}) => spawnSync(command, args, { cwd: root, stdio: 'inherit', env, ...options });
const step = (command, args, options = {}) => {
  const start = Date.now();
  const done = run(command, args, options);
  console.log(`=== ${command} ${args.join(' ')}: ${done.status} after ${Math.round((Date.now() - start) / 1000)} s`);
  if (done.status !== 0) process.exit(1);
};
const sh = line => run('/bin/sh', ['-c', line]);
const printed = (command, args) => spawnSync(command, args, { cwd: root, env, encoding: 'utf8' });
const rest = ms => new Promise(done => setTimeout(done, ms));

const out = realpathSync(mkdtempSync(join(tmpdir(), 'mac-show-')));
const desk = join(out, 'desk');
// The quick parts first: a mistake in them shows before the long builds.
step('swiftc', ['-O', 'tools/mac-show/desk.swift', '-o', desk]);
const card = join(out, 'card');
step('swiftc', ['-O', 'tools/mac-show/card.swift', '-o', card]);
step(card, ['1280', '774', join(out, 'card.h264')]);
const monitor = join(out, 'monitor');
step('clang', ['-fobjc-arc', '-Wall', '-framework', 'Cocoa', 'tools/mac-show/monitor.m', '-o', monitor]);
step('python3', ['tools/mac-show/install.py']);
step('npm', ['run', '-w', 'apps/oink', 'build']);
step('cargo', ['test', '--locked', '-p', 'oink-agent', '--lib', '--no-run', '--features', 'oink-video/test-support']);
const programs = ['build', '--locked', '-p', 'oink-ui', '-p', 'oink-agent', '-p', 'oink-crash', '--bins',
  '--features', 'oink-ui/custom-protocol,oink-video/test-support'];
step('cargo', programs);

const deps = join(root, 'target/debug/deps');
const built = readdirSync(deps).filter(name => /^oink_agent-[0-9a-f]+$/.test(name))
  .map(name => join(deps, name)).sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs)[0];
const trial = join(out, 'trial');
copyFileSync(built, trial);
const app = '/Applications/Meldow Test.app';
const agent = join(app, 'Contents/MacOS/meldow-agent');
console.log('=== the Mac');
sh('sw_vers; system_profiler SPDisplaysDataType | sed -n 1,30p; sysctl -n machdep.cpu.brand_string hw.ncpu; defaults read -g AppleLanguages');
const address = ['en0', 'en1', 'en2'].map(name => printed('ipconfig', ['getifaddr', name]).stdout.trim()).find(Boolean) ?? '';
console.log(`=== the address of this Mac is known: ${address !== ''}`);

// A person answers the question about the local network with Allow. Here a script does.
const allowed = join(out, 'allow.txt');
writeFileSync(join(out, 'allow.sh'), `for n in $(seq 1 1500); do /usr/bin/osascript -e '
tell application "System Events"
  if exists process "UserNotificationCenter" then
    tell process "UserNotificationCenter"
      repeat with w in windows
        repeat with title in {"Allow", "Allow For One Month", "Continue To Allow"}
          if exists button title of w then
            set asked to value of static texts of w
            click button title of w
            return asked
          end if
        end repeat
      end repeat
    end tell
  end if
end tell' >> '${allowed}' 2>&1 || true; sleep 1; done`);

// What a person would grant in System Settings: the app by its signature, the two programs of the trial by their path.
const grant = () => {
  const tcc = '/Library/Application Support/com.apple.TCC/TCC.db';
  const requirement = printed('/usr/bin/codesign', ['-d', '-r-', app]).stdout.match(/designated => (.*)/)?.[1] ?? '';
  console.log(`=== requirement ${requirement}`);
  const compiled = join(out, 'requirement.bin');
  rmSync(compiled, { force: true });
  writeFileSync(join(out, 'requirement.txt'), requirement);
  run('csreq', ['-r', join(out, 'requirement.txt'), '-b', compiled]);
  const signature = existsSync(compiled) ? `X'${readFileSync(compiled).toString('hex')}'` : 'NULL';
  const paths = [trial, desk].flatMap(path => [path, path.replace('/private/var/', '/var/')]);
  const approvals = join(homedir(), 'Library/Group Containers/group.com.apple.replayd/ScreenCaptureApprovals.plist');
  for (const service of ['Accessibility', 'ScreenCapture', 'PostEvent', 'ListenEvent']) {
    const insert = (columns, values) => run('sudo', ['sqlite3', tcc,
      `insert or replace into access (service, client, client_type, auth_value, auth_reason, auth_version${columns}) values ('kTCCService${service}', ${values})`]);
    insert(', csreq', `'app.meldow.test', 0, 2, 4, 1, ${signature}`);
    for (const program of paths) insert('', `'${program}', 1, 2, 4, 1`);
  }
  for (const program of paths) run('defaults', ['write', approvals, program, '-date', '3024-09-21 12:40:36 +0000']);
};

const list = folder => { try { return readdirSync(folder); } catch { return []; } };
const logs = folder => list(folder).flatMap(name => {
  const path = join(folder, name);
  // A file of the browser engine can be gone by now.
  try { return statSync(path).isDirectory() ? logs(path) : path.endsWith('.log') ? [path] : []; } catch { return []; }
});

/** One trial with the app that is installed now, with its data in a folder of its own. */
const attempt = async (name, extra) => {
  console.log(`=== trial of ${name}`);
  const home = join(out, name, 'home');
  mkdirSync(home, { recursive: true });
  writeFileSync(join(out, name, 'started'), '');
  grant();
  spawn('/bin/sh', [join(out, 'allow.sh')], { detached: true, stdio: 'ignore' }).unref();
  // Started as from the Finder.
  run('open', ['-g', '--env', `MELDOW_HOME=${home}`, app]);
  const trialEnv = { ...env, ...extra, TRIAL_AGENT: agent, TRIAL_HOME: home, TRIAL_DESK: desk, TRIAL_MONITOR: monitor, TRIAL_CARD: card, TRIAL_MEDIA: address };
  const call = (...args) => spawnSync(agent, ['--home', home, 'call', ...args], { env: trialEnv, encoding: 'utf8' });
  let ready = false;
  for (let n = 0; n < 40 && !ready; n++) {
    await rest(1000);
    ready = call('overview').status === 0;
  }
  console.log(`=== the backend runs: ${ready}`);
  const done = run(trial, ['--ignored', '--nocapture', '--test-threads', '1', 'two_nodes_tests::mac_show::windows_of_a_pc'],
    { env: trialEnv, timeout: 2_700_000 });
  console.log(`=== the trial of ${name} ended with ${done.status} ${done.signal ?? ''}`);
  sh(`sort '${allowed}' 2>/dev/null | uniq -c | sed 's/^/asked: /' | head -20`);
  sh('ps -axo pid,etime,command | grep -i "meldow\\|/viewers/" | grep -v grep | cut -c1-200');
  sh(`for f in $(find ~/Library/Logs/DiagnosticReports -name '*.ips' -newer '${join(out, name, 'started')}' 2>/dev/null | head -2); do echo "=== crash $(basename $f)"; head -c 9000 "$f"; done`);
  spawnSync(agent, ['--home', home, 'stop'], { env: trialEnv });
  sh('pkill -x meldow; pkill -f "[/]viewers/"; pkill -x monitor; killall TextEdit; sleep 2');
  await rest(5000);
  sh(`echo '=== crash reports after ${name}:'; find ~/Library/Logs/DiagnosticReports -name '*.ips' -newer '${join(out, name, 'started')}' 2>/dev/null; echo '=== panics in the logs of ${name}:'; grep -rhaE 'oink_panic|panicked at' '${home}' --include='*.log' | cut -c1-300 | head -10; echo '=== end of these lists'`);
  for (const file of logs(home)) {
    const lines = readFileSync(file, 'utf8').split('\n').filter(line => !line.includes('window video'));
    console.log(`=== log ${file.split('/').pop()}\n${lines.join('\n').slice(-90_000)}`);
  }
};

step('python3', ['tools/mac-show/bundle.py', app]);
await attempt('new', {});
// The same trial once more with one line of the interface changed, and nothing else.
if (parts.includes('short')) {
  const file = join(root, 'apps/oink/src-tauri/src/viewer/macos.rs');
  const text = readFileSync(file, 'utf8');
  const before = '    native_window(window).is_some_and(|w| w.isOnActiveSpace())\n';
  const after = '    in_front(window) || native_window(window).is_some_and(|w| w.isOnActiveSpace())\n';
  if (text.split(before).length !== 2) { console.log('=== the line to repair is not there'); process.exit(1); }
  writeFileSync(file, text.replace(before, after));
  sh('git diff --stat; git diff -U0 apps/oink/src-tauri/src/viewer/macos.rs | grep -n "in_front(window) ||"');
  step('cargo', programs);
  rmSync(app, { recursive: true, force: true });
  step('python3', ['tools/mac-show/bundle.py', app]);
  await attempt('repaired', { TRIAL_PARTS: 'pairs' });
}
// The version from before only shows what this trial can find. The job may take two hours.
console.log(`=== ${Math.round(process.uptime() / 60)} minutes so far`);
if (parts.includes('old') && process.uptime() < 75 * 60) {
  const old = join(out, 'code-before');
  step('git', ['fetch', '--depth', '1', 'origin', BEFORE]);
  step('git', ['worktree', 'add', '--detach', old, BEFORE]);
  for (const modules of ['node_modules', 'apps/oink/node_modules']) {
    if (existsSync(join(root, modules))) symlinkSync(join(root, modules), join(old, modules));
  }
  symlinkSync(join(root, 'target'), join(old, 'target'));
  mkdirSync(join(old, 'tools/mac-show'), { recursive: true });
  copyFileSync(join(root, 'tools/mac-show/bundle.py'), join(old, 'tools/mac-show/bundle.py'));
  step('npm', ['run', '-w', 'apps/oink', 'build'], { cwd: old });
  step('cargo', programs, { cwd: old });
  rmSync(app, { recursive: true, force: true });
  step('python3', [join(old, 'tools/mac-show/bundle.py'), app], { cwd: old });
  await attempt('before', { TRIAL_OLD: '1', TRIAL_PARTS: 'choice' });
}
process.exit(1);
