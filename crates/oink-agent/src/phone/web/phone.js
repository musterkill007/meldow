(() => {
  'use strict';

  // The fragment is never sent to the HTTP server. Keep the credential in this
  // tab only. Reopening a link cannot resume an already paired session.
  const valid = value => typeof value === 'string' && /^[A-Za-z0-9_-]{43}$/.test(value);
  let key = location.hash.slice(1);
  if (location.hash) history.replaceState(null, '', location.pathname);

  const $ = id => document.getElementById(id);
  const stage = $('stage');
  const video = $('video');
  const control = $('control');
  const zh = /^zh/i.test(navigator.language);
  const t = (chinese, english) => zh ? chinese : english;
  document.documentElement.lang = zh ? 'zh-CN' : 'en';
  $('stop').querySelector('span').textContent = t('结束', 'End');
  $('retry').textContent = t('重新连接', 'Reconnect');
  $('zoomIn').ariaLabel = t('放大', 'Zoom in');
  $('zoomOut').ariaLabel = t('缩小', 'Zoom out');
  $('fit').ariaLabel = t('适应屏幕', 'Fit to screen');
  $('fullscreen').hidden = !document.fullscreenEnabled;
  $('fullscreen').ariaLabel = t('全屏', 'Full screen');

  const rescan = t('请在电脑的 Meldow 中重新生成二维码，再用手机扫码。',
    'Create a new QR code in Meldow on your computer, then scan it with your phone.');
  const expectedWifi = t('请确保手机和电脑连接同一个可信的无线网络。',
    'Keep your phone and computer on the same trusted Wi-Fi network.');
  const waiting = t('正在连接', 'Connecting');
  const retrying = t('正在重新连接', 'Reconnecting');
  const disconnected = t('连接已中断', 'Disconnected');
  const expired = t('二维码已失效', 'QR code expired');
  const ended = t('共享已结束', 'Sharing ended');
  const paused = t('共享已暂停', 'Sharing paused');
  const restoring = t('正在恢复画面', 'Restoring picture');
  const ready = t('已连接', 'Connected');

  let current;
  let wantsControl = true;
  let retryTimer;
  let retryCount = 0;
  let deadline = 0;
  let noticeTimer;
  const live = () => document.body.dataset.state === 'live' && !document.hidden;
  const canControl = () => live() && current?.control && Number.isInteger(current.frame);
  const interactive = () => canControl() && wantsControl;

  function notice(message) {
    clearTimeout(noticeTimer);
    $('notice').textContent = message;
    if (message) noticeTimer = setTimeout(() => { $('notice').textContent = ''; }, 3900);
  }

  function show(state, message, detail = '') {
    cancelGesture();
    notice('');
    document.body.dataset.state = state;
    $('status').textContent = message;
    $('message').textContent = message;
    $('detail').textContent = detail;
    $('retry').hidden = state !== 'error' || !key;
    $('stop').hidden = state === 'ended' || !key;
    $('title').textContent = state === 'live' ? current.title || 'Meldow' : 'Meldow';
    control.disabled = !canControl();
    control.setAttribute('aria-pressed', String(!!interactive()));
    control.querySelector('span').textContent = interactive() ? t('可操作', 'Control') : t('仅查看', 'View only');
    control.ariaLabel = control.disabled ? t('仅查看', 'View only')
      : t('允许触摸操作', 'Enable touch control');
    $('hint').textContent = interactive()
      ? t('点按操作，单指滚动，双指缩放或移动', 'Tap to click, swipe to scroll, pinch to zoom or pan.')
      : t('双指缩放，放大后拖动画面', 'Pinch to zoom. Drag to pan when zoomed in.');
    if (live()) layout();
  }

  function send(s, payload) {
    if (current !== s || s?.channel?.readyState !== 'open') return false;
    try {
      s.channel.send(JSON.stringify(payload));
      return true;
    } catch {
      return false;
    }
  }

  function discard(s, stopping = false) {
    if (!s || current !== s) return;
    current = null;
    s.abort.abort();
    clearTimeout(s.timeout);
    clearInterval(s.heartbeat);
    cancelFrame();
    if (stopping) setTimeout(() => s.pc?.close(), 250);
    else s.pc?.close();
    video.srcObject = null;
    video.load();
  }

  function finish(message = ended, detail = t('可以关闭此页面。', 'You can close this tab.'), stopping = false) {
    key = '';
    clearTimeout(retryTimer);
    if (stopping) send(current, { type: 'stop' });
    discard(current, stopping);
    show('ended', message, detail);
    if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
  }

  function retry() {
    if (document.hidden) {
      show('paused', paused);
    } else if (deadline && Date.now() >= deadline) {
      finish(expired, rescan);
    } else if (!deadline && retryCount >= 3) {
      show('error', disconnected, expectedWifi);
    } else {
      show('retrying', retrying, expectedWifi);
      retryTimer = setTimeout(connect, Math.min(6000, 1000 * 2 ** retryCount++));
    }
  }

  function lost(s) {
    if (s !== current) return;
    if (s.authenticated && !deadline) deadline = Date.now() + 90000;
    discard(s);
    retry();
  }

  // A stationary document may send just one frame. Decode and authorization
  // can complete in either order. Only enable input after both have happened.
  let frameId;
  function cancelFrame() {
    if (frameId !== undefined) video.cancelVideoFrameCallback(frameId);
    frameId = undefined;
    video.onloadeddata = null;
    video.ontimeupdate = null;
  }

  function showPicture(s) {
    if (!s.authenticated || !s.fresh || s.paused || document.hidden) return;
    clearTimeout(s.timeout);
    retryCount = 0;
    deadline = 0;
    show('live', ready);
    if (s.control && !Number.isInteger(s.frame)) {
      notice(t('浏览器无法确认当前画面，暂时仅可查看。', 'View only until the browser can identify the current frame.'));
    }
  }

  function nextFrame(s) {
    cancelFrame();
    s.fresh = false;
    s.frame = undefined;
    const presented = (_, metadata) => {
      if (s !== current || document.hidden || s.paused || !video.videoWidth || !video.videoHeight) return;
      const hadTimestamp = Number.isInteger(s.frame);
      s.frame = metadata?.rtpTimestamp;
      // Keep the picture the user actually sees, including during a video stall.
      if (video.requestVideoFrameCallback && s.control !== false) {
        frameId = video.requestVideoFrameCallback(presented);
      }
      if (s.fresh && hadTimestamp === Number.isInteger(s.frame)) return;
      s.fresh = true;
      s.played = true;
      showPicture(s);
    };
    if (video.requestVideoFrameCallback) {
      frameId = video.requestVideoFrameCallback(presented);
    } else if (!s.played) {
      video.onloadeddata = presented;
    } else {
      const previous = video.currentTime;
      video.ontimeupdate = () => { if (video.currentTime !== previous) presented(); };
    }
  }

  function pause(s) {
    clearTimeout(s.timeout);
    cancelFrame();
    s.fresh = false;
    show('paused', paused, t('在电脑上切换到所选窗口的桌面，或恢复最小化的窗口。画面会自动出现。',
      'Switch to the selected window’s desktop or restore it on your computer. The picture will appear automatically.'));
  }

  function resume(s) {
    clearTimeout(s.timeout);
    show('connecting', restoring);
    nextFrame(s);
    s.timeout = setTimeout(() => lost(s), 15000);
  }

  const inputIssue = new Map([
    ['busy', t('电脑刚有键鼠输入。请松开按键，稍等片刻再试。', 'Release the computer’s keys and buttons, then try again.')],
    ['focus', t('请先把共享窗口切到电脑前台。', 'Bring the shared window to the front on your computer.')],
    ['covered', t('点按位置被其他窗口挡住了。请移开遮挡后重试。', 'Move other windows away from this spot and try again.')],
    ['geometry', t('窗口位置或尺寸已变化。等画面更新后再点。', 'The window moved or resized. Tap again after it updates.')],
    ['permission', t('请在电脑上检查 Meldow 的键鼠控制权限。', 'Check Meldow’s keyboard and mouse access on the computer.')],
    ['stale', t('操作已过期，未执行。请确认画面后重试。', 'Input expired. Check the picture and try again.')],
    ['delivery', t('电脑未能把操作送到这个窗口。', 'The computer could not deliver input to this window.')],
    ['readonly', t('当前仅可查看。请在电脑上允许触摸操作后重新扫码。', 'View only. Allow touch input on the computer and scan again.')],
  ]);

  function receive(s, data) {
    if (current !== s || typeof data !== 'string' || data.length > 8192) return;
    let m;
    try { m = JSON.parse(data); } catch { return; }
    if (m?.type === 'ended') return finish();
    if (m?.type === 'error') {
      if (inputIssue.has(m.reason)) {
        notice(inputIssue.get(m.reason));
      } else if (m.reason === 'blocked') {
        notice(t('仅可操作电脑前台、无遮挡的窗口。电脑正在使用时请稍后再试。',
          'Keep the window in front and unobstructed. Try again when the computer is idle.'));
      } else if (m.reason === 'closed') {
        finish(t('电脑上的窗口已关闭', 'The window was closed'), rescan);
      } else if (m.reason === 'capture') {
        finish(t('无法获取窗口画面', 'Cannot show this window'),
          t('请在电脑上检查录屏权限和窗口状态，然后重新扫码。', 'Check screen recording access and the window on your computer, then scan again.'));
      } else {
        finish(expired, rescan);
      }
      return;
    }
    if (m?.type === 'live' && !s.authenticated) {
      if (!valid(m.key)) return finish(expired, rescan);
      key = m.key;
      s.title = typeof m.title === 'string' ? m.title : '';
      s.control = m.control === true;
      s.authenticated = true;
      s.lastPong = performance.now();
      s.epoch = s.lastPong - m.clock;
      // A window on another desktop may not have its first sample yet.
      clearTimeout(s.timeout);
      if (!s.fresh) s.timeout = setTimeout(() => {
        if (s !== current || s.fresh || document.hidden || s.paused) return;
        show('connecting', t('等待窗口画面', 'Waiting for the window'),
          t('请在电脑上恢复所选窗口，或切换到它所在的桌面。', 'Restore the selected window or switch to its desktop.'));
        s.timeout = setTimeout(() => lost(s), 30000);
      }, 4500);
      s.heartbeat = setInterval(() => {
        if (document.hidden || current !== s) return;
        if (performance.now() - s.lastPong > 12000 || !send(s, { type: 'ping' })) lost(s);
      }, 3000);
      if (document.hidden) {
        pause(s);
        send(s, { type: 'visibility', visible: false });
      } else {
        showPicture(s);
      }
    } else if (s.authenticated) {
      if (m?.type === 'pong') {
        s.lastPong = performance.now();
        // A delayed reply must not make new taps look seconds old. Use the faster
        // of the last two samples, so a sleeping phone can also resynchronize.
        const sample = s.lastPong - m.clock;
        s.epoch = Math.min(s.sample ?? s.epoch, sample);
        s.sample = sample;
      }
      if (m?.type === 'paused') {
        s.paused = true;
        pause(s);
      }
      if (m?.type === 'resumed' && s.paused) {
        s.paused = false;
        if (!document.hidden) resume(s);
      }
    }
  }

  async function post(s, path, body) {
    const response = await fetch(path, {
      method: 'POST', credentials: 'omit', cache: 'no-store', redirect: 'error',
      headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body), signal: s.abort.signal,
    });
    if (current !== s || !response.ok) throw response.status;
    return response;
  }

  function gather(s) {
    if (s.pc.iceGatheringState === 'complete') return;
    return new Promise(resolve => {
      const timer = setTimeout(finishGathering, 3500);
      function finishGathering() {
        clearTimeout(timer);
        s.pc.onicegatheringstatechange = null;
        resolve();
      }
      s.pc.onicegatheringstatechange = () => {
        if (s.pc.iceGatheringState === 'complete') finishGathering();
      };
      s.abort.signal.addEventListener('abort', finishGathering, { once: true });
    });
  }

  async function connect() {
    clearTimeout(retryTimer);
    if (!key || current) return;
    if (document.hidden) return show('paused', paused);
    const s = { abort: new AbortController() };
    current = s;
    show('connecting', retryCount ? retrying : waiting, expectedWifi);
    try {
      const pc = s.pc = new RTCPeerConnection({ iceServers: [] });
      s.timeout = setTimeout(() => lost(s), 19000);
      pc.oniceconnectionstatechange = () => {
        if (pc.iceConnectionState === 'failed') lost(s);
      };
      pc.onconnectionstatechange = () => {
        if (pc.connectionState === 'failed' || pc.connectionState === 'closed') lost(s);
      };
      pc.ontrack = event => {
        if (current !== s || event.track.kind !== 'video') return;
        event.track.onended = () => lost(s);
        video.srcObject = new MediaStream([event.track]);
        nextFrame(s);
        video.play().catch(() => lost(s));
      };
      pc.ondatachannel = ({ channel }) => {
        if (current !== s || channel.label !== 'meldow-phone' || s.channel) {
          channel.close();
          return;
        }
        s.channel = channel;
        channel.onmessage = event => receive(s, event.data);
        channel.onclose = channel.onerror = () => lost(s);
        const authenticate = () => {
          if (current !== s || s.sentKey) return;
          s.sentKey = send(s, { type: 'auth', key });
          if (!s.sentKey) lost(s);
        };
        channel.onopen = authenticate;
        if (channel.readyState === 'open') authenticate();
      };
      // Only the admission prefix crosses HTTP. Send the full key solely
      // inside the encrypted WebRTC channel, never in a query string.
      const offer = await (await post(s, '/offer', { hint: key.slice(0, 16) })).json();
      if (current !== s) return;
      await pc.setRemoteDescription({ type: 'offer', sdp: offer.sdp });
      await pc.setLocalDescription(await pc.createAnswer());
      await gather(s);
      if (current === s) await post(s, '/answer', { id: offer.id, sdp: pc.localDescription.sdp });
    } catch (error) {
      if (current !== s) return;
      if (error === 403 || error === 410) finish(expired, rescan);
      else lost(s);
    }
  }

  document.addEventListener('visibilitychange', () => {
    if (!key) return;
    const s = current;
    if (!s) {
      if (!document.hidden && document.body.dataset.state === 'paused') retry();
      return;
    }
    if (!s.authenticated) return;
    if (document.hidden) {
      pause(s);
    } else {
      s.lastPong = performance.now();
      if (!s.paused) resume(s);
    }
    if (!send(s, { type: 'visibility', visible: !document.hidden })) lost(s);
  });
  window.addEventListener('pagehide', () => finish(ended, rescan, true));
  $('stop').onclick = () => finish(ended, undefined, true);
  $('retry').onclick = () => { retryCount = 0; connect(); };

  // Fit the actual video element to the picture, not to its letterbox.
  // Consequently its transformed client rectangle is also the input map.
  let zoom = 1, panX = 0, panY = 0;
  const clamp = (x, lo, hi) => Math.max(lo, Math.min(hi, x));
  function layout() {
    if (!video.videoWidth || !video.videoHeight) return;
    const w = stage.clientWidth, h = stage.clientHeight;
    const scale = Math.min(w / video.videoWidth, h / video.videoHeight);
    const width = video.videoWidth * scale, height = video.videoHeight * scale;
    const dx = (w - width * zoom) / 2, dy = (h - height * zoom) / 2;
    panX = clamp(panX, Math.min(dx, 0), Math.max(0, -dx));
    panY = clamp(panY, Math.min(dy, 0), Math.max(0, -dy));
    video.style.width = width + 'px';
    video.style.height = height + 'px';
    video.style.transform = 'translate(' + (dx + panX) + 'px,' + (dy + panY) + 'px) scale(' + zoom + ')';
    $('fit').textContent = Math.round(zoom * 100) + '%';
    $('zoomIn').disabled = zoom >= 5;
    $('zoomOut').disabled = zoom <= 1;
  }

  function resetView() {
    cancelGesture();
    zoom = 1;
    panX = panY = 0;
    layout();
  }
  video.onresize = resetView;
  new ResizeObserver(resetView).observe(stage);
  control.onclick = () => {
    if (!canControl()) return;
    wantsControl = !wantsControl;
    show('live', ready);
  };
  $('zoomIn').onclick = () => { zoom = Math.min(5, zoom * 1.5); layout(); };
  $('zoomOut').onclick = () => { zoom = Math.max(1, zoom / 1.5); layout(); };
  $('fit').onclick = resetView;
  $('fullscreen').onclick = async () => {
    try {
      if (document.fullscreenElement) await document.exitFullscreen();
      else await document.documentElement.requestFullscreen();
    } catch {
      notice(t('请在支持全屏的浏览器中打开。', 'Open in a browser with full screen support.'));
    }
  };
  document.onfullscreenchange = () => {
    $('fullscreen').ariaLabel = document.fullscreenElement ? t('退出全屏', 'Exit full screen') : t('全屏', 'Full screen');
  };

  const points = new Map();
  let gesture;
  function cancelGesture() {
    points.clear();
    gesture = null;
  }
  function pinch() {
    const [a, b] = points.values();
    const rect = stage.getBoundingClientRect();
    return {
      x: (a.x + b.x - rect.width) / 2 - rect.left,
      y: (a.y + b.y - rect.height) / 2 - rect.top,
      distance: Math.max(1, Math.hypot(a.x - b.x, a.y - b.y)),
    };
  }
  function input(type, point, event, dy) {
    if (!interactive() || !current.fresh || current.channel.bufferedAmount > 4096) return;
    const rect = video.getBoundingClientRect();
    const x = (point.x - rect.left) / rect.width;
    const y = (point.y - rect.top) / rect.height;
    if (!(x >= 0 && x < 1 && y >= 0 && y < 1)) return;
    if (gesture.width !== video.videoWidth || gesture.height !== video.videoHeight) return;
    const at = Math.floor(event.timeStamp - current.epoch);
    const frame = type === 'tap' ? gesture.frame : current.frame;
    if (!Number.isSafeInteger(at) || at < 0 || !Number.isInteger(frame)) return;
    send(current, { type, x, y, width: gesture.width, height: gesture.height, dy, at, frame });
  }
  stage.oncontextmenu = event => event.preventDefault();
  stage.onpointerdown = event => {
    if (!live() || event.button !== 0) return;
    stage.setPointerCapture(event.pointerId);
    const point = { x: event.clientX, y: event.clientY };
    points.set(event.pointerId, point);
    if (points.size === 1) {
      if (interactive() && $('notice').textContent === inputIssue.get('stale')) notice('');
      gesture = { point, start: performance.now(), frame: current.frame, width: video.videoWidth, height: video.videoHeight,
        panX, panY, lastY: point.y, lastScroll: 0 };
    } else if (points.size === 2) {
      gesture = { pinch: pinch(), zoom, panX, panY };
    } else {
      cancelGesture();
    }
  };
  stage.onpointermove = event => {
    if (!live() || !points.has(event.pointerId)) return;
    const point = { x: event.clientX, y: event.clientY };
    points.set(event.pointerId, point);
    const g = gesture;
    if (g.pinch) {
      const next = pinch();
      zoom = clamp(g.zoom * next.distance / g.pinch.distance, 1, 5);
      panX = next.x - (g.pinch.x - g.panX) * zoom / g.zoom;
      panY = next.y - (g.pinch.y - g.panY) * zoom / g.zoom;
      layout();
    } else {
      const dx = point.x - g.point.x, dy = point.y - g.point.y;
      if (!g.moved && Math.hypot(dx, dy) < 8) return;
      g.moved = true;
      if (!interactive()) {
        panX = g.panX + dx;
        panY = g.panY + dy;
        layout();
      } else if (performance.now() - g.lastScroll >= 50 && Math.abs(point.y - g.lastY) >= 3) {
        input('scroll', g.point, event, clamp(g.lastY - point.y, -480, 480));
        g.lastY = point.y;
        g.lastScroll = performance.now();
      }
    }
  };
  stage.onpointerup = event => {
    if (!points.has(event.pointerId)) return;
    const g = gesture;
    if (!g.pinch && !g.moved && performance.now() - g.start < 500
      && Math.hypot(event.clientX - g.point.x, event.clientY - g.point.y) < 8) input('tap', g.point, event);
    cancelGesture();
  };
  stage.onpointercancel = stage.onlostpointercapture = cancelGesture;
  window.addEventListener('blur', cancelGesture);

  if (!valid(key)) {
    finish(expired, rescan);
  } else if (!window.RTCPeerConnection) {
    finish(t('浏览器不支持视频连接', 'This browser cannot connect'),
      t('请使用支持 WebRTC 的浏览器重新扫码。', 'Scan again with a browser that supports WebRTC.'));
  } else if (document.hidden) {
    show('paused', paused);
  } else {
    connect();
  }
})();
