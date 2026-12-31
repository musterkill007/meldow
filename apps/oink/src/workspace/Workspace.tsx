import { useRef, useState } from 'react';
import { Button, DropdownMenu, Icon, MenuItem, MenuLabel, MenuSeparator, Tooltip, toast } from 'oink-ui';
import { api } from '../api/client';
import type { EmergencyDeliveryCard } from '../api/cards';
import { type LayoutProfilesState, LayoutProfileFailure } from '../api/layoutProfiles';
import { agent } from '../api/store';
import type { Layout } from '../api/types';
import { displayMove } from '../arrange/extensions';
import { profileErrorText } from '../arrange/snapshot';
import type { Screen } from '../arrange/geometry';
import { Glyph } from '../devices/icons';
import type { Device } from '../devices/types';
import { tr, useLanguage } from '../i18n';
import { displayIssue, extendScreenLabel, offeredDirections, sharingIssue } from '../window-share/extendScreen';
import type { useDisplayWorkspace } from '../window-share/useDisplayWorkspace';
import { deviceLabel, inventory, labels } from './labels';
import './workspace.css';

type Display = ReturnType<typeof useDisplayWorkspace>;

function ExtendIcon({ stop = false }: { stop?: boolean }) {
  return <svg className="mw-extend-icon" viewBox="0 0 20 20" fill="none" stroke="currentColor"
    strokeWidth="1.55" strokeLinecap="round" strokeLinejoin="round" aria-hidden>
    <rect x="1.5" y="4" width="13" height="10" rx="2"/>
    <path d="M5 17h6m-3-3v3"/>
    {stop ? <path d="M5.5 9h5M18 5v8"/> : <path d="M5.5 9h5M8 6.5v5M18 5v8"/>}
  </svg>;
}

export function DisplayAction({ display, devices }: { display: Display; devices: Device[] }) {
  const copy = labels[useLanguage()];
  const current = devices.find(d => display.active.has(d.id));
  // Nothing connects while the window picker is only waiting for its driver.
  const connecting = (!!display.pending && display.pending.use !== 'windows')
    || display.live.sessions.some(s => s.state === 'connecting');
  const busy = connecting || !!display.pending;
  if (current) {
    const target = deviceLabel(devices, current.id);
    return <Tooltip interactive={false} content={copy.stop + ' · ' + target}>
      <button className="mw-extend" data-live="" type="button" onClick={() => display.stop(current.id)}
        aria-label={copy.stop + ' · ' + target}><ExtendIcon stop/>{connecting ? copy.waiting : copy.stop}</button>
    </Tooltip>;
  }
  const peers = devices.filter(d => d.group === 'online');
  const actions = peers.flatMap(peer => {
    const row = display.status.get(peer.id);
    if (!row) return [];
    const name = deviceLabel(devices, peer.id);
    return offeredDirections(row).map(direction => ({
      id: peer.id, direction, label: extendScreenLabel(direction, name),
      issue: sharingIssue(display.shared, peer.id, direction) ?? displayIssue(row[direction], name),
    }));
  });
  if (!actions.length && peers.length && display.lookup === 'ready') return null;
  if (actions.length > 1) {
    return <DropdownMenu placement="bottom-end" matchTriggerWidth={false}
      trigger={<button className="mw-extend" type="button" disabled={busy}><ExtendIcon/>{connecting ? copy.waiting : copy.extend}<Icon name="chevron-down"/></button>}>
      {actions.map(action => <MenuItem key={action.id + action.direction} icon={<ExtendIcon/>}
        onSelect={() => display.start(action.id, action.direction)}>
        {action.label}
      </MenuItem>)}
    </DropdownMenu>;
  }
  const target = actions[0];
  const hint = target ? target.issue ?? target.label
    : !peers.length ? copy.setup : display.lookup === 'checking' ? tr('正在检查扩展屏支持…')
    : tr('暂时无法开启扩展屏，请检查两台电脑的连接后重试。');
  const press = () => {
    if (!target) toast.info({ id: 'extend-unavailable', title: hint });
    else display.start(target.id, target.direction);
  };
  return <Tooltip interactive={false} content={hint}>
    <button className="mw-extend" type="button" disabled={busy} aria-description={hint}
      data-unavailable={!target || !!target.issue || undefined} onClick={press}>
      <ExtendIcon/>{connecting ? copy.waiting : target?.direction === 'show' ? copy.show : copy.extend}
    </button>
  </Tooltip>;
}

function PointerIcon() {
  return <svg viewBox="0 0 20 20" width="16" height="16" fill="currentColor" aria-hidden>
    <path d="M4.6 2.5a.7.7 0 0 1 1.1-.6l11.8 8.5c.5.4.3 1.2-.4 1.3l-5 .6-3.3 4.6c-.4.6-1.2.4-1.3-.2Z"/>
  </svg>;
}

function Coverage({ value, devices }: { value: EmergencyDeliveryCard; devices: Device[] }) {
  const copy = labels[useLanguage()];
  const state = { queued: copy.pending, confirmed: copy.done, unreachable: copy.offline, unconfirmed: copy.unknown };
  return <><MenuSeparator/><MenuLabel>{copy.delivery}</MenuLabel>
    {value.recipients.map(r => <MenuLabel key={r.device}>
      {deviceLabel(devices, r.device)} · {r.cleanupPending ? copy.stopped : state[r.state]}
    </MenuLabel>)}</>;
}

/** Local and group operations are distinct. Each peer must resume its own sharing. */
export function SharingMenu({ devices, self, coverage, onPause }: {
  devices: Device[]; self?: Device; coverage?: EmergencyDeliveryCard | null;
  onPause: (id: string, paused: boolean) => void;
}) {
  const copy = labels[useLanguage()];
  const [busy, setBusy] = useState(false);
  const requested = useRef(false);
  if (!self) return null;
  const pauseAll = async () => {
    if (requested.current) return;
    requested.current = true;
    setBusy(true);
    try {
      await api.pauseAll(crypto.randomUUID());
      // Actual delivery reports are published on the card stream.
      await agent.refresh('cards', api.deviceCards).catch(() => {});
    } catch {
      toast.danger({ title: copy.pauseError, description: copy.unavailable });
    } finally { requested.current = false; setBusy(false); }
  };
  return <DropdownMenu placement="bottom-end" matchTriggerWidth={false}
    trigger={<button className="mw-presence" data-paused={self.paused || undefined} type="button"
      aria-label={copy.live} disabled={busy}>
      <span className="mw-led" aria-hidden data-limited={self.accessibilityMissing || self.inputPermissionMissing || self.unknown || undefined}/>{self.paused ? copy.paused : copy.live}
      <Icon name="chevron-down"/>
    </button>}>
    <MenuLabel>{self.name}</MenuLabel>
    <MenuItem disabled={!self.canPause} onSelect={() => onPause(self.id, !self.paused)}>
      {self.paused ? copy.resumeDevice : copy.pauseDevice}
    </MenuItem>
    {devices.length > 1 && <MenuItem onSelect={() => { void pauseAll(); }}>{copy.pauseGroup}</MenuItem>}
    {!!coverage?.recipients.length && <Coverage devices={devices} value={coverage}/>}
  </DropdownMenu>;
}

export function WorkspaceHeading({ devices, count, total }: { devices: Device[]; count: number; total: number }) {
  const language = useLanguage();
  const copy = labels[language];
  return <div className="mw-heading">
    <h1>{copy.title}</h1>
    <span className="mw-count">{count === total ? inventory(language, devices.length, count)
      : devices.some(d => d.group === 'offline') ? tr('布局中 {0} · 显示 {1}', total, count)
      : tr('已检测 {0} · 显示 {1}', total, count)}</span>
  </div>;
}

function Monitor() {
  return <svg aria-hidden viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.55"
    strokeLinecap="round" strokeLinejoin="round" width="17" height="17">
    <rect x="2" y="3.5" width="16" height="11" rx="2"/><path d="M6 17.5h8M10 15v2"/>
  </svg>;
}

/** Explain a filtered layout without making restricted displays interactive.
 * Rechecking permissions and restoring visibility remain explicit user actions. */
export function UnavailableDisplays({ devices, screens, layout, onPermissions, onResume, onShow }: {
  devices: Device[]; screens: Screen[]; layout: Layout | null; onPermissions: () => void;
  onResume: (device: string) => void; onShow: (device: string) => void;
}) {
  const copy = labels[useLanguage()];
  const owner = devices.find(d => d.group === 'self' && screens.some(s => s.device === d.id))
    ?? devices.find(d => d.group === 'online' && screens.some(s => s.device === d.id));
  const hidden = owner && (owner.screenSharing === false || owner.screen === 'disabled'
    || layout?.geometry.screens.some(s => s.key.device === owner.id && (s.hidden || s.device_disabled)));
  const permission = owner?.accessibilityMissing;
  const local = owner?.group === 'self';
  const detected = screens.filter(s => !s.offline && devices.some(d => d.id === s.device && d.group !== 'offline')).length;
  const title = !layout ? tr('等待设备报告屏幕信息') : detected
    ? tr('检测到 {0} 块屏幕，当前未参与共享', detected) : tr('没有可共享的屏幕');
  return <section className="mw-empty" aria-label={title}>
    <div className="mw-empty__icon"><Monitor/></div>
    <h2>{title}</h2>
    {layout && <p>{permission
      ? local ? tr('允许键鼠控制后，这台 Mac 的屏幕会出现在可操作的排列中。现有位置会保留。') : tr('请在「{0}」上检查键鼠控制权限。', owner.name)
      : owner?.paused ? tr('「{0}」已暂停共享', owner.name)
      : hidden ? tr('「{0}」的屏幕已隐藏', owner.name)
      : tr('检查设备连接或在设备菜单中显示屏幕。')}</p>}
    {permission && local ? <Button size="sm" variant="accent" onClick={onPermissions}>{tr('查看本机权限')}</Button>
      : !permission && owner?.paused && owner.canPause && local ? <Button size="sm" onClick={() => onResume(owner.id)}>{copy.resumeDevice}</Button>
      : !permission && hidden && !owner.paused && <Button size="sm" onClick={() => onShow(owner.id)}>{tr('显示全部屏幕')}</Button>}
  </section>;
}

export function WorkspaceInspector({ devices, visible, selected, layout, profiles, display, busy, onPick, onModeChange }: {
  devices: Device[]; visible: Screen[]; selected: string | null; layout: Layout | null;
  profiles: LayoutProfilesState | null; display: Display; busy: boolean; onPick: (id: string) => void; onModeChange: () => void;
}) {
  const copy = labels[useLanguage()];
  const [pending, setPending] = useState(false);
  const lock = useRef(false);
  const screen = visible.find(s => s.id === selected);
  const pointing = devices.filter(d => d.group !== 'offline' && !d.paused && (d.cursor === 'local' || d.cursor === 'locked'));
  const playing = devices.find(d => d.group !== 'offline' && !d.paused && d.speaker.mode === 'exit');
  const standalone = devices.length <= 1;
  const route = display.live.sessions[0];
  const extension = visible.find(s => s.extension?.sessionId === route?.id && s.extension);
  const owner = profiles?.devices.find(d => d.device === screen?.device);
  // The canvas identity is also available for an offline or unbound display.
  const item = screen && layout?.geometry.screens.find(s => s.key.device + ':' + s.key.display === screen.id);
  const name = (device: Device) => deviceLabel(devices, device.id);
  const change = async () => {
    if (!owner || lock.current || busy || owner.availability !== 'ready') return;
    lock.current = true;
    setPending(true);
    try {
      const next = await api.setSyncSystemArrangement({ request_id: crypto.randomUUID(), device: owner.device,
        expected_preference_token: owner.preference_token, enabled: !owner.sync_system_arrangement });
      agent.adoptProfiles(next);
      onModeChange();
    } catch (error) {
      toast.danger({ title: tr('无法更改「{0}」', copy.independent),
        description: error instanceof LayoutProfileFailure ? profileErrorText(error.problem) : copy.unavailable });
    } finally { setPending(false); lock.current = false; }
  };
  const target = visible.find(s => displayMove(s, display.live));
  const footer = <span className="mw-tip">{!visible.length ? '' : busy ? copy.saving : extension ? copy.extensionHint
    : route?.state === 'connecting' ? copy.waiting : standalone ? copy.empty
    : target ? tr('选中「{0}」的另一块屏幕，可把扩展屏移过去', target.name) : copy.moveHint}</span>;
  if (screen && item) {
    const native = profiles?.snapshot?.native.find(n => n.device === item.key.device)
      ?.screens.find(s => s.screen.display === item.key.display);
    const position = native?.origin ?? item.display.bounds;
    const size = native?.size ?? item.display.bounds;
    const who = deviceLabel(devices, item.key.device);
    const label = screen.extension ? copy.extensionLink + ' · ' + screen.extension.viewerName
      : item.display.is_primary ? who + ' · ' + copy.primary : item.display.name || who;
    const move = displayMove(screen, display.live);
    const picture = move
      ? <Button variant="ghost" size="sm" className="mw-adjust"
          onClick={() => display.showOn(move.sessionId, move.monitor)}>{copy.moveDisplay}</Button>
      : screen.shows && <span className="mw-tip">{tr('正在显示「{0}」的扩展屏', screen.shows.sourceName)}</span>;
    return <footer className="mw-inspector">
      <span className="mw-detail" title={label}><Monitor/><bdi>{label}</bdi></span>
      <span className="mw-dim">{size.w} × {size.h}</span>
      <span className="mw-coords" dir="ltr">X {position.x} &nbsp; Y {position.y}</span>
      {picture}
      {owner?.availability === 'ready' && (screen.groupSize ?? 0) > 1 && !screen.offline && !screen.extension
        ? <Tooltip interactive={false} content={copy.nativeHint}>
            <Button variant="ghost" size="sm" className="mw-adjust" aria-pressed={owner.sync_system_arrangement}
              disabled={busy || pending} onClick={() => { void change(); }}>
              {owner.sync_system_arrangement ? copy.disable : copy.enable}
            </Button>
          </Tooltip> : !picture && footer}
    </footer>;
  }
  return <footer className="mw-inspector">
    {pointing.length === 1 && <button type="button" className="mw-detail" onClick={() => onPick(pointing[0].id)}>
      <PointerIcon/><span>{copy.pointer}</span><bdi>{name(pointing[0])}</bdi></button>}
    {playing && <button type="button" className="mw-detail" onClick={() => onPick(playing.id)}>
      <Glyph name="speaker" waves={2}/><span>{copy.playback}</span><bdi>{name(playing)}</bdi></button>}
    {footer}
  </footer>;
}
