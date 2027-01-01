// Throwaway: a window like the viewer's goes into full screen on a real Mac, as it is and with a repair. It always ends with an error.
import { spawn, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
if (process.platform !== 'darwin') process.exit(1);
const root = resolve(import.meta.dirname, '../..');
const run = (command, args, options = {}) => spawnSync(command, args, { cwd: root, stdio: 'inherit', ...options });
const sh = line => run('/bin/sh', ['-c', line]);
console.log('=== the Mac');
sh('sw_vers; xcrun --show-sdk-version; sysctl -n machdep.cpu.brand_string hw.ncpu; system_profiler SPDisplaysDataType | sed -n 1,30p');

const out = realpathSync(mkdtempSync(join(tmpdir(), 'mac-bar-')));
const [hand, app] = [join(out, 'hand'), join(out, 'Bar.app')];
mkdirSync(join(app, 'Contents/MacOS'), { recursive: true });
let failed = false;
for (const [source, target, names] of [
  ['hand.m', hand, ['AppKit', 'CoreGraphics', 'ScreenCaptureKit']],
  ['bar.m', join(app, 'Contents/MacOS/Bar'), ['Cocoa']],
]) {
  failed = run('clang', ['-O1', '-fobjc-arc', '-std=gnu11', '-mmacosx-version-min=14.2', `tools/mac-bar/${source}`, '-o', target,
    ...names.flatMap(name => ['-framework', name])]).status !== 0 || failed;
}
if (failed) process.exit(1);
writeFileSync(join(app, 'Contents/Info.plist'), `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleExecutable</key><string>Bar</string><key>CFBundleIdentifier</key><string>trial.bar</string>
<key>CFBundleName</key><string>Bar</string><key>CFBundlePackageType</key><string>APPL</string>
<key>NSHighResolutionCapable</key><true/></dict></plist>`);

const paths = [hand, hand.replace('/private/var/', '/var/')];
const approvals = join(homedir(), 'Library/Group Containers/group.com.apple.replayd/ScreenCaptureApprovals.plist');
for (const path of paths) {
  for (const service of ['Accessibility', 'ScreenCapture', 'PostEvent', 'ListenEvent']) {
    run('sudo', ['sqlite3', '/Library/Application Support/com.apple.TCC/TCC.db',
      `insert or replace into access (service, client, client_type, auth_value, auth_reason, auth_version) values ('kTCCService${service}', '${path}', 1, 2, 4, 1)`]);
  }
  run('defaults', ['write', approvals, path, '-date', '3024-09-21 12:40:36 +0000']);
}

const names = ['as it is', 'clear window', 'hidden view', 'no title', 'no menu bar', 'empty window', 'kept clear'];
const part = (kind, repair, rounds, kept) => {
  const folder = mkdtempSync(join(out, 'part-'));
  const title = `${kind}, ${names[repair]}${kept ? ', the menu bar stays' : ''}`;
  console.log(`=== ${title}`);
  run('mkfifo', [join(folder, 'in'), join(folder, 'out')]);
  const helper = spawn(hand, [join(folder, 'in'), join(folder, 'out')], { stdio: ['ignore', 'inherit', 'inherit'] });
  const began = Date.now();
  const done = run('open', ['-n', '-W', app, '--args', folder, kind, String(repair), String(rounds), kept ? '1' : '0'], { timeout: 240_000 });
  const said = join(folder, 'said');
  if (existsSync(said)) process.stdout.write(readFileSync(said, 'utf8'));
  console.log(`=== ${title}: ended with ${done.status} ${done.signal ?? ''} after ${Math.round((Date.now() - began) / 1000)} s`);
  helper.kill();
  sh('pkill -x Bar; sleep 1');
};
// Second probe: alpha alone comes back when macOS shows the bar. Two ways that could hold, and full screen without a menu bar.
part('single', 0, 1, false);
for (const kind of ['single', 'display', 'clear']) part(kind, 5, 2, false);
part('single', 6, 2, false);
part('single', 4, 2, false);
sh('defaults write -g AppleMenuBarVisibleInFullscreen -bool true; killall Dock SystemUIServer ControlCenter; sleep 5; defaults read -g AppleMenuBarVisibleInFullscreen');
part('single', 0, 1, true);
for (const kind of ['single', 'display']) part(kind, 5, 2, true);
part('single', 6, 1, true);
sh('defaults delete -g AppleMenuBarVisibleInFullscreen; killall Dock SystemUIServer ControlCenter; sleep 5');
sh('ls -t ~/Library/Logs/DiagnosticReports 2>/dev/null | head -8; for f in $(ls -t ~/Library/Logs/DiagnosticReports/Bar* 2>/dev/null | head -2); do head -c 5000 "$f"; done');
process.exit(1);
