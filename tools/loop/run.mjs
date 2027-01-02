// Throwaway: the connection tests of the video, which the default checks leave out. Three times, for the timing.
import { spawnSync } from 'node:child_process';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
const root = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
let wrong = 0;
const run = args => {
  const done = spawnSync('cargo', args, { cwd: root, stdio: 'inherit' });
  console.log(`=== cargo ${args.join(' ')}: ${done.status}`);
  if (done.status) wrong++;
};
run(['clippy', '--locked', '-p', 'oink-video', '--all-targets', '--features', 'test-support', '--', '-D', 'warnings']);
run(['test', '--locked', '-p', 'oink-video', '--lib', '--', 'receiver::']);
for (let round = 0; round < 3; round++) run(['test', '--locked', '-p', 'oink-video', '--features', 'test-support', '--test', 'receiver_loopback']);
run(['test', '--locked', '-p', 'oink-video', '--features', 'test-support', '--lib', '--', 'sender::']);
console.log(`=== LOOP ${wrong ? 'WRONG ' + wrong : 'RIGHT'}`);
process.exit(1);
