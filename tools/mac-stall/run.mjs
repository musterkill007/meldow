// Throwaway: an extended display whose network does not hold. It always ends with an error.
import { spawn, spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
const root = resolve(import.meta.dirname, '../..');
const mac = process.platform === 'darwin';
const parts = readFileSync(join(import.meta.dirname, 'parts.txt'), 'utf8').trim().split('\n')
  .find(line => line.startsWith(process.platform)).split(' ').slice(1).join(' ');
console.log(`=== parts: ${parts}`);
const env = { ...process.env, OINK_RELEASE_VERSION: '0.4.22-test', OINK_RELEASE_BUILD: '99', TRIAL_PARTS: parts };
const run = (command, args, options = {}) => spawnSync(command, args, { cwd: root, stdio: 'inherit', env, ...options });
const step = (command, args, options = {}) => {
  const start = Date.now();
  const done = run(command, args, options);
  console.log(`=== ${command} ${args.join(' ')}: ${done.status} after ${Math.round((Date.now() - start) / 1000)} s`);
  return done.status === 0;
};
const must = (...all) => { if (!step(...all)) process.exit(1); };
const sh = line => run('/bin/sh', ['-c', line]);
const out = mkdtempSync(join(tmpdir(), 'mac-stall-'));
const stage = join(out, 'Stage.app');
if (mac && parts.includes('session')) {
  mkdirSync(join(stage, 'Contents/MacOS'), { recursive: true });
  must('clang', ['-O2', '-fobjc-arc', '-Wall', '-framework', 'Cocoa', 'tools/mac-stall/stage.m', '-o', join(stage, 'Contents/MacOS/Stage')]);
  writeFileSync(join(stage, 'Contents/Info.plist'), `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleExecutable</key><string>Stage</string><key>CFBundleIdentifier</key><string>trial.stage</string>
<key>CFBundleName</key><string>Stage</string><key>CFBundlePackageType</key><string>APPL</string>
<key>NSHighResolutionCapable</key><true/></dict></plist>`);
}
must(mac ? 'python3' : 'python', ['tools/mac-stall/install.py']);
if (parts.includes('media')) {
  const test = ['test', '--locked', '-p', 'oink-video', '--features', 'test-support', '--test', 'stall'];
  must('cargo', [...test, '--no-run']);
  const words = [...test, '--', '--ignored', '--nocapture', '--test-threads', '1'];
  if (parts.includes('media-patient')) step('cargo', words, { env: { ...env, TRIAL_PATIENT: '1' }, timeout: 600_000 });
  if (parts.includes('media-as-it-is')) step('cargo', words, { env, timeout: 600_000 });
  if (mac && parts.includes('media-address')) {
    sh('sudo ifconfig lo0 alias 127.77.0.1 netmask 255.255.255.255');
    step('cargo', words, { env: { ...env, TRIAL_PATIENT: '1', TRIAL_ADDRESS: '127.77.0.1' }, timeout: 600_000 });
  }
}
if (!parts.includes('control') && !parts.includes('session')) process.exit(1);
must('cargo', ['test', '--locked', '-p', 'oink-agent', '--lib', '--no-run', '--features', 'oink-video/test-support']);
const deps = join(root, 'target/debug/deps');
const built = readdirSync(deps).filter(name => (mac ? /^oink_agent-[0-9a-f]+$/ : /^oink_agent-[0-9a-f]+\.exe$/).test(name))
  .map(name => join(deps, name)).sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs)[0];
const trial = join(out, mac ? 'trial' : 'trial.exe');
copyFileSync(built, trial);
const words = ['--ignored', '--nocapture', '--test-threads', '1'];
if (parts.includes('control')) step(trial, [...words, 'two_nodes_tests::stall::control_comes_back'], { timeout: 900_000 });
if (!parts.includes('session')) process.exit(1);
// A program gets what a person would grant in System Settings.
const approvals = join(homedir(), 'Library/Group Containers/group.com.apple.replayd/ScreenCaptureApprovals.plist');
const grant = program => {
  for (const service of ['Accessibility', 'ScreenCapture', 'PostEvent', 'ListenEvent']) {
    sh(`sudo sqlite3 "/Library/Application Support/com.apple.TCC/TCC.db" "insert or replace into access (service, client, client_type, auth_value, auth_reason, auth_version) values ('kTCCService${service}', '${program}', 1, 2, 4, 1)"`);
  }
  sh(`defaults write '${approvals}' '${program}' -date '3024-09-21 12:40:36 +0000'`);
};
const backendAs = name => {
  must('cargo', ['build', '--locked', '-p', 'oink-agent', '--bin', 'meldow-agent', '--bin', 'meldow-backend', '--features', 'oink-video/test-support']);
  const program = join(out, name);
  copyFileSync(join(root, 'target/debug/meldow-agent'), program); copyFileSync(join(root, 'target/debug/meldow-backend'), `${program}-app`); // the one the app starts
  grant(program); grant(`${program}-app`);
  return program;
};
let agent = backendAs('meldow-agent');
let repaired = false;
grant(trial);
sh('sw_vers; sysctl -n machdep.cpu.brand_string hw.ncpu');
// Every part has a backend, a computer of its own and a window that have only just started.
for (const [number, part] of parts.split(';').entries()) {
  if (part.includes('repaired') && !repaired) {
    // From here on the product has the repairs, and nothing else is different.
    const capture = 'crates/oink-video/native/capture.m';
    must('git', ['checkout', '--', capture]);
    must('git', ['apply', '--verbose', 'tools/mac-stall/repairs.patch']);
    must('python3', ['tools/mac-stall/install.py', 'capture']);
    agent = backendAs('meldow-agent-repaired');
    repaired = true;
  }
  console.log(`=== part ${number + 1}: ${part.trim()}`);
  const home = join(out, `home-${number}`);
  mkdirSync(home);
  const written = join(out, `backend-${number}.txt`);
  const guard = part.includes('off') ? { TRIAL_GUARD: 'off' } : {};
  const late = part.includes('late') ? { TRIAL_LATE: '50' } : {};
  const backend = spawn(`${agent}-app`, [],
    { stdio: ['ignore', openSync(written, 'a'), openSync(written, 'a')], env: { ...env, ...guard, ...late, MELDOW_HOME: home, TRIAL_PEER_ADDRESS: '127.77.0.1:47901' } });
  const over = new Promise(done => backend.on('exit', done));
  let ready = false;
  for (let n = 0; n < 40 && !ready; n++) {
    await new Promise(done => setTimeout(done, 1000));
    ready = spawnSync(agent, ['--home', home, 'call', 'overview'], { env }).status === 0;
  }
  console.log(`=== the backend runs: ${ready}`);
  const phoneFolder = join(out, `phone-${Date.now()}`);
  mkdirSync(phoneFolder);
  const phone = spawn(process.execPath, ['tools/phone/phone.mjs', agent, home, phoneFolder], { cwd: root, stdio: 'inherit', env });
  const phoneOver = new Promise(done => phone.on('exit', done));
  for (let n = 0; n < 90 && !existsSync(join(phoneFolder, 'live')); n++) await new Promise(done => setTimeout(done, 1000));
  console.log(`=== the phone is there: ${existsSync(join(phoneFolder, 'live'))}`);
  step(trial, [...words, 'two_nodes_tests::stall::session::display_comes_back'],
    { env: { ...env, TRIAL_PARTS: part, TRIAL_HOME: home, TRIAL_STAGE: stage, TRIAL_BACKEND: String(backend.pid) }, timeout: 3_000_000 });
  writeFileSync(join(phoneFolder, 'stop'), '');
  console.log(`=== the phone ended with ${await Promise.race([phoneOver, new Promise(done => setTimeout(done, 300_000, 'no end'))])}`);
  phone.kill();
  sh('pkill -x Stage; netstat -s -p udp | grep -iE "dropped|received"; ls -t ~/Library/Logs/DiagnosticReports 2>/dev/null | head -5');
  backend.kill('SIGTERM');
  await Promise.race([over, new Promise(done => setTimeout(done, 10_000))]);
  backend.kill('SIGKILL');
  const said = readFileSync(written, 'utf8');
  console.log(`=== from the screen\n${said.split('\n').filter(line => line.startsWith('CAPTURE')).join('\n')}`);
  console.log(`=== backend output\n${said.split('\n').filter(line => !line.startsWith('CAPTURE')).join('\n').slice(-2500)}`);
}
process.exit(1);
