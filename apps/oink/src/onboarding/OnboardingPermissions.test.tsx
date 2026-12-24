// @vitest-environment jsdom
import { afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { OinkProvider } from 'oink-ui';
import { setLanguage } from '../i18n';
import { agent } from '../api/store';
import { api } from '../api/client';
import type { LaunchAtLoginStatus } from '../api/types';
import type { PermissionId, PrefsApi } from '../settings/prefs';
import type { PermState } from '../settings/SettingsPage';
import { OnboardingPermissions } from './OnboardingPermissions';

vi.mock('oink-ui', async importOriginal => ({ ...await importOriginal<typeof import('oink-ui')>(), speed: () => 0 }));

vi.mock('../api/store', () => ({ agent: { fail: vi.fn(), query: vi.fn().mockResolvedValue(undefined) } }));
beforeAll(() => {
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: true, addEventListener() {}, removeEventListener() {} }) });
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
});
beforeEach(() => { setLanguage('en'); vi.clearAllMocks(); });
afterEach(() => { cleanup(); vi.useRealTimers(); });
const disabled: LaunchAtLoginStatus = { state: 'disabled', problem: null, configured: false };
const missing = { accessibility: 'not_granted', network: 'not_required', files: 'unsupported', audio: 'not_required', screen: 'not_required' } as const;
const granted = { ...missing, accessibility: 'granted' } as const;
function fixture(status: LaunchAtLoginStatus|null = disabled) {
  const preferences = { launchStatus: status, confirmLaunchAtLogin: vi.fn().mockResolvedValue(undefined) } as unknown as PrefsApi;
  const props = { preferences, perms: missing as Record<PermissionId, PermState>, onGrant: vi.fn(), onOpenSettings: vi.fn(), onDone: vi.fn(), container: null, leaving: false };
  const view = () => <OinkProvider defaultMotion="reduced"><OnboardingPermissions {...props}/></OinkProvider>;
  return { props, view, save: vi.mocked(preferences.confirmLaunchAtLogin) };
}
async function skip() {
  fireEvent.click(screen.getByRole('button', { name: 'Skip' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Confirm' }));
}

it.each([
  ['zh-Hans', '按需为这台 Mac 授权。跳过的权限可稍后在 Meldow 设置中开启。'],
  ['en', 'Grant access for the features you use on this Mac. You can finish later in Meldow Settings.'],
])('keeps only the permission summary in the %s subtitle', (lang, subtitle) => {
  setLanguage(lang);
  const {view}=fixture(); render(view());
  expect(document.querySelector('.ob-perms .ob-sub')?.textContent).toBe(subtitle);
});

it('puts the macOS switch first in the shared permission list and applies only on confirmed Skip', async () => {
  const { view, props, save } = fixture(); render(view());
  const toggle = screen.getByRole('switch', {name:'Launch at login'}) as HTMLInputElement;
  expect(toggle.checked).toBe(true);
  expect(document.querySelectorAll('.ob-perms__card')).toHaveLength(1);
  const rows = document.querySelectorAll('.ob-perms__card > .permission-row');
  expect([...rows].map(row => row.querySelector('.ok-row__label')?.textContent)).toEqual(['Launch at login', 'Keyboard and mouse control']);
  expect(rows[0].contains(toggle)).toBe(true);
  expect(rows[0].querySelector('.ok-row__desc')?.textContent).toBe('Starts Meldow in the background at startup');
  fireEvent.click(toggle);
  expect(save).not.toHaveBeenCalled(); expect(props.onGrant).not.toHaveBeenCalled();
  expect(screen.queryByText('All permissions granted')).toBeNull();
  fireEvent.click(screen.getByRole('button', {name:'Skip'}));
  fireEvent.click(await screen.findByRole('button', {name:'Cancel'}));
  expect(save).not.toHaveBeenCalled();
  await skip();
  await waitFor(() => expect(save).toHaveBeenCalledExactlyOnceWith(false));
  expect(props.onDone).toHaveBeenCalledTimes(1);
});

it('lists the file service only in a build that ships it', () => {
  const labels = () => [...document.querySelectorAll('.ob-perms__card .ok-row__label')].map(label => label.textContent);
  const { view, props } = fixture(); const { rerender } = render(view());
  // The self-signed package has no File Provider, and reopening Meldow brings none.
  expect(labels()).not.toContain('File Provider');
  props.perms = { ...missing, files: 'denied' }; rerender(view());
  expect(labels()).toContain('File Provider');
  expect(screen.getByRole('button', { name: 'Enable' })).toBeTruthy();
});

it('confirms an untouched macOS default when leaving', async () => {
  const {view, save} = fixture(); render(view()); await skip();
  await waitFor(() => expect(save).toHaveBeenCalledExactlyOnceWith(true));
});

it('does not apply a draft when the page is closed', () => {
  const {view,save}=fixture(); const {unmount}=render(view());
  fireEvent.click(screen.getByRole('switch')); unmount();
  expect(save).not.toHaveBeenCalled();
});

it('keeps a user draft when a refreshed system snapshot arrives', async () => {
  const {view,props,save}=fixture({...disabled,state:'enabled'});
  const {rerender}=render(view());
  fireEvent.click(screen.getByRole('switch'));
  props.preferences={...props.preferences,launchStatus:{...disabled,state:'enabled',configured:true}};
  rerender(view());
  expect((screen.getByRole('switch') as HTMLInputElement).checked).toBe(false);
  await skip();
  await waitFor(()=>expect(save).toHaveBeenCalledExactlyOnceWith(false));
});

it('preserves a previously confirmed macOS off choice', () => {
  const {view} = fixture({...disabled, configured:true}); render(view());
  expect((screen.getByRole('switch') as HTMLInputElement).checked).toBe(false);
});

it.each([false,true])('excludes the first login row (on=%s) from grant completion and preserves auto-advance timing', async enabled => {
  vi.useFakeTimers();
  const {view, props, save} = fixture(); const {rerender} = render(view());
  if (!enabled) fireEvent.click(screen.getByRole('switch'));
  await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
  expect(save).not.toHaveBeenCalled();
  props.perms = granted; rerender(view());
  expect(screen.getByText('All permissions granted')).toBeTruthy();
  expect(screen.queryByRole('button', { name: 'Skip' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Next' })).toBeNull();
  // Editing the switch neither restarts nor cancels the grant-completion timer.
  await act(async () => { await vi.advanceTimersByTimeAsync(100); });
  fireEvent.click(screen.getByRole('switch')); fireEvent.click(screen.getByRole('switch'));
  await act(async () => { await vi.advanceTimersByTimeAsync(80); });
  expect(save).toHaveBeenCalledExactlyOnceWith(enabled);
  expect(props.onDone).toHaveBeenCalledTimes(1);
});

it('waits for applying the value and permits retry after failure', async () => {
  const {view, props, save} = fixture(); save.mockRejectedValueOnce(new Error('offline'));
  render(view()); await skip();
  await waitFor(() => expect(agent.fail).toHaveBeenCalledWith('unavailable'));
  expect(props.onDone).not.toHaveBeenCalled();
  let finish!: () => void;
  save.mockImplementationOnce(() => new Promise<void>(resolve => { finish = resolve; }));
  await skip();
  expect(props.onDone).not.toHaveBeenCalled();
  await act(async () => { finish(); });
  expect(props.onDone).toHaveBeenCalledTimes(1);
});

it.each([
  ['installed_app_required', 'Move Meldow to the Applications folder, then reopen it'],
  ['main_app_required', 'Test builds cannot launch at login'],
  ['system_unavailable', 'Launch at login is unavailable right now'],
] as const)('says beside the switch why launch at login cannot be set (%s)', (problem, reason) => {
  const {view}=fixture({state:'unavailable',problem,configured:false}); render(view());
  const row = document.querySelector('.ob-perms__card > .permission-row')!;
  expect((screen.getByRole('switch') as HTMLInputElement).disabled).toBe(true);
  expect(row.querySelector('.ok-row__desc')?.textContent).toBe(reason);
});

it('lets an unavailable development process continue without registering', async () => {
  const {view,props,save}=fixture({state:'unavailable',problem:'main_app_required',configured:false});
  render(view());
  expect((screen.getByRole('switch') as HTMLInputElement).disabled).toBe(true);
  await skip();
  await waitFor(()=>expect(props.onDone).toHaveBeenCalledTimes(1));
  expect(save).not.toHaveBeenCalled();
});

it('does not treat a failed OS query as a confirmed choice', async () => {
  const {view,props,save}=fixture({state:'unavailable',problem:'system_unavailable',configured:false});
  render(view()); await skip();
  await waitFor(()=>expect(agent.fail).toHaveBeenCalledWith('unavailable'));
  expect(props.onDone).not.toHaveBeenCalled(); expect(save).not.toHaveBeenCalled();
});

it('shows the Chinese completion label without Next and confirms only once', async () => {
  vi.useFakeTimers();
  setLanguage('zh-Hans');
  const {view,props,save}=fixture(); props.perms=granted; render(view());
  expect(screen.getByRole('status').textContent).toBe('已全部授权');
  expect(screen.queryByRole('button',{name:'下一步'})).toBeNull();
  expect(screen.queryByRole('button',{name:'跳过'})).toBeNull();
  await act(async()=>{await vi.advanceTimersByTimeAsync(180);});
  await act(async()=>{await vi.advanceTimersByTimeAsync(1000);});
  expect(save).toHaveBeenCalledExactlyOnceWith(true);
  expect(props.onDone).toHaveBeenCalledTimes(1);
});

it('cancels automatic advance when a refreshed permission is revoked', async () => {
  vi.useFakeTimers();
  const {view,props,save}=fixture(); props.perms=granted;
  const {rerender}=render(view());
  await act(async()=>{await vi.advanceTimersByTimeAsync(100);});
  props.perms=missing; rerender(view());
  await act(async()=>{await vi.advanceTimersByTimeAsync(1000);});
  expect(screen.getByRole('button',{name:'Skip'})).toBeTruthy();
  expect(screen.queryByRole('button',{name:'Next'})).toBeNull();
  expect(save).not.toHaveBeenCalled();
  expect(props.onDone).not.toHaveBeenCalled();
});

it('reads the actual state if the initial status has not arrived', async () => {
  const read = vi.spyOn(api,'launchAtLoginStatus').mockResolvedValue({...disabled,state:'enabled'});
  const {view, save} = fixture(null); render(view());
  expect((screen.getByRole('switch') as HTMLInputElement).disabled).toBe(true);
  await skip();
  await waitFor(() => expect(save).toHaveBeenCalledWith(true));
  read.mockRestore();
});

const row = (label: string) => [...document.querySelectorAll<HTMLElement>('.ob-perms__card > .permission-row')]
  .find(candidate => candidate.querySelector('.ok-row__label')?.textContent === label)!;
const description = (label: string) => row(label).querySelector('.ok-row__desc')?.textContent;
const current = () => document.querySelector('.ob-perms__card > [aria-current="step"] .ok-row__label')?.textContent;
const fresh = { network: 'not_determined', audio: 'not_determined', accessibility: 'not_granted', files: 'unsupported', screen: 'not_granted' } as const;

it('waits for Screen Recording, which the extended display needs', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const { view, props } = fixture(); props.perms = { ...granted, screen: 'not_granted' };
  const { rerender } = render(view());
  expect(description('Screen Recording')).toBe('Extend this Mac’s desktop to a Windows PC');
  // Every listed grant counts: the page does not move on while this one is open.
  await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
  expect(props.onDone).not.toHaveBeenCalled();
  props.perms = { ...granted, screen: 'granted' }; rerender(view());
  expect(screen.getByText('All permissions granted')).toBeTruthy();
});

it('leads from one permission to the next after a single click', async () => {
  const { view, props } = fixture(); props.perms = fresh;
  const { rerender } = render(view());
  const set = async (change: Partial<Record<PermissionId, PermState>>) => {
    props.perms = { ...props.perms, ...change };
    await act(async () => { rerender(view()); });
  };
  const asked = () => props.onGrant.mock.calls.map(([id]) => id);
  expect([...document.querySelectorAll('.ob-perms__card .ok-row__label')].map(label => label.textContent))
    .toEqual(['Launch at login', 'Local Network', 'System Audio Recording', 'Keyboard and mouse control', 'Screen Recording']);
  expect(current()).toBeUndefined();

  await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Start' })); });
  expect(asked()).toEqual(['network']);
  expect(current()).toBe('Local Network');
  expect(description('Local Network')).toBe('Click Allow in the macOS prompt');
  // Meldow comes back to the front when nothing follows a grant at once, so no
  // step waits for a timer.
  await set({ network: 'granted' });
  expect(asked()).toEqual(['network', 'audio']);
  expect(description('Local Network')).toBe('Used to discover and connect to peers on the local network');
  // A refusal is an answer. The sequence does not argue with it.
  await set({ audio: 'denied' });
  expect(asked()).toEqual(['network', 'audio', 'accessibility']);
  expect(description('Keyboard and mouse control')).toBe('Follow the small window next to System Settings. Meldow comes back when you are done.');
  await set({ accessibility: 'granted' });
  expect(asked()).toEqual(['network', 'audio', 'accessibility', 'screen']);
  await set({ screen: 'granted' });
  expect(current()).toBeUndefined();
  expect(props.onOpenSettings).not.toHaveBeenCalled();

  // Only System Settings can take the refusal back.
  await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Continue' })); });
  expect(props.onOpenSettings).toHaveBeenCalledExactlyOnceWith('audio');
  expect(description('System Audio Recording')).toBe('Follow the small window next to System Settings. Meldow comes back when you are done.');
  await set({ audio: 'granted' });
  expect(screen.getByText('All permissions granted')).toBeTruthy();
  expect(screen.queryByRole('button', { name: 'Continue' })).toBeNull();
});

it('goes on after an alert whose answer stays unknown, but not while the alert is open', async () => {
  vi.useFakeTimers();
  const focus = vi.spyOn(document, 'hasFocus').mockReturnValue(false);
  const { view, props } = fixture(); props.perms = { ...fresh, audio: 'not_required' };
  render(view());
  await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Start' })); });
  await act(async () => { await vi.advanceTimersByTimeAsync(60_000); });
  expect(current()).toBe('Local Network');
  focus.mockReturnValue(true);
  await act(async () => { await vi.advanceTimersByTimeAsync(7_000); });
  expect(current()).toBe('Local Network');
  await act(async () => { await vi.advanceTimersByTimeAsync(1_000); });
  expect(current()).toBe('Keyboard and mouse control');
  // System Settings takes as long as the person needs.
  await act(async () => { await vi.advanceTimersByTimeAsync(600_000); });
  expect(current()).toBe('Keyboard and mouse control');
  expect(props.onGrant.mock.calls).toEqual([['network'], ['accessibility']]);
  // The main button shows the way again.
  await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Continue' })); });
  expect(props.onOpenSettings).toHaveBeenCalledExactlyOnceWith('accessibility');
  focus.mockRestore();
});

it('asks for one permission only when its own button is used', async () => {
  const { view, props } = fixture(); props.perms = fresh;
  const { rerender } = render(view());
  await act(async () => { fireEvent.click(within(row('Keyboard and mouse control')).getByRole('button', { name: 'Grant permission' })); });
  expect(current()).toBe('Keyboard and mouse control');
  props.perms = { ...fresh, accessibility: 'granted' };
  await act(async () => { rerender(view()); });
  expect(current()).toBeUndefined();
  expect(props.onGrant.mock.calls).toEqual([['accessibility']]);
  expect(screen.getByRole('button', { name: 'Start' })).toBeTruthy();
});

it('offers no start when no click can help', () => {
  const { view, props } = fixture(); props.perms = { ...granted, accessibility: 'restart_required' };
  render(view());
  expect(screen.getByRole('button', { name: 'Skip' })).toBeTruthy();
  expect(screen.queryByRole('button', { name: 'Start' })).toBeNull();
});
