// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import type { ReactNode } from 'react';
import { PromoArea } from '../window/PromoArea';
import { sponsorList } from './remoteList';
import { fallbackItems, localized, type SponsorItem } from './list';
import { setLanguage } from '../i18n';

const openUrl = vi.hoisted(() => vi.fn().mockResolvedValue(undefined));
vi.mock('./remoteList', () => ({ sponsorList: vi.fn() }));
vi.mock('../api/client', () => ({ shell: { openUrl } }));
vi.mock('../api/store', () => ({ agent: { fail: vi.fn() } }));
vi.mock('oink-ui', () => ({
  Dialog: ({ title, children, actions }: { title: string; children: ReactNode; actions: ReactNode }) => <div role="dialog" aria-label={title}>{children}{actions}</div>,
  Button: ({ children, onClick, 'aria-label': label }: { children: ReactNode; onClick?: () => void; 'aria-label'?: string }) => <button onClick={onClick} aria-label={label}>{children}</button>,
  DropdownMenu: ({ children, trigger }: { children: ReactNode; trigger: ReactNode }) => <div>{trigger}<div role="menu">{children}</div></div>,
  MenuItem: ({ icon, children, onSelect }: { icon: ReactNode; children: ReactNode; onSelect: () => void }) => <button role="menuitem" onClick={onSelect}>{icon}{children}</button>,
  Tooltip: ({ children }: { children: ReactNode }) => children,
}));
const remote: SponsorItem[] = [
  { id: 'link', name: { default: 'Cloud link', locales: { zh: '云端链接' } }, icon: 'data:image/png;base64,aWNvbg==', action: { type: 'link', url: 'https://example.org/support' } },
  { id: 'qr', name: { default: 'Cloud QR', locales: { zh: '云端扫码' } }, icon: 'data:image/png;base64,aWNvbg==', action: { type: 'qr', image: 'data:image/png;base64,cXI=', caption: { default: 'Scan to support', locales: { zh: '扫码支持' } } } },
];
beforeEach(() => { vi.mocked(sponsorList).mockReset(); openUrl.mockClear(); setLanguage('en'); });
afterEach(cleanup);

it('does not advertise an upstream service while pending and preserves manifest order', async () => {
  let complete!: (items: SponsorItem[] | null) => void;
  vi.mocked(sponsorList).mockReturnValue(new Promise(resolve => { complete = resolve; }));
  render(<PromoArea />);
  expect(screen.queryByRole('menu')).toBeNull();
  expect(fallbackItems).toEqual([]);
  expect(openUrl).not.toHaveBeenCalled();
  await act(async () => complete(remote));
  expect(screen.getAllByRole('menuitem').map(node => node.textContent)).toEqual(['Cloud link', 'Cloud QR']);
  const icon = screen.getAllByRole('menuitem')[0].querySelector('img')!;
  expect(icon.getAttribute('src')).toBe(remote[0].icon);
  expect(icon.getAttribute('width')).toBe('20');
  fireEvent.click(screen.getByRole('menuitem', { name: 'Cloud link' }));
  expect(openUrl).toHaveBeenLastCalledWith('https://example.org/support');
  fireEvent.click(screen.getByRole('menuitem', { name: 'Cloud QR' }));
  expect(screen.getByRole('dialog').getAttribute('aria-label')).toBe('Cloud QR');
  expect(screen.getByRole('img').getAttribute('src')).toBe('data:image/png;base64,cXI=');
  expect(screen.getByText('Scan to support')).toBeTruthy();
});

it.each([null, []])('stays hidden for an unavailable or empty remote list: %s', async items => {
  vi.mocked(sponsorList).mockResolvedValue(items);
  render(<PromoArea />); await act(async () => {});
  expect(screen.queryByRole('menu')).toBeNull();
});

it('updates names and dialog captions immediately on locale changes and falls back to default', async () => {
  vi.mocked(sponsorList).mockResolvedValue(remote);
  render(<PromoArea />); await act(async () => {});
  act(() => setLanguage('zh-Hans'));
  fireEvent.click(screen.getByRole('menuitem', { name: '云端扫码' }));
  expect(screen.getByRole('dialog').getAttribute('aria-label')).toBe('云端扫码');
  expect(screen.getByText('扫码支持')).toBeTruthy();
  act(() => setLanguage('en'));
  expect(screen.getByRole('menuitem', { name: 'Cloud link' })).toBeTruthy();
  expect(screen.getByRole('dialog').getAttribute('aria-label')).toBe('Cloud QR');
  expect(screen.getByText('Scan to support')).toBeTruthy();
  expect(localized({ default: 'Default', locales: { en: 'English', zh: '中文' } }, 'en')).toBe('English');
  expect(localized({ default: 'Default', locales: { en: 'English', zh: '中文' } }, 'zh-Hans')).toBe('中文');
  expect(localized({ default: 'Default', locales: { zh: '中文' } }, 'en')).toBe('Default');
});

it('shows the white QR box and hides a broken preview without another sponsor', async () => {
  vi.mocked(sponsorList).mockResolvedValue(remote);
  const style = document.createElement('style');
  style.textContent = readFileSync('src/sponsor/sponsor.css', 'utf8'); document.head.append(style);
  render(<div data-theme="dark"><PromoArea /></div>); await act(async () => {});
  fireEvent.click(screen.getByRole('menuitem', { name: 'Cloud QR' }));
  const image = screen.getByRole('img');
  expect(getComputedStyle(image).backgroundColor).toBe('rgb(255, 255, 255)');
  expect(getComputedStyle(image).width).toBe('220px');
  expect(getComputedStyle(image).height).toBe('220px');
  fireEvent.error(image);
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(screen.queryByRole('menu')).toBeNull();
  style.remove();
});

it('preserves the hide-sponsor preference', async () => {
  vi.mocked(sponsorList).mockResolvedValue(remote);
  render(<PromoArea sponsor={false} />); await act(async () => {});
  expect(screen.queryByRole('menu')).toBeNull();
  expect(screen.queryByRole('button', { name: 'GitHub' })).toBeNull();
});
