import { expect, it } from 'vitest';
import { setLanguage } from '../i18n';
import { shareErrorText } from './errors';

it('explains actionable extended-display failures and keeps other errors verbatim', () => {
  setLanguage('en');
  expect(shareErrorText('stale_extended_display: an earlier extended display is still registered; restart the Mac to clear it'))
    .toBe('The previous extended display was not closed properly. Restart the Mac, then share again.');
  expect(shareErrorText('accessibility_permission_required: allow Oink'))
    .toBe('Allow Oink in System Settings › Privacy & Security › Accessibility on the Mac.');
  expect(shareErrorText('window_full_screen: exit full screen on the Mac before sharing this window'))
    .toBe('Exit full screen for this window on the Mac first.');
  expect(shareErrorText('window_unavailable: the shared window is no longer available'))
    .toBe('This window was closed or cannot be shared. Click Refresh and choose again.');
  expect(shareErrorText('window_unavailable: The source window is no longer available'))
    .toBe('This window was closed or cannot be shared. Click Refresh and choose again.');
  expect(shareErrorText('window_not_controllable: the shared window cannot be controlled through Accessibility'))
    .toBe('This window cannot be moved to the extended display. Choose another window.');
  expect(shareErrorText('window_move_failed: the shared window did not move to the extended display'))
    .toBe('The window could not be moved to the extended display. Try again later or choose another window.');
  expect(shareErrorText('The paired connection closed')).toBe('The paired connection closed');
});
