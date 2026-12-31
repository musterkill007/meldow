// Passive witness for the H.264 run. No interception of WebRTC or signaling.
(() => {
  const video = document.getElementById('video');
  const center = id => {
    const r = document.getElementById(id).getBoundingClientRect();
    const [x, y] = window.trialOrigin;
    return [x + Math.round((r.left + r.width / 2) * devicePixelRatio),
            y + Math.round((r.top + r.height / 2) * devicePixelRatio)];
  };
  const post = (path, data) => fetch(path, {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(data),
  });
  const probe = document.createElement('canvas').getContext('2d', { willReadFrequently: true });
  let presented = 0;
  function frame() {
    if (document.body.dataset.state === 'live' && window.trialOrigin &&
        video.videoWidth === 640 && video.videoHeight === 360) {
      probe.drawImage(video, 0, 0, 64, 36);
      const pixels = probe.getImageData(0, 0, 64, 36).data.filter((_, i) => i % 4 !== 3);
      if (Math.max(...pixels) - Math.min(...pixels) > 24 && ++presented >= 5) {
        post('/picture', { presented, window: center('stage'), stop: center('stop') });
        return;
      }
    }
    video.requestVideoFrameCallback(frame);
  }
  new MutationObserver((_, observer) => {
    if (document.body.dataset.state === 'ended' && !video.srcObject) {
      observer.disconnect();
      post('/ended', {});
    }
  }).observe(document.body, { attributes: true, attributeFilter: ['data-state'] });
  video.addEventListener('playing', () => video.requestVideoFrameCallback(frame), { once: true });
})();
