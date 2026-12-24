import { useEffect, useRef, useState } from 'react';
import type { CSSProperties } from 'react';
import { Button, Dialog, Group, Icon, Switch, speed } from 'oink-ui';
import type { DialogProps } from 'oink-ui';
import { api } from '../api/client';
import { agent } from '../api/store';
import type { LaunchAtLoginStatus } from '../api/types';
import { tr } from '../i18n';
import type { MessageKey } from '../i18n';
import { PermissionRow } from '../permissions/PermissionRow';
import { PermissionControl, permissionProblem } from '../permissions/PermissionControl';
import type { PermissionId, PrefsApi } from '../settings/prefs';
import type { PermState } from '../settings/SettingsPage';
import { launchUnavailableReason } from '../settings/launchAtLogin';
import { useGrant } from '../settings/useGrant';
import { useGuidedGrants } from './useGuidedGrants';

/** In the order of the guided sequence. The alerts of macOS take one click each
 * and come first. Screen Recording follows late, since macOS offers to quit
 * Meldow after that grant. The file service explains itself and can be declined
 * there, so nothing waits behind it. */
const PERMS: Array<{ id: PermissionId; label: MessageKey; desc: MessageKey }> = [
  { id: 'network', label: '本地网络', desc: '用于发现和连接局域网设备' },
  { id: 'audio', label: '系统音频录制', desc: '将这台 Mac 的系统声音转发到音频出口' },
  { id: 'accessibility', label: '键鼠控制', desc: '在这台 Mac 和组内设备之间共用键鼠' },
  { id: 'screen', label: '屏幕录制', desc: '将这台 Mac 的桌面扩展到 Windows 电脑' },
  { id: 'files', label: '文件提供服务', desc: '接收从组内设备粘贴或拖入的文件' },
];
const ORDER = PERMS.map(p => p.id);

// macOS only: Windows onboarding has no permissions page, launch at login is in Settings.
function initialLaunch(status: LaunchAtLoginStatus | null): boolean | null {
  if (!status) return null;
  if (!status.configured && status.state === 'disabled' && !status.problem) return true;
  return status.state === 'enabled' || status.state === 'requires_approval';
}

export function OnboardingPermissions({ preferences, perms, onGrant, onOpenSettings, container, leaving, onDone }: {
  preferences: PrefsApi;
  perms: Record<PermissionId, PermState>;
  onGrant: (id: PermissionId) => void | Promise<void>;
  onOpenSettings?: (id: PermissionId) => void | Promise<void>;
  container: HTMLElement | null;
  leaving: boolean;
  onDone: () => void;
}) {
  useEffect(() => {
    void agent.query('fileProvider', api.fileProviderStatus).catch(() => {});
  }, []);
  const grant = useGrant(onGrant, onOpenSettings);
  const guide = useGuidedGrants(ORDER, perms, grant);
  const describe = (p: (typeof PERMS)[number]) => guide.step?.id !== p.id || p.id === 'files' ? permissionProblem(p.id, perms[p.id]) ?? tr(p.desc)
    : guide.step.alert ? tr('在弹出的系统提示里点「允许」') : tr('按系统设置旁边的小窗操作，完成后会自动回到 Meldow');
  const done = PERMS.every(p => ['granted', 'not_required', 'unsupported'].includes(perms[p.id]));
  const [ask, setAsk] = useState(false);
  const [launch, setLaunch] = useState(() => initialLaunch(preferences.launchStatus));
  const touched = useRef(false);
  const [saving, setSaving] = useState(false);
  const busy = useRef(false);
  useEffect(() => {
    if (!touched.current) setLaunch(initialLaunch(preferences.launchStatus));
  }, [preferences.launchStatus]);

  // The forward action confirms the displayed value even without a switch edit.
  // Keep the latest draft in the automatic grant-completion callback as well.
  const proceed = async () => {
    if (busy.current || leaving) return;
    busy.current = true;
    setSaving(true);
    try {
      const status = preferences.launchStatus ?? await api.launchAtLoginStatus();
      if (status.state === 'unavailable' && status.problem === 'system_unavailable') throw new Error('unavailable');
      if (status.state !== 'unavailable') {
        await preferences.confirmLaunchAtLogin(launch ?? initialLaunch(status)!);
      }
      onDone();
    } catch {
      agent.fail('unavailable');
      busy.current = false;
      setSaving(false);
    }
  };
  const proceedRef = useRef(proceed);
  proceedRef.current = proceed;
  useEffect(() => {
    if (!done) return;
    const timer = window.setTimeout(() => { void proceedRef.current(); }, 900 * Math.max(speed(), 0.2));
    return () => window.clearTimeout(timer);
  }, [done]);
  const containedProps = { contained: true } as Partial<DialogProps>;

  return (
    <section className="ob-page ob-perms" data-leaving={leaving ? '' : undefined}>
      <div className="ob-main ok-scroll">
        <div className="ob-col">
          <h1 className="ob-title ob-in">{tr('授予必要的系统权限')}</h1>
          <p className="ob-sub ob-in" style={{ '--d': '.05s' } as CSSProperties}>
            {tr('按需为这台 Mac 授权。跳过的权限可稍后在 Meldow 设置中开启。')}
          </p>
          <Group className="ob-perms__card ob-in" style={{ '--d': '.1s' } as CSSProperties}>
            <PermissionRow className="ob-perms__row" label={tr('开机自动启动')} description={launchUnavailableReason(preferences.launchStatus) ?? tr('开机后静默启动 Meldow')}>
              <Switch aria-label={tr('开机自动启动')} checked={launch ?? false} disabled={launch === null || saving || preferences.launchStatus?.state === 'unavailable'} onChange={value => { touched.current = true; setLaunch(value); }} />
            </PermissionRow>
            {/* A row is left out when this Mac or this build gives it nothing to act on. */}
            {PERMS.filter(p => perms[p.id] !== 'not_required' && perms[p.id] !== 'unsupported').map(p => (
              <PermissionRow key={p.id} className="ob-perms__row" aria-current={guide.step?.id === p.id ? 'step' : undefined} label={tr(p.label)} description={describe(p)}>
                <PermissionControl id={p.id} state={perms[p.id]} grant={{ ...grant, grant: async id => guide.single(id) }} quiet/>
              </PermissionRow>
            ))}
          </Group>
        </div>
      </div>
      <footer className="ob-foot ob-in" style={{ '--d': '.15s' } as CSSProperties}>
        {!done ? <>
          <Button variant="ghost" size="sm" className="ob-link" disabled={saving} onClick={() => setAsk(true)}>{tr('跳过')}</Button>
          {guide.available && <Button variant="accent" className="ob-next" disabled={saving} onClick={guide.start}>{guide.started ? tr('继续授权') : tr('开始授权')}</Button>}
        </> : <p className="ob-done" role="status"><Icon name="check-circle" />{tr('已全部授权')}</p>}
      </footer>
      <Dialog
        {...containedProps} className="ob-skip-dialog" open={ask} onOpenChange={setAsk} container={container} size={360}
        title={tr('跳过剩余授权')}
        description={tr('未授予权限的功能暂时无法使用，您可随时在 设置 › 权限 中进行授权。')}
        actions={<>
          <Button onClick={() => setAsk(false)}>{tr('取消')}</Button>
          <Button variant="accent" onClick={() => { setAsk(false); void proceed(); }}>{tr('确认')}</Button>
        </>}
      />
    </section>
  );
}
