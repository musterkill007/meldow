// Hosted interoperability check. A Rust sender replays the H.264 test card
// through the production signaling endpoint and an unmodified phone page.
import { spawn, spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

const env = process.env;
if (env.GITHUB_ACTIONS !== 'true' || env.RUNNER_ENVIRONMENT !== 'github-hosted' ||
    env.RUNNER_OS !== 'Windows' || process.platform !== 'win32' || !env.RUNNER_TEMP) {
  throw new Error('This trial needs an isolated GitHub-hosted Windows desktop.');
}
if (typeof WebSocket !== 'function') throw new Error('Node with native WebSocket support is required.');
const browser = [env.ProgramFiles, env['ProgramFiles(x86)']].filter(Boolean).flatMap(root => [
  join(root, 'Google/Chrome/Application/chrome.exe'),
  join(root, 'Microsoft/Edge/Application/msedge.exe'),
]).find(existsSync);
if (!browser) throw new Error('No Chromium installation on this runner.');

const scratch = await mkdtemp(join(env.RUNNER_TEMP, 'phone-trial-'));
const invitation = join(scratch, 'invite');
const profile = join(scratch, 'browser');
let sender, chrome, socket;
let stage = 'startup';
const metrics = { page: 0, script: 0, offer: 0, answer: 0, h264: false, decoded: 0, clicks: 0 };

function requireStep(ok) {
  if (!ok) throw new Error(stage);
}

function launch(exe, args, environment = env) {
  // Never forward paths, invite fragments, session descriptions or browser logs.
  const child = spawn(exe, args, { env: environment, stdio: 'ignore', windowsHide: true });
  child.on('error', () => { child.failed = true; });
  return child;
}

function terminate(child) {
  if (child?.pid && child.exitCode === null && child.signalCode === null) {
    spawnSync('taskkill.exe', ['/pid', String(child.pid), '/t', '/f'], { stdio: 'ignore', timeout: 8000 });
  }
}

async function waitFor(test, ms = 10000) {
  const deadline = Date.now() + ms;
  do {
    const result = await test();
    if (result) return result;
    requireStep(!sender.failed && !chrome?.failed && (!chrome || chrome.exitCode === null));
    if (stage !== 'stop' && stage !== 'sender exit') requireStep(sender.exitCode === null);
    await delay(125);
  } while (Date.now() < deadline);
  throw new Error(stage);
}

async function connect() {
  const port = await waitFor(async () => {
    const text = await readFile(join(profile, 'DevToolsActivePort'), 'utf8').catch(() => '');
    return Number(text.split('\n')[0]);
  }, 20000);
  const tab = await waitFor(async () => {
    const response = await fetch('http://127.0.0.1:' + port + '/json/list', { signal: AbortSignal.timeout(3000) });
    return (await response.json()).find(t => t.type === 'page' && t.url === 'about:blank');
  });
  socket = new WebSocket(tab.webSocketDebuggerUrl);
  let next = 1;
  const pending = new Map();
  socket.onmessage = event => {
    const { id, result, error, method, params } = JSON.parse(event.data);
    if (method === 'Network.responseReceived') {
      const { pathname } = new URL(params.response.url);
      if (pathname === '/') metrics.page = params.response.status;
      if (pathname === '/phone.js') metrics.script = params.response.status;
      if (pathname === '/offer' && !metrics.offer) metrics.offer = params.response.status;
      if (pathname === '/answer') metrics.answer = params.response.status;
    }
    if (method === 'Network.requestWillBeSent' && params.request.url.endsWith('/answer')) {
      const body = params.request.postData ||
        (params.request.postDataEntries || []).map(e => Buffer.from(e.bytes || '', 'base64').toString()).join('');
      metrics.h264 = /a=rtpmap:\d+ H264\/90000/i.test(body);
    }
    if (pending.has(id)) pending.get(id)(error ? null : result);
  };
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(stage)), 8000);
    socket.onopen = () => { clearTimeout(timer); resolve(); };
    socket.onerror = () => { clearTimeout(timer); reject(new Error(stage)); };
  });
  return (method, params = {}) => new Promise((resolve, reject) => {
    const id = next++;
    const timer = setTimeout(() => { pending.delete(id); reject(new Error(stage)); }, 9000);
    pending.set(id, result => {
      clearTimeout(timer);
      pending.delete(id);
      if (result) resolve(result);
      else reject(new Error(stage));
    });
    socket.send(JSON.stringify({ id, method, params }));
  });
}

async function exercise(url) {
  stage = 'browser';
  chrome = launch(browser, ['--headless=new', '--no-first-run', '--no-default-browser-check',
    '--disable-background-networking', '--remote-debugging-port=0', '--user-data-dir=' + profile, 'about:blank']);
  const cdp = await connect();
  async function evaluate(fn, ...args) {
    const expression = '(' + fn.toString() + ')(...' + JSON.stringify(args) + ')';
    const reply = await cdp('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    requireStep(!reply.exceptionDetails);
    return reply.result.value;
  }
  async function click(id) {
    const point = await evaluate(name => {
      const button = document.getElementById(name);
      const rect = button.getBoundingClientRect();
      const x = rect.left + rect.width / 2, y = rect.top + rect.height / 2;
      return !button.disabled && button.contains(document.elementFromPoint(x, y)) && { x, y };
    }, id);
    requireStep(point);
    for (const type of ['mousePressed', 'mouseReleased']) {
      await cdp('Input.dispatchMouseEvent', { type, ...point, button: 'left', clickCount: 1 });
    }
    metrics.clicks++;
  }

  await cdp('Network.enable', { maxPostDataSize: 32768 });
  await cdp('Emulation.setDeviceMetricsOverride', { width: 412, height: 820, mobile: true, deviceScaleFactor: 2 });
  stage = 'connect';
  const nav = await cdp('Page.navigate', { url });
  requireStep(!nav.errorText);
  await waitFor(() => metrics.page === 200 && metrics.script === 200);
  await waitFor(async () => {
    const state = await evaluate(() => document.body?.dataset.state);
    if (['live', 'connecting', 'retrying', 'error', 'ended', 'paused'].includes(state)) metrics.state = state;
    if (state === 'paused') metrics.waitedForWindow = true;
    return state === 'live';
  }, 33000);

  requireStep(metrics.waitedForWindow === true);
  stage = 'decode';
  await waitFor(() => metrics.h264 && metrics.offer === 200 && metrics.answer >= 200 && metrics.answer < 300);
  const samples = await cdp('Runtime.evaluate', {
    expression: `new Promise(resolve => {
      const video = document.getElementById('video');
      let count = 0;
      function presented() {
        if (++count === 3) resolve(count);
        else video.requestVideoFrameCallback(presented);
      }
      video.requestVideoFrameCallback(presented);
    })`,
    awaitPromise: true,
    returnByValue: true,
  });
  metrics.decoded = samples.result.value;
  requireStep(metrics.decoded === 3);
  await waitFor(async () => {
    const result = await evaluate(() => {
      const video = document.getElementById('video');
      if (video.videoWidth !== 640 || video.videoHeight !== 360 || video.readyState < 2) return null;
      const canvas = document.createElement('canvas');
      canvas.width = 64;
      canvas.height = 36;
      const ctx = canvas.getContext('2d');
      ctx.drawImage(video, 0, 0, 64, 36);
      const pixels = ctx.getImageData(0, 0, 64, 36).data;
      let low = 255, high = 0;
      for (let i = 0; i < pixels.length; i += 4) {
        const lum = (pixels[i] + 2 * pixels[i + 1] + pixels[i + 2]) / 4;
        low = Math.min(low, lum);
        high = Math.max(high, lum);
      }
      return { contrast: Math.round(high - low) };
    });
    if (result) Object.assign(metrics, result);
    return metrics.contrast > 12;
  });
  requireStep(await evaluate(() => location.hash === '' && document.getElementById('control').disabled));
  stage = 'consumed invitation';
  // The public admission prefix must stop working as soon as the QR is used.
  metrics.replay = await evaluate(async hint => {
    const response = await fetch('/offer', {
      method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ hint }),
    });
    return response.status;
  }, new URL(url).hash.slice(1, 17));
  requireStep(metrics.replay === 403);
  metrics.directory = await evaluate(async () => (await fetch('/windows')).status);
  requireStep(metrics.directory === 404);
  stage = 'zoom';
  const width = await evaluate(() => document.getElementById('video').getBoundingClientRect().width);
  requireStep(width > 0);
  await click('zoomIn');
  await waitFor(() => evaluate(w => document.getElementById('video').getBoundingClientRect().width > w * 1.4, width));
  stage = 'fit';
  await click('fit');
  await waitFor(() => evaluate(w => Math.abs(document.getElementById('video').getBoundingClientRect().width - w) < 1, width));
  stage = 'stop';
  await click('stop');
  await waitFor(() => evaluate(() => document.body.dataset.state === 'ended' && !document.getElementById('video').srcObject));
  metrics.state = 'ended';
  stage = 'sender exit';
  await waitFor(() => sender.exitCode !== null, 14000);
  requireStep(sender.exitCode === 0);
  // Let Chrome flush and close its disposable profile before removing it.
  await cdp('Browser.close').catch(() => {});
}

try {
  stage = 'Rust fixture';
  sender = launch('cargo', ['test', '--locked', '-p', 'oink-agent', '--features', 'phone-trial',
    '--lib', 'phone::trial::hosted_sender', '--', '--ignored', '--nocapture'],
    { ...env, MELDOW_TRIAL_INVITE: invitation });
  const url = await waitFor(async () => {
    const value = (await readFile(invitation, 'utf8').catch(() => '')).trim();
    return /^http:\/\/127\.0\.0\.1:\d{1,5}\/#[-\w]{43}$/.test(value) && value;
  }, 90000);
  await exercise(url);
  console.log('Rust to Chromium trial passed', metrics);
} catch {
  console.error('Rust to Chromium trial failed', { stage, ...metrics, exit: sender?.exitCode });
  process.exitCode = 1;
} finally {
  socket?.close();
  terminate(sender);
  terminate(chrome);
  await rm(scratch, { recursive: true, force: true, maxRetries: 6, retryDelay: 200 });
}
