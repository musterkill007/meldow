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
  const model = { state: 'off', control: false, page_opened: false, addresses: [address] };
  const snapshot = () => ({
    state: model.state, title: windowInfo.title, control: model.control, page_opened: model.page_opened,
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
  await act(async () => resolve({ state: 'waiting', title: windowInfo.title, control: false, page_opened: false, url }));
  expect(screen.queryByRole('button', { name: 'Stop sharing with phone' })).toBeNull();
});

it('checks the current address at click time even before the next network poll', async () => {
  setLanguage('en');
  const { model, start, list } = fixture();
  render(<Panel/>);
  await click('Connect Android phone');
  await screen.findByText(address);
  const generate = await button(share());
  model.addresses = ['192.0.2.42'];
  fireEvent.click(generate);
  await screen.findByRole('img', { name: 'QR' });
  expect(start).toHaveBeenCalledExactlyOnceWith({ id: windowInfo.id, pid: windowInfo.pid, control: false, address: '192.0.2.42' });
  expect(list).toHaveBeenCalledTimes(1);
});

it('refreshes the network alone when connectivity changes and never picks an ambiguous replacement', async () => {
  setLanguage('en');
  const { model, start, list } = fixture();
  render(<Panel/>);
  await click('Connect Android phone');
  await screen.findByText(address);
  model.addresses = ['192.0.2.49'];
  act(() => { window.dispatchEvent(new Event('online')); });
  await screen.findByText('192.0.2.49');
  model.addresses = ['192.0.2.50', '192.0.2.51'];
  await click(share());
  await screen.findByText(tr('请选择和手机在同一网络的地址。'));
  expect(screen.queryByRole('button', { name: share() })).toBeNull();
  expect(start).not.toHaveBeenCalled();
  expect(list).toHaveBeenCalledTimes(1);
});

it('distinguishes page access from a paired hidden window and retires a revoked invitation', async () => {
  setLanguage('zh-Hans');
  const { model, stop } = fixture();
  render(<Panel/>);
  await click(tr('连接安卓手机'));
  await click(share());
  await screen.findByText(tr('还没有收到手机的访问请求。'));
  expect(screen.getByText(address + ':54000')).toBeTruthy();
  expect(document.body.innerHTML).not.toContain('secret');
  expect(document.body.textContent).not.toContain('Chrome');
  model.page_opened = true;
  sync();
  await screen.findByText(tr('已收到页面请求，正在等待手机连接。'));
  model.state = 'waiting_window';
  sync();
  await screen.findByText(tr('手机已连接。请在电脑上恢复所选窗口，或切换到它所在的桌面，画面会自动显示。'));
  expect(screen.queryByRole('img', { name: 'QR' })).toBeNull();
  await button(tr('停止共享'));
  expect(stop).not.toHaveBeenCalled();
  model.state = 'live';
  sync();
  await screen.findByText(tr('安卓手机已连接。关闭此面板不会停止共享。'));
  model.state = 'network_changed';
  sync();
  await screen.findByText(tr('网络已切换，旧二维码已失效。请重新选择窗口。'));
  await button(share());
  expect(screen.queryByRole('button', { name: tr('停止手机共享') })).toBeNull();
});

it.each([
  ['phone_address_changed', '网络地址已更改，请确认新地址后重新生成二维码。'],
  ['phone_bind_failed', '无法在此地址连接手机。请检查本地网络权限或选择其他地址。'],
  ['phone_window_unavailable', '找不到这个窗口。请在电脑上打开它，再刷新窗口列表。'],
  ['phone_sharing_paused', '请先解锁电脑并恢复本机共享。'],
  ['phone_control_unavailable', '请允许键鼠控制，或关闭触摸操作后仅查看。'],
  ['phone_busy', '请先停止当前手机共享，再选择其他窗口。'],
  ['screen_recording_permission_required', '共享窗口需要屏幕录制权限。'],
  [url, '无法生成二维码，请刷新后重试。'],
] as const)('shows a safe, specific invitation failure (%#)', async (message, text) => {
  setLanguage('en');
  const { start } = fixture();
  start.mockRejectedValueOnce({ code: 'unavailable', message,
    problem: { code: 'local_service_unavailable', unknownCode: null, nativeCode: null, retryAfterMs: null } });
  render(<Panel/>);
  await click('Connect Android phone');
  await click(share());
  expect((await screen.findByRole('alert')).textContent).toBe(tr(text));
  expect(document.body.innerHTML).not.toContain(url);
});
