import { expect, it } from 'vitest';
import { setLanguage } from '../i18n';
import { shareErrorText } from './errors';

it('explains actionable extended-display failures and keeps other errors verbatim', () => {
  setLanguage('en');
  expect(shareErrorText('stale_extended_display: an earlier extended display is still registered; restart the Mac to clear it'))
    .toBe('The previous extended display was not closed properly. Restart the Mac, then share again.');
  expect(shareErrorText('accessibility_permission_required: allow Oink'))
    .toBe('Allow Oink in System Settings › Privacy & Security › Accessibility on the Mac.');
  expect(shareErrorText('exit full screen on the Mac before sharing this window'))
    .toBe('Exit full screen for this window on the Mac first.');
  expect(shareErrorText('The paired connection closed')).toBe('The paired connection closed');
});
