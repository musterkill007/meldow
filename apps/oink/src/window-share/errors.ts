import { tr, type MessageKey } from '../i18n';

/** Native failures that a person can act on; anything else is shown as reported. */
const KNOWN: ReadonlyArray<readonly [string, MessageKey]> = [
  ['stale_extended_display', '上一次的扩展屏没有正常关闭，请重启 Mac 后再共享'],
  ['extended_display_busy', 'Mac 暂时没有响应，请稍后再共享'],
  ['virtual_display_unavailable', '此 macOS 版本不支持扩展屏共享'],
  ['accessibility_permission_required', '请在 Mac 的“系统设置 › 隐私与安全性 › 辅助功能”中允许 Oink'],
  ['screen_recording_permission_required', '请在 Mac 的“系统设置 › 隐私与安全性 › 屏幕录制”中允许 Oink'],
  ['window_full_screen', '请先在 Mac 上退出这个窗口的全屏'],
  ['window_unavailable', '这个窗口已关闭或无法共享，请点“刷新”后重新选择'],
  ['window_not_controllable', '这个窗口不能移到扩展屏，请选择其他窗口'],
  ['window_ambiguous', '无法确定要共享的窗口，请点“刷新”后重新选择'],
  ['window_move_failed', '无法把这个窗口移到扩展屏，请稍后重试或选择其他窗口'],
];

export function shareErrorText(error: string): string {
  const known = KNOWN.find(([marker]) => error.startsWith(marker));
  return known ? tr(known[1]) : error;
}
