// Throwaway: shares windows of a small application on a real Mac with the product's native code. It always ends with an error.
import { spawnSync } from 'node:child_process';
import { copyFileSync, mkdirSync, mkdtempSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
if (process.platform !== 'darwin') process.exit(1);
const root = resolve(import.meta.dirname, '../..');
const run = (command, args, options = {}) => spawnSync(command, args, { cwd: root, stdio: 'inherit', ...options });
const sh = line => run('/bin/sh', ['-c', line]);
const out = mkdtempSync(join(tmpdir(), 'mac-menu-'));
const [probe, app] = [join(out, 'probe'), join(out, 'Stage.app')];
mkdirSync(join(app, 'Contents/MacOS'), { recursive: true });
const frameworks = names => names.flatMap(name => ['-framework', name]);
const plain = ['-O2', '-fobjc-arc', '-std=c11', '-mmacosx-version-min=14.2'];
let failed = false;
for (const [source, target, names] of [
  ['stage.m', join(app, 'Contents/MacOS/Stage'), ['Cocoa']],
  ['probe.m', probe, ['Foundation', 'AppKit', 'ApplicationServices', 'ScreenCaptureKit', 'VideoToolbox', 'CoreMedia', 'CoreVideo',
    'CoreGraphics', 'IOKit', 'Carbon']],
]) failed = run('clang', [...plain, `tools/mac-menu/${source}`, '-o', target, ...frameworks(names)]).status !== 0 || failed;
if (failed) process.exit(1);
writeFileSync(join(app, 'Contents/Info.plist'), `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleExecutable</key><string>Stage</string><key>CFBundleIdentifier</key><string>trial.stage</string>
<key>CFBundleName</key><string>Stage</string><key>CFBundlePackageType</key><string>APPL</string>
<key>NSHighResolutionCapable</key><true/></dict></plist>`);
sh('sw_vers; sysctl -n machdep.cpu.brand_string hw.ncpu');
const approvals = join(homedir(), 'Library/Group Containers/group.com.apple.replayd/ScreenCaptureApprovals.plist');
for (const service of ['Accessibility', 'ScreenCapture', 'PostEvent', 'ListenEvent']) {
  sh(`sudo sqlite3 "/Library/Application Support/com.apple.TCC/TCC.db" "insert or replace into access (service, client, client_type, auth_value, auth_reason, auth_version) values ('kTCCService${service}', '${probe}', 1, 2, 4, 1)"`);
}
sh(`defaults write '${approvals}' '${probe}' -date '3024-09-21 12:40:36 +0000'`);
for (const setting of [
  'com.apple.TextEdit RichText -int 0', 'com.apple.TextEdit NSShowAppCentricOpenPanelInsteadOfUntitledFile -bool false',
  'com.apple.TextEdit NSQuitAlwaysKeepsWindows -bool false', '-g NSAutomaticSpellingCorrectionEnabled -bool false',
]) sh(`defaults write ${setting}`);
writeFileSync(join(out, 'One.txt'), 'One '.repeat(400));
const part = (name, before, opens = `open '${app}';`) => {
  sh(`pkill -x Stage; sleep 1; ${before ?? ''} ${opens} sleep 3`);
  const began = Date.now();
  const done = run(probe, [name], { timeout: 300_000 });
  console.log(`=== ${name} ended with ${done.status} ${done.signal ?? ''} after ${Math.round((Date.now() - began) / 1000)} s`);
};
writeFileSync(join(out, 'Two.txt'), 'Two '.repeat(400));
const text = `open -a TextEdit '${out}/One.txt'; sleep 1;`;
const both = `open -a TextEdit '${out}/Two.txt'; sleep 1; ${text}`;
for (const name of ['Three', 'Four', 'Five']) writeFileSync(join(out, `${name}.txt`), `${name} `.repeat(400));
const five = `for name in Five Four Three Two One; do open -a TextEdit "${out}/$name.txt"; sleep 1; done;`;
sh(`${five} sleep 2; pkill -x TextEdit; sleep 2; defaults write com.apple.WindowManager EnableTiledWindowMargins -bool false; killall WindowManager; sleep 3; defaults read com.apple.WindowManager`);
part('refit', five);
part('aside', five);
sh('for s in "GloballyEnabled -bool true" "AutoHide -bool false" "AppWindowGroupingBehavior -int 1"; do defaults write com.apple.WindowManager $s; done; killall WindowManager; sleep 4');
part('refit-staged', five);
copyFileSync(probe, join(out, 'probe-last'));
sh('ls -t ~/Library/Logs/DiagnosticReports 2>/dev/null | head -5; for f in $(ls -t ~/Library/Logs/DiagnosticReports/*probe* 2>/dev/null | head -1); do head -c 6000 "$f"; done');
process.exit(1);
