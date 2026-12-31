import { tr, type MessageKey } from '../i18n';

/** Native failures that a person can act on; anything else is shown as reported. */
const KNOWN: ReadonlyArray<readonly [string, MessageKey]> = [
  ['independent_busy', '请先停止独立窗口或扩展屏，再开始新的共享。'],
  ['independent_gives_screen', '这台电脑的桌面已经扩展过去了，把窗口直接拖到扩展屏上就行。'],
  ['independent_gives_windows', '请先送回独立窗口，再扩展桌面。'],
  ['independent_other_peer', '正在和另一台电脑共享，请先停止。'],
  ['independent_limit', '同时共享的窗口已达上限，请先送回一个窗口。'],
  ['independent_unavailable', '无法发送此窗口，请确认它仍然打开且支持移动。'],
  ['independent_connecting', '正在连接第一个窗口，请稍候。'],
  ['independent_unsupported', '请在两台电脑上使用支持独立窗口的版本，并检查直连状态。'],
  ['accessibility_required', '独立窗口需要键鼠控制权限。'],
  ['extended_display_in_use_by_other_app', '其他应用正在使用扩展屏，请先在该应用中停止扩展'],
  ['display_source_paused', '桌面来源已暂停共享。恢复共享后即可重新开启扩展屏。'],
  ['display_request_unsupported', '请在提供桌面的电脑上更新 Meldow，或从那台电脑开启扩展屏。'],
  ['display_request_busy', '已有扩展屏正在使用，请先停止当前扩展。'],
  ['display_request_denied', '请在提供桌面的电脑上右键点击接收画面的设备，选择“允许这台设备发起扩展屏并回传键鼠”。也可以从提供桌面的电脑直接开启。'],
  ['display_request_interrupted', '扩展请求已中断，请检查设备连接。'],
  ['display_request_timeout', '桌面来源未及时响应，请重试。'],
  ['display_request_revoked', '桌面来源已收回本机的扩展屏请求权限。'],
  ['display_move_unsupported', '请在显示画面的电脑上更新 Meldow，再选择显示器。'],
  ['display_monitor_missing', '这块显示器已断开，请另选一块。'],
  ['display_driver_busy', '正在处理虚拟显示器驱动，请等待当前操作完成后再重试。'],
  ['display_driver_missing', '请在提供桌面的电脑上打开 Meldow 的“设置 › 布局”，按“提供扩展屏”旁的提示安装、更新或修复驱动。'],
  ['display_driver_unmanaged', '提供桌面的电脑上已有其他应用安装的虚拟显示器驱动。Meldow 不会改动它，请先在原应用中卸载驱动。'],
  ['display_source_hardware_unsupported', '受硬件限制，所选电脑目前只能显示其他电脑的扩展桌面。'],
  ['display_first_use_unconfirmed', '请在提供桌面的电脑上打开 Meldow 的“设置 › 布局”，在“提供扩展屏”旁点击“检查屏幕”。'],
  ['display_driver_failed', '虚拟显示器未能启动。请在提供桌面的电脑上确认原有屏幕已恢复正常，再重试。'],
  ['stale_extended_display', '上一次的扩展屏没有正常关闭，请重启 Mac 后再共享'],
  ['extended_display_busy', 'Mac 暂时没有响应，请稍后再共享'],
  ['virtual_display_unavailable', '此 macOS 版本不支持扩展屏共享'],
  ['extended_display_unsupported', '请在另一台电脑上更新 Meldow，再使用这个方向的扩展屏。'],
  ['extended_display_not_dedicated', '扩展屏处于镜像或与其他屏幕重叠，已停止采集。请在 Mac 的“系统设置 › 显示器”中取消镜像后重新开启'],
  ['screen_recording_permission_required', '请在 Mac 的“系统设置 › 隐私与安全性 › 屏幕录制”中允许 Meldow'],
  ['screen_recording_reopen_required', '屏幕录制已允许，但 macOS 要求重新打开 Mac 上的 Meldow 才能生效'],
  ['window video connection timed out', '画面没能接通，请重试。'],
  ['window video connection was interrupted', '和另一台电脑的网络断开了，请检查网络后重新开启。'],
  ['window video connection did not recover', '和另一台电脑的网络断开了，请检查网络后重新开启。'],
];

/** The Mac that owns the desktop may not record its screen. Only a person at that Mac can change it. */
export const needsScreenRecording = (error: string | null | undefined) =>
  !!error?.startsWith('screen_recording_permission_required');

/** macOS keeps this Mac's Meldow from the local network. Only a person at this Mac can change it. */
export const needsLocalNetwork = (error: string | null | undefined) =>
  !!error?.startsWith('local_network_permission_required');

export function shareErrorText(error: string): string {
  const known = KNOWN.find(([marker]) => error.startsWith(marker));
  return known ? tr(known[1]) : error;
}

/** Keep the driver settings actionable even if another change is in progress. */
export function driverBusyText(detail?: string): string | undefined {
  if (detail?.startsWith('display_driver_busy') || detail?.startsWith('display_request_busy')) return shareErrorText(detail);
}
