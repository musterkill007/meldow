// @vitest-environment jsdom
import { act, cleanup, renderHook, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ApiFailure } from '../api/client';
import type { PermissionItem } from '../api/types';
import type { Device } from '../devices/types';
import type { WindowSession } from './types';
import { useDisplayWorkspace } from './useDisplayWorkspace';

const harness = vi.hoisted(() => ({
  listeners: new Set<(event: unknown) => void>(),
  refresh: vi.fn(async () => {}),
  query: vi.fn(async () => {}),
  grant: vi.fn(),
  driver: vi.fn(),
  errors: vi.fn(),
  prompts: vi.fn(),
  hints: vi.fn(),
  notifications: vi.fn(async () => {}),
  share: { independentPeers: vi.fn(async () => [] as string[]), directions: vi.fn(), start: vi.fn(), request: vi.fn(), sessions: vi.fn(), stop: vi.fn(),
    showOn: vi.fn(), access: vi.fn(), setAccess: vi.fn() },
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
  return { ...actual, api: { ...actual.api, requestPermission: harness.grant, displayDriverStatus: harness.driver },
    shell: { ...actual.shell, openNotificationSettings: harness.notifications } };
});
vi.mock('./api', () => ({ windowShare: harness.share }));
vi.mock('oink-ui', () => ({ toast: { danger: harness.errors, warning: harness.prompts, info: harness.hints } }));

const mac = 'a'.repeat(64), win = 'b'.repeat(64), third = 'c'.repeat(64);
const available = { state: 'available' } as const;
const hidden = { state: 'not_offered' } as const;
const update = { state: 'action_required', reason: 'update_required' } as const;
const rows = [
  { peer: win, give: available, show: hidden },
  { peer: mac, give: hidden, show: available },
  { peer: third, give: update, show: hidden },
];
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
function refused(message = refusal) {
  return new ApiFailure({ code: 'unavailable', message,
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
  s.directions.mockResolvedValue(rows);
  s.independentPeers.mockResolvedValue([]);
  s.sessions.mockResolvedValue([]);
  s.start.mockResolvedValue(session());
  s.request.mockResolvedValue(session('viewer'));
  s.stop.mockResolvedValue(null);
  s.access.mockResolvedValue([]);
  harness.grant.mockResolvedValue(null);
  harness.driver.mockResolvedValue({ state: 'installed', confirmed: true });
});
afterEach(cleanup);

it('uses the backend direction for each peer and never grants by a matching name', async () => {
  const { result } = renderHook(() => useDisplayWorkspace(true, 'mac', cards(mac)));
  await waitFor(() => expect(result.current.status.get(win)?.give).toEqual(available));
  expect(result.current.status.get(third)?.give).toEqual(update);
  await act(async () => { result.current.start(third, 'give'); result.current.start(win, 'give'); result.current.start(win, 'give'); });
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
  await waitFor(() => expect(result.current.status.get(mac)?.show).toEqual(available));
  await act(async () => { result.current.start(mac, 'show'); });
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

it('moves the extended display to a monitor and says what stands in the way', async () => {
  harness.share.showOn.mockResolvedValueOnce(null)
    .mockRejectedValueOnce(refused('display_move_unsupported: update Meldow on the computer that shows the picture'));
  const { result } = renderHook(() => useDisplayWorkspace(true, 'win', cards(win)));
  await act(async () => { result.current.showOn(session().id, 'outer'); });
  expect(harness.share.showOn).toHaveBeenCalledExactlyOnceWith(session().id, 'outer');
  expect(harness.errors).not.toHaveBeenCalled();
  await act(async () => { result.current.showOn(session().id, 'outer'); });
  expect(harness.errors).toHaveBeenCalledExactlyOnceWith({ title: 'Could not move the extended display',
    description: 'Update Meldow on the computer that shows the picture, then choose a monitor.' });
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
  await waitFor(() => expect(result.current.status.get(win)?.give).toEqual(available));
  await act(async () => { result.current.start(win, 'give'); });
  expect(harness.share.start).not.toHaveBeenCalled();
  expect(harness.errors).not.toHaveBeenCalled();
  expect(harness.prompts).toHaveBeenCalledTimes(1);
  // The prompt's action registers Meldow with the system and opens the pane.
  await act(async () => { harness.prompts.mock.calls[0][0].action.onClick(); });
  expect(harness.grant).toHaveBeenCalledExactlyOnceWith('screen_recording');
  expect(harness.query).toHaveBeenCalledWith('permissions', expect.any(Function));
  rerender({ state: 'Granted' });
  await act(async () => { result.current.start(win, 'give'); });
  expect(harness.share.start).toHaveBeenCalledExactlyOnceWith(win);
  expect(harness.prompts).toHaveBeenCalledTimes(1);
});

it('offers the same grant when the Mac itself refuses to record', async () => {
  harness.share.start.mockRejectedValueOnce(refused());
  const { result } = renderHook(() => useDisplayWorkspace(true, 'mac', cards(mac)));
  await waitFor(() => expect(result.current.status.get(win)?.give).toEqual(available));
  await act(async () => { result.current.start(win, 'give'); });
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
  await waitFor(() => expect(result.current.status.get(mac)?.show).toEqual(available));
  await act(async () => { result.current.start(mac, 'show'); });
  expect(harness.share.request).toHaveBeenCalledExactlyOnceWith(mac);
  emit({ ...session('viewer'), state: 'failed', error: refusal });
  expect(harness.errors).toHaveBeenCalledTimes(2);
  expect(harness.prompts).not.toHaveBeenCalled();
});

it('explains on the Mac that macOS holds back notifications, until the hint was closed once', async () => {
  const first = renderHook(() => useDisplayWorkspace(true, 'mac', cards(mac)));
  await waitFor(() => expect(first.result.current.status.get(win)?.give).toEqual(available));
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
  await waitFor(() => expect(result.current.status.get(mac)?.show).toEqual(available));
  emit(session('viewer'));
  await waitFor(() => expect(result.current.active.has(mac)).toBe(true));
  expect(harness.hints).not.toHaveBeenCalled();
});

it('shows a Windows desktop on a Mac without asking the Mac to record its screen', async () => {
  harness.share.directions.mockResolvedValue([{ peer: win, give: available, show: available }]);
  const { result } = renderHook(() => useDisplayWorkspace(true, 'mac', cards(mac), recording('Denied')));
  await waitFor(() => expect(result.current.status.get(win)?.show).toEqual(available));
  await act(async () => { result.current.start(win, 'show'); });
  expect(harness.share.request).toHaveBeenCalledExactlyOnceWith(win);
  expect(harness.share.start).not.toHaveBeenCalled();
  emit({ ...session('viewer'), peer: win });
  expect(harness.prompts).not.toHaveBeenCalled();
  expect(harness.hints).not.toHaveBeenCalled();
});

it('a Windows source can start a session without a Mac permission or notification prompt', async () => {
  harness.share.directions.mockResolvedValue([{ peer: mac, give: available, show: available }]);
  const { result } = renderHook(() => useDisplayWorkspace(true, 'win', cards(win), recording('Denied')));
  await waitFor(() => expect(result.current.status.get(mac)?.give).toEqual(available));
  await act(async () => { result.current.start(mac, 'give'); });
  expect(harness.driver).toHaveBeenCalledOnce();
  expect(harness.share.start).toHaveBeenCalledExactlyOnceWith(mac);
  emit({ ...session(), peer: mac });
  expect(harness.prompts).not.toHaveBeenCalled();
  expect(harness.hints).not.toHaveBeenCalled();
});

it('a Mac peer can offer both directions and a second start cannot race an active session', async () => {
  const peers = cards(mac).map(d => ({ ...d, os: 'mac' as const }));
  harness.share.directions.mockResolvedValue([{ peer: third, give: available, show: available }]);
  const { result } = renderHook(() => useDisplayWorkspace(true, 'mac', peers));
  await waitFor(() => expect(result.current.status.get(third)?.give).toEqual(available));
  await act(async () => { result.current.start(third, 'give'); });
  expect(harness.share.start).toHaveBeenCalledExactlyOnceWith(third);
  emit({ ...session(), peer: third, state: 'connecting' });
  await act(async () => { result.current.start(third, 'show'); });
  expect(harness.share.request).not.toHaveBeenCalled();
  emit({ ...session(), peer: third, state: 'closed' });
  await act(async () => { result.current.start(third, 'show'); });
  expect(harness.share.request).toHaveBeenCalledExactlyOnceWith(third);
});

it.each((['emergency', 'pause', 'incoming', 'unmount'] as const).flatMap(reason => [
  { reason, use: 'desktop' }, { reason, use: 'windows' },
]))('discards a late driver reply for $use after $reason', async ({ reason, use }) => {
  let finish!: (status: { state: string; confirmed: boolean }) => void;
  harness.driver.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
  harness.share.directions.mockResolvedValue([{ peer: mac, give: available, show: available }]);
  harness.share.independentPeers.mockResolvedValue([mac]);
  const { result, rerender, unmount } = renderHook(({ paused }) =>
    useDisplayWorkspace(true, 'win', cards(win).map(d => ({ ...d, paused: d.id === mac && paused }))),
    { initialProps: { paused: false } });
  await waitFor(() => expect(result.current.independent.peers).toEqual([mac]));
  const ask = () => use === 'desktop' ? result.current.start(mac, 'give') : result.current.independent.open(mac);
  act(() => { ask(); ask(); });
  expect(harness.driver).toHaveBeenCalledOnce();
  if (reason === 'emergency') {
    act(() => { for (const listener of harness.listeners) listener({ type: 'emergency_stop' }); });
  } else if (reason === 'pause') rerender({ paused: true });
  else if (reason === 'incoming') emit({ ...session(), peer: mac });
  else unmount();
  await act(async () => { finish({ state: 'installed', confirmed: true }); });
  expect(harness.share.start).not.toHaveBeenCalled();
  if (reason === 'unmount') return;
  expect(result.current.pending).toBeNull();
  expect(result.current.independent.selected).toBeNull();
});

it.each([
  { use: 'desktop', shown: 'a window', display: false }, { use: 'windows', shown: 'the desktop', display: true },
] as const)('goes on preparing to give $use when $shown of the other computer appears here', async ({ use, display }) => {
  let finish!: (status: { state: string; confirmed: boolean }) => void;
  harness.driver.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
  harness.share.directions.mockResolvedValue([{ peer: mac, give: available, show: available }]);
  harness.share.independentPeers.mockResolvedValue([mac]);
  const { result } = renderHook(() => useDisplayWorkspace(true, 'win', cards(win)));
  await waitFor(() => expect(result.current.independent.peers).toEqual([mac]));
  act(() => { if (use === 'desktop') result.current.start(mac, 'give'); else result.current.independent.open(mac); });
  emit({ ...session('viewer'), display });
  await act(async () => { finish({ state: 'installed', confirmed: true }); });
  if (use === 'desktop') expect(harness.share.start).toHaveBeenCalledExactlyOnceWith(mac);
  else expect(result.current.independent.selected).toBe(mac);
  expect(harness.hints).not.toHaveBeenCalled();
});

it.each([
  { windows: 'given', direction: 'source', closed: 'give', open: 'show' },
  { windows: 'shown', direction: 'viewer', closed: 'show', open: 'give' },
] as const)('says why it cannot $closed a desktop beside windows $windows, and can still $open one', async ({ direction, closed, open }) => {
  harness.share.directions.mockResolvedValue([{ peer: win, give: available, show: available }]);
  const { result } = renderHook(() => useDisplayWorkspace(true, 'mac', cards(mac)));
  await waitFor(() => expect(result.current.status.get(win)?.show).toEqual(available));
  emit({ ...session(direction), peer: win, display: false });
  await act(async () => { result.current.start(win, closed); });
  expect(harness.hints).toHaveBeenCalledExactlyOnceWith({ id: 'extend-unavailable',
    title: 'Return the separate windows before extending the desktop.' });
  expect(harness.share.start).not.toHaveBeenCalled();
  expect(harness.share.request).not.toHaveBeenCalled();
  await act(async () => { result.current.start(win, open); });
  expect(open === 'give' ? harness.share.start : harness.share.request).toHaveBeenCalledExactlyOnceWith(win);
  expect(harness.hints).toHaveBeenCalledOnce();
});

it('offers windows only to the computer something is shared with, and gives its reason once they cannot follow', async () => {
  harness.share.independentPeers.mockResolvedValue([win, third]);
  const { result } = renderHook(() => useDisplayWorkspace(true, 'mac', cards(mac)));
  await waitFor(() => expect(result.current.independent.peers).toEqual([win, third]));
  emit({ ...session('viewer'), peer: third });
  expect(result.current.independent.peers).toEqual([third]);
  expect(result.current.independent.issue).toBeUndefined();
  emit({ ...session('viewer'), peer: third, state: 'closed' });
  emit({ ...session(), peer: third });
  expect(result.current.independent.peers).toEqual([]);
  expect(result.current.independent.issue).toContain('Drag the window onto the extended display');
});

it('skips Windows setup for unsupported directions, paused devices and old peers', async () => {
  harness.share.directions.mockResolvedValue([{ peer: mac, give: update, show: available },
    { peer: third, give: hidden, show: available }]);
  const { result, rerender } = renderHook(({ paused }) =>
    useDisplayWorkspace(true, 'win', cards(win).map(d => ({ ...d, paused: d.id === win && paused }))),
    { initialProps: { paused: false } });
  await waitFor(() => expect(result.current.status.get(mac)?.give).toEqual(update));
  await act(async () => { result.current.start(mac, 'give'); result.current.start(third, 'give'); });
  harness.share.directions.mockResolvedValue([{ peer: mac, give: available, show: available }, rows[2]]);
  rerender({ paused: true });
  await act(async () => { window.dispatchEvent(new Event('focus')); });
  expect(result.current.status.get(mac)?.give).toEqual(available);
  await act(async () => { result.current.start(mac, 'give'); });
  expect(harness.driver).not.toHaveBeenCalled();
  expect(harness.share.start).not.toHaveBeenCalled();
});

it.each([
  ['update_required', 'Update Meldow on Studio'], ['paused', 'Resume sharing'],
  ['direct_required', 'direct connection'], ['unavailable', 'Check the connection'],
])('explains %s without starting a session or asking for permission', async (reason, text) => {
  harness.share.directions.mockResolvedValue([{ peer: win, give: { state: 'action_required', reason }, show: hidden }]);
  const { result } = renderHook(() => useDisplayWorkspace(true, 'mac', cards(mac), recording('NotGranted')));
  await waitFor(() => expect(result.current.status.has(win)).toBe(true));
  await act(async () => { result.current.start(win, 'give'); result.current.start(win, 'show'); });
  expect(harness.hints).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ title: expect.stringContaining(text) }));
  expect(harness.share.start).not.toHaveBeenCalled();
  expect(harness.share.request).not.toHaveBeenCalled();
  expect(harness.prompts).not.toHaveBeenCalled();
});

it('retries while the link is negotiating and ignores stale snapshots after reconnect', async () => {
  harness.share.directions.mockResolvedValueOnce([]);
  const { result } = renderHook(() => useDisplayWorkspace(true, 'mac', cards(mac)));
  await waitFor(() => expect(result.current.lookup).toBe('ready'));
  expect(harness.share.directions).toHaveBeenCalledTimes(2);
  let finish!: (rows: unknown) => void;
  harness.share.directions.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }))
    .mockResolvedValueOnce([{ peer: win, give: update, show: available }, rows[2]]);
  await act(async () => {
    for (const listener of harness.listeners) listener({ type: 'group' });
    for (const listener of harness.listeners) listener({ type: 'pause' });
  });
  expect(result.current.status.get(win)?.give).toEqual(update);
  await act(async () => { finish(rows); });
  expect(result.current.status.get(win)?.give).toEqual(update);
  expect(result.current.status.get(win)?.show).toEqual(available);
});

it('allows an offline peer’s saved display access to be revoked on Windows', async () => {
  const grant = { peer: mac, scope: '7'.repeat(64), allowed: true };
  harness.share.access.mockResolvedValue([grant]);
  harness.share.setAccess.mockResolvedValue([{ ...grant, allowed: false }]);
  const peers = cards(win).map(d => d.id === win ? d : { ...d, group: 'offline' as const });
  const { result } = renderHook(() => useDisplayWorkspace(true, 'win', peers));
  await waitFor(() => expect(result.current.grants).toEqual([grant]));
  expect(harness.share.directions).not.toHaveBeenCalled();
  await act(async () => { result.current.setAccess(grant); });
  expect(harness.share.setAccess).toHaveBeenCalledExactlyOnceWith(mac, grant.scope, false);
  expect(result.current.grants[0].allowed).toBe(false);
});
