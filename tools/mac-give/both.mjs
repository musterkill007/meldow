// Throwaway: both trials of a Mac on one machine, one after the other. Another system gets its machine
// sooner and only checks whether their code compiles. It always ends with an error.
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
const root = resolve(import.meta.dirname, '../..');
const env = { ...process.env, OINK_RELEASE_VERSION: '0.4.18-test', OINK_RELEASE_BUILD: '99' };
const run = (command, ...args) => {
  const start = Date.now();
  const done = spawnSync(command, args, { cwd: root, stdio: 'inherit', env });
  console.log(`##### ${command} ${args.slice(0, 5).join(' ')}: ${done.status} after ${Math.round((Date.now() - start) / 1000)} s`);
};
if (process.platform === 'darwin') {
  // Each on a machine of its own.
  const which = readFileSync(resolve(import.meta.dirname, 'which.txt'), 'utf8');
  if (which.includes('give')) run('node', 'tools/mac-give/run.mjs');
  run('/bin/sh', '-c', "killall TextEdit 'Google Chrome'; defaults write com.apple.WindowManager GloballyEnabled -bool false; killall WindowManager; sleep 3");
  if (which.includes('show')) {
    run('/bin/sh', '-c', 'swiftc -O tools/mac-give/mode.swift -o "$TMPDIR/mode" && "$TMPDIR/mode" 1920 1080');
    run('node', 'tools/mac-show/run.mjs');
  }
} else {
  run('python', 'tools/mac-give/install.py', '--check');
  run('python', 'tools/mac-show/install.py', '--check');
  run('cargo', 'check', '--locked', '-p', 'oink-agent', '--tests', '--features', 'oink-video/test-support');
}
process.exit(1);
