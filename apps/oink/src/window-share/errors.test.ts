import { expect, it } from 'vitest';
import { setLanguage } from '../i18n';
import { needsLocalNetwork, shareErrorText } from './errors';

it('explains actionable extended-display failures and keeps other errors verbatim', () => {
  setLanguage('en');
  expect(shareErrorText('extended_display_in_use_by_other_app: stop the extended display in the other app first'))
    .toBe('Stop the extended display in the other app, then try again.');
  expect(shareErrorText('stale_extended_display: an earlier extended display is still registered; restart the Mac to clear it'))
    .toBe('The previous extended display was not closed properly. Restart the Mac, then share again.');
  expect(shareErrorText('extended_display_unsupported: the paired device must update Meldow to show this Mac\'s extended display'))
    .toBe('Update Meldow on the other computer to use the extended display in this direction.');
  expect(shareErrorText('virtual_display_unavailable: this macOS version does not support extended displays'))
    .toBe('This version of macOS does not support extended-display sharing.');
  expect(shareErrorText('extended_display_not_dedicated: the extended display is mirrored or overlaps another screen'))
    .toBe('The extended display was mirrored or overlapped another screen, so capture stopped. Turn off mirroring in System Settings › Displays on the Mac, then open it again.');
  expect(shareErrorText('The paired connection closed')).toBe('The paired connection closed');
});

it.each(['en', 'zh-Hans'] as const)('translates source errors without assuming the sender is a Mac in %s', language => {
  setLanguage(language);
  for (const marker of ['display_request_denied', 'display_request_unsupported', 'display_driver_busy', 'display_driver_missing',
    'display_driver_unmanaged', 'display_source_hardware_unsupported', 'display_first_use_unconfirmed', 'display_driver_failed']) {
    const detail = shareErrorText(marker + ': backend detail');
    expect(detail).not.toMatch(/Mac|backend detail/);
    expect(detail).toMatch(language === 'en' ? /[a-z]/ : /[一-龥]/);
  }
  expect(shareErrorText('display_driver_missing: install or repair'))
    .toMatch(language === 'en' ? /Settings .* Layout.*install, update or repair/ : /设置.*布局.*安装、更新或修复/);
  expect(shareErrorText('display_request_denied: no grant'))
    .toMatch(language === 'en' ? /right-click the viewing device.*Allow display requests and input/ : /右键点击接收画面的设备.*允许这台设备发起扩展屏并回传键鼠/);
  setLanguage('en');
});

it.each([
  ['independent_gives_screen', '这台电脑的桌面已经扩展过去了，把窗口直接拖到扩展屏上就行。',
    'This computer’s desktop is already extended. Drag the window onto the extended display.'],
  ['independent_gives_windows', '请先送回独立窗口，再扩展桌面。', 'Return the separate windows before extending the desktop.'],
  ['independent_other_peer', '正在和另一台电脑共享，请先停止。', 'Sharing with another computer is in progress. Stop it first.'],
  ['window video connection timed out', '画面没能接通，请重试。', 'The picture did not come through. Try again.'],
  ['window video connection was interrupted', '和另一台电脑的网络断开了，请检查网络后重新开启。',
    'The network connection to the other computer was lost. Check the network, then start again.'],
  ['display_move_unsupported', '请在显示画面的电脑上更新 Meldow，再选择显示器。',
    'Update Meldow on the computer that shows the picture, then choose a monitor.'],
  ['display_monitor_missing', '这块显示器已断开，请另选一块。', 'This monitor is no longer connected. Choose another one.'],
])('says in both languages what %s asks for', (marker, zh, en) => {
  setLanguage('zh-Hans');
  expect(shareErrorText(marker + ': backend detail')).toBe(zh);
  setLanguage('en');
  expect(shareErrorText(marker + ': backend detail')).toBe(en);
});

it('recognizes only the local network refusal among native failures', () => {
  expect(needsLocalNetwork('local_network_permission_required')).toBe(true);
  expect(needsLocalNetwork('the H.264 decoder keeps failing')).toBe(false);
  expect(needsLocalNetwork(null)).toBe(false);
});
