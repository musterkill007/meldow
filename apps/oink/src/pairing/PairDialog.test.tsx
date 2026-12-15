// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { OinkProvider } from 'oink-ui';
import { agent } from '../api/store';
import type { PairView } from '../api/pairing';
import { setLanguage } from '../i18n';
import { usePairing, type Pairing, type PairSession } from './usePairing';
import type { Peer } from './data';
import { AddPanel, RequestsGroup } from './AddPanel';
import { ManualSearch, PairDialog } from './PairDialog';
beforeAll(() => {
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }) });
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
});
afterEach(() => { cleanup(); agent.reset(); setLanguage('en'); });
function Dialog() { const pairing = usePairing(); return <PairDialog pairing={pairing} container={null} />; }
const nearby: Peer = { id: 'computer', device: 'computer', name: 'Studio', compatible: true,
  os: 'win', ip: '192.0.2.34', port: 47570, deviceId: 'AAAA-BBBB-CCCC' };

it('keeps manual pairing visible with or without nearby computers', async () => {
  setLanguage('en');
  const actions = { openManual: vi.fn(), connect: vi.fn().mockResolvedValue(undefined), refresh: vi.fn() };
  const view = (peers: Peer[]) => <OinkProvider defaultMotion="reduced">
    <AddPanel pairing={{ nearby: peers, actions } as unknown as Pairing}/>
  </OinkProvider>;
  const { rerender } = render(view([]));
  expect(screen.getByText('Searching for nearby devices')).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Pair by IP address' }));
  expect(actions.openManual).toHaveBeenCalledOnce();
  const second = { ...nearby, name: 'Notebook', id: 'notebook', device: 'notebook', ip: '192.0.2.35' };
  rerender(view([nearby, second]));
  expect(screen.queryByText('Searching for nearby devices')).toBeNull();
  expect(screen.getByRole('button', { name: 'Pair by IP address' })).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Connect to Notebook' }));
  await waitFor(() => expect(actions.connect).toHaveBeenCalledExactlyOnceWith(second));
});

it.each(['in', 'out'] as const)('identifies the computer that needs the six digits (%s)', async dir => {
  setLanguage('en');
  const session: PairSession = {
    key: 1, pairId: 'pair', status: 'input', dir, peer: nearby, source: dir === 'in' ? 'request' : 'nearby',
    code: dir === 'in' ? '' : '902416', input: '', wrongs: 0, sourceCount: 3, targetCount: 1,
  };
  const pairing = { dialog: { open: true, mode: 'pair', key: 1, session },
    actions: { cancel: vi.fn(), exited: vi.fn(), setInput: vi.fn(), submit: vi.fn() } } as unknown as Pairing;
  render(<OinkProvider defaultMotion="reduced"><PairDialog pairing={pairing} container={null} /></OinkProvider>);
  const dialog = await screen.findByRole('dialog', { name: 'Pair with Studio' });
  if (dir === 'in') {
    expect(dialog.textContent).toContain('Enter the six-digit code shown on that device.');
    expect(dialog.textContent).toContain('Accepting adds about 3 devices');
    expect(screen.getAllByRole('textbox')).toHaveLength(6);
  } else {
    expect(dialog.textContent).toContain('Open Meldow on Studio and enter the code below.');
    expect(dialog.textContent).not.toContain('Accepting adds about');
    expect(screen.getByRole('group', { name: 'Pairing code' }).textContent).toBe('902416');
  }
});

it.each(['nearby', 'manual'] as const)('omits request-only group acceptance when reopening via %s', async source => {
  setLanguage('en');
  const session: PairSession = {
    key: 1, pairId: 'pair', status: 'input', dir: 'in', peer: nearby, source, code: '', input: '',
    wrongs: 0, sourceCount: null, targetCount: null,
  };
  const pairing = { dialog: { open: true, mode: 'pair', key: 1, session },
    actions: { cancel: vi.fn(), exited: vi.fn(), setInput: vi.fn(), submit: vi.fn() } } as unknown as Pairing;
  render(<OinkProvider defaultMotion="reduced"><PairDialog pairing={pairing} container={null} /></OinkProvider>);
  const dialog = await screen.findByRole('dialog', { name: 'Pair with Studio' });
  expect(dialog.textContent).toContain('Enter the six-digit code shown on Studio.');
  expect(dialog.textContent).not.toContain('Accepting adds');
  expect(dialog.textContent).toContain('Only continue if you trust Studio and its group.');
});

it('keeps hidden pairing actions out of the tab order', () => {
  const pairing = { requests: [{ ...nearby, revision: '1', sourceCount: 3, targetCount: 1 }],
    actions: { accept: vi.fn(), reject: vi.fn() } } as unknown as Pairing;
  const view = (hidden: boolean) => <OinkProvider defaultMotion="reduced">
    <RequestsGroup pairing={pairing} hidden={hidden} collapsed={false} onExpand={vi.fn()}/>
  </OinkProvider>;
  const { container, rerender } = render(view(true));
  const group = container.querySelector('section')!;
  expect(group.hasAttribute('inert')).toBe(true);
  rerender(view(false));
  expect(group.hasAttribute('inert')).toBe(false);
});

it('never shows a stale pairing action after the address changes', async () => {
  setLanguage('en');
  let resolve!: (peer: Peer) => void;
  const pending = new Promise<Peer>(done => { resolve = done; });
  const actions = { search: vi.fn().mockReturnValue(pending) };
  const pairing = { defaultPort: 47570, actions } as unknown as Pairing;
  render(<OinkProvider defaultMotion="reduced"><ManualSearch pairing={pairing}/></OinkProvider>);
  const ip = screen.getByRole('textbox', { name: 'IP address' });
  fireEvent.change(ip, { target: { value: nearby.ip } });
  const search = screen.getByRole('button', { name: 'Search' });
  fireEvent.click(search);
  expect(actions.search).toHaveBeenCalledExactlyOnceWith(nearby.ip, nearby.port);
  expect(search.getAttribute('aria-busy')).toBe('true');
  fireEvent.change(ip, { target: { value: '192.0.2.55' } });
  expect(search.hasAttribute('aria-busy')).toBe(false);
  await act(async () => { resolve(nearby); await pending; });
  expect(screen.queryByRole('button', { name: 'Connect to Studio' })).toBeNull();
  expect(search.getAttribute('data-state')).toBeNull();
  expect(screen.queryByText('Device found')).toBeNull();
});

it('can submit a new port immediately and ignores late errors from the previous port', async () => {
  setLanguage('en');
  let rejectOld!: (reason: Error) => void;
  const old = new Promise<Peer>((_, reject) => { rejectOld = reject; });
  const next = { ...nearby, name: 'Notebook', port: 54321 };
  const actions = { search: vi.fn().mockReturnValueOnce(old).mockResolvedValueOnce(next) };
  const pairing = { defaultPort: nearby.port, actions } as unknown as Pairing;
  render(<OinkProvider defaultMotion="reduced"><ManualSearch pairing={pairing}/></OinkProvider>);
  const search = screen.getByRole('button', { name: 'Search' });
  fireEvent.change(screen.getByRole('textbox', { name: 'IP address' }), { target: { value: nearby.ip } });
  fireEvent.click(search);
  fireEvent.change(screen.getByRole('textbox', { name: 'Port' }), { target: { value: String(next.port) } });
  fireEvent.click(search);
  expect(actions.search).toHaveBeenNthCalledWith(2, nearby.ip, next.port);
  expect(await screen.findByRole('button', { name: 'Connect to Notebook' })).toBeTruthy();
  await act(async () => { rejectOld(new Error('offline')); await old.catch(() => {}); });
  expect(search.getAttribute('data-state')).not.toBe('error');
  expect(screen.queryByText('Search failed')).toBeNull();
  expect(screen.getByRole('button', { name: 'Connect to Notebook' })).toBeTruthy();
});

describe('pairing trust note', () => {
  it.each(['en', 'zh-Hans'] as const)('keeps the tooltip inline with correct word spacing in %s', async language => {
    setLanguage(language);
    const address = { family: 0, address: [192, 0, 2, 1], port: 47470, interface_scope: 0 };
    const view: PairView = { id: 'pair', revision: '1', direction: 'incoming', phase: 2, attempts_left: 3, feedback: 'waiting', terminal: null, peer: { address, expected_id: 'peer', verified: { device: 'peer', name: 'Peer', os: 'macos', remote: address, listen: null } } };
    agent.adopt('pairings', { revision: '1', requests: [], sessions: [view] });
    render(<OinkProvider defaultMotion="reduced"><Dialog /></OinkProvider>);
    await waitFor(() => expect(document.querySelector('.pair__note')?.textContent).toBe(language === 'en'
      ? 'Devices in the group can control this computer after pairing. Only continue if you trust Peer and its group.'
      : '配对后，组内设备可以控制本机。请确认你信任「Peer」及其所在组。'));
    const trigger = document.querySelector('.pair__peer')!;
    expect(document.querySelector('.pair__membership')?.textContent).toContain(language === 'en'
      ? 'every device in the group' : '所在组的全部设备将加入本组');
    expect(trigger.textContent).toBe('Peer');
    expect(trigger.getAttribute('aria-label')).toContain('Peer');
    expect(trigger.getAttribute('tabindex')).toBe('0');
    expect(trigger.getAttribute('aria-label')).toContain('192.0.2.1:47470');
  });
});


it('opens the manual-IP result context menu and blocks that peer', async () => {
  const peer = { id: 'peer', device: 'peer', name: 'Peer', compatible: true, os: 'mac', ip: '192.0.2.1', port: 47470, deviceId: 'AAAA-BBBB-CCCC' };
  const block = vi.fn().mockResolvedValue(undefined);
  const pairing = { defaultPort: 47570, actions: { search: vi.fn().mockResolvedValue(peer), pairFound: vi.fn(), block } } as unknown as Pairing;
  render(<OinkProvider defaultMotion="reduced"><ManualSearch pairing={pairing}/></OinkProvider>);
  fireEvent.change(screen.getByRole('textbox', { name: 'IP address' }), { target: { value: '192.0.2.1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Search' }));
  const result = await screen.findByText('Peer');
  fireEvent.contextMenu(result);
  fireEvent.click(await screen.findByRole('menuitem', { name: 'Block' }));
  expect(block).toHaveBeenCalledExactlyOnceWith(peer);
});

it('removes a completed result immediately if the port changes', async () => {
  setLanguage('en');
  const pairing = { defaultPort: 47570, actions: { search: vi.fn().mockResolvedValue(nearby) } } as unknown as Pairing;
  render(<OinkProvider defaultMotion="reduced"><ManualSearch pairing={pairing}/></OinkProvider>);
  fireEvent.change(screen.getByRole('textbox', { name: 'IP address' }), { target: { value: nearby.ip } });
  fireEvent.click(screen.getByRole('button', { name: 'Search' }));
  expect(await screen.findByRole('button', { name: 'Connect to Studio' })).toBeTruthy();
  fireEvent.change(screen.getByRole('textbox', { name: 'Port' }), { target: { value: '54321' } });
  expect(screen.queryByRole('button', { name: 'Connect to Studio' })).toBeNull();
});
