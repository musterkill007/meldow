import type { LaunchAtLoginStatus } from '../api/types';
import { tr } from '../i18n';

/**
 * Why the launch-at-login switch cannot act, as the description of its row.
 * A switch that is greyed out with no reason beside it reads as a broken app.
 */
export function launchUnavailableReason(status: LaunchAtLoginStatus | null | undefined): string | undefined {
  if (status?.state !== 'unavailable') return undefined;
  // macOS runs a downloaded app from a temporary copy until it has been moved
  // in Finder, and only the app in Applications can register a login item.
  if (status.problem === 'installed_app_required') return tr('请先将 Meldow 移到「应用程序」文件夹，再重新打开');
  if (status.problem === 'main_app_required') return tr('测试版不支持开机自动启动');
  return tr('当前无法设置开机自动启动');
}
