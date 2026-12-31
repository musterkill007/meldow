import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { createIconLoader, IndependentWindowIcon } from './IndependentWindowIcon';
import { Button, Dialog, DropdownMenu, Icon, MenuItem, Tooltip, toast, type DialogProps } from 'oink-ui';
import { ApiFailure, api } from '../api/client';
import { agent } from '../api/store';
import type { PermissionItem } from '../api/types';
import type { Device } from '../devices/types';
import { problemText, tr } from '../i18n';
import { deviceLabel } from '../workspace/labels';
import { windowShare } from './api';
import { shareErrorText } from './errors';
import type { SharedWindow } from './types';
import type { useDisplayWorkspace } from './useDisplayWorkspace';
import './independent-windows.css';

type Control = ReturnType<typeof useDisplayWorkspace>['independent'];

function WindowsIcon() {
  return <svg className="mw-extend-icon" viewBox="0 0 20 20" fill="none" stroke="currentColor"
    strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden>
    <path d="M5.5 12.5H4A1.5 1.5 0 0 1 2.5 11V4.5A1.5 1.5 0 0 1 4 3h8a1.5 1.5 0 0 1 1.5 1.5V6"/>
    <rect x="6.5" y="7.5" width="11" height="9.5" rx="1.5"/><path d="M7 10.5h10"/>
  </svg>;
}

export function IndependentAction({ control, devices }: { control: Control; devices: Device[] }) {
  const { peers, open, host, sent, issue, waiting } = control;
  if (issue) return <Tooltip interactive={false} content={issue}>
    <button className="mw-extend mw-windows" type="button" data-unavailable="" aria-label={tr('独立窗口')}
      aria-description={issue} onClick={() => toast.info({ id: 'independent-unavailable', title: issue })}>
      <WindowsIcon/><span>{tr('独立窗口')}</span>
    </button>
  </Tooltip>;
  if (!peers.length) return null;
  const choose = peers.length > 1;
  const label = host ? tr('管理独立窗口') : tr('独立窗口');
  const button = <button className="mw-extend mw-windows" type="button" data-live={host ? '' : undefined}
    aria-label={label} disabled={waiting} onClick={choose ? undefined : () => open(peers[0])}>
    <WindowsIcon/><span>{tr('独立窗口')}</span>
    {host && sent.length > 0 && <b>{sent.length}</b>}
    {choose && <Icon name="chevron-down"/>}
  </button>;
  if (choose) return <DropdownMenu placement="bottom-end" matchTriggerWidth={false} trigger={button}>
    {peers.map(id => <MenuItem key={id} icon={<WindowsIcon/>} onSelect={() => open(id)}>
      {tr('在「{0}」上使用独立窗口', deviceLabel(devices, id))}
    </MenuItem>)}
  </DropdownMenu>;
  return <Tooltip interactive={false} content={tr('在「{0}」上使用独立窗口', deviceLabel(devices, peers[0]))}>
    {button}
  </Tooltip>;
}

const windowKey = (win: SharedWindow) => win.pid + ':' + win.id;
function describe(error: unknown) {
  if (error instanceof ApiFailure && error.detail) return shareErrorText(error.detail);
  return problemText(error instanceof ApiFailure ? error.problem.code : 'unavailable');
}

function refreshPermissions(reason: unknown) {
  if (reason instanceof ApiFailure && /^(accessibility_required|screen_recording_permission_required)/.test(reason.detail ?? '')) {
    void agent.query('permissions', api.permissions).catch(() => {});
  }
}

function name(win: SharedWindow) {
  return win.title.trim() || win.app_name.trim() || tr('未命名窗口');
}

export function WindowLabel({ win, load }: { win: SharedWindow; load: ReturnType<typeof createIconLoader> }) {
  const title = name(win);
  return <><IndependentWindowIcon win={win} load={load}/><div className="iw-label">
    <bdi title={title}>{title}</bdi>
    {win.app_name && win.app_name !== title && <bdi>{win.app_name}</bdi>}
  </div></>;
}

export function IndependentDialog({ control, peer, devices, permissions, container }: {
  control: Control; peer: string; devices: Device[]; permissions: readonly PermissionItem[]; container: HTMLElement | null;
}) {
  const { sent, select } = control;
  const [loadIcon] = useState(createIconLoader);
  const [retiredId, setRetiredId] = useState<string>();
  const host = control.host?.id === retiredId ? undefined : control.host;
  const [listing, setListing] = useState(false);
  const [opening, setOpening] = useState(false);
  const [windows, setWindows] = useState<SharedWindow[] | null>(null);
  const [listError, setListError] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const running = useRef(false);
  const [revision, setRevision] = useState(0);
  const preparing = useRef<AbortController | null>(null);
  useLayoutEffect(() => () => { preparing.current?.abort(); }, [peer]);
  const managedHost = useRef(!!host);
  const sharedList = useRef<HTMLDivElement>(null);
  const previousCount = useRef(sent.length);
  useLayoutEffect(() => {
    const list = sharedList.current;
    if (list && sent.length > previousCount.current) list.scrollTop = list.scrollHeight;
    previousCount.current = sent.length;
  }, [sent.length]);
  const close = () => {
    preparing.current?.abort();
    select(null);
  };
  const connected = host?.state === 'ready';
  const waiting = sent.some(s => s.state === 'connecting');
  const allowed = (kind: PermissionItem['kind']) =>
    !permissions.some(p => p.kind === kind && p.state !== 'Granted' && p.state !== 'NotApplicable');
  const missing = !allowed('accessibility') ? 'accessibility' : !allowed('screen_recording') ? 'screen_recording' : null;
  const shown = new Set(sent.map(s => windowKey(s.source_window)));
  const available = windows?.filter(w => !shown.has(windowKey(w)));

  // An interrupted established host closes its manager. If first-send
  // preparation fails, leave the picker open so another row can be chosen.
  useEffect(() => {
    if (preparing.current) return;
    if (host) managedHost.current = true;
    else if (managedHost.current) select(null);
  }, [host?.id, busy, select]);

  // Enumerate only in this computer's open manager. The receiver sees only sent windows.
  useEffect(() => {
    if (missing) {
      preparing.current?.abort();
      setWindows(null);
      return;
    }
    let active = true;
    setListing(true);
    setListError(null);
    void Promise.resolve().then(async () => {
      if (!active) return;
      try {
        const list = await windowShare.independentWindows();
        if (active) setWindows(list);
      } catch (reason) {
        if (!active) return;
        setListError(describe(reason));
        refreshPermissions(reason);
      } finally {
        if (active) setListing(false);
      }
    });
    return () => { active = false; };
  }, [missing, revision]);

  useEffect(() => {
    if (!missing) return;
    const refresh = () => { void agent.query('permissions', api.permissions).catch(() => {}); };
    window.addEventListener('focus', refresh);
    return () => window.removeEventListener('focus', refresh);
  }, [missing]);

  const run = async (action: string, operation: () => Promise<unknown>) => {
    if (running.current) return;
    running.current = true;
    setBusy(action);
    setError(null);
    try {
      await operation();
    } catch (reason) {
      setError(describe(reason));
      refreshPermissions(reason);
    } finally {
      setBusy(null);
      running.current = false;
    }
  };
  // Only an explicit Send creates a display. The backend atomically checks its
  // identity and any window dragged across meanwhile before cleanup.
  const start = (win: SharedWindow) => void run(windowKey(win), async () => {
    if (host) {
      await windowShare.independentSend(peer, win);
      return;
    }
    const request = new AbortController();
    preparing.current = request;
    setOpening(true);
    try {
      const marker = await windowShare.independentStart(peer);
      setOpening(false);
      const release = async () => {
        try {
          if (await windowShare.independentStopEmpty(marker.id)) setRetiredId(marker.id);
        } catch (reason) {
          toast.danger({ title: tr('无法停止独立窗口'), description: describe(reason) });
        }
      };
      if (request.signal.aborted) {
        await release();
        return;
      }
      try {
        await windowShare.independentSend(peer, win);
      } catch (reason) {
        await release();
        throw reason;
      }
    } finally {
      setOpening(false);
      preparing.current = null;
    }
  });
  const grant = () => {
    if (missing) void run('grant', async () => {
      await api.requestPermission(missing);
      await agent.query('permissions', api.permissions);
    });
  };
  return <Dialog {...({ contained: true } as Partial<DialogProps>)} open container={container}
    size={490} align="start" dismissible={!busy || opening} onOpenChange={open => { if (!open && (!running.current || opening)) close(); }}
    title={tr('在「{0}」上使用独立窗口', deviceLabel(devices, peer))}
    description={tr('选择要发送的窗口，或按“设置 › 键鼠”里的方式直接拖过去。对方可以用键鼠操作这些窗口。')}
    actions={<>
      {!opening && host && <Button disabled={!!busy} loading={busy === 'stop'} onClick={() => void run('stop', async () => {
        await windowShare.stop(host.id);
        close();
      })}>{sent.length ? tr('停止并全部送回') : tr('停止独立窗口')}</Button>}
      {(!host || opening) && <Button disabled={!!busy && !opening} onClick={close}>{tr('取消')}</Button>}
      {missing ? <Button variant="accent" disabled={!!busy} loading={busy === 'grant'} onClick={grant}>{tr('前往授权')}</Button>
        : !opening && host && <Button variant="accent" disabled={!!busy} onClick={close}>{tr('完成')}</Button>}
    </>}>
    <div className="iw-manager">
      {missing && <p role="status">{missing === 'accessibility'
        ? tr('独立窗口需要键鼠控制权限。') : tr('独立窗口需要屏幕录制权限。')}</p>}
      {!missing && (opening || (host && !connected)) && <p role="status">{tr('正在连接')}</p>}
      {error && <p role="alert">{error}</p>}
      {sent.length > 0 && <section>
        <h3>{tr('正在共享的窗口')}<span aria-live="polite">{sent.length}</span></h3>
        <div className="iw-list iw-sent" ref={sharedList}>{sent.map(s => <div className="iw-row" key={s.id}>
          <WindowLabel win={s.source_window} load={loadIcon}/>
          {s.state === 'connecting' && <span role="status">{tr('正在连接')}</span>}
          <Button size="sm" disabled={!!busy} loading={busy === s.id}
            aria-label={tr('将「{0}」送回本机', name(s.source_window))}
            onClick={() => void run(s.id, () => windowShare.stop(s.id))}>{tr('送回本机')}</Button>
        </div>)}</div>
      </section>}
      {!missing && <section>
        <div className="iw-list-heading">
          <h3>{tr('可发送的窗口')}</h3>
          <Button size="sm" variant="ghost" disabled={listing || !!busy} onClick={() => setRevision(r => r + 1)}>{tr('刷新')}</Button>
        </div>
        {listError ? <p role="alert">{tr('无法更新窗口列表')} · {listError}</p>
          : !available ? <p role="status">{tr('正在查找窗口…')}</p>
          : available.length === 0 ? <p>{tr('在这台电脑上打开要发送的窗口，然后刷新列表。')}</p>
          : <div className="iw-list">{available.map(w => <div className="iw-row" key={windowKey(w)}>
            <WindowLabel win={w} load={loadIcon}/>
            <Button size="sm" disabled={(!!host && !connected) || !!busy || waiting} loading={busy === windowKey(w)}
              aria-label={tr('发送「{0}」', name(w))}
              onClick={() => start(w)}>{tr('发送')}</Button>
          </div>)}</div>}
      </section>}
    </div>
  </Dialog>;
}
