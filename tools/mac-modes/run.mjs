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
const done = run(probe, [], { timeout: 150_000 });
console.log(`=== ended with ${done.status} ${done.signal ?? ''}`);
sh(`log show --style compact --last 3m --predicate 'process == "WindowServer" OR process == "modes"' 2>/dev/null | grep -i "virtual\\|mode\\|resolution\\|bandwidth\\|fail\\|error\\|invalid" | cut -c1-260 | head -250`);
process.exit(1);
