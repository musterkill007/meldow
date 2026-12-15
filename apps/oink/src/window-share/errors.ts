import { tr, type MessageKey } from '../i18n';

/** Native failures that a person can act on; anything else is shown as reported. */
const KNOWN: ReadonlyArray<readonly [string, MessageKey]> = [
  ['extended_display_in_use_by_other_app', '其他应用正在使用扩展屏，请先在该应用中停止扩展'],
  ['stale_extended_display', '上一次的扩展屏没有正常关闭，请重启 Mac 后再共享'],
  ['extended_display_busy', 'Mac 暂时没有响应，请稍后再共享'],
  ['virtual_display_unavailable', '此 macOS 版本不支持扩展屏共享'],
  ['extended_display_unsupported', '显示桌面的设备暂不支持扩展屏，请更新 Meldow 后再试'],
  ['extended_display_not_dedicated', '扩展屏处于镜像或与其他屏幕重叠，已停止采集。请在 Mac 的“系统设置 › 显示器”中取消镜像后重新开启'],
  ['screen_recording_permission_required', '请在 Mac 的“系统设置 › 隐私与安全性 › 屏幕录制”中允许 Meldow'],
];

export function shareErrorText(error: string): string {
  const known = KNOWN.find(([marker]) => error.startsWith(marker));
  return known ? tr(known[1]) : error;
}
