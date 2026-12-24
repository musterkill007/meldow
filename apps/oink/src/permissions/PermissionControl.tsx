import { Icon } from 'oink-ui';
import { tr } from '../i18n';
import type { PermissionId } from '../settings/prefs';
import type { PermState } from '../settings/SettingsPage';
import type { useGrant } from '../settings/useGrant';
import { PermissionButton } from './PermissionRow';

/** Whether a click can still get this permission. */
export function canGrant(id: PermissionId, state: PermState) {
  return state === 'denied' || state === 'not_granted' || state === 'not_determined' || (id === 'audio' && state === 'unknown');
}

/** What is left to do when the permission is there and does not work. It takes
 * the place of the description, which has the room for it. */
export function permissionProblem(id: PermissionId, state: PermState) {
  if (state !== 'restart_required') return undefined;
  return id === 'files' ? tr('文件服务不可用，请重新打开 Meldow')
    : tr('已授权，但键鼠尚未恢复。请重新打开 Meldow。');
}

/** `quiet` leaves the accent to another button of the page. */
export function PermissionControl({ id, state, grant, quiet }: { id: PermissionId; state: PermState; grant: ReturnType<typeof useGrant>; quiet?: boolean }) {
  if (state === 'restart_required') return <span className="setp__note permission-restart" role="status"><Icon name="alert"/>{tr('需要重新打开')}</span>;
  if (state === 'unsupported') return <span className="setp__note">{tr('此设备不支持')}</span>;
  if (state === 'not_required') return <span className="setp__note">{tr('无需授权')}</span>;
  if (state === 'granted') return <span className="ob-granted setp__granted"><Icon name="check-circle"/>{tr('已授权')}</span>;
  if (!canGrant(id, state)) return <span className="setp__note">{tr('不可用')}</span>;
  const fallback = grant.requested.has(id) && grant.canOpenSettings;
  return <PermissionButton variant={quiet ? 'soft' : 'accent'} loading={grant.pending.has(id)} onClick={() => grant.grant(id)}>
    {id === 'files' ? tr('启用') : fallback || (id === 'network' && state === 'denied') ? tr('打开设置') : tr('前往授权')}
  </PermissionButton>;
}
