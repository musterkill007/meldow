// @vitest-environment jsdom
import type { ReactNode } from 'react';
import { act, cleanup, fireEvent, render } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ViewerApp } from './ViewerApp';
import type { NativeStatus, WindowSession } from './types';

const native = vi.hoisted(() => ({
  attach: vi.fn(), answer: vi.fn(), bounds: vi.fn(), stop: vi.fn(), fullscreen: vi.fn(), stats: vi.fn(),
  ready: vi.fn(), close: vi.fn(), unlisten: vi.fn(),
  session: null as null | ((event: { payload: WindowSession }) => void),
  picture: null as null | ((event: { payload: NativeStatus }) => void),
  toolbar: null as null | ((event: { payload: boolean }) => void),
}));
vi.mock('./api', () => ({ viewer: native }));
vi.mock('../api/client', () => ({ shell: { ready: native.ready, close: native.close } }));
vi.mock('../window/ready', () => ({ revealWhenReady: () => () => {} }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, callback: (event: { payload: never }) => void) => {
    if (name === 'viewer-session') native.session = callback as (event: { payload: WindowSession }) => void;
    if (name === 'viewer-native') native.picture = callback as (event: { payload: NativeStatus }) => void;
    if (name === 'viewer-toolbar') native.toolbar = callback as (event: { payload: boolean }) => void;
    return native.unlisten;
  }),
}));
vi.mock('oink-ui', () => ({
  OinkProvider: ({ children }: { children: ReactNode }) => <>{children}</>,
  Button: ({ children, onClick }: { children: ReactNode; onClick: () => void }) =>
    <button onClick={onClick}>{children}</button>,
  Segmented: ({ options, value, onChange, disabled, 'aria-label': label }: {
    options: { value: string; label: ReactNode }[]; value: string; onChange: (value: string) => void;
    disabled?: boolean; 'aria-label'?: string;
  }) => <div role="radiogroup" aria-label={label}>{options.map(option =>
    <button key={option.value} role="radio" aria-checked={option.value === value} disabled={disabled}
      onClick={() => onChange(option.value)}>{option.label}</button>)}</div>,
}));

class Peer extends EventTarget {
  static instances: Peer[] = [];
  iceGatheringState = 'complete';
  connectionState = 'new';
  localDescription: RTCSessionDescriptionInit | null = null;
  ontrack: ((event: { track: Pick<MediaStreamTrack, 'kind'>; streams: MediaStream[] }) => void) | null = null;
  onconnectionstatechange: (() => void) | null = null;
  close = vi.fn(() => { this.connectionState = 'closed'; });
  setRemoteDescription = vi.fn(async (_description: RTCSessionDescriptionInit) => {});
  constructor() { super(); Peer.instances.push(this); }
  async createAnswer(): Promise<RTCSessionDescriptionInit> { return { type: 'answer', sdp: 'receiver-answer' }; }
  async setLocalDescription(description: RTCSessionDescriptionInit) { this.localDescription = description; }
}

function session(id = 'a'.repeat(32), offer: string | null = 'source-offer'): WindowSession {
  return {
    id, peer: 'b'.repeat(64), direction: 'viewer', state: 'connecting', offer_sdp: offer, error: null, display: true,
    source_window: { id: 1, pid: 2, app_name: 'Studio Mac', title: 'Extended display', rect: { x: 0, y: 0, width: 800, height: 600 } },
    geometry: { revision: 1, rect: { x: 0, y: 0, width: 800, height: 600 }, width: 800, height: 600, rtp_timestamp: 1 },
  };
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.clearAllMocks();
  Peer.instances = [];
  native.session = null;
  native.picture = null;
  native.toolbar = null;
  sequence = 0;
  native.attach.mockResolvedValue({ session: session(), language: 'en' });
  native.answer.mockImplementation(async () => {
    native.session?.({ payload: { ...session(), state: 'ready', offer_sdp: null } });
  });
  native.bounds.mockResolvedValue(undefined);
  native.stop.mockResolvedValue(undefined);
  native.fullscreen.mockResolvedValue(undefined);
  native.stats.mockResolvedValue(undefined);
  vi.stubGlobal('RTCPeerConnection', Peer);
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  vi.spyOn(HTMLMediaElement.prototype, 'play').mockResolvedValue();
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

async function openViewer() {
  let view: ReturnType<typeof render>;
  await act(async () => {
    view = render(<ViewerApp />);
    await import('@tauri-apps/api/event');
  });
  return view!;
}

async function publishSession(next: WindowSession) {
  await act(async () => { native.session?.({ payload: next }); });
}

it('keeps the answered receiver and its deadline alive when the native session clears the offer', async () => {
  const view = await openViewer();
  expect(native.answer).toHaveBeenCalledExactlyOnceWith('receiver-answer');
  expect(Peer.instances).toHaveLength(1);
  const peer = Peer.instances[0];
  expect(peer.close).not.toHaveBeenCalled();
  await act(async () => { await vi.advanceTimersByTimeAsync(29_999); });
  expect(native.stop).not.toHaveBeenCalled();
  await act(async () => { await vi.advanceTimersByTimeAsync(1); });
  expect(native.stop).toHaveBeenCalledExactlyOnceWith(false);
  expect(peer.close).toHaveBeenCalledOnce();
  const failure = view.getByRole('alert').textContent;
  await publishSession({ ...session(), state: 'closed', offer_sdp: null });
  expect(view.getByRole('alert').textContent).toBe(failure);
});

it('can receive and play video after the answer acknowledgement removes the offer', async () => {
  const view = await openViewer();
  const peer = Peer.instances[0];
  expect(peer.ontrack).not.toBeNull();
  const stream = { id: 'window-video' } as MediaStream;
  const element = view.container.querySelector('video')!;
  await act(async () => {
    peer.ontrack?.({ track: { kind: 'video' }, streams: [stream] });
  });
  expect(element.srcObject).toBe(stream);
  fireEvent.playing(element);
  await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
  expect(native.stop).not.toHaveBeenCalled();
  expect(peer.close).not.toHaveBeenCalled();
  view.unmount();
  expect(peer.close).toHaveBeenCalledOnce();
  expect(element.srcObject).toBeNull();
});

it('replaces the receiver only for a new session and waits for that session to provide its own offer', async () => {
  native.answer.mockResolvedValue(undefined);
  const view = await openViewer();
  const first = Peer.instances[0];
  const element = view.container.querySelector('video')!;
  fireEvent.playing(element);
  await publishSession({ ...session(undefined, 'replacement-offer'), state: 'ready' });
  expect(Peer.instances).toHaveLength(1);
  expect(first.setRemoteDescription).toHaveBeenCalledExactlyOnceWith({ type: 'offer', sdp: 'source-offer' });
  expect(first.close).not.toHaveBeenCalled();

  const next = session('c'.repeat(32), null);
  await publishSession(next);
  expect(first.close).toHaveBeenCalledOnce();
  expect(Peer.instances).toHaveLength(1);
  expect(element.srcObject).toBeNull();
  expect(view.container.querySelector('.window-viewer__status')).not.toBeNull();
  await publishSession({ ...next, offer_sdp: 'next-session-offer' });
  expect(Peer.instances).toHaveLength(2);
  expect(Peer.instances[1].setRemoteDescription).toHaveBeenCalledExactlyOnceWith({ type: 'offer', sdp: 'next-session-offer' });
  view.unmount();
  expect(Peer.instances[1].close).toHaveBeenCalledOnce();
});

it.each(['closed', 'failed'] as const)('closes the receiver and its deadline when the session becomes %s', async state => {
  await openViewer();
  const peer = Peer.instances[0];
  await publishSession({ ...session(), state, offer_sdp: null });
  expect(peer.close).toHaveBeenCalledOnce();
  await publishSession({ ...session(), state, offer_sdp: 'late-offer' });
  expect(Peer.instances).toHaveLength(1);
  await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
  expect(native.stop).not.toHaveBeenCalled();
});

it.each([true, false])('uses an attach offer only when the newer pending session has the same identity (%s)', async sameSession => {
  let attached!: (value: { session: WindowSession; language: string }) => void;
  native.attach.mockReturnValue(new Promise(resolve => { attached = resolve; }));
  native.answer.mockResolvedValue(undefined);
  await openViewer();
  const pending = session(sameSession ? 'a'.repeat(32) : 'c'.repeat(32), null);
  await publishSession({ ...pending, state: 'ready' });
  expect(Peer.instances).toHaveLength(0);
  await act(async () => { attached({ session: session(), language: 'en' }); });
  expect(Peer.instances).toHaveLength(sameSession ? 1 : 0);
  if (sameSession) {
    expect(Peer.instances[0].setRemoteDescription).toHaveBeenCalledExactlyOnceWith({ type: 'offer', sdp: 'source-offer' });
  }
});

it('reports the whole stage so the Mac extended display can match the picture area', async () => {
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({ x: 0, y: 0, width: 1280, height: 676 } as DOMRect);
  await openViewer();
  const last = native.bounds.mock.calls.at(-1)?.[0];
  expect(last).toMatchObject({ stage_width: 1280, stage_height: 676 });
});

it('toggles native full screen from the toolbar', async () => {
  const view = await openViewer();
  await act(async () => { fireEvent.click(view.getByText('Full screen')); });
  expect(native.fullscreen).toHaveBeenCalledExactlyOnceWith(true);
  expect(view.queryByRole('button', { name: 'Exit full screen' })).toBeNull();
  fireEvent(window, new MouseEvent('pointermove', { clientY: window.innerHeight - 2, buttons: 1 }));
  expect(view.queryByRole('button', { name: 'Exit full screen' })).toBeNull();
  fireEvent(window, new MouseEvent('pointermove', { clientY: window.innerHeight - 2 }));
  expect(view.getByRole('button', { name: 'Exit full screen' })).toBeTruthy();
  fireEvent(window, new MouseEvent('pointermove', { clientY: window.innerHeight - 64 }));
  expect(view.queryByRole('button', { name: 'Exit full screen' })).toBeNull();
  fireEvent(window, new MouseEvent('pointermove', { clientY: window.innerHeight - 2 }));
  await act(async () => { fireEvent.click(view.getByText('Exit full screen')); });
  expect(native.fullscreen).toHaveBeenLastCalledWith(false);
});

it('reveals controls above native video without resizing the stream or forwarding control clicks', async () => {
  const current = { ...session(), state: 'ready' as const };
  native.attach.mockResolvedValue({ session: current, language: 'en',
    native: { sequence: 1, playing: true, presented_revision: 1, error: null } });
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
    return { x: 0, y: 0, width: 1706.67, height: this.tagName === 'FOOTER' ? 44 : 960 } as DOMRect;
  });
  const view = await openViewer();
  const latest = () => native.bounds.mock.calls.at(-1)?.[0];
  await act(async () => { fireEvent.click(view.getByText('Full screen')); });
  expect(view.container.querySelector('main')?.dataset.fullscreen).toBe('true');
  const size = { viewport_width: 1706.67, viewport_height: 960, stage_width: 1706.67, stage_height: 960 };
  expect(latest()).toMatchObject({ ...size, overlay_height: 0, media_ready: true });
  act(() => native.toolbar?.({ payload: true }));
  expect(view.getByRole('button', { name: 'Exit full screen' })).toBeTruthy();
  expect(latest()).toMatchObject({ ...size, overlay_height: 44, media_ready: false });
  act(() => native.toolbar?.({ payload: false }));
  expect(latest()).toMatchObject({ ...size, overlay_height: 0, media_ready: true });
  await act(async () => { fireEvent.keyDown(window, { key: 'Escape' }); });
  expect(native.fullscreen).toHaveBeenLastCalledWith(false);
  expect(view.getByRole('button', { name: 'Full screen' })).toBeTruthy();
});

it('logs the frames the page actually presented per window and stops with the session', async () => {
  let frameCallback: ((now: number, metadata: VideoFrameCallbackMetadata) => void) | null = null;
  Object.defineProperty(HTMLVideoElement.prototype, 'requestVideoFrameCallback', {
    configurable: true, value: (callback: typeof frameCallback) => { frameCallback = callback; return 1; },
  });
  Object.defineProperty(HTMLVideoElement.prototype, 'cancelVideoFrameCallback', { configurable: true, value: () => {} });
  try {
    await openViewer();
    const start = performance.now();
    const metadata = (presentedFrames: number) =>
      ({ presentedFrames, width: 1920, height: 1080, rtpTimestamp: presentedFrames * 1500 } as VideoFrameCallbackMetadata);
    expect(frameCallback).not.toBeNull();
    act(() => { frameCallback?.(start, metadata(1)); });
    let presented = 0;
    while (performance.now() + 1000 / 60 < start + 10_000) {
      vi.advanceTimersByTime(1000 / 60);
      presented += 1;
      act(() => { frameCallback?.(performance.now(), metadata(1 + presented)); });
    }
    expect(native.stats).not.toHaveBeenCalled();
    await act(async () => { vi.advanceTimersByTime(50); });
    expect(native.stats).toHaveBeenCalledOnce();
    const rate = native.stats.mock.calls[0][0];
    expect(rate).toMatchObject({ presented_frames: presented, dropped_frames: 0, width: 1920, height: 1080 });
    expect(Math.abs(rate.window_ms - 10_000)).toBeLessThan(20);
    expect(rate.presented_frames * 1000 / rate.window_ms).toBeGreaterThan(59);
    await publishSession({ ...session(), state: 'closed', offer_sdp: null });
    await act(async () => { vi.advanceTimersByTime(30_000); });
    expect(native.stats).toHaveBeenCalledOnce();
  } finally {
    cleanup();
    delete (HTMLVideoElement.prototype as Partial<HTMLVideoElement>).requestVideoFrameCallback;
    delete (HTMLVideoElement.prototype as Partial<HTMLVideoElement>).cancelVideoFrameCallback;
  }
});

it('switches between following the window and a fixed 1080p stream in one session', async () => {
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({ x: 0, y: 0, width: 1600, height: 856 } as DOMRect);
  const view = await openViewer();
  const transport = () => native.bounds.mock.calls.at(-1)?.[0].transport;
  expect(transport()).toBe('follow');
  expect(view.getByRole('radio', { name: 'Follow window' }).getAttribute('aria-checked')).toBe('true');

  await act(async () => { fireEvent.click(view.getByRole('radio', { name: 'Fixed 1080p' })); });
  expect(transport()).toBe('fixed_1080p');
  // Resizing the window and entering full screen keep the fixed stream.
  await act(async () => { window.dispatchEvent(new Event('resize')); });
  expect(transport()).toBe('fixed_1080p');
  await act(async () => { fireEvent.click(view.getByText('Full screen')); });
  expect(native.fullscreen).toHaveBeenCalledExactlyOnceWith(true);
  await act(async () => { window.dispatchEvent(new Event('resize')); });
  expect(transport()).toBe('fixed_1080p');

  fireEvent(window, new MouseEvent('pointermove', { clientY: window.innerHeight - 2 }));
  await act(async () => { fireEvent.click(view.getByRole('radio', { name: 'Follow window' })); });
  expect(transport()).toBe('follow');
  await act(async () => { fireEvent.click(view.getByRole('radio', { name: 'Fixed 1080p' })); });
  expect(transport()).toBe('fixed_1080p');

  await publishSession({ ...session(), state: 'closed', offer_sdp: null });
  expect((view.getByRole('radio', { name: 'Fixed 1080p' }) as HTMLButtonElement).disabled).toBe(true);
});

it('names the Mac whose extended display it shows and stops the whole display', async () => {
  const view = await openViewer();
  expect(view.getByText("Studio Mac's extended display")).toBeTruthy();
  await act(async () => { fireEvent.click(view.getByText('Stop extended display')); });
  expect(native.stop).toHaveBeenCalledOnce();
});

it('shows one window from an older Mac without offering a size it would reject', async () => {
  const legacy = { ...session(), display: false,
    source_window: { id: 1, pid: 2, app_name: 'Editor', title: 'Notes', rect: { x: 0, y: 0, width: 800, height: 600 } } };
  native.attach.mockResolvedValue({ session: legacy, language: 'en' });
  native.answer.mockImplementation(async () => {
    native.session?.({ payload: { ...legacy, state: 'ready', offer_sdp: null } });
  });
  const view = await openViewer();
  expect(view.getByText('Editor')).toBeTruthy();
  expect(view.queryByRole('radio', { name: 'Fixed 1080p' })).toBeNull();
  expect(view.getByText('Stop sharing window')).toBeTruthy();
});

const waiting: NativeStatus = { sequence: 0, playing: false, presented_revision: 0, error: null };
let sequence = 0;
/** Publishes a native status as the next change, or with an explicit sequence. */
async function publishPicture(status: Omit<NativeStatus, 'sequence'> & { sequence?: number }) {
  sequence += 1;
  await act(async () => { native.picture?.({ payload: { sequence, ...status } }); });
}

it('leaves a natively presented stream to the window: no page receiver, no second answer', async () => {
  native.attach.mockResolvedValue({ session: session(), language: 'en', native: waiting });
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({ x: 0, y: 0, width: 800, height: 600 } as DOMRect);
  const view = await openViewer();
  expect(Peer.instances).toHaveLength(0);
  expect(native.answer).not.toHaveBeenCalled();
  expect(view.getByRole('status').textContent).toBe('Connecting to the extended display…');
  expect(view.queryByText('800 × 600')).toBeNull();
  // The window answered: the session is ready, and its picture arrives.
  await publishSession({ ...session(), state: 'ready', offer_sdp: null });
  expect(Peer.instances).toHaveLength(0);
  expect(native.bounds.mock.calls.at(-1)?.[0].media_ready).toBe(false);
  await publishPicture({ playing: true, presented_revision: 0, error: null });
  expect(view.container.querySelector('.window-viewer__status')).toBeNull();
  expect(native.bounds.mock.calls.at(-1)?.[0].media_ready).toBe(false);
  await publishPicture({ playing: true, presented_revision: 1, error: null });
  expect(native.bounds.mock.calls.at(-1)?.[0]).toMatchObject({
    media_ready: true, geometry_revision: 1, rect: { x: 0, y: 0, width: 800, height: 600 },
  });
  expect(view.getByText('800 × 600')).toBeTruthy();
  // The source resized: the picture of the previous geometry no longer admits input.
  const resized = { ...session().geometry, revision: 2, width: 1600, height: 900, rtp_timestamp: 9000 };
  await publishSession({ ...session(), state: 'ready', offer_sdp: null, geometry: resized });
  expect(native.bounds.mock.calls.at(-1)?.[0]).toMatchObject({ media_ready: false, geometry_revision: 2 });
  await publishPicture({ playing: true, presented_revision: 2, error: null });
  expect(native.bounds.mock.calls.at(-1)?.[0]).toMatchObject({ media_ready: true, geometry_revision: 2 });
  await act(async () => { await vi.advanceTimersByTimeAsync(60_000); });
  expect(native.stop).not.toHaveBeenCalled();
  expect(native.stats).not.toHaveBeenCalled();
});

it('keeps a native status that overtook the attach reply', async () => {
  let attached!: (value: { session: WindowSession; language: string; native: NativeStatus }) => void;
  native.attach.mockReturnValue(new Promise(resolve => { attached = resolve; }));
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({ x: 0, y: 0, width: 800, height: 600 } as DOMRect);
  const view = await openViewer();
  await publishPicture({ playing: true, presented_revision: 1, error: null });
  await act(async () => { attached({ session: { ...session(), state: 'ready', offer_sdp: null }, language: 'en', native: waiting }); });
  expect(view.container.querySelector('.window-viewer__status')).toBeNull();
  expect(native.bounds.mock.calls.at(-1)?.[0].media_ready).toBe(true);
  expect(Peer.instances).toHaveLength(0);
});

it('keeps the newest native status when an older one arrives after it', async () => {
  native.attach.mockResolvedValue({ session: session(), language: 'en', native: waiting });
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({ x: 0, y: 0, width: 800, height: 600 } as DOMRect);
  await openViewer();
  await publishSession({ ...session(), state: 'ready', offer_sdp: null });
  // The geometry change (no picture of it yet) was computed first but is delivered last.
  await publishPicture({ sequence: 3, playing: true, presented_revision: 1, error: null });
  await publishPicture({ sequence: 2, playing: true, presented_revision: 0, error: null });
  expect(native.bounds.mock.calls.at(-1)?.[0].media_ready).toBe(true);
});

it('ends the session when the native picture fails or never appears', async () => {
  native.attach.mockResolvedValue({ session: session(), language: 'en', native: waiting });
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({ x: 0, y: 0, width: 800, height: 600 } as DOMRect);
  const view = await openViewer();
  await publishSession({ ...session(), state: 'ready', offer_sdp: null });
  await publishPicture({ playing: true, presented_revision: 1, error: null });
  expect(native.bounds.mock.calls.at(-1)?.[0].media_ready).toBe(true);
  await publishPicture({ playing: true, presented_revision: 1, error: 'the H.264 decoder keeps failing' });
  expect(native.stop).toHaveBeenCalledExactlyOnceWith(false);
  expect(view.getByRole('alert').textContent).toBe('The window connection was lost');
  expect(native.bounds.mock.calls.at(-1)?.[0].media_ready).toBe(false);
  cleanup();

  native.stop.mockClear();
  const silent = await openViewer();
  await act(async () => { await vi.advanceTimersByTimeAsync(29_999); });
  expect(native.stop).not.toHaveBeenCalled();
  await act(async () => { await vi.advanceTimersByTimeAsync(1); });
  expect(native.stop).toHaveBeenCalledExactlyOnceWith(false);
  expect(silent.getByRole('alert')).toBeTruthy();
});
