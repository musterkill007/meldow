// Throwaway: a phone looks at windows of this PC, taps and swipes. It always ends with an error.
import { spawn, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
if (process.platform !== 'win32') process.exit(1);
const root = resolve(import.meta.dirname, '../..');
const env = { ...process.env, OINK_RELEASE_VERSION: '0.4.26-test', OINK_RELEASE_BUILD: '99' };
const run = (command, args, options = {}) => spawnSync(command, args, { cwd: root, stdio: 'inherit', env, ...options });
const step = (command, args) => { const at = Date.now(), done = run(command, args); console.log(`=== ${command} ${args.slice(0, 6).join(' ')}: ${done.status} after ${Math.round((Date.now() - at) / 1000)} s`); if (done.status !== 0) process.exit(1); };
const wait = ms => new Promise(done => setTimeout(done, ms));
const say = (what, found) => console.log(`PHONE ${new Date().toISOString().slice(11, 23)} ${what}${found === undefined ? '' : ` ${JSON.stringify(found)}`}`);
const out = mkdtempSync(join(tmpdir(), 'phone-win-'));
const tool = join(out, 'Tool.exe');
step('C:\\Windows\\Microsoft.NET\\Framework64\\v4.0.30319\\csc.exe', ['/nologo', '/optimize+', '/target:exe', `/out:${tool}`, '/r:System.Windows.Forms.dll', '/r:System.Drawing.dll', join(root, 'tools/phonewin/Tool.cs')]);
step('python', ['tools/phonewin/install.py']);
step('cargo', ['build', '--locked', '-p', 'oink-winsvc', '--bin', 'meldow-service']);
step('cargo', ['build', '--locked', '-p', 'oink-agent', '--bin', 'meldow-agent']);
step('powershell', ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', 'tools/phonewin/prepare.ps1', join(root, 'target/debug/meldow-agent.exe')]);
const agent = join(process.env.ProgramFiles, 'Meldow Test', 'meldow-agent.exe'), home = join(out, 'home'), written = join(out, 'backend.txt');
mkdirSync(home);
const ask = (...args) => spawnSync(tool, args.map(String), { encoding: 'utf8', timeout: 20_000 }).stdout.trim();
const call = (name, body) => {
  const done = spawnSync(agent, ['--home', home, 'call', name, ...(body ? [JSON.stringify(body)] : [])], { encoding: 'utf8', timeout: 20_000, env });
  if (done.status !== 0) throw new Error(`${name}: ${`${done.stderr}${done.stdout}`.trim().slice(-300)}`);
  return JSON.parse(done.stdout || 'null');
};
// A program of an ordinary person, not of an administrator.
const start = (program, ...args) => { const line = [program, ...args].map(part => `\\"${part}\\"`).join(' '); return spawnSync('cmd', ['/c', `runas /trustlevel:0x20000 "${line}"`], { encoding: 'utf8', windowsVerbatimArguments: true }); };
// Should that not work for a program, it runs with the rights of this script.
const open = async (there, program, ...args) => {
  const told = start(program, ...args);
  for (let n = 0; n < 50; n++) { await wait(300); if (there()) return true; }
  say('not opened as an ordinary person, now with more rights', { status: told.status, text: `${told.stdout}${told.stderr}`.trim().slice(-200) });
  spawn(program, args, { stdio: 'ignore', detached: true });
  for (let n = 0; n < 50; n++) { await wait(300); if (there()) return true; }
  return false;
};
const backend = spawn(agent, ['--home', home, 'run'], { stdio: ['ignore', openSync(written, 'a'), openSync(written, 'a')], env, windowsHide: true });
let ready = false;
for (let n = 0; n < 40 && !ready; n++) { await wait(1000); ready = spawnSync(agent, ['--home', home, 'call', 'overview'], { env }).status === 0; }
console.log(`=== the backend runs: ${ready}`);
const failed = error => say(`WRONG ${error.message}`);
// The phone: a browser without a window, as wide as a phone.
const connect = async (folder, pick) => {
  let port = 0;
  for (let n = 0; n < 150 && !port; n++) { await wait(200); try { port = Number(readFileSync(join(folder, 'DevToolsActivePort'), 'utf8').split('\n')[0]); } catch {} }
  await wait(1500);
  const tab = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find(t => t.type === 'page' && pick(t));
  const socket = new WebSocket(tab.webSocketDebuggerUrl); let next = 1; const pending = new Map();
  await new Promise((done, no) => { socket.onopen = done; socket.onerror = no; });
  socket.onmessage = event => { const { id, result, error } = JSON.parse(event.data); pending.get(id)?.(error ? { failed: error.message } : result); pending.delete(id); };
  const cdp = (method, params = {}) => Promise.race([new Promise(done => { pending.set(next, done); socket.send(JSON.stringify({ id: next++, method, params })); }), wait(8000).then(() => ({ failed: `${method} got no answer` }))]);
  return { cdp, value: async expression => (await cdp('Runtime.evaluate', { returnByValue: true, expression })).result?.value };
};
const edge = 'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe', quiet = ['--no-first-run', '--no-default-browser-check', '--disable-background-networking', '--remote-debugging-port=0'];
const phoneFolder = join(out, 'phone');
const browser = spawn(edge, ['--headless=new', ...quiet, '--disable-background-timer-throttling', `--user-data-dir=${phoneFolder}`, 'about:blank'], { stdio: 'ignore' });
const phone = await connect(phoneFolder, () => true);
await phone.cdp('Emulation.setDeviceMetricsOverride', { width: 412, height: 820, mobile: true, deviceScaleFactor: 2 });
const look = () => phone.value(`(() => { const v = document.getElementById('video'); return v && { state: document.body.dataset.state, message: document.getElementById('message').textContent,
  notice: document.getElementById('notice').textContent, frames: v.getVideoPlaybackQuality().totalVideoFrames, w: v.videoWidth, h: v.videoHeight, rect: (r => [r.left, r.top, r.width, r.height])(v.getBoundingClientRect()) }; })()`);
let shared;
const share = async id => {
  try { call('phone_stop'); } catch {}
  await wait(1200);
  shared = call('phone_windows').find(w => w.id === id);
  if (!shared) { say('WRONG the window is not in the list', call('phone_windows').map(w => `${w.id} ${w.app_name} ${w.title}`)); return false; }
  say('in front', ask('front', id));
  const given = call('phone_start', { id, pid: shared.pid, control: true, address: call('phone_addresses')[0] });
  await phone.cdp('Page.navigate', { url: 'about:blank' }); await phone.cdp('Page.navigate', { url: given.url });
  const began = Date.now();
  for (let n = 0; n < 120; n++) { await wait(250); const now = await look(); if (now?.state === 'live' && now.frames > 2) { say('live', { after: Date.now() - began, w: now.w, h: now.h, window: shared.rect }); await wait(1500); return true; } }
  say('WRONG the phone got no picture', { ...(await look()), status: call('phone_status').state });
  return false;
};
// A point of the screen, in the page of the phone. The picture is fitted into its place.
const at = async (x, y) => {
  const { rect: [left, top, w, h], w: vw, h: vh } = await look(), scale = Math.min(w / vw, h / vh);
  return { x: left + (w - vw * scale) / 2 + (x - shared.rect.x) / shared.rect.width * vw * scale, y: top + (h - vh * scale) / 2 + (y - shared.rect.y) / shared.rect.height * vh * scale };
};
const touch = (type, points) => phone.cdp('Input.dispatchTouchEvent', { type, touchPoints: points });
const tap = async (x, y) => { const p = await at(x, y); await touch('touchStart', [p]); await wait(60); await touch('touchEnd', []); await wait(900); };
// The finger goes up by the way, the page follows it.
const swipe = async (x, y, way) => { const p = await at(x, y); await touch('touchStart', [p]); for (let n = 1; n <= 10; n++) { await wait(60); await touch('touchMove', [{ x: p.x, y: p.y + way * n * 12 }]); } await touch('touchEnd', []); await wait(900); };
const trial = async (name, body) => { try { await body(); } catch (error) { say(`WRONG ${name}: ${error.message}`); } };

await trial('an ordinary window', async () => {
  const file = join(out, 'beside.txt');
  let text = '';
  await open(() => { try { text = readFileSync(file, 'utf8'); } catch {} return /ready/.test(text); }, tool, 'beside', file);
  say('the window', text.trim().split(/\r?\n/));
  console.log(ask('levels'));
  const id = Number(text.match(/ready (\d+)/)[1]), place = kind => text.match(new RegExp(`place ${kind} (-?\\d+) (-?\\d+)`)).slice(1).map(Number);
  if (!await share(id)) return;
  const pointer = ask('pointer');
  const since = async body => { const had = readFileSync(file, 'utf8').length; await body(); return readFileSync(file, 'utf8').slice(had).trim().split(/\r?\n/).join(' ; '); };
  const told = [];
  for (let n = 0; n < 4; n++) { const got = await since(() => tap(...place('Field'))); told.push({ got, right: /field down/.test(got) && /field up/.test(got), notice: (await look()).notice || undefined }); await wait(500); }
  say('taps on a drawn field', { right: told.every(t => t.right), told });
  const pressed = [];
  for (let n = 0; n < 3; n++) { const got = await since(() => tap(...place('Button'))); pressed.push({ got, right: /button click/.test(got), notice: (await look()).notice || undefined }); await wait(500); }
  say('taps on a button', { right: pressed.every(t => t.right), pressed });
  const rolled = [];
  for (const way of [-1, -1, 1]) { const got = await since(() => swipe(...place('ListBox'), way)); rolled.push({ way, got, right: /list top/.test(got), notice: (await look()).notice || undefined }); await wait(500); }
  say('swipes over a list', { right: rolled.every(t => t.right), rolled });
  say('the pointer', { right: pointer.split(' front')[0] === ask('pointer').split(' front')[0], before: pointer, after: ask('pointer') });
  spawnSync('taskkill', ['/F', '/FI', 'WINDOWTITLE eq For the phone']);
});
await trial('Notepad', async () => {
  const text = join(out, 'lines.txt');
  writeFileSync(text, Array.from({ length: 400 }, (_, n) => `Line ${n} of the text that the phone looks at`).join('\r\n'));
  let found;
  await open(() => (found = call('phone_windows').find(w => /lines/.test(w.title))), 'C:\\Windows\\System32\\notepad.exe', text);
  if (!found) { say('WRONG no window of Notepad', call('phone_windows').map(w => `${w.id} ${w.app_name} ${w.title}`)); return; }
  if (!await share(found.id)) return;
  const middle = () => [shared.rect.x + shared.rect.width * 0.3, shared.rect.y + shared.rect.height * 0.5];
  const before = ask('edit', found.id); await tap(...middle()); const after = ask('edit', found.id);
  say('a tap in Notepad sets the caret', { right: before !== after, before, after, notice: (await look()).notice || undefined });
  await swipe(...middle(), -1); const rolled = ask('edit', found.id);
  say('a swipe in Notepad', { right: rolled.split('first')[1] !== after.split('first')[1], before: after, after: rolled, notice: (await look()).notice || undefined });
  spawnSync('taskkill', ['/F', '/IM', 'notepad.exe']);
});
for (const [name, program] of [['Chrome', 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe'], ['Edge', edge]]) await trial(name, async () => {
  const folder = join(out, name); if (!existsSync(program)) { say(`no ${name} here`); return; }
  const page = join(out, `${name}.html`);
  writeFileSync(page, `<title>page of ${name}</title><body style="margin:0;height:6000px;background:linear-gradient(#cde,#345)"><script>window.got=[];for(const k of ['mousedown','mouseup','click','wheel'])addEventListener(k,e=>got.push([k,e.isTrusted,Math.round(e.clientX),Math.round(e.clientY)].join(' ')))</script>`);
  await open(() => existsSync(join(folder, 'DevToolsActivePort')), program, ...quiet, `--user-data-dir=${folder}`, '--window-position=250,150', '--window-size=800,650', `file:///${page.replaceAll('\\', '/')}`);
  const inside = await connect(folder, t => t.title === `page of ${name}` || t.url.startsWith('file:'));
  let found;
  for (let n = 0; n < 40 && !found; n++) { await wait(500); found = call('phone_windows').find(w => w.title.includes(`page of ${name}`)); }
  if (!found) { say(`WRONG no window of ${name}`, call('phone_windows').map(w => `${w.id} ${w.app_name} ${w.title}`)); return; }
  if (!await share(found.id)) return;
  const middle = () => [shared.rect.x + shared.rect.width / 2, shared.rect.y + shared.rect.height * 0.6];
  const taps = [], swipes = [];
  for (let n = 0; n < 4; n++) { await inside.value('got.length = 0'); await tap(...middle()); taps.push({ got: await inside.value("got.join(', ')"), notice: (await look()).notice || undefined }); await wait(500); }
  say(`taps in ${name}`, { right: taps.every(t => /click true/.test(t.got ?? '')), taps });
  for (const way of [-1, -1, 1]) { await inside.value('got.length = 0'); const from = await inside.value('Math.round(scrollY)'); await swipe(...middle(), way); swipes.push({ way, from, to: await inside.value('Math.round(scrollY)'), got: await inside.value("got.length + ' ' + (got[0] ?? '')"), notice: (await look()).notice || undefined }); await wait(500); }
  say(`swipes in ${name}`, { right: swipes.every(s => (s.to - s.from) * s.way < -20), swipes });
  say('the pointer', ask('pointer'));
});
console.log(ask('levels'));
browser.kill();
spawnSync(agent, ['--home', home, 'stop'], { env, timeout: 30_000 }); await wait(2500); backend.kill();
const logs = folder => { try { return readdirSync(folder); } catch { return []; } };
const all = folder => logs(folder).flatMap(name => { const path = join(folder, name); try { return statSync(path).isDirectory() ? all(path) : path.endsWith('.log') ? [path] : []; } catch { return []; } });
console.log(`=== backend output\n${readFileSync(written, 'utf8').slice(-3000)}`);
for (const file of all(home)) console.log(`=== log\n${readFileSync(file, 'utf8').split('\n').filter(line => /phone|WARN|ERROR/.test(line)).join('\n').slice(-30_000)}`);
process.exit(1);
