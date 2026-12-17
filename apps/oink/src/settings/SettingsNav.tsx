import { useEffect, useRef, type KeyboardEvent } from 'react';
import { SearchInput } from 'oink-ui';
import { useAgent } from '../api/store';
import { formatNumber, tr, useLanguage } from '../i18n';
import type { Platform } from '../window/DesktopWindow';
import { navigationGroups, settingsText } from './organization';
import { settingsIndex, type SectionId } from './schema';
import { useSponsorItems } from '../sponsor/Sponsor';

export function SettingsNav({ platform, query, onQuery, active, onJump }: {
  platform: Platform;
  query: string;
  onQuery: (q: string) => void;
  active: SectionId;
  onJump: (id: SectionId) => void;
}) {
  useLanguage();
  const search = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLElement>(null);
  const sponsor = useSponsorItems().items.length > 0;
  const { entries } = settingsIndex(platform, query, useAgent(), undefined, { sponsor });
  const first = entries.find(s => s.matched);
  const current = entries.find(s => s.id === active && s.matched) ?? first;
  const searching = !!query.trim();

  useEffect(() => {
    const focusSearch = (event: globalThis.KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || event.altKey || event.shiftKey ||
        event.metaKey !== (platform === 'mac') || event.ctrlKey !== (platform === 'win') ||
        event.key.toLowerCase() !== 'f') return;
      if (document.querySelector('[aria-modal="true"], [data-recording]') || search.current?.closest('[inert]')) return;
      event.preventDefault();
      search.current?.focus();
      search.current?.select();
    };
    window.addEventListener('keydown', focusSearch);
    return () => window.removeEventListener('keydown', focusSearch);
  }, [platform]);

  useEffect(() => {
    if (!current || document.activeElement === search.current) return;
    const button = list.current?.querySelector<HTMLElement>('[aria-current]');
    const rail = button?.closest<HTMLElement>('.win__side-clip');
    if (!button || !rail || list.current?.contains(document.activeElement)) return;
    const item = button.getBoundingClientRect();
    const bounds = rail.getBoundingClientRect();
    const top = Math.max(bounds.top, search.current?.getBoundingClientRect().bottom ?? 0) + 10;
    if (item.top < top) rail.scrollTop += item.top - top;
    else if (item.bottom > bounds.bottom) rail.scrollTop += item.bottom - bounds.bottom;
  }, [current?.id]);

  const move = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.defaultPrevented || event.nativeEvent.isComposing || event.altKey || event.ctrlKey || event.metaKey) return;
    const fromSearch = event.target === search.current;
    const { key } = event;
    if (!fromSearch && key === 'Escape') {
      event.preventDefault();
      search.current?.focus();
      return;
    }
    if (!['ArrowDown', 'ArrowUp'].includes(key) && (fromSearch || !['Home', 'End'].includes(key))) return;
    const buttons = Array.from(list.current?.querySelectorAll<HTMLButtonElement>('button:enabled') ?? []);
    if (!buttons.length) return;
    event.preventDefault();
    const index = buttons.indexOf(event.target as HTMLButtonElement);
    const next = key === 'Home' ? 0 : key === 'End' ? buttons.length - 1
      : key === 'ArrowDown' ? Math.min(index + 1, buttons.length - 1) : index < 0 ? buttons.length - 1 : index - 1;
    if (next < 0) search.current?.focus();
    else buttons[next].focus();
  };

  return <div className="setnav" onKeyDown={move}>
    <div className="setnav__find">
      <SearchInput ref={search} size="sm" className="setnav__search" pill={false}
        placeholder={tr('搜索设置')} aria-label={tr('搜索设置')} clearLabel={settingsText('clear')}
        aria-keyshortcuts={platform === 'mac' ? 'Meta+F' : 'Control+F'}
        suffix={!query && <kbd aria-hidden="true">{platform === 'mac' ? '⌘F' : 'Ctrl F'}</kbd>}
        value={query} onChange={onQuery} onSearch={() => { if (first) onJump(first.id); }}/>
    </div>
    <nav ref={list} aria-label={tr('设置章节')}>
      {navigationGroups.map(group => (
        <div className="setnav__group" key={group.label}>
          <div className="setnav__heading">{settingsText(group.label)}</div>
          <ul className="setnav__list">
            {entries.filter(s => group.sections.some(id => id === s.id)).map(s => (
              <li key={s.id}>
                <button type="button" className="setnav__item ok-focusable" aria-current={current?.id === s.id ? 'true' : undefined}
                  data-miss={s.matched ? undefined : ''} disabled={!s.matched} onClick={() => onJump(s.id)}>
                  <span aria-hidden="true" className="setnav__icon">{s.icon}</span>
                  <span className="setnav__name">{s.title}</span>
                  {searching && s.matched && <span className="setnav__count" aria-hidden="true">{formatNumber(s.count)}</span>}
                </button>
              </li>
            ))}
          </ul>
        </div>
      ))}
    </nav>
  </div>;
}
