import { tr } from '../i18n';

/** Whether a paired device can show this Mac's extended display. */
export type ExtendScreenStatus = 'checking' | 'supported' | 'unsupported' | 'unavailable';

/** The entry's label; a peer that only knows the first window-share release must update first. */
export function extendScreenLabel(status: ExtendScreenStatus | undefined, sourceName?: string): string {
  if (sourceName && status === 'supported') return tr('显示「{0}」的扩展桌面', sourceName);
  if (sourceName && status === 'unsupported') return tr('这台 Mac 暂不支持从显示端发起扩展，请在 Mac 上开启扩展屏。');
  return status === 'supported' ? tr('开启扩展屏')
    : status === 'unsupported' ? tr('开启扩展屏（显示桌面的设备需更新 Meldow）')
    : status === 'unavailable' ? tr('扩展屏暂不可用') : tr('正在检查扩展屏支持…');
}
