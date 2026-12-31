import { useEffect, useRef, useState } from 'react';
import { toast } from 'oink-ui';
import { ApiFailure, api, shell } from '../api/client';
import { agent } from '../api/store';
import type { PermissionItem } from '../api/types';
import type { Device } from '../devices/types';
import { problemText, tr } from '../i18n';
import { displayDriverDescription, driverChange } from '../settings/DisplayDriver';
import { windowShare, type DisplayAccess } from './api';
import type { DisplayDriverPrompt } from './DisplaySourceSetup';
import { needsScreenRecording, shareErrorText } from './errors';
import { displayIssue, sharingIssue, type DisplayDirection, type DisplayDirections, type SharingUse } from './extendScreen';
import type { WindowSession } from './types';

function describe(error: unknown) {
  if (error instanceof ApiFailure && error.detail) return shareErrorText(error.detail);
  return problemText(error instanceof ApiFailure ? error.problem.code : 'unavailable');
}

function failure(error: unknown) {
  return error instanceof ApiFailure ? error.detail : undefined;
}

/** Explains the missing permission on the Mac itself. The action opens that list
 * and shows how to add Meldow to it. */
export function askScreenRecording() {
  toast.warning({
    id: 'screen-recording-required',
    title: tr('扩展屏需要屏幕录制权限'),
    description: tr('按系统设置旁边的小窗操作就行，授权后不用重新打开 Meldow。'),
    duration: 0,
    action: { label: tr('前往授权'), onClick: () => {
      void api.requestPermission('screen_recording').then(
        () => agent.query('permissions', api.permissions).catch(() => {}),
        error => { toast.danger({ title: tr('无法开启扩展屏'), description: describe(error) }); });
    } },
  });
}

/** Opens the page of macOS that decides about notifications on a shared screen. */
export function openNotificationSettings() {
  void shell.openNotificationSettings().catch(() => {
    toast.danger({ title: tr('无法打开系统设置'), description: tr('请自己打开系统设置，再点“通知”。') });
  });
}

const notificationsExplained = 'meldow:display-notifications';
/** macOS shows no notifications and plays none of their sounds while a screen is
 * shared, which includes the extended display. Meldow can neither read nor change
 * that setting, so it explains it until the hint has been closed once. */
function explainNotifications() {
  try { if (localStorage.getItem(notificationsExplained)) return; }
  catch { return; } // Nothing could be remembered: stay silent instead of repeating it.
  toast.info({
    id: 'display-notifications',
    title: tr('扩展屏开着时，macOS 不弹通知'),
    description: tr('提示音也不会响。想照常收到，请把“当镜像或共享屏幕时”改成“允许通知”。'),
    duration: 0,
    action: { label: tr('打开设置'), onClick: openNotificationSettings },
    onDismiss: () => { try { localStorage.setItem(notificationsExplained, '1'); } catch { /* as above */ } },
  });
}

// The host owns the virtual display. It is a local control, never a draggable window.
const HOST_WINDOW_ID = 0xffffffff;

function isLive(session: WindowSession) {
  return session.state === 'connecting' || session.state === 'ready';
}

export function useDisplayWorkspace(enabled: boolean, platform: 'mac' | 'win', devices: readonly Device[],
  permissions: readonly PermissionItem[] = [], testBuild = false) {
  const [live, setLive] = useState<ReadonlyMap<string, WindowSession>>(new Map());
  const [status, setStatus] = useState<ReadonlyMap<string, DisplayDirections>>(new Map());
  const [independentPeers, setIndependentPeers] = useState<readonly string[]>();
  const [windowPeer, setWindowPeer] = useState<string | null>(null);
  const [lookup, setLookup] = useState<'checking' | 'unavailable' | 'ready'>('checking');
  const [grants, setGrants] = useState<DisplayAccess[]>([]);
  const [pending, setPending] = useState<{ peer: string; use: SharingUse } | null>(null);
  const [driverPrompt, setDriverPrompt] = useState<DisplayDriverPrompt | null>(null);
  const preparing = useRef<AbortController | null>(null);
  const [saving, setSaving] = useState<string | null>(null);
  const revision = useRef(0);
  const saveInFlight = useRef(false);
  const starting = useRef(false);
  const localDeviceId = devices.find(d => d.group === 'self')?.id;
  const peers = devices.filter(d => d.group === 'online').map(d => d.id).sort().join(',');
  const memberIds = devices.filter(d => d.group !== 'self').map(d => d.id).sort().join(',');
  const needsRecording = platform === 'mac' && permissions.some(p =>
    p.kind === 'screen_recording' && ['NotGranted', 'NotDetermined', 'Denied'].includes(p.state));

  useEffect(() => {
    if (!enabled) return;
    let active = true;
    // Subscribe before reading the initial snapshot. An ended session must not
    // be resurrected by a response sent before its close event.
    const changed = new Set<string>();
    let loading = true;
    const unsubscribe = agent.onEvent(event => {
      if (event.type === 'emergency_stop') preparing.current?.abort();
      if (event.type !== 'window_share') return;
      const session = event.data.session;
      if (loading) changed.add(session.id);
      setLive(previous => {
        const next = new Map(previous);
        if (isLive(session)) next.set(session.id, session);
        else next.delete(session.id);
        return next;
      });
      if (session.state !== 'failed') return;
      if (!session.display) {
        if (session.direction === 'source') toast.danger({
          title: tr('独立窗口已中断'),
          description: session.error ? shareErrorText(session.error) : tr('窗口连接已中断'),
        });
      } else if (platform === 'mac' && session.direction === 'source' && needsScreenRecording(session.error)) askScreenRecording();
      else toast.danger({
        title: tr('扩展屏已中断'),
        description: session.error ? shareErrorText(session.error) : tr('窗口连接已中断'),
      });
    });
    void windowShare.sessions().then(sessions => {
      if (!active) return;
      const initial = (sessions ?? []).filter(s => isLive(s) && !changed.has(s.id));
      setLive(previous => {
        const next = new Map([...previous].filter(([id]) => changed.has(id)));
        for (const session of initial) next.set(session.id, session);
        return next;
      });
    }).catch(() => {}).finally(() => { loading = false; });
    return () => { active = false; unsubscribe(); preparing.current?.abort(); };
  }, [enabled, localDeviceId, platform]);

  const all = [...live.values()];
  const sessions = all.filter(s => s.display);
  const windows = all.filter(s => !s.display);
  const host = windows.find(s => s.direction === 'source' && s.source_window.id === HOST_WINDOW_ID);
  // A PC whose hardware allows no virtual display can give neither its desktop nor a window.
  const windowsSource = platform === 'win' && [...status.values()].some(row => row.give.state !== 'not_offered');
  const canGive = enabled && (platform === 'mac' || windowsSource);
  const localPaused = devices.some(d => d.group === 'self' && d.paused);
  const targets = devices.filter(d => d.group === 'online' && (d.os === 'mac' || d.os === 'win'));
  // The negotiated list, not the OS or extended-display support, determines
  // which peers can display single windows.
  const able = !canGive || localPaused ? [] : targets
    .filter(d => !d.paused && independentPeers?.includes(d.id)).map(d => d.id);
  const canOpen = host ? [host.peer] : able.filter(id => !sharingIssue(all, id, 'windows'));
  // With nobody free, the reason is that of the computer something is shared with already.
  const taken = able.find(id => all.some(s => s.peer === id)) ?? able[0];
  const explain = testBuild && canGive && targets.length > 0 && independentPeers !== undefined;
  const independent = {
    peers: canOpen,
    issue: canOpen.length ? undefined : taken ? sharingIssue(all, taken, 'windows')
      : !explain ? undefined : localPaused ? tr('请在右上角的“已暂停”菜单中选择“恢复本机共享”。')
      : targets.every(d => d.paused) ? tr('请先在接收窗口的电脑上恢复共享。')
      : shareErrorText('independent_unsupported'),
    host,
    sent: windows.filter(s => s.direction === 'source' && s.source_window.id !== HOST_WINDOW_ID && s.peer === host?.peer),
    selected: windowPeer && canOpen.includes(windowPeer) ? windowPeer : null,
    select: setWindowPeer,
    waiting: !!pending && !host,
  };
  useEffect(() => {
    if (windowPeer && !independent.selected) setWindowPeer(null);
  }, [windowPeer, independent.selected]);
  const sharing = platform === 'mac' && sessions.some(s => s.direction === 'source' && s.state === 'ready');
  useEffect(() => { if (sharing) explainNotifications(); }, [sharing]);
  // Updating a video frame must not cause a new profile query. Binding, closing
  // or replacing a display, on the other hand, can change native editability.
  const binding = JSON.stringify([...sessions, ...(host ? [host] : [])].map(s => [s.id, s.state, s.source_display_key, s.peer, s.geometry.rect.width, s.geometry.rect.height]));
  const previousBinding = useRef('[]');
  useEffect(() => {
    if (!enabled || previousBinding.current === binding) return;
    previousBinding.current = binding;
    void agent.refresh('layoutProfiles', api.layoutProfiles).catch(() => {});
    void agent.refresh('layout', api.layout).catch(() => {});
  }, [enabled, binding]);

  useEffect(() => {
    setStatus(new Map());
    setIndependentPeers(undefined);
    if (!enabled || !peers) { setLookup('ready'); return; }
    const ids = peers.split(',');
    let active = true;
    let request = 0;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let delay = 250;
    const refresh = () => {
      clearTimeout(timer);
      const current = ++request;
      const retry = () => {
        timer = setTimeout(refresh, delay);
        delay = Math.min(delay * 2, 5000);
      };
      void windowShare.directions().then(async rows => {
        // Asked second: Windows names no peers until it has checked its own hardware.
        const compatible = await windowShare.independentPeers().catch(() => []);
        if (!active || current !== request) return;
        const next = new Map(rows.map(row => [row.peer, row]));
        setStatus(next);
        setIndependentPeers(compatible ?? []);
        // The device can appear in the group before its new link has agreed
        // capabilities. Re-read that snapshot even if no further event arrives.
        const incomplete = ids.some(id => !next.has(id));
        const transient = rows.some(row => [row.give, row.show].some(
          state => state.state === 'action_required' && state.reason === 'unavailable'));
        setLookup(incomplete ? 'checking' : 'ready');
        if (incomplete || transient) retry();
      }).catch(() => {
        if (!active || current !== request) return;
        setStatus(new Map());
        setIndependentPeers([]);
        setLookup('unavailable');
        retry();
      });
    };
    setLookup('checking');
    refresh();
    // A reconnected device can retain the same ID with a new capability set.
    const off = agent.onEvent(event => {
      if (event.type === 'group' || event.type === 'pause') refresh();
    });
    window.addEventListener('focus', refresh);
    return () => {
      active = false;
      clearTimeout(timer);
      window.removeEventListener('focus', refresh);
      off();
    };
  }, [enabled, peers, localDeviceId, platform, localPaused]);

  useEffect(() => {
    const current = ++revision.current;
    if (!enabled || !memberIds) { setGrants([]); return; }
    void windowShare.access().then(value => {
      if (current === revision.current) setGrants(value ?? []);
    }).catch(() => { if (current === revision.current) setGrants([]); });
    return () => { revision.current++; };
  }, [enabled, memberIds, peers, localDeviceId, windowsSource]);

  const setAccess = (row: DisplayAccess) => {
    if (saveInFlight.current) return;
    const current = ++revision.current;
    saveInFlight.current = true;
    setSaving(row.peer);
    void windowShare.setAccess(row.peer, row.scope, !row.allowed).then(next => {
      if (current === revision.current) setGrants(next);
    }).catch(error => {
      toast.danger({ title: tr('无法更改扩展屏请求权限'), description: describe(error) });
      void windowShare.access().then(next => {
        if (current === revision.current) setGrants(next);
      }).catch(() => {});
    }).finally(() => { saveInFlight.current = false; setSaving(null); });
  };

  // A native permission prompt may outlive the peer, a pause, or the
  // workspace itself. Its late completion must never start a new session.
  useEffect(() => {
    const check = preparing.current;
    if (!check || check.signal.aborted || !pending) return;
    const peer = devices.find(device => device.id === pending.peer && device.group === 'online');
    const give = status.get(pending.peer)?.give;
    if (!peer || peer.paused || devices.some(d => d.group === 'self' && d.paused)
      || sharingIssue([...live.values()], pending.peer, pending.use) || lookup === 'unavailable'
      || (give && give.state !== 'available')) {
      check.abort();
      toast.info({ title: shareErrorText('display_request_interrupted') });
    }
  }, [pending, devices, status, live, lookup]);

  const prepareSource = async (failed: string, peerName?: string) => {
    const check = new AbortController();
    preparing.current = check;
    try {
      const driver = await api.displayDriverStatus();
      if (check.signal.aborted) return false;
      if (driver.state === 'installed' && driver.confirmed) return true;
      const operation = driver.state === 'installed' ? 'check' : driverChange(driver);
      if (!operation) {
        toast.warning({ title: failed,
          description: displayDriverDescription(driver) || shareErrorText('display_source_hardware_unsupported') });
        return false;
      }
      return await new Promise<boolean>(resolve => {
        check.signal.addEventListener('abort', () => resolve(false), { once: true });
        setDriverPrompt({ operation, peerName, onClose: resolve });
      });
    } finally {
      preparing.current = null;
      setDriverPrompt(null);
    }
  };

  const start = (id: string, direction: DisplayDirection) => {
    if (!enabled || starting.current) return;
    const peer = devices.find(device => device.id === id && device.group === 'online');
    const availability = status.get(id)?.[direction];
    if (!peer || !availability || availability.state === 'not_offered') return;
    const paused = peer.paused || devices.some(d => d.group === 'self' && d.paused);
    const issue = sharingIssue(all, id, direction)
      ?? displayIssue(paused ? { state: 'action_required', reason: 'paused' } : availability, peer.name);
    if (issue) {
      toast.info({ id: 'extend-unavailable', title: issue });
      return;
    }
    const give = direction === 'give';
    if (give && needsRecording) { askScreenRecording(); return; }
    starting.current = true;
    setPending({ peer: id, use: direction });
    const failed = tr('无法开启扩展屏');
    const open = async () => {
      if (give && platform === 'win' && !(await prepareSource(failed, peer.name))) return;
      await (give ? windowShare.start(id) : windowShare.request(id));
    };
    void open().catch(error => {
      if (give && platform === 'mac' && needsScreenRecording(failure(error))) askScreenRecording();
      else toast.danger({ title: failed, description: describe(error) });
    }).finally(() => { starting.current = false; setPending(null); });
  };
  /** Opens the window picker. Windows needs the same driver as for a whole
   * desktop and asks first, so that no two dialogs lie on each other. */
  const openWindows = (id: string) => {
    if (host || platform === 'mac') { setWindowPeer(id); return; }
    if (starting.current) return;
    starting.current = true;
    setPending({ peer: id, use: 'windows' });
    const failed = tr('无法使用独立窗口');
    void prepareSource(failed).then(ready => { if (ready) setWindowPeer(id); })
      .catch(error => toast.danger({ title: failed, description: describe(error) }))
      .finally(() => { starting.current = false; setPending(null); });
  };
  const stop = (id: string) => {
    void Promise.all(sessions.filter(s => s.peer === id).map(s => windowShare.stop(s.id)))
      .catch(error => toast.danger({ title: tr('无法停止扩展屏'), description: describe(error) }));
  };
  const showOn = (sessionId: string, monitor: string) => {
    void windowShare.showOn(sessionId, monitor)
      .catch(error => toast.danger({ title: tr('无法移动扩展屏'), description: describe(error) }));
  };
  const active = new Set(sessions.map(s => s.peer));
  return { status, lookup, active, start, stop, showOn, grants, saving, setAccess, pending, driverPrompt, shared: all,
    independent: { ...independent, open: openWindows }, live: { localDeviceId, sessions } } as const;
}
