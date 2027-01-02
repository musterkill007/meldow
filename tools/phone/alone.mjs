// Throwaway: the phone alone, without another trial beside it. It always ends with an error.
import { spawn, spawnSync } from 'node:child_process';
import { copyFileSync, mkdirSync, mkdtempSync, openSync, readFileSync, readdirSync, realpathSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
if (process.platform !== 'darwin') process.exit(1);
const root = resolve(import.meta.dirname, '../..');
const env = { ...process.env, OINK_RELEASE_VERSION: '0.4.25-test', OINK_RELEASE_BUILD: '99' };
const run = (command, args, options = {}) => spawnSync(command, args, { cwd: root, stdio: 'inherit', env, ...options });
const out = realpathSync(mkdtempSync(join(tmpdir(), 'phone-')));
if (run('cargo', ['build', '--locked', '-p', 'oink-agent', '--bin', 'meldow-agent', '--features', 'oink-video/test-support']).status) process.exit(1);
const agent = join(out, 'meldow-agent'), home = join(out, 'home'), folder = join(out, 'phone'), written = join(out, 'backend.txt');
copyFileSync(join(root, 'target/debug/meldow-agent'), agent);
mkdirSync(home); mkdirSync(folder);
for (const service of ['Accessibility', 'ScreenCapture', 'PostEvent', 'ListenEvent']) {
  run('/bin/sh', ['-c', `sudo sqlite3 "/Library/Application Support/com.apple.TCC/TCC.db" "insert or replace into access (service, client, client_type, auth_value, auth_reason, auth_version) values ('kTCCService${service}', '${agent}', 1, 2, 4, 1)"`]);
}
run('/bin/sh', ['-c', `defaults write '${join(homedir(), 'Library/Group Containers/group.com.apple.replayd/ScreenCaptureApprovals.plist')}' '${agent}' -date '3024-09-21 12:40:36 +0000'; sw_vers`]);
const backend = spawn(agent, ['--home', home, 'run'], { stdio: ['ignore', openSync(written, 'a'), openSync(written, 'a')], env });
let ready = false;
for (let n = 0; n < 40 && !ready; n++) { await new Promise(done => setTimeout(done, 1000)); ready = spawnSync(agent, ['--home', home, 'call', 'overview'], { env }).status === 0; }
console.log(`=== the backend runs: ${ready}`);
writeFileSync(join(folder, 'stop'), '');
console.log(`=== the phone ended with ${run(process.execPath, ['tools/phone/phone.mjs', agent, home, folder], { timeout: 900_000, env: { ...env, BREAKS: '3 5 8 10 13 20' } }).status}`);
backend.kill('SIGTERM');
await new Promise(done => setTimeout(done, 2000));
console.log(`=== backend output\n${readFileSync(written, 'utf8').slice(-3000)}`);
const logs = at => readdirSync(at, { withFileTypes: true }).flatMap(e => e.isDirectory() ? logs(join(at, e.name)) : e.name.endsWith('.log') ? [join(at, e.name)] : []);
for (const file of logs(home)) console.log(`=== log\n${readFileSync(file, 'utf8').split('\n').filter(l => /phone|window video|WARN|ERROR/.test(l)).join('\n').slice(-40_000)}`);
process.exit(1);
