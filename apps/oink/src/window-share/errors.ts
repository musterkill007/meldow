import { tr, type MessageKey } from '../i18n';

/** Native failures that a person can act on; anything else is shown as reported. */
const KNOWN: ReadonlyArray<readonly [string, MessageKey]> = [
  ['stale_extended_display', '上一次的扩展屏没有正常关闭，请重启 Mac 后再共享'],
  ['extended_display_busy', 'Mac 暂时没有响应，请稍后再共享'],
  ['virtual_display_unavailable', '此 macOS 版本不支持扩展屏共享'],
  ['accessibility_permission_required', '请在 Mac 的“系统设置 › 隐私与安全性 › 辅助功能”中允许 Oink'],
  ['screen_recording_permission_required', '请在 Mac 的“系统设置 › 隐私与安全性 › 屏幕录制”中允许 Oink'],
  ['exit full screen on the Mac', '请先在 Mac 上退出这个窗口的全屏'],
];

export function shareErrorText(error: string): string {
  const known = KNOWN.find(([marker]) => error.startsWith(marker));
  return known ? tr(known[1]) : error;
}
