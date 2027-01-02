// Throwaway: the connection tests of the video, which the default checks leave out. Three times, for the timing.
// Afterwards the repair is switched off in two ways, and the tests for it have to fail.
import { spawnSync } from 'node:child_process';
import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
const root = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
let wrong = 0;
const run = (args, good = true) => {
  const done = spawnSync('cargo', args, { cwd: root, stdio: 'inherit' });
  console.log(`=== cargo ${args.join(' ')}: ${done.status}${good ? '' : ', it has to fail'}`);
  if ((done.status === 0) !== good) wrong++;
};
run(['clippy', '--locked', '-p', 'oink-video', '--all-targets', '--features', 'test-support', '--', '-D', 'warnings']);
run(['test', '--locked', '-p', 'oink-video', '--lib', '--', 'receiver::']);
for (let round = 0; round < 3; round++) run(['test', '--locked', '-p', 'oink-video', '--features', 'test-support', '--test', 'receiver_loopback']);
run(['test', '--locked', '-p', 'oink-video', '--features', 'test-support', '--lib', '--', 'sender::']);
const file = join(root, 'crates/oink-video/src/sender/native.rs'), text = readFileSync(file, 'utf8');
const change = (before, after) => { if (text.split(before).length !== 2) { console.log(`=== not found once: ${before}`); wrong++; } writeFileSync(file, text.replace(before, after)); };
console.log('=== without the repetition');
change('const LAST_PACKET_RETRY: Duration = Duration::from_millis(1500);', 'const LAST_PACKET_RETRY: Duration = Duration::from_secs(1500);');
run(['test', '--locked', '-p', 'oink-video', '--features', 'test-support', '--test', 'receiver_loopback', '--', 'the_last_picture'], false);
console.log('=== a hidden window goes on');
change('state.chain == Chain::Ready && !state.closed', 'state.chain == Chain::Ready || !state.closed');
run(['test', '--locked', '-p', 'oink-video', '--features', 'test-support', '--lib', '--', 'a_last_packet'], false);
writeFileSync(file, text);
console.log(`=== LOOP ${wrong ? 'WRONG ' + wrong : 'RIGHT'}`);
process.exit(1);
