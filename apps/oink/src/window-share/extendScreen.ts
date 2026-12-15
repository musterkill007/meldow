import { tr } from '../i18n';

/** Whether a paired device can show this Mac's extended display. */
export type ExtendScreenStatus = 'checking' | 'supported' | 'unsupported' | 'unavailable';

/** The entry's label; a peer that only knows the first window-share release must update first. */
export function extendScreenLabel(status: ExtendScreenStatus | undefined): string {
  return status === 'supported' ? tr('开启扩展屏')
    : status === 'unsupported' ? tr('开启扩展屏（显示桌面的设备需更新 Meldow）')
    : status === 'unavailable' ? tr('扩展屏暂不可用') : tr('正在检查扩展屏支持…');
}
