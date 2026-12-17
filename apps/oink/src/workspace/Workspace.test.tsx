// @vitest-environment jsdom
import { afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { OinkProvider, Toaster, toast } from 'oink-ui';
import { fingerprint } from '../api/identity';
import type { Device } from '../devices/types';
import { setLanguage } from '../i18n';
import { distinguishDevices, inventory } from './labels';
import { DisplayAction, SharingMenu, WorkspaceHeading } from './Workspace';
import type { ComponentProps } from 'react';

const commands = vi.hoisted(() => ({ pauseAll: vi.fn(), refresh: vi.fn(), grant: vi.fn(), query: vi.fn() }));
vi.mock('../api/client', async original => ({ ...await original<typeof import('../api/client')>(),
  api: { pauseAll: commands.pauseAll, deviceCards: vi.fn(), requestPermission: commands.grant, permissions: vi.fn() } }));
vi.mock('../api/store', () => ({ agent: { refresh: commands.refresh, query: commands.query } }));

beforeAll(() => {
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }) });
});
beforeEach(() => {
  setLanguage('en');
  vi.clearAllMocks();
  commands.pauseAll.mockResolvedValue({ requestId: 'pause', eventToken: 'ack' });
  commands.refresh.mockResolvedValue(null);
  commands.grant.mockResolvedValue(null);
  commands.query.mockResolvedValue(null);
});
afterEach(() => { toast.dismiss(); cleanup(); });

const devices = ['Desk', 'Studio', 'Studio', 'Notebook'].map((name, index) => ({
  id: (index + 1).toString().repeat(64), name, group: index === 0 ? 'self' : index === 3 ? 'offline' : 'online',
  os: index === 0 ? 'mac' : 'win', paused: false, canPause: true,
})) as Device[];
const [local, first, second, offline] = devices;
function state(): ComponentProps<typeof DisplayAction>['display'] {
  return {
    role: 'source', live: { localDeviceId: local.id, sessions: [] }, status: new Map([[first.id, 'supported'], [second.id, 'supported']]),
    active: new Set<string>(), start: vi.fn(), stop: vi.fn(), setAccess: vi.fn(), saving: null, pending: null, grants: [],
    needsRecording: false,
  };
}
const action = (display: ReturnType<typeof state>, shown: Device[]) =>
  <OinkProvider defaultMotion="reduced"><DisplayAction display={display} devices={shown}/><Toaster/></OinkProvider>;
it('uses a single click for one destination and an explicit choice for multiple devices', async () => {
  const display = state();
  const view = render(<OinkProvider defaultMotion="reduced"><DisplayAction display={display} devices={[local, first, offline]}/></OinkProvider>);
  fireEvent.click(screen.getByRole('button', { name: 'Extend display' }));
  expect(display.start).toHaveBeenCalledExactlyOnceWith(first.id);
  const named = distinguishDevices(devices);
  expect(devices[1].name).toBe('Studio');
  expect(named[1].name).toBe('Studio · ' + fingerprint(first.id));
  view.rerender(<OinkProvider defaultMotion="reduced"><DisplayAction display={display} devices={named}/></OinkProvider>);
  fireEvent.click(screen.getByRole('button', { name: 'Extend display' }));
  fireEvent.click(await screen.findByRole('menuitem', { name: named[2].name }));
  expect(display.start).toHaveBeenLastCalledWith(second.id);
  expect(display.start).toHaveBeenCalledTimes(2);
  expect(display.stop).not.toHaveBeenCalled();
});
it('answers a click that cannot open a display, and asks for screen recording first', async () => {
  // No viewer is connected: the click says so, where it used to do nothing.
  const waiting = { ...state(), status: new Map() };
  const view = render(action(waiting, [local, offline]));
  fireEvent.click(screen.getByRole('button', { name: 'Extend display' }));
  expect(await screen.findByText('Connect a Windows computer to extend your Mac desktop to it.')).toBeTruthy();
  expect(waiting.start).not.toHaveBeenCalled();
  // The missing permission comes first, with or without a viewer.
  const title = 'The extended display needs the Screen Recording permission';
  const blocked = { ...state(), needsRecording: true, status: new Map() };
  view.rerender(action(blocked, [local, offline]));
  fireEvent.click(screen.getByRole('button', { name: 'Extend display' }));
  expect(await screen.findByText(title)).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Grant permission' }));
  expect(commands.grant).toHaveBeenCalledExactlyOnceWith('screen_recording');
  await waitFor(() => expect(commands.query).toHaveBeenCalledWith('permissions', expect.any(Function)));
  await waitFor(() => expect(screen.queryByText(title)).toBeNull());
  const ready = { ...state(), needsRecording: true };
  view.rerender(action(ready, [local, first]));
  fireEvent.click(screen.getByRole('button', { name: 'Extend display' }));
  expect(await screen.findByText(title)).toBeTruthy();
  for (const display of [blocked, ready]) expect(display.start).not.toHaveBeenCalled();
});
it('never stops the selected card in place of the actual viewer', () => {
  const display = { ...state(), active: new Set([second.id]) };
  render(<DisplayAction display={display} devices={distinguishDevices(devices)}/>);
  fireEvent.click(screen.getByRole('button', { name: /Stop extending/ }));
  expect(display.stop).toHaveBeenCalledExactlyOnceWith(second.id);
});
it('keeps local pause separate from the group command and shows each receipt', async () => {
  const onPause = vi.fn();
  const coverage = { eventToken: 'test', recipients: [
    { device: first.id, state: 'confirmed' as const, cleanupPending: false },
    { device: offline.id, state: 'unreachable' as const, cleanupPending: null },
  ] };
  render(<OinkProvider defaultMotion="reduced"><SharingMenu devices={devices} self={local} coverage={coverage} onPause={onPause}/></OinkProvider>);
  const menu = screen.getByRole('button', { name: 'Input and sharing' });
  fireEvent.click(menu);
  expect(await screen.findByText(/Notebook · Unreachable/)).toBeTruthy();
  expect(screen.getByText(/Studio .* · Confirmed/)).toBeTruthy();
  fireEvent.click(screen.getByRole('menuitem', { name: 'Pause sharing on this device' }));
  expect(onPause).toHaveBeenCalledExactlyOnceWith(local.id, true);
  expect(commands.pauseAll).not.toHaveBeenCalled();
  await waitFor(() => expect(screen.queryByRole('menu')).toBeNull());
  fireEvent.click(menu);
  fireEvent.click(await screen.findByRole('menuitem', { name: 'Pause the whole group' }));
  await waitFor(() => expect(commands.refresh).toHaveBeenCalled());
  expect(commands.pauseAll).toHaveBeenCalledTimes(1);
  expect(onPause).toHaveBeenCalledTimes(1);
});
it('reports real group and visible display counts in all four locales', () => {
  expect(inventory('en', 1, 1)).toBe('1 device · 1 display');
  expect(inventory('en', 4, 6)).toBe('4 devices · 6 displays');
  expect(inventory('zh-Hans', 3, 4)).toBe('3 台设备 · 4 块屏幕');
  expect(inventory('ja', 3, 4)).toContain('画面 4 台');
  expect(inventory('ko', 3, 4)).toContain('화면 4개');
});

it('separates retained offline displays from active hardware', () => {
  render(<WorkspaceHeading devices={devices} count={2} total={4}/>);
  expect(screen.getByText('4 in layout · 2 shown')).toBeTruthy();
});
