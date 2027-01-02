// Throwaway: how often the sender leaves large pictures out on this machine, and what its counters say then. It always ends with an error.
import { spawn, spawnSync } from 'node:child_process';
import { cpus } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
if (process.platform !== 'win32') process.exit(1);
const root = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const base = ['test', '--locked', '-p', 'oink-video', '--features', 'test-support', '--test', 'receiver_loopback'];
const one = 'sustained_large_pictures_keep_their_frame_order_and_clock';
const run = (name, args) => {
  const done = spawnSync('cargo', [...base, '--', ...args], { cwd: root, encoding: 'utf8', maxBuffer: 1 << 26 });
  const text = `${done.stdout}\n${done.stderr}`;
  for (const line of text.split(/\r?\n/)) if (/ORDER|changed large|test result|only \d+ large|unexpected recovery|FAILED$/.test(line)) console.log(`   ${name}: ${line.trim().slice(0, 1500)}`);
};
console.log(`=== ${cpus().length} processors, ${cpus()[0].model}`);
spawnSync('cargo', [...base, '--no-run'], { cwd: root, stdio: 'inherit' });
for (let round = 1; round <= 6; round++) run(`with the others, ${round}`, ['--nocapture']);
for (let round = 1; round <= 8; round++) run(`alone, ${round}`, ['--nocapture', one]);
const busy = Array.from({ length: cpus().length }, () => spawn(process.execPath, ['-e', 'for (;;) {}']));
for (let round = 1; round <= 8; round++) run(`alone on a busy machine, ${round}`, ['--nocapture', one]);
for (const child of busy) child.kill();
process.exit(1);
