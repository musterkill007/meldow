// @vitest-environment jsdom
import { afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { OinkProvider, Toaster, toast } from 'oink-ui';
import { fingerprint } from '../api/identity';
import type { Layout } from '../api/types';
import { presentScreens, renderLayout } from '../arrange/adapter';
import type { Device } from '../devices/types';
import { setLanguage } from '../i18n';
import type { WindowSession } from '../window-share/types';
import { useDisplayWorkspace } from '../window-share/useDisplayWorkspace';
import { distinguishDevices, inventory } from './labels';
import { DisplayAction, SharingMenu, WorkspaceHeading, WorkspaceInspector } from './Workspace';
import type { ComponentProps } from 'react';

const commands = vi.hoisted(() => ({ pauseAll: vi.fn(), refresh: vi.fn(), grant: vi.fn(), query: vi.fn() }));
vi.mock('../api/client', async original => ({ ...await original<typeof import('../api/client')>(),
  api: { pauseAll: commands.pauseAll, deviceCards: vi.fn(), requestPermission: commands.grant, permissions: vi.fn() } }));
vi.mock('../api/store', () => ({ agent: { refresh: commands.refresh, query: commands.query, onEvent: () => () => {} } }));
const share = vi.hoisted(() => ({ independentPeers: async () => [], directions: vi.fn(), start: vi.fn(), request: vi.fn(), sessions: async () => [], access: async () => [] }));
vi.mock('../window-share/api', () => ({ windowShare: share }));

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
const available = { state: 'available' } as const;
const hidden = { state: 'not_offered' } as const;
function state(): ComponentProps<typeof DisplayAction>['display'] {
  return {
    independent: { peers: [], issue: undefined, host: undefined, sent: [], selected: null, select: vi.fn(), open: vi.fn(), waiting: false },
    lookup: 'ready', live: { localDeviceId: local.id, sessions: [] }, shared: [], driverPrompt: null,
    status: new Map([first, second].map(({ id }) => [id, { peer: id, give: available, show: hidden }])),
    active: new Set<string>(), start: vi.fn(), stop: vi.fn(), showOn: vi.fn(), setAccess: vi.fn(), saving: null, pending: null, grants: [],
  };
}
const action = (display: ReturnType<typeof state>, shown: Device[]) =>
  <OinkProvider defaultMotion="reduced"><DisplayAction display={display} devices={shown}/><Toaster/></OinkProvider>;
it('uses a single click for one destination and an explicit choice for multiple devices', async () => {
  const display = state();
  const view = render(<OinkProvider defaultMotion="reduced"><DisplayAction display={display} devices={[local, first, offline]}/></OinkProvider>);
  fireEvent.click(screen.getByRole('button', { name: 'Extend display' }));
  expect(display.start).toHaveBeenCalledExactlyOnceWith(first.id, 'give');
  const named = distinguishDevices(devices);
  expect(devices[1].name).toBe('Studio');
  expect(named[1].name).toBe('Studio · ' + fingerprint(first.id));
  view.rerender(<OinkProvider defaultMotion="reduced"><DisplayAction display={display} devices={named}/></OinkProvider>);
  fireEvent.click(screen.getByRole('button', { name: 'Extend display' }));
  fireEvent.click(await screen.findByRole('menuitem', { name: 'Extend this desktop to ' + named[2].name }));
  expect(display.start).toHaveBeenLastCalledWith(second.id, 'give');
  expect(display.start).toHaveBeenCalledTimes(2);
  expect(display.stop).not.toHaveBeenCalled();
});
it('explains how to connect a device and hides directions excluded by the backend', async () => {
  const waiting = { ...state(), status: new Map() };
  const view = render(action(waiting, [local, offline]));
  fireEvent.click(screen.getByRole('button', { name: 'Extend display' }));
  expect(await screen.findByText('Connect another computer to choose where to extend the desktop.')).toBeTruthy();
  expect(waiting.start).not.toHaveBeenCalled();
  const neither = new Map([[first.id, { peer: first.id, give: hidden, show: hidden }]]);
  view.rerender(action({ ...waiting, status: neither }, [local, first]));
  expect(screen.queryByRole('button', { name: 'Extend display' })).toBeNull();
});
it('lets the user choose which desktop to share even for a single peer', async () => {
  const display = { ...state(), status: new Map([[first.id, { peer: first.id, give: available, show: available }]]) };
  render(action(display, [local, first]));
  fireEvent.click(screen.getByRole('button', { name: 'Extend display' }));
  expect(await screen.findByRole('menuitem', { name: 'Extend this desktop to Studio' })).toBeTruthy();
  fireEvent.click(screen.getByRole('menuitem', { name: 'Show Studio’s extended desktop here' }));
  expect(display.start).toHaveBeenCalledExactlyOnceWith(first.id, 'show');
});
it('keeps a single viewer request one click away', () => {
  const display = { ...state(), status: new Map([[first.id, { peer: first.id, give: hidden, show: available }]]) };
  render(action(display, [local, first]));
  fireEvent.click(screen.getByRole('button', { name: 'Show desktop' }));
  expect(display.start).toHaveBeenCalledExactlyOnceWith(first.id, 'show');
});
it('opens the local grant only for sending and explains the remote update independently', async () => {
  share.directions.mockResolvedValue([{ peer: first.id, give: available,
    show: { state: 'action_required', reason: 'update_required' } }]);
  function Connected() {
    const peers = [local, first];
    const display = useDisplayWorkspace(true, 'mac', peers, [{ kind: 'screen_recording', state: 'NotGranted', required: false }]);
    return action(display, peers);
  }
  render(<Connected/>);
  const menu = () => screen.getByRole('button', { name: 'Extend display' });
  await waitFor(() => expect(menu().getAttribute('aria-haspopup')).toBeTruthy());
  fireEvent.click(menu());
  fireEvent.click(await screen.findByRole('menuitem', { name: 'Show Studio’s extended desktop here' }));
  expect(await screen.findByText('Update Meldow on Studio to use the extended display in this direction.')).toBeTruthy();
  expect(screen.queryByRole('button', { name: 'Grant permission' })).toBeNull();
  await waitFor(() => expect(screen.queryByRole('menu')).toBeNull());
  fireEvent.click(menu());
  fireEvent.click(await screen.findByRole('menuitem', { name: 'Extend this desktop to Studio' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Grant permission' }));
  expect(commands.grant).toHaveBeenCalledExactlyOnceWith('screen_recording');
  await waitFor(() => expect(commands.query).toHaveBeenCalledWith('permissions', expect.any(Function)));
  expect(share.start).not.toHaveBeenCalled();
  expect(share.request).not.toHaveBeenCalled();
});
it('never stops the selected card in place of the actual viewer', () => {
  const display = { ...state(), active: new Set([second.id]) };
  render(<DisplayAction display={display} devices={distinguishDevices(devices)}/>);
  fireEvent.click(screen.getByRole('button', { name: /Stop extending/ }));
  expect(display.stop).toHaveBeenCalledExactlyOnceWith(second.id);
});
it('gives the ordinary hint while an extended display has no tile of its own', () => {
  const quiet = devices.map(d => ({ ...d, speaker: { mode: 'unused' } })) as Device[];
  const inspector = (session: Pick<WindowSession, 'state'>) => <WorkspaceInspector devices={quiet}
    visible={[{ id: 'desk', name: 'Desk', x: 0, y: 0, w: 1920, h: 1080, wallpaper: 0 }]} selected={null} layout={null} profiles={null}
    display={{ ...state(), live: { localDeviceId: local.id, sessions: [session as WindowSession] } }}
    busy={false} onPick={vi.fn()} onModeChange={vi.fn()}/>;
  const view = render(inspector({ state: 'connecting' }));
  expect(screen.getByText('Connecting display')).toBeTruthy();
  view.rerender(inspector({ state: 'ready' }));
  expect(screen.getByText('Drag to arrange. Double-click to select a computer.')).toBeTruthy();
});
it('moves the extended display to the selected monitor of the computer that shows it', () => {
  const layout = { geometry: { screens: ['inner', 'outer'].map((display, index) => ({
    key: { device: first.id, display }, device_name: first.name, origin: { x: index, y: 0 }, size: { w: 1, h: 1 },
    display: { key: display, name: display, bounds: { x: index * 1920, y: 0, w: 1920, h: 1920 }, is_primary: false, is_virtual: false },
  })) } } as Layout;
  const session = { id: 'extended', peer: first.id, display: true, direction: 'source', state: 'ready',
    place: { monitor: 'inner', covers: true } } as WindowSession;
  const display = { ...state(), live: { localDeviceId: local.id, sessions: [session] } };
  const quiet = devices.map(d => ({ ...d, speaker: { mode: 'unused' } })) as Device[];
  const visible = presentScreens(renderLayout(layout, {}), quiet, display.live);
  const inspector = (selected: string | null) => <OinkProvider defaultMotion="reduced"><WorkspaceInspector devices={quiet}
    visible={visible} selected={selected && first.id + ':' + selected} layout={layout} profiles={null}
    display={display} busy={false} onPick={vi.fn()} onModeChange={vi.fn()}/></OinkProvider>;
  const view = render(inspector(null));
  expect(screen.getByText('Select another display of Studio to move the extended display there')).toBeTruthy();
  view.rerender(inspector('inner'));
  expect(screen.getByText('Showing Desk’s extended display')).toBeTruthy();
  expect(screen.queryByRole('button')).toBeNull();
  view.rerender(inspector('outer'));
  fireEvent.click(screen.getByRole('button', { name: 'Move the extended display here' }));
  expect(display.showOn).toHaveBeenCalledExactlyOnceWith('extended', 'outer');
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
it('reports real group and visible display counts in both languages', () => {
  expect(inventory('en', 1, 1)).toBe('1 device · 1 display');
  expect(inventory('en', 4, 6)).toBe('4 devices · 6 displays');
  expect(inventory('zh-Hans', 3, 4)).toBe('3 台设备 · 4 块屏幕');
});

it('separates retained offline displays from active hardware', () => {
  render(<WorkspaceHeading devices={devices} count={2} total={4}/>);
  expect(screen.getByText('4 in layout · 2 shown')).toBeTruthy();
});
