import { useCallback, useEffect, useRef, useState } from 'react';
import { Button, OinkProvider, Segmented } from 'oink-ui';
import { setLanguage, tr, useLanguage } from '../i18n';
import { Mark } from '../brand/Brand';
import { DEFAULT_ACCENT } from '../settings/appearance';
import { shell } from '../api/client';
import { revealWhenReady } from '../window/ready';
import { viewer } from './api';
import { needsLocalNetwork, shareErrorText } from './errors';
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
  const [pausedId, setPausedId] = useState<string | null>(null);
  const [startVisible, setStartVisible] = useState(true);
  // The window cannot answer the source before macOS lets it into the local network.
  const [awaitsNetwork, setAwaitsNetwork] = useState(false);
  const video = useRef<HTMLVideoElement>(null);
  const stage = useRef<HTMLDivElement>(null);
  const toolbar = useRef<HTMLElement>(null);
  const lastFrame = useRef<{ width: number; height: number; rtpTimestamp?: number } | null>(null);
  const native = receiver === 'native';
  // Legacy shared windows have a page receiver and no independent track.
  const independent = native && session?.display === false;
  // The native picture is the only witness of what it shows.
  const showing = native ? !!nativeStatus?.playing && !nativeStatus.error : playing;
  const shownRevision = native ? nativeStatus?.presented_revision ?? 0 : presentedRevision;
  const ended = session?.state === 'closed' || session?.state === 'failed';
  // The one native failure that a person at this Mac can end, so it is named and leads to its switch.
  const networkBlocked = native && needsLocalNetwork(nativeStatus?.error);
  const paused = independent && session.state === 'ready' && session.id === pausedId && !error && !nativeStatus?.error;
  // The picture can go on earlier. No click and no key gets through before this ends.
  const interrupted = session?.state === 'ready' && !!session.interrupted && !error;
  const overlay = fullscreen && (controls || ended || !!error || paused || interrupted);
  const state = useRef({ session, playing: showing, error, presentedRevision: shownRevision, transport, native, overlay, paused });
  state.current = { session, playing: showing, error, presentedRevision: shownRevision, transport, native, overlay, paused };

  const sendBounds = useCallback((resume: boolean) => {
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
      ...(resume ? { resume: true } : {}),
      media_ready: ready && !failure && !state.current.paused && document.visibilityState === 'visible'
        && revision === current.geometry.revision && current.state === 'ready'
        // A native picture reports its revision only for a picture of the geometry's size.
        && (nativePicture || (element.videoWidth === current.geometry.width
          && element.videoHeight === current.geometry.height)),
      stage_width: area.width, stage_height: area.height, stage_x: area.x, stage_y: area.y,
      transport: state.current.transport,
    }).then(() => {
      // The click belongs to the local control. Re-publish an input-ready
      // surface only after the native viewer has accepted this resume.
      if (resume) setPausedId(id => id === current.id ? null : id);
    }).catch(() => { /* Keep the button available for retry if still open. */ });
  }, []);
  const publishBounds = useCallback(() => sendBounds(false), [sendBounds]);

  useEffect(() => {
    let stopped = false;
    const unlisten: (() => void)[] = [];
    let pending: WindowSession | null = null;
    const stopReveal = revealWhenReady(() => { void shell.ready(); });
    document.documentElement.dataset.view = 'viewer';
    void (async () => {
      const { getCurrentWebviewWindow } = await import('@tauri-apps/api/webviewWindow');
      const own = getCurrentWebviewWindow();
      // The plain `listen` also hears what is sent to every other viewer of this process.
      const on = async <T,>(name: string, receive: (payload: T) => void) => {
        if (stopped) return;
        const off = await own.listen<T>(name, event => { if (!stopped) receive(event.payload); });
        if (stopped) off();
        else unlisten.push(off);
      };
      await on<WindowSession>('viewer-session', next => {
        pending = retainInitialOffer(pending, next);
        setSession(current => retainInitialOffer(current, next));
      });
      // Sent only while the window presents natively, from more than one
      // thread: the highest sequence is the truth, whatever arrives last.
      await on<NativeStatus>('viewer-native', next => setNativeStatus(current => newerNativeStatus(current, next)));
      // The remote input route can consume pointer events, so the window reports them.
      await on<boolean>('viewer-toolbar', setControls);
      // AppKit also lets the user enter and exit full screen using the system controls.
      await on<boolean>('viewer-fullscreen', next => {
        setFullscreen(next);
        setControls(false);
      });
      await on<string>('viewer-paused', setPausedId);
      await on<boolean>('viewer-start-visible', setStartVisible);
      await on<string>('viewer-language', setLanguage);
      await on('viewer-local-network', () => setAwaitsNetwork(true));
      if (stopped) return;
      const attached = await viewer.attach();
      if (stopped) return;
      setAwaitsNetwork(false);
      setLanguage(attached.language);
      // A status event may have overtaken this reply's snapshot.
      const snapshot = attached.native;
      if (snapshot) setNativeStatus(current => newerNativeStatus(current, snapshot));
      setReceiver(attached.native ? 'native' : 'page');
      setSession(current => retainInitialOffer(current,
        pending ? retainInitialOffer(attached.session, pending) : attached.session));
    })().catch(() => { if (!stopped) setError(tr('无法打开共享窗口')); });
    return () => { stopped = true; stopReveal(); unlisten.forEach(off => off()); };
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
    // Over a native picture the window alone decides. Unlike this page it also
    // notices a pointer that leaves across the bottom edge.
    if (!native) window.addEventListener('pointermove', onPointer);
    return () => {
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('pointermove', onPointer);
    };
  }, [fullscreen, native, changeFullscreen]);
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
    setError(nativeStatus.error === 'window_presentation_unavailable'
      ? tr('无法显示独立窗口，请关闭后从原电脑重新发送。') : tr('窗口连接已中断'));
    void viewer.stop(false).catch(() => {});
  }, [native, nativeStatus?.error, ended]);
  useEffect(() => {
    // A window closed or returned at the source goes away here as well.
    // Leave an actionable failure visible until the user closes it.
    if (independent && session?.state === 'closed' && !error && !nativeStatus?.error && !session.error) {
      void shell.close().catch(() => {});
    }
  }, [independent, session?.state, session?.error, nativeStatus?.error, error]);
  useEffect(() => {
    // A hidden independent window can intentionally receive no first frame.
    // Give it a full connection deadline once it is actually visible.
    if (!native || showing || ended || error || (independent && !startVisible)) return;
    let deadline: ReturnType<typeof setTimeout> | undefined;
    const waiting = () => {
      clearTimeout(deadline);
      if (independent && document.visibilityState !== 'visible') return;
      deadline = setTimeout(() => {
        if (independent && document.visibilityState !== 'visible') return;
        setError(tr('窗口连接已中断'));
        void viewer.stop(false).catch(() => {});
      }, 30_000);
    };
    waiting();
    if (independent) document.addEventListener('visibilitychange', waiting);
    return () => {
      clearTimeout(deadline);
      document.removeEventListener('visibilitychange', waiting);
    };
  }, [native, independent, startVisible, showing, ended, error]);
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
    window.addEventListener('focus', publishBounds);
    document.addEventListener('visibilitychange', publishBounds);
    return () => {
      observer.disconnect();
      window.removeEventListener('resize', publishBounds);
      window.removeEventListener('focus', publishBounds);
      document.removeEventListener('visibilitychange', publishBounds);
    };
  }, [publishBounds]);
  useEffect(publishBounds, [session, showing, error, shownRevision, transport, native, fullscreen, overlay, paused, publishBounds]);

  // Only an extended desktop offers a fixed transport size.
  const display = session?.display ?? false;
  const status = error ?? (session?.state === 'failed' ? tr('窗口连接已中断')
    : session?.state === 'closed' ? (display ? tr('扩展屏已结束') : tr('窗口共享已结束'))
    : paused ? tr('窗口已暂停')
    : !showing ? (awaitsNetwork ? tr('如果 macOS 正在问能否使用本地网络，请点“允许”，画面随后就会出现。')
      : display ? tr('正在连接扩展屏…') : tr('正在连接共享窗口…')) : null);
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
        {paused && <Button size="sm" variant="accent" onClick={() => sendBounds(true)}>{tr('恢复窗口')}</Button>}
        {session?.error && <p className="window-viewer__detail">{shareErrorText(session.error)}</p>}
        {networkBlocked && <>
          <p className="window-viewer__detail">{independent
            ? tr('请在这台 Mac 的“系统设置 › 隐私与安全性 › 本地网络”中允许 Meldow，然后从原电脑重新发送窗口。')
            : tr('macOS 还没有允许 Meldow 使用本地网络。如果屏幕上有 macOS 的询问，请点“允许”；否则请在“系统设置 › 隐私与安全性 › 本地网络”中打开每一个 Meldow。然后重新开启扩展屏。')}</p>
          <Button size="sm" onClick={() => { void viewer.networkSettings().catch(() => {}); }}>{tr('打开本地网络设置')}</Button>
        </>}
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
      {interrupted && <span role="status">{tr('连接中断，正在恢复…')}</span>}
      {/* The notice alone must not put a button under a click that is meant for the picture. */}
      <span className="window-viewer__actions" hidden={interrupted && fullscreen && !controls}>
        {display && <Segmented<ViewerTransport> size="sm" aria-label={tr('传输分辨率')} value={transport} disabled={ended}
          onChange={setTransport}
          options={[{ value: 'follow', label: tr('跟随窗口') }, { value: 'fixed_1080p', label: tr('固定 1080p') }]} />}
        {/* A window outside full screen has the system's own button. */}
        {fullscreen && !ended && <Button size="sm" onClick={() => { void viewer.minimize().then(() => setControls(false)).catch(() => {}); }}>
          {tr('最小化')}
        </Button>}
        {(!ended || fullscreen) && <Button size="sm" onClick={() => changeFullscreen(!fullscreen)}>
          {fullscreen ? tr('退出全屏') : tr('全屏')}
        </Button>}
        <Button size="sm" className="window-viewer__stop" onClick={() => { void viewer.stop().catch(() => { void shell.close(); }); }}>
          {ended ? tr('关闭') : display ? tr('停止扩展屏') : independent ? tr('送回原电脑') : tr('停止共享窗口')}
        </Button>
      </span>
    </footer>
  </main></OinkProvider>;
}
