// Throwaway: which modes a virtual display gets on this Mac. It always ends with an error.
import { spawnSync } from 'node:child_process';
import { mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
if (process.platform !== 'darwin') process.exit(1);
const root = resolve(import.meta.dirname, '../..');
const run = (command, args, options = {}) => spawnSync(command, args, { cwd: root, stdio: 'inherit', ...options });
const sh = line => run('/bin/sh', ['-c', line]);
const probe = join(mkdtempSync(join(tmpdir(), 'mac-modes-')), 'modes');
const names = ['Foundation', 'AppKit', 'ApplicationServices', 'ScreenCaptureKit', 'VideoToolbox', 'CoreMedia', 'CoreVideo', 'CoreGraphics', 'IOKit', 'Carbon'];
if (run('clang', ['-O2', '-fobjc-arc', '-std=c11', '-mmacosx-version-min=14.2', 'tools/mac-modes/modes.m', '-o', probe,
  ...names.flatMap(name => ['-framework', name])]).status !== 0) process.exit(1);
sh('sw_vers; sysctl -n machdep.cpu.brand_string hw.ncpu; uptime; system_profiler SPDisplaysDataType');
for (const way of ['loop', 'loop, callback', 'loop, shared', 'application', 'loop', 'application']) {
  const done = run(probe, [way], { timeout: 60_000 });
  console.log(`=== ended with ${done.status} ${done.signal ?? ''}`);
}
process.exit(1);
