import { useEffect, useRef, useState } from 'react';
import { Button, Dialog, Select, Switch, Tooltip, toast, type DialogProps } from 'oink-ui';
import { ApiFailure, api, call } from '../api/client';
import { agent } from '../api/store';
import type { PermissionItem } from '../api/types';
import { tr } from '../i18n';
import { createIconLoader } from './IndependentWindowIcon';
import { WindowLabel } from './IndependentWindows';
import { PhoneQr } from './PhoneQr';
import type { SharedWindow } from './types';
import './phone-share.css';

interface PhoneStatus {
  state: 'off' | 'waiting' | 'connecting' | 'live' | 'waiting_window' | 'paused' | 'network_changed' | 'expired' | 'ended' | 'error';
  page_opened?: boolean;
  title?: string | null;
  url?: string | null;
  control: boolean;
}

interface Props {
  container: HTMLElement | null;
  permissions: readonly PermissionItem[];
  paused: boolean;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}

function active(status?: PhoneStatus) {
  return status?.state === 'waiting' || status?.state === 'connecting' ||
    status?.state === 'live' || status?.state === 'waiting_window' || status?.state === 'paused';
}

function statusText(state?: PhoneStatus['state']) {
  switch (state) {
    case 'waiting': return tr('等待手机扫码');
    case 'connecting': return tr('正在连接');
    case 'live': return tr('手机共享中');
    case 'waiting_window': return tr('等待显示窗口');
    case 'paused': return tr('手机共享已暂停');
    default: return tr('连接安卓手机');
  }
}

// Native errors may contain private information. Translate known identifiers only.
function startError(error: unknown) {
  switch (error instanceof ApiFailure ? error.detail : undefined) {
    case 'phone_address_changed': return tr('网络地址已更改，请确认新地址后重新生成二维码。');
    case 'phone_bind_failed': return tr('无法在此地址连接手机。请检查本地网络权限或选择其他地址。');
    case 'phone_window_unavailable': return tr('找不到这个窗口。请在电脑上打开它，再刷新窗口列表。');
    case 'phone_sharing_paused': return tr('请先解锁电脑并恢复本机共享。');
    case 'phone_control_unavailable': return tr('请允许键鼠控制，或关闭触摸操作后仅查看。');
    case 'phone_busy': return tr('请先停止当前手机共享，再选择其他窗口。');
    case 'screen_recording_permission_required': return tr('共享窗口需要屏幕录制权限。');
    default: return tr('无法生成二维码，请刷新后重试。');
  }
}

// The title bar stays mounted when the sheet is closed, so a live share
// always has a stop button. Opening the sheet alone never creates a listener.
export function PhoneShare({ container, permissions, paused, open, onOpenChange }: Props) {
  const [status, setStatus] = useState<PhoneStatus>();
  const [failed, setFailed] = useState(false);
  const [error, setError] = useState<string>();
  const [pending, setPending] = useState<'stop' | number>();
  const [reload, setReload] = useState(0);
  const generation = useRef(0);
  const busy = useRef(false);
  const sharing = active(status);

  useEffect(() => {
    if (pending !== undefined) return;
    let timer: number | undefined;
    const check = async () => {
      window.clearTimeout(timer);
      if (busy.current || document.hidden) return;
      const ticket = ++generation.current;
      const current = () => ticket === generation.current;
      try {
        const next = await call<PhoneStatus>('phone_status');
        if (!current()) return;
        setStatus(open ? next : { ...next, url: null });
        setFailed(false);
        if (!active(next)) return;
      } catch {
        if (!current()) return;
        setFailed(true);
        if (!sharing) return;
      }
      timer = window.setTimeout(check, open ? 1000 : 4000);
    };
    void check();
    document.addEventListener('visibilitychange', check);
    return () => {
      ++generation.current;
      window.clearTimeout(timer);
      document.removeEventListener('visibilitychange', check);
    };
  }, [open, pending, reload, sharing]);

  const change = async (win?: SharedWindow, control = false, checkAddress?: () => Promise<string>, again = false) => {
    if (busy.current) return;
    busy.current = true;
    ++generation.current;
    setPending(win?.id ?? 'stop');
    setError(undefined);
    try {
      if (win) {
        const address = await checkAddress?.();
        if (!address) return;
        const next = await call<PhoneStatus>('phone_start', { id: win.id, pid: win.pid, control, address });
        setStatus(next);
      } else {
        await call<void>('phone_stop');
        setStatus({ state: 'off', control: false });
        if (!again) onOpenChange(false);
      }
      setFailed(false);
    } catch (reason) {
      const message = win ? startError(reason) : tr('无法停止手机共享，请重试。');
      if (open) setError(message);
      else toast.danger({ title: message });
    } finally {
      busy.current = false;
      setPending(undefined);
    }
  };
  const disabled = pending !== undefined;
  const label = statusText(status?.state);
  const close = () => {
    if (busy.current) return;
    setError(undefined);
    onOpenChange(false);
  };
  return <>
    <div className="ph-entry" data-state={sharing ? status?.state : undefined}>
      <Tooltip interactive={false} content={label}>
        <button type="button" aria-label={label} aria-haspopup="dialog" onClick={() => onOpenChange(true)}>
          <svg aria-hidden width="17" height="17" viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round">
            <rect x="4.5" y="1.6" width="11" height="16.8" rx="2.8"/><path d="M8.4 15.6h3.2"/>
          </svg>
          <span>{label}</span>
        </button>
      </Tooltip>
      {sharing && <Tooltip interactive={false} content={tr('停止手机共享')}>
        <button className="ph-stop" type="button" aria-label={tr('停止手机共享')} disabled={disabled} onClick={() => void change()}>
          <svg aria-hidden width="16" height="16" viewBox="0 0 16 16" fill="currentColor"><rect x="3" y="3" width="10" height="10" rx="2"/></svg>
        </button>
      </Tooltip>}
    </div>
    {open && <Dialog {...({ contained: true } as Partial<DialogProps>)} open container={container}
      size={480} align="start" dismissible={!disabled} onOpenChange={value => { if (!value) close(); }}
      title={label}
      description={sharing ? undefined : tr('选择一个窗口，手机只能看到这个窗口。请在同一可信局域网内使用。')}
      actions={<>
        {sharing && <Button disabled={disabled} loading={pending === 'stop'} onClick={() => void change()}>{tr('停止共享')}</Button>}
        {sharing && <Button disabled={disabled} onClick={() => void change(undefined, false, undefined, true)}>{tr('切换窗口')}</Button>}
        <Button variant={sharing ? 'accent' : undefined} disabled={disabled} onClick={close}>{sharing ? tr('完成') : tr('取消')}</Button>
      </>}>
      <div className="iw-manager ph-manager">
        {error && <p role="alert">{error}</p>}
        {failed ? <div className="ph-line">
          <p role="alert">{tr('无法读取手机连接状态。')}</p>
          <Button size="sm" onClick={() => setReload(n => n + 1)}>{tr('重试')}</Button>
        </div> : !status ? <p role="status">{tr('正在读取…')}</p>
          : sharing ? <Session status={status}/>
          : paused ? <p role="status">{tr('请在右上角的“已暂停”菜单中选择“恢复本机共享”。')}</p>
          : <>
            {status.state === 'network_changed' && <p role="status">{tr('网络已切换，旧二维码已失效。请重新选择窗口。')}</p>}
            {status.state === 'expired' && <p role="status">{tr('二维码已过期，请重新选择窗口。')}</p>}
            {status.state === 'ended' && <p role="status">{tr('手机共享已结束。')}</p>}
            {status.state === 'error' && <p role="alert">{tr('手机连接失败，请检查网络并重新选择窗口。')}</p>}
            <Picker permissions={permissions} pending={pending} onShare={change}/>
          </>}
      </div>
    </Dialog>}
  </>;
}

function Session({ status }: { status: PhoneStatus }) {
  const pairing = status.state === 'waiting' || status.state === 'connecting';
  const waiting = status.state === 'waiting_window';
  // Show only the numeric endpoint for the single-use invitation.
  const endpoint = status.url?.match(/^http:\/\/((?:\d{1,3}\.){3}\d{1,3}:\d{1,5})\//)?.[1];
  return <>
    <div className="ph-current">
      <bdi title={status.title ?? undefined}>{status.title || tr('共享窗口')}</bdi>
      <span>{status.control ? tr('允许触摸操作') : tr('仅查看')}</span>
    </div>
    {pairing && status.url ? <div className="ph-code">
      <PhoneQr value={status.url}/>
      <p>{tr('手机和电脑连到同一可信网络后，扫码用手机自带浏览器打开。')}</p>
      {endpoint && <small className="ph-address">{endpoint}</small>}
      <p role="status">{status.page_opened ? tr('已收到页面请求，正在等待手机连接。') : tr('还没有收到手机的访问请求。')}</p>
      <small>{tr('二维码 3 分钟内有效，请勿转发。')}</small>
    </div> : waiting ? <p role="status">{tr('手机已连接。请在电脑上恢复所选窗口，或切换到它所在的桌面，画面会自动显示。')}</p>
      : <p role="status">{status.state === 'paused'
      ? tr('请在手机上返回共享页面，恢复后再操作。')
      : status.state === 'live' ? tr('安卓手机已连接。关闭此面板不会停止共享。') : tr('正在连接')}</p>}
    {status.control && !waiting && <p>{tr('要从手机操作，请先将共享窗口置于电脑前台，并暂停使用本机键鼠。')}</p>}
  </>;
}

interface PickerProps {
  permissions: readonly PermissionItem[];
  pending?: number | 'stop';
  onShare: (win: SharedWindow, control: boolean, checkAddress: () => Promise<string>) => Promise<void>;
}

function selectAddress(addresses: readonly string[], previous: string) {
  return addresses.includes(previous) ? previous : addresses.length === 1 ? addresses[0] : '';
}

function Picker({ permissions, pending, onShare }: PickerProps) {
  const [load] = useState(createIconLoader);
  const [control, setControl] = useState(false);
  const [address, setAddress] = useState('');
  const [addresses, setAddresses] = useState<string[] | null>();
  const [windows, setWindows] = useState<SharedWindow[] | null>();
  const failure = addresses === null || windows === null;
  const [revision, setRevision] = useState(0);
  const [granting, setGranting] = useState(false);
  const lacks = (kind: PermissionItem['kind']) =>
    permissions.some(p => p.kind === kind && p.state !== 'Granted' && p.state !== 'NotApplicable');
  const missing = lacks('screen_recording') ? 'screen_recording' : control && lacks('accessibility') ? 'accessibility' : null;
  const disabled = pending !== undefined || granting;

  useEffect(() => {
    let current = true;
    setWindows(undefined);
    if (missing) return;
    void call<SharedWindow[]>('phone_windows')
      .then(list => { if (current) setWindows(list); })
      .catch(() => { if (current) setWindows(null); });
    return () => { current = false; };
  }, [revision, missing]);

  // A Wi-Fi change can leave the picker open. Check just the network,
  // without asking each desktop app for its windows again.
  useEffect(() => {
    if (missing || disabled) return;
    let current = true;
    let running = false;
    let timer: number | undefined;
    const refresh = async () => {
      if (running) return;
      window.clearTimeout(timer);
      if (document.hidden) return;
      running = true;
      const next = await call<string[]>('phone_addresses').catch(() => null);
      running = false;
      if (!current) return;
      setAddresses(previous => previous && next && previous.join() === next.join() ? previous : next);
      if (next) setAddress(previous => selectAddress(next, previous));
      timer = window.setTimeout(refresh, 3000);
    };
    void refresh();
    window.addEventListener('online', refresh);
    window.addEventListener('focus', refresh);
    document.addEventListener('visibilitychange', refresh);
    return () => {
      current = false;
      window.clearTimeout(timer);
      window.removeEventListener('online', refresh);
      window.removeEventListener('focus', refresh);
      document.removeEventListener('visibilitychange', refresh);
    };
  }, [revision, missing, disabled]);

  // Revalidate on click as well, including switches between polling ticks.
  const checkAddress = async () => {
    const next = await call<string[]>('phone_addresses').catch(() => null);
    const selected = next ? selectAddress(next, address) : '';
    setAddresses(next);
    setAddress(selected);
    return selected;
  };

  const grant = async () => {
    if (!missing) return;
    setGranting(true);
    try {
      await api.requestPermission(missing);
      await agent.query('permissions', api.permissions);
    } catch {
      toast.danger({ title: tr('无法获取权限，请在系统设置中检查。') });
    } finally {
      setGranting(false);
    }
  };
  return <>
    {!missing && addresses && addresses.length > 0 && <div className="ph-line">
      <b>{tr('本机局域网地址')}</b>
      {addresses.length === 1 ? <bdi className="ph-address">{address}</bdi>
        : <Select size="sm" aria-label={tr('本机局域网地址')} disabled={disabled} value={address || null}
            placeholder={tr('请选择地址')} onChange={setAddress} options={addresses.map(value => ({ value, label: value }))}/>}
    </div>}
    {missing !== 'screen_recording' && <div className="ph-line">
      <div>
        <b>{tr('允许触摸操作')}</b>
        <p>{control ? tr('仅当前台窗口未被遮挡且本机键鼠空闲时可操作。') : tr('默认仅查看，不移动窗口。')}</p>
      </div>
      <Switch aria-label={tr('允许触摸操作')} checked={control} onChange={setControl} disabled={disabled}/>
    </div>}
    {missing ? <div className="ph-line">
      <p role="status">{missing === 'screen_recording'
        ? tr('共享窗口需要屏幕录制权限。') : tr('允许手机操作需要键鼠控制权限。')}</p>
      <Button size="sm" variant="accent" disabled={disabled} onClick={() => void grant()}>{tr('前往授权')}</Button>
    </div> : <section>
      <div className="iw-list-heading">
        <h3>{tr('可发送的窗口')}</h3>
        <Button size="sm" variant="ghost" disabled={disabled || (!failure && (!windows || !addresses))} onClick={() => setRevision(n => n + 1)}>{tr('刷新')}</Button>
      </div>
      {failure ? <p role="alert">{tr('无法获取窗口或网络地址，请刷新。')}</p>
        : !windows || !addresses ? <p role="status">{tr('正在查找窗口…')}</p>
        : !addresses.length ? <p role="status">{tr('找不到局域网地址，请连接网络后刷新。')}</p>
        : !address ? <p role="status">{tr('请选择和手机在同一网络的地址。')}</p>
        : !windows.length ? <p>{tr('在这台电脑上打开要发送的窗口，然后刷新列表。')}</p>
        : <div className="iw-list">{windows.map(win => <div className="iw-row" key={win.pid + ':' + win.id}>
          <WindowLabel win={win} load={load}/>
          <Button size="sm" disabled={disabled} loading={pending === win.id}
            aria-label={tr('共享「{0}」给手机', win.title || win.app_name || tr('未命名窗口'))}
            onClick={() => void onShare(win, control, checkAddress)}>{tr('生成二维码')}</Button>
        </div>)}</div>}
    </section>}
  </>;
}
