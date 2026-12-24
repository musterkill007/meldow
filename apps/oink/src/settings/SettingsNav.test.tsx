// @vitest-environment jsdom
import { useState } from 'react';
import { afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { OinkProvider } from 'oink-ui';
import { setLanguage, tr } from '../i18n';
import { agent } from '../api/store';
import type { DeviceCardsView } from '../api/cards';
import type { InputSettings } from '../api/types';
import { SettingsNav } from './SettingsNav';
import { sectionsFor, settingsIndex, type SectionId } from './schema';
import { sponsorList } from '../sponsor/remoteList';

vi.mock('../sponsor/remoteList', () => ({ sponsorList: vi.fn() }));

beforeAll(() => {
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: true, addEventListener() {}, removeEventListener() {} }) });
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
});
beforeEach(() => { vi.mocked(sponsorList).mockResolvedValue(null); });
afterEach(() => {
  cleanup();
  agent.adopt('input', null);
  agent.adopt('cards', null);
  agent.adopt('permissions', []);
  agent.adopt('report', null);
});

function Rail({ platform, jump }: { platform: 'win' | 'mac'; jump: (section: SectionId) => void }) {
  const [query, setQuery] = useState('');
  return <OinkProvider defaultMotion="reduced">
    <SettingsNav platform={platform} query={query} onQuery={setQuery} active="general" onJump={jump}/>
  </OinkProvider>;
}

it.each(['zh-Hans', 'en'])('keeps all applicable categories and their original controls in %s', language => {
  setLanguage(language);
  for (const platform of ['mac', 'win'] as const) {
    const { unmount } = render(<Rail platform={platform} jump={vi.fn()}/>);
    const buttons = within(screen.getByRole('navigation')).getAllByRole('button');
    const sections = sectionsFor(platform);
    expect(buttons).toHaveLength(platform === 'mac' ? 10 : 9);
    expect(buttons.map(b => b.textContent)).toEqual(sections.map(s => s.title));
    const { entries } = settingsIndex(platform, '', agent.get(), true, { sponsor: true, reports: true });
    expect(entries.flatMap(s => s.groups.flatMap(g => g.items.map(i => i.id))))
      .toEqual(sections.flatMap(s => s.items.map(i => i.id)));
    unmount();
  }
});

it('lists the file service permission and the uninstall only in a build that ships their program', () => {
  setLanguage('en');
  const entries = (state: 'unsupported' | 'error' | null, query = '') => settingsIndex('mac', query, {
    ...agent.get(), fileProvider: state && { state, needed: false, opening: false, detail: null },
  }, true).entries;
  const listed = (state: 'unsupported' | 'error' | null) => entries(state)
    .flatMap(section => section.groups.flatMap(group => group.items.map(item => item.id)))
    .filter(id => id === 'perm-files' || id === 'uninstall');
  expect(listed('unsupported')).toEqual([]);
  // A provider that failed is still this build's to repair, and so is one not reported yet.
  expect(listed('error')).toEqual(['perm-files', 'uninstall']);
  expect(listed(null)).toEqual(['perm-files', 'uninstall']);

  const about = (state: 'unsupported' | 'error') => entries(state, 'uninstall').find(section => section.id === 'about')!.matched;
  expect(about('unsupported')).toBe(false);
  expect(about('error')).toBe(true);
});

it('offers to hide the sponsor button only in a build that shows one', async () => {
  setLanguage('en');
  const listed = (sponsor: boolean) => settingsIndex('mac', '', agent.get(), true, { sponsor }).entries
    .flatMap(section => section.groups.flatMap(group => group.items.map(item => item.id))).includes('hideSponsor');
  expect(listed(false)).toBe(false);
  expect(listed(true)).toBe(true);

  const appearance = () => screen.getByRole('button', { name: 'Appearance' }) as HTMLButtonElement;
  const first = render(<Rail platform="mac" jump={vi.fn()}/>);
  fireEvent.change(screen.getByRole('searchbox'), { target: { value: 'Hide sponsor button' } });
  await waitFor(() => expect(sponsorList).toHaveBeenCalled());
  expect(appearance().disabled).toBe(true);
  first.unmount();

  vi.mocked(sponsorList).mockResolvedValue([{ id: 'link', name: { default: 'Support' },
    icon: 'data:image/png;base64,aWNvbg==', action: { type: 'link', url: 'https://example.org/support' } }]);
  render(<Rail platform="mac" jump={vi.fn()}/>);
  fireEvent.change(screen.getByRole('searchbox'), { target: { value: 'Hide sponsor button' } });
  await waitFor(() => expect(appearance().disabled).toBe(false));
});

it.each([
  [null, false],
  [{ configured: false, delivery_disabled: true, choice: 'denied' }, false],
  [{ configured: true, delivery_disabled: true, choice: 'denied' }, false],
  [{ configured: true, delivery_disabled: false, choice: 'unasked' }, true],
  [{ configured: false, delivery_disabled: true, choice: 'granted' }, true],
] as const)('lists the report switch only while it has a use: %j', (report, listed) => {
  setLanguage('en');
  agent.adopt('report', report && { configured: report.configured, delivery_disabled: report.delivery_disabled,
    consent: { choice: report.choice, policy_version: 3, generation: 1 } });
  const diagnostics = (query: string) => settingsIndex('mac', query, agent.get(), true).entries.find(section => section.id === 'diagnostics')!;
  expect(diagnostics('').groups.flatMap(group => group.items.map(item => item.id)).includes('crashReports')).toBe(listed);
  expect(diagnostics(tr('上报崩溃记录和性能数据')).matched).toBe(listed);
  // The privacy notice is found through About either way.
  expect(settingsIndex('mac', 'privacy policy', agent.get(), true).entries.find(section => section.id === 'about')!.matched).toBe(true);
});

it.each(['mac', 'win'] as const)('finds device shortcuts and moves focus between matching categories on %s', platform => {
  setLanguage('en');
  agent.adopt('input', { hotkeys: [{ device: 'peer', action: 'move_pointer_to', enabled: false, keys: [] }] } as unknown as InputSettings);
  agent.adopt('cards', { cards: [{ device: 'peer', name: 'Studio North' }] } as unknown as DeviceCardsView);
  const jump = vi.fn();
  render(<Rail platform={platform} jump={jump}/>);
  const search = screen.getByRole('searchbox');
  expect(fireEvent.keyDown(window, { key: 'f', metaKey: true, ctrlKey: true })).toBe(true);
  expect(document.activeElement).not.toBe(search);
  fireEvent.keyDown(window, { key: 'f', metaKey: platform === 'mac', ctrlKey: platform === 'win' });
  expect(document.activeElement).toBe(search);
  fireEvent.change(search, { target: { value: 'Studio North' } });
  const results = screen.getByRole('button', { name: 'Shortcuts' });
  expect(results.getAttribute('aria-current')).toBe('true');
  expect(results.textContent).toContain('1');
  fireEvent.keyDown(search, { key: 'Enter' });
  expect(jump).toHaveBeenCalledExactlyOnceWith('shortcuts');
  fireEvent.keyDown(search, { key: 'ArrowDown' });
  expect(document.activeElement).toBe(results);
  fireEvent.keyDown(results, { key: 'Escape' });
  expect(document.activeElement).toBe(search);
  fireEvent.keyDown(search, { key: 'Escape' });
  expect((search as HTMLInputElement).value).toBe('');
  fireEvent.keyDown(search, { key: 'ArrowUp' });
  expect(document.activeElement).toBe(screen.getByRole('button', { name: 'About' }));
  fireEvent.keyDown(document.activeElement!, { key: 'Home' });
  expect(document.activeElement).toBe(screen.getByRole('button', { name: 'General' }));
});

it.each([
  [null, false], ['NotApplicable', false], ['NotDetermined', true], ['Denied', true], ['Granted', true],
] as const)('keeps the rail and pane aligned for local network permission %s', (state, applicable) => {
  setLanguage('en');
  agent.adopt('permissions', state ? [{ kind: 'local_network', state, required: false }] : []);
  const snapshot = agent.get();
  const query = tr('本地网络');
  const rail = settingsIndex('mac', query, snapshot);
  // App derives the pane's permission from this same snapshot. Both an
  // unreported permission and NotApplicable map to not_required.
  const pane = settingsIndex('mac', query, snapshot, applicable);
  const counts = (entries: typeof pane.entries) => entries.map(({ id, matched, count }) => [id, matched, count]);
  expect(counts(rail.entries)).toEqual(counts(pane.entries));
  expect(rail.entries.find(section => section.id === 'permissions')).toMatchObject({
    matched: applicable, count: applicable ? 1 : 0,
  });
});

it('keeps unavailable network permission out of search, and ignores Find while recording shortcuts', () => {
  setLanguage('en');
  const jump = vi.fn();
  render(<><button data-recording="">Recording</button><Rail platform="mac" jump={jump}/></>);
  const recorder = screen.getByText('Recording');
  recorder.focus();
  fireEvent.keyDown(recorder, { key: 'f', metaKey: true });
  expect(document.activeElement).toBe(recorder);
  const search = screen.getByRole('searchbox');
  fireEvent.change(search, { target: { value: tr('本地网络') } });
  expect((screen.getByRole('button', { name: 'Permissions' }) as HTMLButtonElement).disabled).toBe(true);
  fireEvent.keyDown(search, { key: 'Enter' });
  expect(jump).not.toHaveBeenCalled();
});
