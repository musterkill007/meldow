// Throwaway: which windows go on moving when another program is in front, with and without Stage Manager. It always ends with an error.
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
if (process.platform !== 'darwin') process.exit(1);
const root = resolve(import.meta.dirname, '../..');
const run = (command, args, options = {}) => spawnSync(command, args, { cwd: root, stdio: 'inherit', ...options });
const start = Date.now();
// Every step has a limit of its own and says how it ended, so that a question of the system cannot hold the whole run up.
const sh = (line, seconds = 60) => {
  const from = Date.now();
  const done = run('/bin/sh', ['-c', line], { timeout: seconds * 1000, killSignal: 'SIGKILL' });
  console.log(`--- ${((Date.now() - start) / 1000).toFixed(1)} s: ${line.trim().slice(0, 60).replace(/\s+/g, ' ')} -> ${done.status} ${done.signal ?? ''} after ${((Date.now() - from) / 1000).toFixed(1)} s`);
};
const out = mkdtempSync(join(tmpdir(), 'mac-shelf-'));
const [probe, app] = [join(out, 'probe'), join(out, 'Stage.app')];
mkdirSync(join(app, 'Contents/MacOS'), { recursive: true });
const frameworks = names => names.flatMap(name => ['-framework', name]);
const plain = ['-O2', '-fobjc-arc', '-std=c11', '-mmacosx-version-min=14.2'];
let failed = false;
for (const [source, target, names] of [
  ['stage.m', join(app, 'Contents/MacOS/Stage'), ['Cocoa']],
  ['probe.m', probe, ['Foundation', 'AppKit', 'ApplicationServices', 'ScreenCaptureKit', 'VideoToolbox', 'CoreMedia', 'CoreVideo',
    'CoreGraphics', 'IOKit', 'Carbon']],
]) failed = run('clang', [...plain, `tools/mac-shelf/${source}`, '-o', target, ...frameworks(names)]).status !== 0 || failed;
if (failed) process.exit(1);
writeFileSync(join(app, 'Contents/Info.plist'), `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleExecutable</key><string>Stage</string><key>CFBundleIdentifier</key><string>trial.stage</string>
<key>CFBundleName</key><string>Stage</string><key>CFBundlePackageType</key><string>APPL</string>
<key>NSHighResolutionCapable</key><true/></dict></plist>`);
sh('sw_vers; sysctl -n machdep.cpu.brand_string hw.ncpu; "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" --version');
sh("sudo xattr -dr com.apple.quarantine '/Applications/Google Chrome.app'");
const approvals = join(homedir(), 'Library/Group Containers/group.com.apple.replayd/ScreenCaptureApprovals.plist');
for (const service of ['Accessibility', 'ScreenCapture', 'PostEvent', 'ListenEvent']) {
  sh(`sudo sqlite3 "/Library/Application Support/com.apple.TCC/TCC.db" "insert or replace into access (service, client, client_type, auth_value, auth_reason, auth_version) values ('kTCCService${service}', '${probe}', 1, 2, 4, 1)"`);
}
sh(`defaults write '${approvals}' '${probe}' -date '3024-09-21 12:40:36 +0000'`);
for (const setting of [
  'com.apple.TextEdit RichText -int 0', 'com.apple.TextEdit NSShowAppCentricOpenPanelInsteadOfUntitledFile -bool false',
  'com.apple.TextEdit NSQuitAlwaysKeepsWindows -bool false', '-g NSAutomaticSpellingCorrectionEnabled -bool false',
]) sh(`defaults write ${setting}`);
for (const name of ['One', 'Two']) writeFileSync(join(out, `${name}.txt`), `${name} `.repeat(400));
writeFileSync(join(out, 'moving.html'), `<!doctype html><title>moving</title><body style="margin:0;background:#fff">
<canvas id="c" width="640" height="400"></canvas><script>
const c = document.getElementById('c').getContext('2d'); let n = 0;
function draw() { n++; c.fillStyle = '#fff'; c.fillRect(0, 0, 640, 400); c.fillStyle = '#08f';
  c.fillRect((n * 7) % 640, 60, 60, 200); requestAnimationFrame(draw); }
draw(); setInterval(() => { document.title = 'moving ' + document.visibilityState + ' ' + n; }, 250);
</script>`);
sh(`open -a TextEdit '${out}/Two.txt'; sleep 2`);
sh(`open -a TextEdit '${out}/One.txt'; sleep 1`);
sh(`open '${app}'; sleep 2`);
sh(`open -na 'Google Chrome' --args '--user-data-dir=${out}/chrome' --no-first-run --no-default-browser-check --use-mock-keychain --window-size=640,460 '--app=file://${out}/moving.html'; sleep 8`);
const began = Date.now();
const done = run(probe, ['shelf6'], { timeout: 600_000 });
console.log(`=== shelf ended with ${done.status} ${done.signal ?? ''} after ${Math.round((Date.now() - began) / 1000)} s`);
sh('cat /tmp/stage-sight.txt | tail -40; ls -t ~/Library/Logs/DiagnosticReports 2>/dev/null | head -5; for f in $(ls -t ~/Library/Logs/DiagnosticReports/*probe* 2>/dev/null | head -1); do head -c 6000 "$f"; done');
process.exit(1);
