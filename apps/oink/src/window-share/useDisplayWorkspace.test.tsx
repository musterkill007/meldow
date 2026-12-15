// @vitest-environment jsdom
import { act, cleanup, renderHook, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { Device } from '../devices/types';
import type { WindowSession } from './types';
import { displayRole, useDisplayWorkspace } from './useDisplayWorkspace';

const harness = vi.hoisted(() => ({
  listeners: new Set<(event: unknown) => void>(),
  refresh: vi.fn(async () => {}),
  errors: vi.fn(),
  share: { peers: vi.fn(), sources: vi.fn(), start: vi.fn(), request: vi.fn(), sessions: vi.fn(), stop: vi.fn(),
    access: vi.fn(), setAccess: vi.fn() },
}));
vi.mock('../api/store', () => ({ agent: {
  onEvent: (listener: (event: unknown) => void) => {
    harness.listeners.add(listener);
    return () => harness.listeners.delete(listener);
  },
  refresh: harness.refresh,
} }));
vi.mock('./api', () => ({ windowShare: harness.share }));
vi.mock('oink-ui', () => ({ toast: { danger: harness.errors } }));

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
function emit(value: WindowSession) {
  act(() => {
    for (const listener of harness.listeners) listener({ type: 'window_share', data: { session: value } });
  });
}
beforeEach(() => {
  vi.clearAllMocks();
  const s = harness.share;
  s.peers.mockResolvedValue([win]);
  s.sources.mockResolvedValue([mac]);
  s.sessions.mockResolvedValue([]);
  s.start.mockResolvedValue(session());
  s.request.mockResolvedValue(session('viewer'));
  s.stop.mockResolvedValue(null);
  s.access.mockResolvedValue([]);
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
