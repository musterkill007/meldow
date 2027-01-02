// Throwaway: what changes first when the unseen screen goes. It always ends with an error.
import { spawn, spawnSync } from 'node:child_process';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
if (process.platform !== 'darwin') process.exit(1);
const root = resolve(import.meta.dirname, '../..');
const run = (command, args, options = {}) => spawnSync(command, args, { cwd: root, stdio: 'inherit', ...options });
const sh = line => run('/bin/sh', ['-c', line], { timeout: 60_000, killSignal: 'SIGKILL' });
const out = mkdtempSync(join(tmpdir(), 'mac-gone-'));
const [probe, monitor] = [join(out, 'probe'), join(out, 'monitor')];
const frameworks = names => names.flatMap(name => ['-framework', name]);
const plain = ['-O2', '-fobjc-arc', '-std=gnu11', '-mmacosx-version-min=14.2'];
let failed = run('clang', [...plain, 'tools/mac-gone/monitor.m', '-o', monitor, ...frameworks(['Cocoa'])]).status !== 0;
failed = run('clang', [...plain, 'tools/mac-gone/probe.m', '-o', probe, ...frameworks(['Foundation', 'AppKit', 'ApplicationServices', 'ScreenCaptureKit',
  'VideoToolbox', 'CoreMedia', 'CoreVideo', 'CoreGraphics', 'IOKit', 'Carbon'])]).status !== 0 || failed;
if (failed) process.exit(1);
sh('sw_vers; sysctl -n machdep.cpu.brand_string hw.ncpu');
const approvals = join(homedir(), 'Library/Group Containers/group.com.apple.replayd/ScreenCaptureApprovals.plist');
for (const service of ['Accessibility', 'ScreenCapture', 'PostEvent', 'ListenEvent']) {
  sh(`sudo sqlite3 "/Library/Application Support/com.apple.TCC/TCC.db" "insert or replace into access (service, client, client_type, auth_value, auth_reason, auth_version) values ('kTCCService${service}', '${probe}', 1, 2, 4, 1)"`);
}
sh(`defaults write '${approvals}' '${probe}' -date '3024-09-21 12:40:36 +0000'`);
for (const setting of ['com.apple.TextEdit RichText -int 0', 'com.apple.TextEdit NSShowAppCentricOpenPanelInsteadOfUntitledFile -bool false',
  'com.apple.TextEdit NSQuitAlwaysKeepsWindows -bool false']) sh(`defaults write ${setting}`);
for (const name of ['One', 'Two']) writeFileSync(join(out, `${name}.txt`), `${name} `.repeat(400));
const second = spawn(monitor, [], { stdio: 'inherit' });
sh(`sleep 2; open -a TextEdit '${out}/Two.txt'; sleep 2; open -a TextEdit '${out}/One.txt'; sleep 2`);
const editor = spawnSync('pgrep', ['-x', 'TextEdit'], { encoding: 'utf8' }).stdout.trim().split('\n')[0];
const began = Date.now();
const done = run(probe, [monitor, editor], { timeout: 300_000 });
console.log(`=== gone ended with ${done.status} ${done.signal ?? ''} after ${Math.round((Date.now() - began) / 1000)} s`);
second.kill();
process.exit(1);
