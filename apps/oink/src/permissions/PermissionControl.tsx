import { Icon } from 'oink-ui';
import { tr } from '../i18n';
import type { PermissionId } from '../settings/prefs';
import type { PermState } from '../settings/SettingsPage';
import type { useGrant } from '../settings/useGrant';
import { PermissionButton } from './PermissionRow';

/** macOS applies a Screen Recording grant only to a Meldow started after it,
 * and reports nothing before that. Once asked, the row says what is left to do. */
export function awaitsReopen(id: PermissionId, state: PermState, grant: ReturnType<typeof useGrant>) {
  return id === 'screen' && state !== 'granted' && grant.requested.has(id);
}

export function PermissionControl({ id, state, grant }: { id: PermissionId; state: PermState; grant: ReturnType<typeof useGrant> }) {
  if (state === 'restart_required') return <span className="setp__note permission-restart" role="status"><Icon name="alert"/>{id === 'files' ? tr('文件服务不可用，请重新打开 Meldow') : tr('已授权。键鼠尚未恢复，请重新打开 Meldow。')}</span>;
  if (state === 'unknown' && id !== 'audio') return <span className="setp__note">{tr('不可用')}</span>;
  if (state === 'unsupported') return <span className="setp__note">{tr('此设备不支持')}</span>;
  if (state === 'not_required') return <span className="setp__note">{tr('无需授权')}</span>;
  if (state === 'granted') return <span className="ob-granted setp__granted"><Icon name="check-circle"/>{tr('已授权')}</span>;
  const fallback = grant.requested.has(id) && grant.canOpenSettings;
  return <PermissionButton variant="accent" loading={grant.pending.has(id)} onClick={() => grant.grant(id)}>
    {id === 'files' ? tr('启用') : fallback || (id === 'network' && state === 'denied') ? tr('打开设置') : tr('前往授权')}
  </PermissionButton>;
}
