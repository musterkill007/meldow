// Throwaway: windows of a computer that a test plays, on a real Mac desktop. It always ends with an error.
import { spawn, spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, statSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
if (process.platform !== 'darwin') process.exit(1);
const root = resolve(import.meta.dirname, '../..');
const parts = readFileSync(join(import.meta.dirname, 'parts.txt'), 'utf8').trim();
const env = { ...process.env, OINK_RELEASE_VERSION: '0.4.18-test', OINK_RELEASE_BUILD: '99', TRIAL_PARTS: parts };
const run = (command, args, options = {}) => spawnSync(command, args, { cwd: root, stdio: 'inherit', env, ...options });
const step = (command, args) => {
  const start = Date.now();
  const done = run(command, args);
  console.log(`=== ${command} ${args.join(' ')}: ${done.status} after ${Math.round((Date.now() - start) / 1000)} s`);
  if (done.status !== 0) process.exit(1);
};
const sh = line => run('/bin/sh', ['-c', line]);
const printed = (command, args) => spawnSync(command, args, { cwd: root, env, encoding: 'utf8' });

const out = realpathSync(mkdtempSync(join(tmpdir(), 'mac-show-')));
const desk = join(out, 'desk');
// The quick parts first: a mistake in them shows before the long builds.
step('swiftc', ['-O', 'tools/mac-show/desk.swift', '-o', desk]);
const monitor = join(out, 'monitor');
step('clang', ['-fobjc-arc', '-Wall', '-framework', 'Cocoa', 'tools/mac-show/monitor.m', '-o', monitor]);
step('python3', ['tools/mac-show/install.py']);
step('npm', ['run', '-w', 'apps/oink', 'build']);
step('cargo', ['test', '--locked', '-p', 'oink-agent', '--lib', '--no-run', '--features', 'oink-video/test-support']);
step('cargo', ['build', '--locked', '-p', 'oink-ui', '-p', 'oink-agent', '-p', 'oink-crash', '--bins',
  '--features', 'oink-ui/custom-protocol,oink-video/test-support']);

const deps = join(root, 'target/debug/deps');
const built = readdirSync(deps).filter(name => /^oink_agent-[0-9a-f]+$/.test(name))
  .map(name => join(deps, name)).sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs)[0];
const trial = join(out, 'trial');
copyFileSync(built, trial);
const app = '/Applications/Meldow Test.app';
step('python3', ['tools/mac-show/bundle.py', app]);
const agent = join(app, 'Contents/MacOS/meldow-agent');
const home = join(out, 'home');
mkdirSync(home);
console.log('=== the Mac');
sh('sw_vers; system_profiler SPDisplaysDataType | sed -n 1,30p; sysctl -n machdep.cpu.brand_string hw.ncpu; defaults read -g AppleLanguages');

// What a person would grant in System Settings: the app by its signature, the two programs of the trial by their path.
const tcc = '/Library/Application Support/com.apple.TCC/TCC.db';
const requirement = printed('/usr/bin/codesign', ['-d', '-r-', app]).stdout.match(/designated => (.*)/)?.[1] ?? '';
console.log(`=== requirement ${requirement}`);
const compiled = join(out, 'requirement.bin');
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
// A person answers the question about the local network with Allow. Here a script does.
const allowed = join(out, 'allow.txt');
writeFileSync(join(out, 'allow.sh'), `for n in $(seq 1 240); do /usr/bin/osascript -e '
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
spawn('/bin/sh', [join(out, 'allow.sh')], { detached: true, stdio: 'ignore' }).unref();

// Started as from the Finder, with its data in a folder of this trial.
run('open', ['-g', '--env', `MELDOW_HOME=${home}`, app]);
const address = ['en0', 'en1', 'en2'].map(name => printed('ipconfig', ['getifaddr', name]).stdout.trim()).find(Boolean) ?? '';
console.log(`=== the address of this Mac is known: ${address !== ''}`);
const trialEnv = { ...env, TRIAL_AGENT: agent, TRIAL_HOME: home, TRIAL_DESK: desk, TRIAL_MONITOR: monitor, TRIAL_MEDIA: address };
let ready = false;
for (let n = 0; n < 40 && !ready; n++) {
  await new Promise(done => setTimeout(done, 1000));
  ready = spawnSync(agent, ['--home', home, 'call', 'overview'], { env: trialEnv }).status === 0;
}
console.log(`=== the backend runs: ${ready}`);
const done = run(trial, ['--ignored', '--nocapture', '--test-threads', '1', 'two_nodes_tests::mac_show::windows_of_a_pc'],
  { env: trialEnv, timeout: 900_000 });
console.log(`=== the trial ended with ${done.status} ${done.signal ?? ''}`);
sh(`sort '${allowed}' 2>/dev/null | uniq -c | sed 's/^/asked: /' | head -20`);
sh('ps -axo pid,etime,command | grep -i "meldow\\|/viewers/" | grep -v grep | cut -c1-200');
sh('ls -t ~/Library/Logs/DiagnosticReports 2>/dev/null | head -8');
sh('for f in $(ls -t ~/Library/Logs/DiagnosticReports/*.ips 2>/dev/null | grep -i "meldow\\|trial" | head -2); do echo "=== crash $(basename $f)"; head -c 9000 "$f"; done');
spawnSync(agent, ['--home', home, 'stop'], { env: trialEnv });
await new Promise(done => setTimeout(done, 2000));
const list = folder => { try { return readdirSync(folder); } catch { return []; } };
const logs = folder => list(folder).flatMap(name => {
  const path = join(folder, name);
  // A file of the browser engine can be gone by now.
  try { return statSync(path).isDirectory() ? logs(path) : path.endsWith('.log') ? [path] : []; } catch { return []; }
});
for (const file of logs(home)) {
  const lines = readFileSync(file, 'utf8').split('\n').filter(line => !line.includes('window video'));
  console.log(`=== log ${file.split('/').pop()}\n${lines.join('\n').slice(-90_000)}`);
}
process.exit(1);
