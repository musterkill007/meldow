// @vitest-environment jsdom
import { useState } from 'react';
import { afterEach, beforeAll, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { OinkProvider } from 'oink-ui';
import { setLanguage, tr } from '../i18n';
import { agent } from '../api/store';
import type { DeviceCardsView } from '../api/cards';
import type { InputSettings } from '../api/types';
import { SettingsNav } from './SettingsNav';
import { sectionsFor, settingsIndex, type SectionId } from './schema';

beforeAll(() => {
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: true, addEventListener() {}, removeEventListener() {} }) });
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
});
afterEach(() => {
  cleanup();
  agent.adopt('input', null);
  agent.adopt('cards', null);
  agent.adopt('permissions', []);
});

function Rail({ platform, jump }: { platform: 'win' | 'mac'; jump: (section: SectionId) => void }) {
  const [query, setQuery] = useState('');
  return <OinkProvider defaultMotion="reduced">
    <SettingsNav platform={platform} query={query} onQuery={setQuery} active="general" onJump={jump}/>
  </OinkProvider>;
}

it.each(['zh-Hans', 'en', 'ja', 'ko'])('keeps all applicable categories and their original controls in %s', language => {
  setLanguage(language);
  for (const platform of ['mac', 'win'] as const) {
    const { unmount } = render(<Rail platform={platform} jump={vi.fn()}/>);
    const buttons = within(screen.getByRole('navigation')).getAllByRole('button');
    const sections = sectionsFor(platform);
    expect(buttons).toHaveLength(platform === 'mac' ? 9 : 8);
    expect(buttons.map(b => b.textContent)).toEqual(sections.map(s => s.title));
    const { entries } = settingsIndex(platform, '', agent.get(), true);
    expect(entries.flatMap(s => s.groups.flatMap(g => g.items.map(i => i.id))))
      .toEqual(sections.flatMap(s => s.items.map(i => i.id)));
    unmount();
  }
});

it.each(['mac', 'win'] as const)('finds device shortcuts and moves focus between matching categories on %s', platform => {
  setLanguage('en');
  agent.adopt('input', { hotkeys: [{ device: 'peer', action: 'move_pointer_to', enabled: false, keys: [] }] } as unknown as InputSettings);
  agent.adopt('cards', { cards: [{ device: 'peer', name: 'Studio North' }] } as unknown as DeviceCardsView);
  const jump = vi.fn();
  render(<Rail platform={platform} jump={jump}/>);
  const search = screen.getByRole('searchbox');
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
  expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Diagnostics' }));
  fireEvent.keyDown(document.activeElement!, { key: 'Home' });
  expect(document.activeElement).toBe(screen.getByRole('button', { name: 'General' }));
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
