// Injected only into the Android trial. Simulate signaling and window capture,
// but run both WebRTC transports, decoding and the actual viewer in WebView.
(() => {
  'use strict';
  const hostFetch = window.fetch.bind(window);
  const id = key => document.getElementById(key);
  const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
  const state = () => document.body?.dataset.state;
  const key = n => 'ABC'[n].repeat(43);
  const h264 = c => c.mimeType.toLowerCase() === 'video/h264';
  const profile = c => /(?:^|;)\s*profile-level-id=([a-f0-9]{6})(?:;|$)/i.exec(c.sdpFmtpLine)?.[1].toLowerCase();
  const mode1 = c => /(?:^|;)\s*packetization-mode=1(?:;|$)/i.test(c.sdpFmtpLine);
  const desktop = c => h264(c) && mode1(c) && profile(c) === '42e01f';
  const stats = { connections: 0, taps: 0, scrolls: 0, decoded: 0, paused: 0, live: 0, visibility: 0,
    step: 'page', offered: 0, answered: 0, webview: Number(navigator.userAgent.match(/Chrome\/(\d+)/)?.[1]) };
  const width = 640, height = 400;
  let stage = 'boot', failed, session, stopped = false;

  const fail = name => { failed ||= name; };
  function check(condition, name) {
    if (!condition) { fail(name); throw new Error(name); }
  }
  async function wait(test, limit = 6500) {
    const until = performance.now() + limit;
    while (!test()) {
      if (failed || performance.now() >= until) throw new Error(stage);
      await pause(80);
    }
    if (failed) throw new Error(failed);
  }
  async function report(extra = {}) {
    const result = await hostFetch('/fixture', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ ...stats, stage: failed || stage, state: state(), rtc: session?.pc.connectionState,
        ice: session?.pc.iceConnectionState, width: id('video')?.videoWidth, ...extra }),
    });
    check(result.ok, 'fixture_action');
  }

  // Colored borders distinguish rendered video from controls and black/white frames.
  const source = document.createElement('canvas');
  source.width = width; source.height = height;
  const ctx = source.getContext('2d');
  let tick = 0;
  function draw() {
    ctx.fillStyle = '#143353'; ctx.fillRect(0, 0, width, height);
    ctx.fillStyle = '#fff'; ctx.fillRect(18, 18, 604, 364);
    ctx.fillStyle = '#143353';
    ctx.font = 'bold 32px sans-serif'; ctx.fillText('Meldow', 46, 77);
    ctx.font = '24px sans-serif'; ctx.fillText('Android   /   WebRTC', 46, 117);
    for (let i = 0; i < 8; i++) {
      const value = 95 + Math.sin(i + tick / 10) * 36 + i * 8;
      ctx.fillStyle = i === 7 ? '#ff7351' : '#32ac98';
      ctx.fillRect(46 + i * 70, 343 - value, 52, value);
    }
    tick++;
  }
  const probe = document.createElement('canvas').getContext('2d', { willReadFrequently: true });
  function rendered() {
    const video = id('video');
    if (state() !== 'live' || video.videoWidth !== width || video.videoHeight !== height) return false;
    probe.drawImage(video, 0, 0, 64, 40);
    const [r, g, b] = probe.getImageData(0, 0, 1, 1).data;
    const [white] = probe.getImageData(55, 7, 1, 1).data;
    return b > g + 12 && g > r + 12 && white > 200;
  }

  // Chrome for Android may advertise different encoder and decoder H.264
  // levels. Keep every original payload, fmtp and fallback. Rank compatible
  // profiles first in the synthetic peer's offered m-line only.
  function preferDesktop(sdp, encoders, decoders) {
    const ranks = new Map();
    for (const [, pt] of sdp.matchAll(/^a=rtpmap:(\d+) H264\/90000/gim)) {
      const fmtp = sdp.split('\r\n').find(l => l.startsWith('a=fmtp:' + pt + ' '));
      const c = { mimeType: 'video/H264', sdpFmtpLine: fmtp?.slice(fmtp.indexOf(' ') + 1) };
      const code = profile(c);
      if (!code || !mode1(c)) continue;
      const matches = other => h264(other) && mode1(other) && (
        profile(other) === code || (profile(other)?.slice(0, 4) === code.slice(0, 4)
          && c.sdpFmtpLine.includes('level-asymmetry-allowed=1') && other.sdpFmtpLine.includes('level-asymmetry-allowed=1')));
      if (encoders.some(matches) && decoders.some(matches)) {
        ranks.set(pt, desktop(c) ? 0 : code.startsWith('42e0') ? 1 : 2);
      }
    }
    stats.preference = ranks.size ? 'h264' : 'default';
    return sdp.replace(/^(m=video \S+ \S+ )([^\r\n]+)/m, (_, prefix, list) =>
      prefix + list.split(' ').sort((a, b) => (ranks.get(a) ?? 3) - (ranks.get(b) ?? 3)).join(' '));
  }

  async function offer() {
    const number = stats.connections;
    check(number < 2 && !stopped, 'unexpected_connection');
    stats.step = 'transport';
    const pc = new RTCPeerConnection({ iceServers: [] });
    stats.step = 'channel';
    const dc = pc.createDataChannel('meldow-phone');
    stats.step = 'draw';
    draw();
    stats.step = 'canvas';
    const stream = source.captureStream(12);
    const track = stream.getVideoTracks()[0];
    stats.step = 'video';
    const sender = pc.addTrack(track, stream);
    // Prefer the desktop profile when this Android image can both encode and
    // decode it. Some AVDs can decode H.264 but have only a VP8 encoder.
    const sendCodecs = window.RTCRtpSender?.getCapabilities?.('video')?.codecs || [];
    const recvCodecs = window.RTCRtpReceiver?.getCapabilities?.('video')?.codecs || [];
    stats.h264 = Number(recvCodecs.some(h264));
    stats.h264Sender = Number(sendCodecs.some(h264));
    stats.send42e01f = Number(sendCodecs.some(desktop));
    stats.recv42e01f = Number(recvCodecs.some(desktop));
    const profiles = codecs => [...new Set(codecs.filter(c => h264(c) && mode1(c)).map(profile).filter(Boolean))].join('_');
    stats.recvProfiles = profiles(recvCodecs);
    stats.sendProfiles = profiles(sendCodecs);
    const timer = setInterval(draw, 90);
    const send = message => dc.send(JSON.stringify(message));
    const start = performance.now();
    const clock = () => Math.floor(performance.now() - start);
    let authorized = false;
    session = { pc, dc, track, sender, send,
      close() { clearInterval(timer); track.stop(); dc.close(); pc.close(); } };
    dc.onmessage = event => {
      const m = JSON.parse(event.data);
      if (!authorized) {
        if (m.type !== 'auth' || m.key !== key(number)) return fail('wrong_auth');
        authorized = true;
        stats.connections++;
        send({ type: 'live', clock: clock(), title: 'Meldow', control: number === 0, key: key(number + 1) });
      } else if (m.type === 'ping') {
        send({ type: 'pong', clock: clock() });
      } else if (m.type === 'visibility') {
        stats.visibility++;
      } else if (m.type === 'tap' || m.type === 'scroll') {
        if (number !== 0 || state() !== 'live') return fail('unauthorized_input');
        if (!Number.isInteger(m.frame) || !Number.isSafeInteger(m.at) || m.at > clock() + 2) return fail('input_stamp');
        if (m.width !== width || m.height !== height || !(m.x >= 0 && m.x <= 1 && m.y >= 0 && m.y <= 1)) {
          return fail('input_geometry');
        }
        if (m.type === 'tap') {
          if (Math.abs(m.x - 0.5) > 0.05 || Math.abs(m.y - 0.5) > 0.05) return fail('wrong_tap');
          stats.taps++;
        } else {
          if (!(m.dy > 0)) return fail('wrong_scroll');
          stats.scrolls++;
        }
      } else if (m.type === 'stop') {
        stopped = true;
      }
    };
    stats.step = 'local_offer';
    await pc.setLocalDescription(await pc.createOffer());
    stats.step = 'candidates';
    const began = performance.now();
    await wait(() => {
      const sdp = pc.localDescription.sdp;
      stats.candidates = (sdp.match(/^a=candidate:/gm) || []).length;
      return stats.candidates > 0 && (pc.iceGatheringState === 'complete' ||
        (performance.now() - began > 1200 && /^a=candidate:.* udp /im.test(sdp)));
    }, 11000);
    stats.step = 'offer_sent';
    stats.offered++;
    return { id: 'd'.repeat(32), sdp: preferDesktop(pc.localDescription.sdp, sendCodecs, recvCodecs) };
  }
  async function signal(url, options) {
    stats.step = 'request';
    const target = new URL(url, location.href);
    const body = options.body;
    const sent = [target.href, body, JSON.stringify(options.headers)].join(' ');
    check(![0, 1, 2].some(n => sent.includes(key(n))), 'secret_in_request');
    check(target.origin === location.origin && options.method === 'POST', 'unexpected_request');
    if (target.pathname === '/offer') {
      check(JSON.parse(body).hint === key(stats.connections).slice(0, 16), 'wrong_hint');
      return new Response(JSON.stringify(await offer()), { headers: { 'Content-Type': 'application/json' } });
    }
    check(target.pathname === '/answer', 'unexpected_route');
    const answer = JSON.parse(body);
    check(answer.id === 'd'.repeat(32), 'wrong_session');
    stats.step = 'answer';
    await session.pc.setRemoteDescription({ type: 'answer', sdp: answer.sdp });
    stats.answered++;
    stats.step = 'answered';
    return new Response(null, { status: 204 });
  }
  window.fetch = async (url, options) => {
    try {
      return await signal(url, options);
    } catch (error) {
      stats.fault = error.name;
      fail('signaling');
      throw error;
    }
  };

  function point(button, dy = 0) {
    const b = id(button).getBoundingClientRect();
    const x = b.left + b.width / 2, y = b.top + b.height / 2 + dy;
    const el = document.elementFromPoint(x, y);
    check(el && id(button).contains(el), 'target_occluded');
    const [left, top] = window.trialOrigin;
    return [left + Math.round(x * devicePixelRatio), top + Math.round(y * devicePixelRatio)];
  }
  const tap = button => report({ action: 'tap', points: point(button) });
  async function freshVideo() {
    await wait(rendered, 27000);
    const video = id('video');
    const previous = video.getVideoPlaybackQuality().totalVideoFrames;
    await wait(() => video.getVideoPlaybackQuality().totalVideoFrames >= previous + 3);
    stats.decoded += video.getVideoPlaybackQuality().totalVideoFrames - previous;
    stats.live++;
    const all = await session.pc.getStats();
    all.forEach(s => {
      if (s.type === 'outbound-rtp' && s.kind === 'video') {
        const codec = all.get(s.codecId);
        stats.codec = codec?.mimeType?.split('/')[1] || 'unknown';
        if (codec && h264(codec)) stats.profile = profile(codec);
      }
    });
  }
  async function run() {
    stage = 'first_picture';
    await report();
    await freshVideo();
    stage = 'locate_view';
    await wait(() => window.trialOrigin);
    check(!location.hash && stats.connections === 1, 'fragment_retained');
    await report({ action: 'portrait' });
    stage = 'touch';
    await tap('stage');
    await wait(() => stats.taps === 1);
    stage = 'scroll';
    await report({ action: 'swipe', points: [...point('stage', 32), ...point('stage', -32)] });
    await wait(() => stats.scrolls > 0);
    stage = 'input_reasons';
    const notices = new Set();
    for (const reason of ['focus', 'covered', 'geometry', 'busy', 'permission', 'stale', 'delivery']) {
      const previous = id('notice').textContent;
      session.send({ type: 'error', reason });
      await wait(() => id('notice').textContent && id('notice').textContent !== previous);
      notices.add(id('notice').textContent);
      check(state() === 'live', 'input_refusal_ended_video');
    }
    stats.reasons = notices.size;
    check(stats.reasons === 7, 'ambiguous_refusals');
    stage = 'manual_view_only';
    await tap('control');
    await wait(() => id('control').getAttribute('aria-pressed') === 'false');
    await tap('stage');
    await pause(500);
    check(stats.taps === 1, 'view_only_sent_tap');
    stage = 'zoom';
    await tap('zoomIn');
    await wait(() => parseInt(id('fit').textContent) > 100);
    await tap('fit');
    await wait(() => parseInt(id('fit').textContent) === 100);
    stage = 'pause';
    await session.sender.replaceTrack(null);
    session.send({ type: 'paused' });
    await wait(() => state() === 'paused');
    stats.paused++;
    stage = 'resume';
    session.send({ type: 'resumed' });
    await session.sender.replaceTrack(session.track);
    await freshVideo();
    stage = 'rotate';
    await report({ action: 'rotate' });
    await wait(() => innerWidth > innerHeight && rendered(), 11000);
    await pause(700);
    await report({ action: 'landscape' });
    stage = 'reconnect';
    session.close();
    await wait(() => stats.connections === 2, 32000);
    await freshVideo();
    stage = 'remote_view_only';
    check(id('control').disabled && id('control').getAttribute('aria-pressed') === 'false', 'control_not_revoked');
    await tap('stage');
    await pause(500);
    check(stats.taps === 1, 'revoked_input');
    stage = 'stop';
    await tap('stop');
    await wait(() => state() === 'ended' && !id('video').srcObject);
    await pause(1200);
    check(stopped && stats.connections === 2 && state() === 'ended' && !failed, 'stop_failed');
    session.close();
    stage = 'complete';
  }
  window.addEventListener('load', () => {
    run().then(() => report({ complete: true, success: true }))
      .catch(() => report({ complete: true, success: false }));
  });
})();
