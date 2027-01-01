// Throwaway: a small signed application that macOS does not know sends into the local network, first as the version
// before did and then through the product's own wait. A script answers the question of macOS after five seconds.
import { spawn, spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';

const root = resolve(import.meta.dirname, '../..');

// The new tests of the product alone, on both systems. All of ci.yml takes an hour.
function tests() {
  for (const line of [
    'npm run -w apps/oink build',
    'npm run -w apps/oink test -- src/window-share',
    'cargo test --locked -p oink-video --lib -- local_network a_receiver_that peer_reflexive',
    'cargo test --locked -p oink-ui --lib -- viewer::tests',
    'cargo clippy --locked -p oink-video -p oink-ui --all-targets -- -D warnings',
  ]) {
    const began = Date.now();
    const done = spawnSync(line, { cwd: root, stdio: 'inherit', shell: true });
    found(line, { right: done.status === 0, seconds: Math.round((Date.now() - began) / 1000) });
  }
}
const found = (what, facts) => console.log(JSON.stringify({ what, found: facts }));

if (process.platform !== 'darwin') {
  tests();
  process.exit(1);
}
const out = mkdtempSync(join(homedir(), 'net-trial-'));
const PRESS_AFTER = 5000;

const pause = ms => new Promise(done => setTimeout(done, ms));
const printed = (command, args) =>
  (spawnSync(command, args, { cwd: root, encoding: 'utf8', maxBuffer: 1e8 }).stdout ?? '').trim();
const run = (command, args) => {
  const began = Date.now();
  const done = spawnSync(command, args, { cwd: root, stdio: 'inherit' });
  console.log(`=== ${[command, ...args].join(' ')}: ${done.status} after ${Math.round((Date.now() - began) / 1000)} s`);
  if (done.status !== 0) process.exit(1);
};

console.log(`=== ${printed('sw_vers', []).replace(/\s+/g, ' ')}`);
copyFileSync(join(root, 'tools/mac-net/trial.rs'), join(root, 'crates/oink-video/examples/net_trial.rs'));
run('cargo', ['build', '--locked', '-p', 'oink-video', '--example', 'net_trial']);
const program = join(root, 'target/debug/examples/net_trial');

// The target is an address nobody has, in the network of this Mac. Its entry in the ARP table is fixed, so a datagram
// to it always leaves and nothing but the permission decides.
const way = printed('route', ['-n', 'get', 'default']);
const device = /interface: (\S+)/.exec(way)?.[1] ?? 'en0';
const router = /gateway: (\S+)/.exec(way)?.[1];
const [, own, mask] = /inet (\S+) netmask (0x[0-9a-f]{8})/.exec(printed('ifconfig', [device])) ?? [];
if (!own) {
  console.log(`=== ${device} has no address`);
  process.exit(1);
}
const number = address => address.split('.').reduce((sum, part) => sum * 256 + Number(part), 0);
const address = value => [24, 16, 8, 0].map(shift => (value >>> shift) & 255).join('.');
const known = printed('arp', ['-an']);
const free = value => ![own, router].includes(address(value)) && !known.includes(`(${address(value)})`);
let last = ((number(own) | ~Number(mask)) >>> 0) - 1;
while (!free(last)) last -= 1;
const target = address(last);
run('sudo', ['arp', '-s', target, '02:00:00:00:00:fe']);
console.log(`=== ${printed('arp', ['-n', target])}`);

// The question of macOS, looked at or answered. Gives the text and the buttons of every window of that program.
const script = `on run argv
  set wantedChoice to item 1 of argv
  set allText to ""
  tell application "System Events"
    if not (exists process "UserNotificationCenter") then return ""
    tell process "UserNotificationCenter"
      repeat with w in windows
        set askedText to ""
        repeat with t in static texts of w
          set askedText to askedText & (value of t as text) & " "
        end repeat
        repeat with b in buttons of w
          set askedText to askedText & "[" & (title of b as text) & "]"
        end repeat
        if askedText contains "local network" then
          repeat with b in buttons of w
            set oneTitle to (title of b as text)
            set isAllow to wantedChoice is "allow" and oneTitle is "Allow"
            set isRefuse to wantedChoice is "refuse" and oneTitle starts with "Don"
            if isAllow or isRefuse then
              click b
              return askedText & " pressed"
            end if
          end repeat
        end if
        set allText to allText & askedText & " // "
      end repeat
    end tell
  end tell
  return allText
end run`;
const complaints = new Set();
const question = choice => {
  const done = spawnSync('osascript', ['-e', script, choice], { encoding: 'utf8' });
  if (done.stderr) complaints.add(`osascript: ${done.stderr.trim()}`);
  const text = (done.stdout ?? '').trim();
  if (text && !/local network/i.test(text)) complaints.add(`another window: ${text}`);
  return /local network/i.test(text) ? text : '';
};

// One start of an application, until it has written its last line. Times are milliseconds since its first one.
async function start(title, app, choice, file) {
  const path = join(out, file);
  const told = () => existsSync(path)
    ? readFileSync(path, 'utf8').split('\n').filter(Boolean).map(line => {
      const cut = line.indexOf(' ');
      return { at: Number(line.slice(0, cut)), text: line.slice(cut + 1) };
    })
    : [];
  console.log(`=== ${title}, at ${new Date().toISOString()}`);
  spawn('open', ['-n', app, '--args', path, own, target], { stdio: 'inherit' });
  const events = [];
  let asked = '';
  let pressed = false;
  const limit = Date.now() + 60_000;
  while (Date.now() < limit && !told().some(line => line.text === '== end')) {
    const [first] = told();
    const due = first !== undefined && Date.now() - first.at >= PRESS_AFTER;
    if (!pressed) {
      const before = Date.now();
      const text = question(due ? choice : 'look');
      if (text && !asked) {
        asked = text;
        events.push({ at: Date.now(), text: `the script has seen the question: ${text}` });
      }
      if (text.endsWith(' pressed')) {
        pressed = true;
        events.push({ at: before, text: `the script goes to ${choice}` });
        events.push({ at: Date.now(), text: 'the script has pressed' });
      }
    }
    await pause(100);
  }
  const lines = told();
  const began = lines[0]?.at ?? 0;
  const all = [...lines, ...events].sort((a, b) => a.at - b.at).map(line => ({ at: line.at - began, text: line.text }));
  for (const line of all) console.log(`   ${`${line.at} ms`.padEnd(10)}${line.text}`);
  const at = pattern => all.find(line => pattern.test(line.text));
  const wait = at(/^the product's wait ended/);
  return {
    asked,
    pressed,
    at,
    waited: Number(/after (\d+) ms/.exec(wait?.text ?? '')?.[1] ?? NaN),
    free: /the way is free/.test(wait?.text ?? ''),
    blocked: /: blocked/.test(wait?.text ?? ''),
    told: at(/^the product tells the person/) !== undefined,
  };
}

const build = (app, identifier, name) =>
  run('python3', ['tools/mac-net/bundle.py', out, program, app, identifier, name]);
const app = join(out, 'Net Trial.app');
const other = join(out, 'Other Trial.app');
build(app, 'trial.net.viewer', 'Net Trial');
build(other, 'trial.net.refused', 'Other Trial');
question('look');
const since = printed('date', ['+%Y-%m-%d %H:%M:%S']);

const first = await start('the first start', app, 'allow', 'first.txt');
const begins = first.at(/^the product's wait begins/)?.at;
const tells = first.at(/^the product tells the person/)?.at;
const goes = first.at(/^the script goes to allow/)?.at;
const ends = first.at(/^the product's wait ended/)?.at;
found('macOS asks', { right: first.asked !== '', asked: first.asked });
found('a connected socket is closed', {
  right: /send error 32 /.test(first.at(/^a connected socket: send/)?.text ?? ''),
  connect: first.at(/^a connected socket: connect/)?.text, send: first.at(/^a connected socket: send/)?.text,
});
found('a socket that is not connected gets no route', {
  right: /send_to error 65 /.test(first.at(/^a socket that is not connected/)?.text ?? ''),
  send: first.at(/^a socket that is not connected/)?.text,
});
found('the old wait ends while macOS still refuses', {
  right: first.at(/^now: .*the old wait would end; not connected error 65/) !== undefined,
});
found('the wait of the product ends with the answer of the person', {
  right: first.free && first.pressed && ends >= goes && ends - goes < 2500, waited_ms: first.waited, goes, ends,
});
found('it tells the person after a second', {
  right: tells - begins >= 1000 && tells - begins < 1600, after_ms: tells - begins,
});

const second = await start('the same application again', app, 'allow', 'second.txt');
found('no question and no wait', {
  right: second.asked === '' && second.free && second.waited < 200 && !second.told,
  waited_ms: second.waited, asked: second.asked,
});

build(app, 'trial.net.viewer', 'Net Trial');
const next = await start('the next build in its place', app, 'allow', 'next.txt');
found('the next build (no right or wrong here)', {
  asked: next.asked, waited_ms: next.waited, free: next.free, told: next.told,
});

const refused = await start('another one, and the person refuses', other, 'refuse', 'refused.txt');
found('a refusal ends the wait in time', {
  right: refused.pressed && refused.blocked && refused.waited >= 15_000 && refused.waited < 16_000,
  waited_ms: refused.waited, asked: refused.asked,
});

for (const complaint of complaints) console.log(`=== ${complaint}`);
if (!first.asked) {
  const count = 'tell application "System Events" to count windows of process "UserNotificationCenter"';
  const { stdout, stderr } = spawnSync('osascript', ['-e', count], { encoding: 'utf8' });
  console.log(`=== windows of the program that asks: ${stdout}${stderr}`);
}
// What the system itself says. The kernel writes one line for every connected socket that it closes.
const about = 'eventMessage CONTAINS "defunct" OR (process == "nehelper" AND NOT eventMessage CONTAINS "team ID" AND'
  + ' (eventMessage CONTAINS[c] "local network" OR eventMessage CONTAINS "trial.net." OR eventMessage CONTAINS "net-trial"'
  + ' OR eventMessage CONTAINS "app rules"))';
const system = printed('sudo', ['/usr/bin/log', 'show', '--style', 'compact', '--info', '--start', since,
  '--predicate', about]).split('\n');
const closed = system.filter(line => line.includes('as defunct'));
console.log(`=== the system's own lines, and ${closed.length} about closed sockets`);
for (const line of closed.slice(0, 2)) console.log(`   ${line.slice(0, 260)}`);
const said = line => line.slice(line.indexOf('] ') + 2);
const others = system.filter(line => !line.includes('defunct'))
  .filter((line, n, all) => said(line) !== said(all[n - 1] ?? ''));
for (const line of others.slice(0, 200)) console.log(`   ${line.slice(0, 260)}`);
spawnSync('pkill', ['-f', 'Contents/MacOS/(Net|Other) Trial']);
rmSync(join(root, 'crates/oink-video/examples/net_trial.rs'));
tests();
process.exit(1);
