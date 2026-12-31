// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { useState } from 'react';
import { afterEach, beforeAll, expect, it, vi } from 'vitest';
import { OinkProvider, toast } from 'oink-ui';
import { transport, type Transport } from '../api/transport';
import type { PermissionItem } from '../api/types';
import { setLanguage, tr } from '../i18n';
import { windowShare } from './api';
import { PhoneShare } from './PhoneShare';

const windowInfo = { id: 19, pid: 502, app_name: 'Editor', title: 'Budget', rect: { x: 5, y: 5, width: 500, height: 300 } };
const address = '192.0.2.21';
const url = 'http://' + address + ':54000/#' + 'secret'.repeat(6);

function Panel({ permissions = [], paused = false }: { permissions?: PermissionItem[]; paused?: boolean }) {
  const [open, onOpenChange] = useState(false);
  return <OinkProvider defaultMotion="reduced">
    <PhoneShare container={null} open={open} onOpenChange={onOpenChange} permissions={permissions} paused={paused}/>
  </OinkProvider>;
}

function fixture() {
  const model = { state: 'off', control: false, addresses: [address] };
  const snapshot = () => ({
    state: model.state, title: windowInfo.title, control: model.control,
    url: model.state === 'waiting' ? url : null,
  });
  const start = vi.fn(async (params?: Record<string, unknown>) => {
    model.state = 'waiting';
    model.control = params?.control === true;
    return snapshot();
  });
  const stop = vi.fn(async () => { model.state = 'off'; });
  const read = vi.fn(async () => snapshot());
  const list = vi.fn(async () => [windowInfo]);
  vi.spyOn(windowShare, 'independentWindowIcons').mockResolvedValue([]);
  const ipc = vi.spyOn(transport, 'call').mockImplementation(async <R,>({ method, params }: Parameters<Transport['call']>[0]) => {
    switch (method) {
      case 'phone_status': return await read() as R;
      case 'phone_addresses': return model.addresses as R;
      case 'phone_windows': return await list() as R;
      case 'phone_start': return await start(params) as R;
      case 'phone_stop': await stop(); return null as R;
      default: throw new Error('Unexpected call');
    }
  });
  return { model, start, stop, read, list, ipc };
}

beforeAll(() => {
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: true, addEventListener() {}, removeEventListener() {} }) });
});
afterEach(() => { cleanup(); toast.dismiss(); vi.restoreAllMocks(); setLanguage('en'); });

const button = (name: string) => screen.findByRole('button', { name });
const click = async (name: string) => fireEvent.click(await button(name));
const sync = () => act(() => { document.dispatchEvent(new Event('visibilitychange')); });
const share = () => tr('共享「{0}」给手机', windowInfo.title);

it.each(['en', 'zh-Hans'] as const)('shares only the chosen window and stops it from the title bar in %s', async language => {
  setLanguage(language);
  const { model, start, stop, list, ipc } = fixture();
  render(<Panel/>);
  expect(list).not.toHaveBeenCalled();
  await click(tr('连接安卓手机'));
  await button(share());
  expect(start).not.toHaveBeenCalled();
  await click(share());
  expect(await screen.findByRole('img', { name: 'QR' })).toBeTruthy();
  expect(start).toHaveBeenCalledExactlyOnceWith({ id: windowInfo.id, pid: windowInfo.pid, control: false, address });
  expect(document.body.innerHTML).not.toContain(url);
  expect(screen.getByText(tr('仅查看'))).toBeTruthy();
  model.state = 'live';
  sync();
  await screen.findByText(tr('安卓手机已连接。关闭此面板不会停止共享。'));
  expect(screen.queryByRole('img', { name: 'QR' })).toBeNull();
  await click(tr('完成'));
  expect(stop).not.toHaveBeenCalled();
  await click(tr('停止手机共享'));
  await waitFor(() => expect(stop).toHaveBeenCalledTimes(1));
  await button(tr('连接安卓手机'));
  expect(ipc.mock.calls.every(([request]) => request.method.startsWith('phone_'))).toBe(true);
});

it('requires an explicit touch opt-in and resets it when choosing another window', async () => {
  setLanguage('en');
  const { start, stop } = fixture();
  render(<Panel/>);
  await click('Connect Android phone');
  await button(share());
  fireEvent.click(screen.getByRole('switch', { name: 'Allow touch control' }));
  await click(share());
  await screen.findByRole('img', { name: 'QR' });
  expect(start).toHaveBeenLastCalledWith({ id: windowInfo.id, pid: windowInfo.pid, control: true, address });
  await click('Switch window');
  await button(share());
  expect(stop).toHaveBeenCalledTimes(1);
  expect(screen.getByRole('switch')).toHaveProperty('checked', false);
});

it('allows viewing without accessibility and requests permission only for touch', async () => {
  setLanguage('en');
  const { start } = fixture();
  render(<Panel permissions={[{ kind: 'accessibility', state: 'NotGranted', required: true }]}/>);
  await click('Connect Android phone');
  await button(share());
  fireEvent.click(screen.getByRole('switch'));
  await button('Grant permission');
  expect(screen.queryByRole('button', { name: share() })).toBeNull();
  expect(start).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('switch'));
  await button(share());
});

it('does not enumerate on denied screen recording or while sharing is paused', async () => {
  setLanguage('en');
  const { list } = fixture();
  const view = render(<Panel paused/>);
  await click('Connect Android phone');
  await screen.findByText(tr('请在右上角的“已暂停”菜单中选择“恢复本机共享”。'));
  view.rerender(<Panel permissions={[{ kind: 'screen_recording', state: 'Denied', required: false }]}/>);
  await button('Grant permission');
  expect(list).not.toHaveBeenCalled();
});

it('refreshes after the network returns and replaces an expired QR code with the window picker', async () => {
  setLanguage('en');
  const { model } = fixture();
  model.addresses = [];
  render(<Panel/>);
  await click('Connect Android phone');
  await screen.findByText(tr('找不到局域网地址，请连接网络后刷新。'));
  model.addresses = [address];
  await click('Refresh');
  await click(share());
  await screen.findByRole('img', { name: 'QR' });
  model.state = 'expired';
  sync();
  await screen.findByText(tr('二维码已过期，请重新选择窗口。'));
  expect(screen.queryByRole('img', { name: 'QR' })).toBeNull();
  await button(share());
});

it('never shows raw IPC errors and ignores an out-of-date status after stop', async () => {
  setLanguage('en');
  const { start, read, stop } = fixture();
  start.mockRejectedValueOnce(new Error(url));
  render(<Panel/>);
  await click('Connect Android phone');
  await click(share());
  await screen.findByRole('alert');
  expect(document.body.innerHTML).not.toContain(url);
  await click(share());
  await screen.findByRole('img', { name: 'QR' });
  let resolve!: (value: Awaited<ReturnType<typeof read>>) => void;
  read.mockImplementationOnce(() => new Promise(done => { resolve = done; }));
  sync();
  await click('Stop sharing');
  await button('Connect Android phone');
  expect(stop).toHaveBeenCalledTimes(1);
  await act(async () => resolve({ state: 'waiting', title: windowInfo.title, control: false, url }));
  expect(screen.queryByRole('button', { name: 'Stop sharing with phone' })).toBeNull();
});
