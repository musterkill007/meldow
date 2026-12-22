import { useCallback, useEffect, useRef, useState } from 'react';
import { Button, OinkProvider, Segmented } from 'oink-ui';
import { setLanguage, tr, useLanguage } from '../i18n';
import { Mark } from '../brand/Brand';
import { DEFAULT_ACCENT } from '../settings/appearance';
import { shell } from '../api/client';
import { revealWhenReady } from '../window/ready';
import { viewer } from './api';
import { shareErrorText } from './errors';
import { PRESENTED_WINDOW_MS, presentedSampler } from './presented';
import { receiveWindow } from './receiver';
import {
  frameMatchesGeometry, newerNativeStatus, pictureRect,
  type NativeStatus, type ViewerTransport, type WindowSession,
} from './types';
import './window-share.css';

function retainInitialOffer(previous: WindowSession | null, next: WindowSession): WindowSession {
  if (next.state === 'closed' || next.state === 'failed') return { ...next, offer_sdp: null };
  // The backend clears SDP after accepting the answer; that acknowledgement
  // must not retire the receiver which is still connecting or playing.
  return previous?.id === next.id && previous.offer_sdp
    ? { ...next, offer_sdp: previous.offer_sdp } : next;
}

export function ViewerApp() {
  const language = useLanguage();
  const [session, setSession] = useState<WindowSession | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [playing, setPlaying] = useState(false);
  const [presentedRevision, setPresentedRevision] = useState(0);
  const [inputCompatible, setInputCompatible] = useState(true);
  const [fullscreen, setFullscreen] = useState(false);
  const [controls, setControls] = useState(false);
  const [transport, setTransport] = useState<ViewerTransport>('follow');
  // Who receives the stream: unknown until attached, then the window itself
  // (a native picture above this page) or this page's own receiver.
  const [receiver, setReceiver] = useState<'native' | 'page' | null>(null);
  const [nativeStatus, setNativeStatus] = useState<NativeStatus | null>(null);
  const video = useRef<HTMLVideoElement>(null);
  const stage = useRef<HTMLDivElement>(null);
  const toolbar = useRef<HTMLElement>(null);
  const lastFrame = useRef<{ width: number; height: number; rtpTimestamp?: number } | null>(null);
  const native = receiver === 'native';
  // The native picture is the only witness of what it shows.
  const showing = native ? !!nativeStatus?.playing && !nativeStatus.error : playing;
  const shownRevision = native ? nativeStatus?.presented_revision ?? 0 : presentedRevision;
  const ended = session?.state === 'closed' || session?.state === 'failed';
  const overlay = fullscreen && (controls || ended || !!error);
  const state = useRef({ session, playing: showing, error, presentedRevision: shownRevision, transport, native, overlay });
  state.current = { session, playing: showing, error, presentedRevision: shownRevision, transport, native, overlay };

  const publishBounds = useCallback(() => {
    const element = video.current;
    const { session: current, playing: ready, error: failure, presentedRevision: revision, native: nativePicture } = state.current;
    if (!element || !current) return;
    const box = element.getBoundingClientRect();
    const area = (stage.current ?? element).getBoundingClientRect();
    const rect = pictureRect({ x: box.x, y: box.y, width: box.width, height: box.height },
      element.videoWidth || current.geometry.width, element.videoHeight || current.geometry.height);
    if (!rect) return;
    // innerWidth and innerHeight round fractional CSS pixels before DPI conversion.
    const viewport = document.documentElement.getBoundingClientRect();
    void viewer.bounds({ rect, viewport_width: viewport.width || window.innerWidth, viewport_height: viewport.height || window.innerHeight,
      overlay_height: state.current.overlay ? toolbar.current?.getBoundingClientRect().height ?? 0 : 0,
      geometry_revision: current.geometry.revision,
      media_ready: ready && !failure && !state.current.overlay && document.visibilityState === 'visible'
        && revision === current.geometry.revision && current.state === 'ready'
        // A native picture reports its revision only for a picture of the geometry's size.
        && (nativePicture || (element.videoWidth === current.geometry.width
          && element.videoHeight === current.geometry.height)),
      stage_width: area.width, stage_height: area.height, transport: state.current.transport,
    }).catch(() => { /* A closing native window has already released its input. */ });
  }, []);

  useEffect(() => {
    let stopped = false;
    let unlisten: (() => void) | undefined;
    let unlistenNative: (() => void) | undefined;
    let unlistenToolbar: (() => void) | undefined;
    let pending: WindowSession | null = null;
    const stopReveal = revealWhenReady(() => { void shell.ready(); });
    document.documentElement.dataset.view = 'viewer';
    void (async () => {
      const { listen } = await import('@tauri-apps/api/event');
      unlisten = await listen<WindowSession>('viewer-session', event => {
        pending = retainInitialOffer(pending, event.payload);
        if (!stopped) setSession(current => retainInitialOffer(current, event.payload));
      });
      if (stopped) { unlisten(); return; }
      // Sent only while the window presents natively, from more than one
      // thread: the highest sequence is the truth, whatever arrives last.
      unlistenNative = await listen<NativeStatus>('viewer-native', event => {
        if (!stopped) setNativeStatus(current => newerNativeStatus(current, event.payload));
      });
      if (stopped) { unlistenNative(); return; }
      // A native child window or the remote input route can consume pointer events.
      unlistenToolbar = await listen<boolean>('viewer-toolbar', event => {
        if (!stopped) setControls(event.payload);
      });
      if (stopped) { unlistenToolbar(); return; }
      const attached = await viewer.attach();
      if (stopped) return;
      setLanguage(attached.language);
      // A status event may have overtaken this reply's snapshot.
      const snapshot = attached.native;
      if (snapshot) setNativeStatus(current => newerNativeStatus(current, snapshot));
      setReceiver(attached.native ? 'native' : 'page');
      setSession(current => retainInitialOffer(current,
        pending ? retainInitialOffer(attached.session, pending) : attached.session));
    })().catch(() => { if (!stopped) setError(tr('无法打开共享窗口')); });
    return () => { stopped = true; stopReveal(); unlisten?.(); unlistenNative?.(); unlistenToolbar?.(); };
  }, []);

  const changeFullscreen = useCallback((next: boolean) => {
    void viewer.fullscreen(next).then(() => {
      setControls(false);
      setFullscreen(next);
    }).catch(() => {});
  }, []);

  useEffect(() => {
    if (!fullscreen) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !event.repeat) changeFullscreen(false);
    };
    const onPointer = (event: PointerEvent) => {
      if (event.buttons) return;
      const bottom = window.innerHeight - event.clientY;
      if (bottom <= 6) setControls(true);
      else if (bottom > 48) setControls(false);
    };
    window.addEventListener('keydown', onKey);
    window.addEventListener('pointermove', onPointer);
    return () => {
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('pointermove', onPointer);
    };
  }, [fullscreen, changeFullscreen]);
  useEffect(() => {
    const element = video.current;
    if (receiver !== 'page' || !element || !session?.id || ended) return;
    setPresentedRevision(0);
    lastFrame.current = null;
    if (typeof element.requestVideoFrameCallback !== 'function') {
      setInputCompatible(false);
      return;
    }
    let stopped = false;
    let callback = 0;
    // Actual presented frames per window for the logs; never the configured target.
    const sampler = presentedSampler();
    const report = setInterval(() => {
      const rate = sampler.flush(performance.now());
      if (rate) void viewer.stats(rate).catch(() => { /* A closing viewer drops its last window. */ });
    }, PRESENTED_WINDOW_MS);
    const presented = (now: number, metadata: VideoFrameCallbackMetadata) => {
      if (stopped) return;
      const current = state.current.session;
      const frame = metadata;
      sampler.frame(now, frame.presentedFrames, element.getVideoPlaybackQuality?.().droppedVideoFrames ?? 0,
        frame.width, frame.height);
      lastFrame.current = { width: frame.width, height: frame.height, rtpTimestamp: frame.rtpTimestamp };
      setInputCompatible(frame.rtpTimestamp !== undefined);
      if (current && frameMatchesGeometry(current.geometry, frame)) {
        setPresentedRevision(current.geometry.revision);
      }
      callback = element.requestVideoFrameCallback(presented);
    };
    callback = element.requestVideoFrameCallback(presented);
    return () => { stopped = true; clearInterval(report); element.cancelVideoFrameCallback(callback); };
  }, [receiver, session?.id, ended]);
  useEffect(() => {
    if (!session) return;
    setPresentedRevision(lastFrame.current && frameMatchesGeometry(session.geometry, lastFrame.current)
      ? session.geometry.revision : 0);
  }, [session?.geometry.revision, session?.geometry.rtp_timestamp, session?.geometry.width, session?.geometry.height]);
  useEffect(() => {
    setError(null);
    setPlaying(false);
  }, [session?.id]);
  useEffect(() => {
    // The native picture ended (decoder, device or connection): so does the session.
    if (!native || !nativeStatus?.error || ended) return;
    setError(tr('窗口连接已中断'));
    void viewer.stop(false).catch(() => {});
  }, [native, nativeStatus?.error, ended]);
  useEffect(() => {
    // The same patience as the page's receiver has for its first picture.
    if (!native || showing || ended || error) return;
    const deadline = setTimeout(() => {
      setError(tr('窗口连接已中断'));
      void viewer.stop(false).catch(() => {});
    }, 30_000);
    return () => clearTimeout(deadline);
  }, [native, showing, ended, error]);
  useEffect(() => {
    // Not before the window says who receives: a native picture has answered the offer already.
    if (receiver !== 'page' || !session?.offer_sdp || ended) return;
    const controller = new AbortController();
    const failed = () => {
      if (controller.signal.aborted) return;
      setPlaying(false);
      setError(tr('窗口连接已中断'));
      void viewer.stop(false).catch(() => {});
      controller.abort();
    };
    setError(null);
    setPlaying(false);
    const deadline = setTimeout(failed, 30_000);
    const element = video.current;
    const connected = () => clearTimeout(deadline);
    element?.addEventListener('playing', connected, { once: true });
    void receiveWindow(session.offer_sdp, controller.signal, stream => {
      if (!element || controller.signal.aborted) return;
      element.srcObject = stream;
      void element.play().catch(failed);
    }, failed, sdp => viewer.answer(sdp)).catch(error => {
      if (!(error instanceof DOMException && error.name === 'AbortError')) failed();
    });
    return () => {
      clearTimeout(deadline);
      element?.removeEventListener('playing', connected);
      controller.abort();
      if (element) element.srcObject = null;
    };
  }, [receiver, session?.id, session?.offer_sdp, ended]);

  useEffect(() => {
    const observer = new ResizeObserver(publishBounds);
    if (video.current) observer.observe(video.current);
    if (stage.current) observer.observe(stage.current);
    window.addEventListener('resize', publishBounds);
    document.addEventListener('visibilitychange', publishBounds);
    return () => {
      observer.disconnect();
      window.removeEventListener('resize', publishBounds);
      document.removeEventListener('visibilitychange', publishBounds);
    };
  }, [publishBounds]);
  useEffect(publishBounds, [session, showing, error, shownRevision, transport, native, fullscreen, overlay, publishBounds]);

  // A Mac of the first release shares one window and keeps its own size.
  const display = session?.display ?? false;
  const status = error ?? (session?.state === 'failed' ? tr('窗口连接已中断')
    : session?.state === 'closed' ? (display ? tr('扩展屏已结束') : tr('窗口共享已结束'))
    : !showing ? (display ? tr('正在连接扩展屏…') : tr('正在连接共享窗口…')) : null);
  const name = session ? (display ? tr('{0} 的扩展屏', session.source_window.app_name) : session.source_window.app_name) : 'Meldow';
  return <OinkProvider defaultTheme="dark" defaultAccent={DEFAULT_ACCENT.value} locale={language === 'zh-Hans' ? 'zh-CN' : 'en-US'}><main className="window-viewer" data-fullscreen={fullscreen}>
    <div className="window-viewer__stage" ref={stage}>
      <video ref={video} autoPlay muted playsInline disablePictureInPicture
        aria-label={display ? name : session?.source_window.title || tr('共享窗口')}
        onPlaying={() => setPlaying(true)} onWaiting={() => setPlaying(false)}
        onResize={publishBounds} onLoadedMetadata={publishBounds}
        onContextMenu={event => event.preventDefault()} />
      {status && <div className="window-viewer__status" role={error || session?.state === 'failed' ? 'alert' : 'status'}>
        <svg className="window-viewer__mark" viewBox="0 0 104 88" aria-hidden><Mark/></svg>
        <p>{status}</p>
        {session?.error && <p className="window-viewer__detail">{shareErrorText(session.error)}</p>}
      </div>}
    </div>
    <footer ref={toolbar} className="window-viewer__toolbar" hidden={fullscreen && !overlay}>
      <span className="window-viewer__source" title={display ? name : session?.source_window.title}>
        <svg viewBox="0 0 104 88" aria-hidden><Mark/></svg>
        <bdi>{name}</bdi>
        {display && session && !ended && showing && shownRevision === session.geometry.revision &&
          <span className="window-viewer__size">{session.geometry.width} × {session.geometry.height}</span>}
      </span>
      {!inputCompatible && <span role="status">{tr('请更新系统浏览器组件以启用窗口控制')}</span>}
      <span className="window-viewer__actions">
        {display && <Segmented<ViewerTransport> size="sm" aria-label={tr('传输分辨率')} value={transport} disabled={ended}
          onChange={setTransport}
          options={[{ value: 'follow', label: tr('跟随窗口') }, { value: 'fixed_1080p', label: tr('固定 1080p') }]} />}
        {(!ended || fullscreen) && <Button size="sm" onClick={() => changeFullscreen(!fullscreen)}>
          {fullscreen ? tr('退出全屏') : tr('全屏')}
        </Button>}
        <Button size="sm" className="window-viewer__stop" onClick={() => { void viewer.stop().catch(() => { void shell.close(); }); }}>
          {ended ? tr('关闭') : display ? tr('停止扩展屏') : tr('停止共享窗口')}
        </Button>
      </span>
    </footer>
  </main></OinkProvider>;
}
