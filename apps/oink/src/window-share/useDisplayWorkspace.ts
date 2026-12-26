import { useEffect, useRef, useState } from 'react';
import { toast } from 'oink-ui';
import { ApiFailure, api, shell } from '../api/client';
import { agent } from '../api/store';
import type { PermissionItem } from '../api/types';
import type { Device } from '../devices/types';
import { problemText, tr } from '../i18n';
import { windowShare, type DisplayAccess } from './api';
import { needsScreenRecording, shareErrorText } from './errors';
import type { ExtendScreenStatus } from './extendScreen';
import type { WindowSession } from './types';

// Choose the direction by platform at the boundary. The rest of the workspace
// follows source/viewer roles and the actual session supplied by the backend.
export function displayRole(local: 'mac' | 'win', peer: Device['os']) {
  if (local === 'mac' && peer === 'win') return 'source';
  if (local === 'win' && peer === 'mac') return 'viewer';
  return null;
}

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

function isLive(session: WindowSession) {
  return session.display && (session.state === 'connecting' || session.state === 'ready');
}

export function useDisplayWorkspace(enabled: boolean, platform: 'mac' | 'win', devices: readonly Device[],
  permissions: readonly PermissionItem[] = []) {
  const [live, setLive] = useState<ReadonlyMap<string, WindowSession>>(new Map());
  const [status, setStatus] = useState<ReadonlyMap<string, ExtendScreenStatus>>(new Map());
  const [grants, setGrants] = useState<DisplayAccess[]>([]);
  const [pending, setPending] = useState<string | null>(null);
  const [saving, setSaving] = useState<string | null>(null);
  const revision = useRef(0);
  const saveInFlight = useRef(false);
  const starting = useRef(false);
  const localDeviceId = devices.find(d => d.group === 'self')?.id;
  const candidates = devices.filter(d => d.group === 'online' && displayRole(platform, d.os));
  const peers = candidates.map(d => d.id).sort().join(',');
  const memberIds = devices.filter(d => d.group !== 'self' && displayRole(platform, d.os)).map(d => d.id).sort().join(',');
  const role: 'source' | 'viewer' = platform === 'mac' ? 'source' : 'viewer';
  // Known before a session is attempted, so the click can say what is missing
  // even while no viewer is connected. The backend checks again on start.
  const needsRecording = role === 'source' && permissions.some(p =>
    p.kind === 'screen_recording' && ['NotGranted', 'NotDetermined', 'Denied'].includes(p.state));

  useEffect(() => {
    if (!enabled) return;
    let active = true;
    // Subscribe before reading the initial snapshot. An ended session must not
    // be resurrected by a response sent before its close event.
    const changed = new Set<string>();
    let loading = true;
    const unsubscribe = agent.onEvent(event => {
      if (event.type !== 'window_share') return;
      const session = event.data.session;
      if (!session.display) return;
      if (loading) changed.add(session.id);
      setLive(previous => {
        const next = new Map(previous);
        if (isLive(session)) next.set(session.id, session);
        else next.delete(session.id);
        return next;
      });
      if (session.state !== 'failed') return;
      if (session.direction === 'source' && needsScreenRecording(session.error)) askScreenRecording();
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
    return () => { active = false; unsubscribe(); };
  }, [enabled, localDeviceId]);

  const sessions = [...live.values()];
  const sharing = sessions.some(s => s.direction === 'source' && s.state === 'ready');
  useEffect(() => { if (sharing) explainNotifications(); }, [sharing]);
  // Updating a video frame must not cause a new profile query. Binding, closing
  // or replacing a display, on the other hand, can change native editability.
  const binding = JSON.stringify(sessions.map(s => [s.id, s.state, s.source_display_key, s.peer, s.geometry.rect.width, s.geometry.rect.height]));
  const previousBinding = useRef('[]');
  useEffect(() => {
    if (!enabled || previousBinding.current === binding) return;
    previousBinding.current = binding;
    void agent.refresh('layoutProfiles', api.layoutProfiles).catch(() => {});
    void agent.refresh('layout', api.layout).catch(() => {});
  }, [enabled, binding]);

  useEffect(() => {
    if (!enabled) return;
    const ids = peers ? peers.split(',') : [];
    let active = true;
    let request = 0;
    const refresh = () => {
      const current = ++request;
      if (!ids.length) { setStatus(new Map()); return; }
      const read = role === 'source' ? windowShare.peers : windowShare.sources;
      void read().then(supported => {
        if (active && current === request) setStatus(new Map(ids.map(id => [id, supported.includes(id) ? 'supported' : 'unsupported'])));
      }).catch(() => { if (active && current === request) setStatus(new Map(ids.map(id => [id, 'unavailable']))); });
    };
    setStatus(new Map(ids.map(id => [id, 'checking'])));
    refresh();
    // A reconnected device can retain the same ID with a new capability set.
    const off = agent.onEvent(event => {
      if (event.type === 'group' || event.type === 'pause') refresh();
    });
    return () => { active = false; off(); };
  }, [enabled, role, peers]);

  useEffect(() => {
    const current = ++revision.current;
    if (!enabled || role !== 'source' || !memberIds) { setGrants([]); return; }
    void windowShare.access().then(value => {
      if (current === revision.current) setGrants(value ?? []);
    }).catch(() => { if (current === revision.current) setGrants([]); });
    return () => { revision.current++; };
  }, [enabled, role, memberIds, peers, localDeviceId]);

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

  const start = (id: string) => {
    if (starting.current || sessions.some(s => s.peer === id)) return;
    if (needsRecording) { askScreenRecording(); return; }
    if (status.get(id) !== 'supported') return;
    starting.current = true;
    setPending(id);
    const open = role === 'source' ? windowShare.start : windowShare.request;
    void open(id).catch(error => {
      if (role === 'source' && needsScreenRecording(failure(error))) askScreenRecording();
      else toast.danger({ title: tr('无法开启扩展屏'), description: describe(error) });
    }).finally(() => { starting.current = false; setPending(null); });
  };
  const stop = (id: string) => {
    void Promise.all(sessions.filter(s => s.peer === id).map(s => windowShare.stop(s.id)))
      .catch(error => toast.danger({ title: tr('无法停止扩展屏'), description: describe(error) }));
  };
  const active = new Set(sessions.map(s => s.peer));
  return { role, status, active, start, stop, grants, saving, setAccess, pending, needsRecording,
    live: { localDeviceId, sessions } } as const;
}
