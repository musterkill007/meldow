// Throwaway: a phone looks at one window of this Mac while another trial runs beside it, and taps into it at the end.
// phone.mjs <agent> <home> <folder>: writes <folder>/live when the picture is there, ends after <folder>/stop.
import { spawn, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, openSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
const [agent, home, folder] = process.argv.slice(2);
mkdirSync(folder, { recursive: true });
const sh = line => spawnSync('/bin/sh', ['-c', line], { encoding: 'utf8' });
const wait = ms => new Promise(done => setTimeout(done, ms));
const say = (what, found) => console.log(`PHONE ${new Date().toISOString().slice(11, 23)} ${what}${found === undefined ? '' : ` ${JSON.stringify(found)}`}`);
const call = (name, body) => {
  const done = spawnSync(agent, ['--home', home, 'call', name, ...(body ? [JSON.stringify(body)] : [])], { encoding: 'utf8', timeout: 20_000 });
  if (done.status !== 0) throw new Error(`${name}: ${`${done.stderr}${done.stdout}`.trim().slice(-300)}`);
  return JSON.parse(done.stdout || 'null');
};
const app = join(folder, 'Beside.app');
mkdirSync(join(app, 'Contents/MacOS'), { recursive: true });
const made = spawnSync('clang', ['-O2', '-fobjc-arc', '-Wall', '-framework', 'Cocoa', join(import.meta.dirname, 'beside.m'), '-o', join(app, 'Contents/MacOS/Beside')], { stdio: 'inherit' });
if (made.status !== 0) { say('WRONG the window for the phone was not built'); process.exit(1); }
writeFileSync(join(app, 'Contents/Info.plist'), `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleExecutable</key><string>Beside</string><key>CFBundleIdentifier</key><string>trial.beside</string>
<key>CFBundleName</key><string>Beside</string><key>CFBundlePackageType</key><string>APPL</string>
<key>NSHighResolutionCapable</key><true/></dict></plist>`);
const printed = join(folder, 'beside.txt');
const beside = spawn(join(app, 'Contents/MacOS/Beside'), [], { stdio: ['ignore', openSync(printed, 'a'), 'inherit'] });
// Not the browser of the trial beside this one: that one is ended by its name.
const browser = ['/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge', '/Applications/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing',
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'].find(existsSync);
const profile = join(folder, 'browser');
const phone = spawn(browser, ['--headless=new', '--no-first-run', '--no-default-browser-check', '--disable-background-networking', '--disable-background-timer-throttling',
  '--remote-debugging-port=0', `--user-data-dir=${profile}`, 'about:blank'], { stdio: 'ignore' });
say('browser', browser?.split('/').pop());
let port = 0;
for (let n = 0; n < 150 && !port; n++) { await wait(200); try { port = Number(readFileSync(join(profile, 'DevToolsActivePort'), 'utf8').split('\n')[0]); } catch {} }
const tab = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find(t => t.type === 'page');
const socket = new WebSocket(tab.webSocketDebuggerUrl);
await new Promise((done, failed) => { socket.onopen = done; socket.onerror = failed; });
let next = 1;
const pending = new Map();
socket.onmessage = event => { const { id, result, error } = JSON.parse(event.data); pending.get(id)?.(error ? { failed: error.message } : result); pending.delete(id); };
const cdp = (method, params = {}) => Promise.race([new Promise(done => { pending.set(next, done); socket.send(JSON.stringify({ id: next++, method, params })); }),
  wait(8000).then(() => ({ failed: `${method} got no answer` }))]);
const look = async () => (await cdp('Runtime.evaluate', { returnByValue: true, expression: `(() => { const v = document.getElementById('video');
  return v && { state: document.body.dataset.state, message: document.getElementById('message').textContent, notice: document.getElementById('notice').textContent,
    frames: v.getVideoPlaybackQuality().totalVideoFrames, w: v.videoWidth, h: v.videoHeight, at: (r => [r.left + r.width / 2, r.top + r.height / 2])(v.getBoundingClientRect()),
    // The colour of the page at its upper edge, where nothing else is drawn.
    page: (() => { if (!v.videoWidth) return null; const c = document.createElement('canvas'); c.width = 48; c.height = 36; const x = c.getContext('2d'); x.drawImage(v, 0, 0, 48, 36);
      const [r, g, b] = x.getImageData(24, 8, 1, 1).data; return r > 200 && g > 200 && b > 200 ? 'white' : r > 180 && g < 110 && b < 110 ? 'red' : g > 150 && r < 120 ? 'green' : [r, g, b].join(' '); })() }; })()` })).result?.value;
await cdp('Emulation.setDeviceMetricsOverride', { width: 412, height: 820, mobile: true, deviceScaleFactor: 2 });
const share = async control => {
  const window = call('phone_windows').find(w => w.app_name === 'Beside');
  if (!window) throw new Error('the window is not in the list');
  const given = call('phone_start', { id: window.id, pid: window.pid, control, address: call('phone_addresses')[0] });
  await cdp('Page.navigate', { url: 'about:blank' });
  const gone = await cdp('Page.navigate', { url: given.url });
  const began = Date.now();
  for (let n = 0; n < 120; n++) { await wait(250); const now = await look(); if (now?.state === 'live' && now.frames > 2) { say('live', { after: Date.now() - began, w: now.w, h: now.h }); return true; } }
  say('WRONG the phone got no picture', { ...(await look()), status: call('phone_status').state, gone: gone.failed ?? gone.errorText });
  return false;
};
const again = async control => { try { return await share(control); } catch (error) { say(`WRONG ${error.message}`); return false; } };
let live = await again(false);
writeFileSync(join(folder, 'live'), '');
const total = { seconds: 0, live: 0, pictures: 0, ended: 0, still: [] };
let before = await look(), since = 0, state = before?.state;
while (!existsSync(join(folder, 'stop')) && total.seconds < 2400) {
  await wait(1000);
  total.seconds++;
  const now = await look();
  if (now?.state !== state) { say(`the page is ${now?.state}`, { message: now?.message, status: (() => { try { return call('phone_status').state; } catch (error) { return error.message; } })() }); state = now?.state; }
  const more = Math.max(0, (now?.frames ?? 0) - (before?.frames ?? 0));
  total.pictures += more;
  if (state === 'live') total.live++;
  if (more) { if (since && Date.now() - since > 2500) { const gap = Date.now() - since; total.still.push(gap); say(`no new picture for ${gap} ms`); } since = 0; } else since ||= Date.now() - 1000;
  if (!now || ['ended', 'error'].includes(state)) { total.ended++; say('WRONG the session has ended', { message: now?.message }); await wait(1500); await again(false); state = (await look())?.state; since = 0; }
  before = await look() ?? now;
}
say('beside the other trial', { ...total, right: total.ended === 0 && total.still.every(ms => ms < 6000) && total.live > total.seconds * 0.95 });
// A tap of the phone, with the window in front and nobody at the Mac.
try { call('phone_stop'); } catch (error) { say(`WRONG ${error.message}`); }
await wait(2500);
say('after stopping at the computer', { page: (await look())?.state, status: call('phone_status').state });
spawnSync('open', [app]);
spawnSync('/bin/sh', ['-c', "osascript -e 'tell application id \"trial.beside\" to activate'"], { stdio: 'ignore', timeout: 10_000 });
await wait(2000);
if (await again(true)) {
  const clicks = () => readFileSync(printed, 'utf8').split('\n').filter(line => line.startsWith('clicked')).length;
  const at = clicks();
  let arrived = 0;
  const told = [];
  // Three by a mouse in the browser, then five by a finger, as a real phone does.
  for (let n = 0; n < 8; n++) {
    await wait(1500);
    const now = await look(), had = clicks(), finger = n >= 3;
    const control = (await cdp('Runtime.evaluate', { returnByValue: true, expression: "document.getElementById('control').textContent.trim() + ' ' + document.getElementById('control').ariaPressed" })).result?.value;
    if (finger) {
      await cdp('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: now.at[0], y: now.at[1] }] });
      await wait(60);
      await cdp('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    } else for (const type of ['mousePressed', 'mouseReleased']) await cdp('Input.dispatchMouseEvent', { type, x: now.at[0], y: now.at[1], button: 'left', clickCount: 1 });
    await wait(700);
    const came = clicks() > had;
    arrived += came;
    told.push({ by: finger ? 'finger' : 'mouse', came, control, state: now.state, at: now.at.map(Math.round), notice: (await look())?.notice || undefined });
  }
  say('taps of the phone', { right: arrived >= 7, arrived, of: 8, clicks: clicks() - at, front: sh("lsappinfo front | xargs lsappinfo info -only name").stdout.trim(), told });
  say('what the window said', readFileSync(printed, 'utf8').split('\n').slice(-6));
  await cdp('Runtime.evaluate', { expression: "document.getElementById('stop').click()" });
  await wait(2500);
  say('after stopping at the phone', { page: (await look())?.state, status: call('phone_status').state });
}
// The network to the phone stands still while the person turns the page once. Which page does the phone show afterwards?
for (const seconds of [3, 5, 1.5, 3]) {
  try { call('phone_stop'); } catch {}
  await wait(2500);
  if (!await again(false)) continue;
  beside.kill('SIGUSR1');
  await wait(3000);
  const old = (await look())?.page, address = call('phone_addresses')[0];
  const shut = sh(`printf 'block drop quick on lo0 inet proto udp from ${address} to ${address}\\n' | sudo pfctl -q -f - -E`);
  const began = Date.now();
  await wait(1000);
  beside.kill('SIGUSR2');
  await wait(seconds * 1000 - 1000);
  sh('sudo pfctl -q -F rules; sudo pfctl -q -d');
  const opened = Date.now(), states = [];
  let fresh = null;
  for (let n = 0; n < 130 && !fresh; n++) {
    const now = await look();
    if (now && states.at(-1)?.split(' ')[0] !== now.state) states.push(`${now.state} ${Date.now() - opened}`);
    if (now?.page && now.page !== old && now.state === 'live') fresh = Date.now() - opened;
    else await wait(250);
  }
  const last = await look();
  say(`a turned page after ${seconds} s without a network`, { right: fresh !== null, 'new page after ms': fresh, old, page: last?.page, state: last?.state, states, shut: shut.status === 0 ? undefined : shut.stderr.slice(-200), outage: opened - began });
}
beside.kill(); phone.kill();
rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
process.exit(0);
