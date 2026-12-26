// @vitest-environment jsdom
import { act, cleanup, renderHook, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ApiFailure } from '../api/client';
import type { PermissionItem } from '../api/types';
import type { Device } from '../devices/types';
import type { WindowSession } from './types';
import { displayRole, useDisplayWorkspace } from './useDisplayWorkspace';

const harness = vi.hoisted(() => ({
  listeners: new Set<(event: unknown) => void>(),
  refresh: vi.fn(async () => {}),
  query: vi.fn(async () => {}),
  grant: vi.fn(),
  errors: vi.fn(),
  prompts: vi.fn(),
  hints: vi.fn(),
  notifications: vi.fn(async () => {}),
  share: { peers: vi.fn(), sources: vi.fn(), start: vi.fn(), request: vi.fn(), sessions: vi.fn(), stop: vi.fn(),
    access: vi.fn(), setAccess: vi.fn() },
}));
vi.mock('../api/store', () => ({ agent: {
  onEvent: (listener: (event: unknown) => void) => {
    harness.listeners.add(listener);
    return () => harness.listeners.delete(listener);
  },
  refresh: harness.refresh,
  query: harness.query,
} }));
vi.mock('../api/client', async original => {
  const actual = await original<typeof import('../api/client')>();
  return { ...actual, api: { ...actual.api, requestPermission: harness.grant },
    shell: { ...actual.shell, openNotificationSettings: harness.notifications } };
});
vi.mock('./api', () => ({ windowShare: harness.share }));
vi.mock('oink-ui', () => ({ toast: { danger: harness.errors, warning: harness.prompts, info: harness.hints } }));

const mac = 'a'.repeat(64), win = 'b'.repeat(64), third = 'c'.repeat(64);
function cards(local: string) {
  return [mac, win, third].map(id => ({
    id, name: 'Studio', group: local === id ? 'self' : 'online', os: id === mac ? 'mac' : 'win',
  })) as Device[];
}
function session(direction: WindowSession['direction'] = 'source'): WindowSession {
  const rect = { x: 0, y: 1024, width: 1920, height: 1080 };
  return {
    id: '01'.repeat(16), direction, state: 'ready', peer: direction === 'source' ? win : mac,
    display: true, source_display_key: 'AB9A70AD-0096-4CC7-AAA1-09C3A4260104',
    source_window: { id: 1, pid: 0, app_name: 'Studio', title: 'Desk', rect },
    geometry: { rect, revision: 1, width: 1920, height: 1080 }, offer_sdp: null, error: null,
  };
}
const refusal = 'screen_recording_permission_required: allow Meldow to record the screen on the Mac';
function recording(state: PermissionItem['state']): PermissionItem[] {
  return [{ kind: 'screen_recording', state, required: false }];
}
function refused() {
  return new ApiFailure({ code: 'unavailable', message: refusal,
    problem: { code: 'local_service_unavailable', unknownCode: null, nativeCode: null, retryAfterMs: null } });
}
function emit(value: WindowSession) {
  act(() => {
    for (const listener of harness.listeners) listener({ type: 'window_share', data: { session: value } });
  });
}
beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
  const s = harness.share;
  s.peers.mockResolvedValue([win]);
  s.sources.mockResolvedValue([mac]);
  s.sessions.mockResolvedValue([]);
  s.start.mockResolvedValue(session());
  s.request.mockResolvedValue(session('viewer'));
  s.stop.mockResolvedValue(null);
  s.access.mockResolvedValue([]);
  harness.grant.mockResolvedValue(null);
});
afterEach(cleanup);

it('only offers the implemented direction and never grants by a matching name', async () => {
  expect(displayRole('win', 'win')).toBeNull();
  expect(displayRole('mac', 'mac')).toBeNull();
  expect(displayRole('win', 'mac')).toBe('viewer');
  const { result } = renderHook(() => useDisplayWorkspace(true, 'mac', cards(mac)));
  await waitFor(() => expect(result.current.status.get(win)).toBe('supported'));
  expect(result.current.status.get(third)).toBe('unsupported');
  await act(async () => { result.current.start(third); result.current.start(win); result.current.start(win); });
  expect(harness.share.start).toHaveBeenCalledExactlyOnceWith(win);
  expect(harness.share.request).not.toHaveBeenCalled();
  emit(session());
  expect(result.current.active.has(win)).toBe(true);
  await act(async () => { result.current.stop(third); });
  expect(harness.share.stop).not.toHaveBeenCalled();
  await act(async () => { result.current.stop(win); });
  expect(harness.share.stop).toHaveBeenCalledExactlyOnceWith(session().id);
});

it('refreshes the viewer on UUID bind, mode change and close, never on each frame', async () => {
  const { result } = renderHook(() => useDisplayWorkspace(true, 'win', cards(win)));
  await waitFor(() => expect(result.current.status.get(mac)).toBe('supported'));
  await act(async () => { result.current.start(mac); });
  expect(harness.share.request).toHaveBeenCalledExactlyOnceWith(mac);
  expect(harness.share.start).not.toHaveBeenCalled();
  const view = session('viewer');
  emit({ ...view, state: 'connecting', source_display_key: null });
  emit(view);
  const observed = harness.refresh.mock.calls.length;
  emit({ ...view, geometry: { ...view.geometry, rtp_timestamp: 42 } });
  expect(harness.refresh.mock.calls.length).toBe(observed);
  emit({ ...view, geometry: { ...view.geometry, rect: { ...view.geometry.rect, height: 900 } } });
  emit({ ...view, state: 'closed' });
  expect(harness.refresh.mock.calls.length).toBe(observed + 4);
  expect(result.current.live.sessions).toHaveLength(0);
});

it('cannot revive a stopped extension from an older snapshot', async () => {
  let resolve!: (value: WindowSession[]) => void;
  harness.share.sessions.mockReturnValueOnce(new Promise<WindowSession[]>(finish => { resolve = finish; }));
  const { result, unmount } = renderHook(() => useDisplayWorkspace(true, 'mac', cards(mac)));
  emit({ ...session(), state: 'closed' });
  await act(async () => { resolve([session()]); });
  expect(result.current.live.sessions).toHaveLength(0);
  unmount();
  expect(harness.listeners.size).toBe(0);
});

it('sends the owner grant scope and displays only the acknowledged state', async () => {
  const grant = { peer: win, scope: '8'.repeat(64), allowed: false };
  harness.share.access.mockResolvedValue([grant]);
  harness.share.setAccess.mockResolvedValue([{ ...grant, allowed: true }]);
  const { result } = renderHook(() => useDisplayWorkspace(true, 'mac', cards(mac)));
  await waitFor(() => expect(result.current.grants).toEqual([grant]));
  await act(async () => {
    result.current.setAccess(grant);
    result.current.setAccess(grant);
    expect(result.current.grants[0].allowed).toBe(false);
  });
  expect(harness.share.setAccess).toHaveBeenCalledExactlyOnceWith(win, grant.scope, true);
  expect(result.current.grants[0].allowed).toBe(true);
});

it('asks for screen recording on the Mac before it opens a display', async () => {
  const { result, rerender } = renderHook(({ state }) => useDisplayWorkspace(true, 'mac', cards(mac), recording(state)),
    { initialProps: { state: 'NotGranted' as PermissionItem['state'] } });
  await waitFor(() => expect(result.current.status.get(win)).toBe('supported'));
  expect(result.current.needsRecording).toBe(true);
  await act(async () => { result.current.start(win); });
  expect(harness.share.start).not.toHaveBeenCalled();
  expect(harness.errors).not.toHaveBeenCalled();
  expect(harness.prompts).toHaveBeenCalledTimes(1);
  // The prompt's action registers Meldow with the system and opens the pane.
  await act(async () => { harness.prompts.mock.calls[0][0].action.onClick(); });
  expect(harness.grant).toHaveBeenCalledExactlyOnceWith('screen_recording');
  expect(harness.query).toHaveBeenCalledWith('permissions', expect.any(Function));
  rerender({ state: 'Granted' });
  expect(result.current.needsRecording).toBe(false);
  await act(async () => { result.current.start(win); });
  expect(harness.share.start).toHaveBeenCalledExactlyOnceWith(win);
  expect(harness.prompts).toHaveBeenCalledTimes(1);
});

it('offers the same grant when the Mac itself refuses to record', async () => {
  harness.share.start.mockRejectedValueOnce(refused());
  const { result } = renderHook(() => useDisplayWorkspace(true, 'mac', cards(mac)));
  await waitFor(() => expect(result.current.status.get(win)).toBe('supported'));
  await act(async () => { result.current.start(win); });
  expect(harness.prompts).toHaveBeenCalledTimes(1);
  // A viewer's request can fail on the Mac for the same reason.
  emit({ ...session(), state: 'failed', error: refusal });
  expect(harness.prompts).toHaveBeenCalledTimes(2);
  expect(harness.errors).not.toHaveBeenCalled();
  harness.grant.mockRejectedValueOnce(refused());
  await act(async () => { harness.prompts.mock.calls[1][0].action.onClick(); });
  expect(harness.errors).toHaveBeenCalledTimes(1);
});

it('only reports the refusal on a viewer, which cannot grant it', async () => {
  harness.share.request.mockRejectedValueOnce(refused());
  const { result } = renderHook(() => useDisplayWorkspace(true, 'win', cards(win), recording('NotGranted')));
  await waitFor(() => expect(result.current.status.get(mac)).toBe('supported'));
  expect(result.current.needsRecording).toBe(false);
  await act(async () => { result.current.start(mac); });
  expect(harness.share.request).toHaveBeenCalledExactlyOnceWith(mac);
  emit({ ...session('viewer'), state: 'failed', error: refusal });
  expect(harness.errors).toHaveBeenCalledTimes(2);
  expect(harness.prompts).not.toHaveBeenCalled();
});

it('explains on the Mac that macOS holds back notifications, until the hint was closed once', async () => {
  const first = renderHook(() => useDisplayWorkspace(true, 'mac', cards(mac)));
  await waitFor(() => expect(first.result.current.status.get(win)).toBe('supported'));
  emit({ ...session(), state: 'connecting' });
  expect(harness.hints).not.toHaveBeenCalled();
  emit(session());
  expect(harness.hints).toHaveBeenCalledOnce();
  const hint = harness.hints.mock.calls[0][0];
  expect(hint).toMatchObject({ id: 'display-notifications', duration: 0 });
  hint.action.onClick();
  expect(harness.notifications).toHaveBeenCalledOnce();
  expect(harness.errors).not.toHaveBeenCalled();
  harness.notifications.mockRejectedValueOnce(new Error('refused'));
  hint.action.onClick();
  await waitFor(() => expect(harness.errors).toHaveBeenCalledOnce());
  first.unmount();
  // It was still open, so the next extended display explains it again.
  harness.share.sessions.mockResolvedValue([session()]);
  const second = renderHook(() => useDisplayWorkspace(true, 'mac', cards(mac)));
  await waitFor(() => expect(harness.hints).toHaveBeenCalledTimes(2));
  hint.onDismiss();
  second.unmount();
  const third = renderHook(() => useDisplayWorkspace(true, 'mac', cards(mac)));
  await waitFor(() => expect(third.result.current.active.has(win)).toBe(true));
  expect(harness.hints).toHaveBeenCalledTimes(2);
});

it('says nothing about notifications on the computer that only shows the picture', async () => {
  const { result } = renderHook(() => useDisplayWorkspace(true, 'win', cards(win)));
  await waitFor(() => expect(result.current.status.get(mac)).toBe('supported'));
  emit(session('viewer'));
  await waitFor(() => expect(result.current.active.has(mac)).toBe(true));
  expect(harness.hints).not.toHaveBeenCalled();
});
