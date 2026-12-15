import { expect, it } from 'vitest';
import { setLanguage } from '../i18n';
import { shareErrorText } from './errors';

it('explains actionable extended-display failures and keeps other errors verbatim', () => {
  setLanguage('en');
  expect(shareErrorText('extended_display_in_use_by_other_app: stop the extended display in the other app first'))
    .toBe('Stop the extended display in the other app, then try again.');
  expect(shareErrorText('stale_extended_display: an earlier extended display is still registered; restart the Mac to clear it'))
    .toBe('The previous extended display was not closed properly. Restart the Mac, then share again.');
  expect(shareErrorText('extended_display_unsupported: the paired device must update Meldow to show this Mac\'s extended display'))
    .toBe('Update Meldow on the viewing device to use extended displays.');
  expect(shareErrorText('virtual_display_unavailable: this macOS version does not support extended displays'))
    .toBe('This version of macOS does not support extended-display sharing.');
  expect(shareErrorText('extended_display_not_dedicated: the extended display is mirrored or overlaps another screen'))
    .toBe('The extended display was mirrored or overlapped another screen, so capture stopped. Turn off mirroring in System Settings › Displays on the Mac, then open it again.');
  expect(shareErrorText('The paired connection closed')).toBe('The paired connection closed');
});
