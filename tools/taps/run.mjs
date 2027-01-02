// Throwaway: posts a click and a scroll to one process in many ways and says which ones arrive. It always ends with an error.
import { spawn, spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
if (process.platform !== 'darwin') process.exit(1);
const root = resolve(import.meta.dirname, '../..');
const out = realpathSync(mkdtempSync(join(tmpdir(), 'taps-')));
const sh = line => spawnSync('/bin/sh', ['-c', line], { encoding: 'utf8' });
const wait = ms => new Promise(done => setTimeout(done, ms));
const tool = join(out, 'taps');
if (spawnSync('clang', ['-O1', '-fobjc-arc', '-Wall', join(root, 'tools/taps/taps.m'), '-o', tool, '-framework', 'Cocoa', '-framework', 'WebKit', '-framework', 'ApplicationServices'], { stdio: 'inherit' }).status) process.exit(1);
for (const service of ['Accessibility', 'PostEvent', 'ListenEvent', 'ScreenCapture'])
  sh(`sudo sqlite3 "/Library/Application Support/com.apple.TCC/TCC.db" "insert or replace into access (service, client, client_type, auth_value, auth_reason, auth_version) values ('kTCCService${service}', '${tool}', 1, 2, 4, 1)"`);
console.log(sh('sw_vers; sysctl -n machdep.cpu.brand_string').stdout);
const bundle = join(out, 'Taps.app'); mkdirSync(join(bundle, 'Contents/MacOS'), { recursive: true });
copyFileSync(tool, join(bundle, 'Contents/MacOS/Taps'));
writeFileSync(join(bundle, 'Contents/Info.plist'), `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleExecutable</key><string>Taps</string><key>CFBundleIdentifier</key><string>trial.taps</string>
<key>CFBundleName</key><string>Taps</string><key>CFBundlePackageType</key><string>APPL</string><key>NSHighResolutionCapable</key><true/></dict></plist>`);
const ways = ['now', 'f51', 'f51+place', 'f51+place+pause', 'nosource+f51+place', 'session+f51+place', 'sky+f51+place', 'f51+place+move', 'nsevent+place', 'nsevent+f51+place', 'nsevent+f51+place+move', 'global'];
const window = pid => { const t = spawnSync(tool, ['list', String(pid)], { encoding: 'utf8' }).stdout.trim().split(' ').map(Number); return t.length === 5 ? { id: t[0], x: t[1], y: t[2], w: t[3], h: t[4] } : null; };
const post = (way, pid, id, x, y, dy) => spawnSync(tool, ['post', way, String(pid), String(id), String(x), String(y), ...(dy ? [String(dy)] : [])], { encoding: 'utf8', timeout: 8000 }).stdout.trim();
const table = [];
let serial = 0;
for (const way of ways) {
  const said = join(out, `said-${++serial}.txt`);
  const app = spawn(join(bundle, 'Contents/MacOS/Taps'), ['app'], { stdio: ['ignore', openSync(said, 'a'), 'inherit'] });
  for (let n = 0; n < 60 && !(existsSync(said) && /READY/.test(readFileSync(said, 'utf8')) && /web ready/.test(readFileSync(said, 'utf8'))); n++) await wait(100);
  await wait(400);
  const id = Number(readFileSync(said, 'utf8').match(/WINDOW target (\d+)/)?.[1]);
  const list = sh(`lsappinfo front | xargs lsappinfo info -only name`).stdout.trim();
  const at = window(app.pid);
  const top = at.y + at.h - 500;
  const row = [way.padEnd(30)];
  if (at.id !== id) console.log(`the front window is ${at.id}, the target ${id}`);
  let pointer = '';
  for (const [name, x, y, dy, good] of [['scroll first', 300, 430, 90, /GOT scroll/], ['web scroll first', 400, 300, -90, /web scroll/], ['plain', 300, 60, 0, /plain down[\s\S]*plain up/], ['button', 170, 180, 0, /GOT button/], ['web', 100, 270, 0, /web click/], ['scroll', 300, 430, 90, /GOT scroll/], ['web scroll', 400, 300, -90, /web scroll/]]) {
    const had = readFileSync(said, 'utf8').length;
    pointer = post(way, app.pid, id, at.x + x, top + y, dy);
    await wait(250);
    const got = readFileSync(said, 'utf8').slice(had).trim();
    row.push(`${name} ${good.test(got) ? 'YES' : 'no '}`);
    console.log(`DETAIL ${way} | ${name} | front ${list} | ${pointer} | ${got.replaceAll('\n', ' ; ') || 'nothing arrived'}`);
  }
  if (way === 'f51+place') console.log(spawnSync(tool, ['post', 'dump+f51+place', String(app.pid), String(id), String(at.x + 300), String(top + 60)], { encoding: 'utf8' }).stdout);
  app.kill('SIGKILL');
  table.push(row);
}
// A page in Chrome, in an ordinary window.
const profile = join(out, 'browser');
const chrome = spawn('/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', ['--no-first-run', '--no-default-browser-check', '--disable-background-networking', '--remote-debugging-port=0',
  `--user-data-dir=${profile}`, '--window-position=200,100', '--window-size=900,700',
  `data:text/html,<title>page</title><body style="margin:0;height:5000px;background:%23cde"><script>window.got=[];for(const k of ['mousedown','mouseup','click','wheel'])addEventListener(k,e=>got.push(k+' '+e.isTrusted+' '+Math.round(e.clientX)+' '+Math.round(e.clientY)))</script>`], { stdio: 'ignore' });
let port = 0;
for (let n = 0; n < 150 && !port; n++) { await wait(200); try { port = Number(readFileSync(join(profile, 'DevToolsActivePort'), 'utf8').split('\n')[0]); } catch {} }
await wait(3000);
const tab = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find(t => t.type === 'page' && t.url.startsWith('data:'));
const socket = new WebSocket(tab.webSocketDebuggerUrl);
await new Promise((done, failed) => { socket.onopen = done; socket.onerror = failed; });
let next = 1; const pending = new Map();
socket.onmessage = event => { const { id, result } = JSON.parse(event.data); pending.get(id)?.(result); pending.delete(id); };
const ask = expression => Promise.race([new Promise(done => { pending.set(next, done); socket.send(JSON.stringify({ id: next++, method: 'Runtime.evaluate', params: { expression, returnByValue: true } })); }), wait(4000)]);
sh(`osascript -e 'tell application "Google Chrome" to activate'`); await wait(1000);
const at = window(chrome.pid);
console.log('chrome window', at, sh('lsappinfo front | xargs lsappinfo info -only name').stdout.trim());
for (const [n, way] of ways.entries()) {
  for (const [name, dy, good] of [['chrome', 0, /click true/], ['chrome scroll', -90, /wheel true/]]) {
    await ask('got.length=0;scrollTo(0,0)');
    const pointer = post(way, chrome.pid, at.id, at.x + 450, at.y + 450, dy);
    await wait(300);
    const found = (await ask(`got.join(' ; ')+' | y '+scrollY`))?.result?.value ?? 'no answer';
    table[n].push(`${name} ${good.test(found) ? 'YES' : 'no '}`);
    console.log(`DETAIL ${way} | ${name} | ${pointer} | ${found}`);
  }
}
for (const row of table) console.log(`TAP ${row.join('  ')}`);
chrome.kill('SIGKILL');
process.exit(1);
