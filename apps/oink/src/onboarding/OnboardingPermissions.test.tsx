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
const missing = { accessibility: 'not_granted', input: 'not_granted', network: 'not_required', files: 'unsupported', audio: 'not_required', screen: 'not_required' } as const;
const granted = { ...missing, accessibility: 'granted', input: 'granted' } as const;
function fixture(status: LaunchAtLoginStatus|null = disabled) {
  const preferences = { launchStatus: status, confirmLaunchAtLogin: vi.fn().mockResolvedValue(undefined) } as unknown as PrefsApi;
  const props = { preferences, perms: missing as Record<PermissionId, PermState>, onGrant: vi.fn(), onDone: vi.fn(), container: null, leaving: false };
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
  ['ja', 'この Mac で使う機能に必要な権限を許可します。後から Meldow の設定でも許可できます。'],
  ['ko', '이 Mac에서 사용할 기능에 필요한 권한을 허용하세요. 나중에 Meldow 설정에서도 허용할 수 있습니다.'],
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
  expect([...rows].map(row => row.querySelector('.ok-row__label')?.textContent)).toEqual(['Launch at login', 'Accessibility', 'Input Monitoring']);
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
  expect(screen.getByText('Accessibility already allows Input Monitoring. No additional permission is needed.')).toBeTruthy();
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

it('offers Screen Recording for the extended display, waits for it and says what is left after the request', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const { view, props } = fixture(); props.perms = { ...granted, screen: 'not_granted' };
  const { rerender } = render(view());
  const row = () => [...document.querySelectorAll<HTMLElement>('.ob-perms__card > .permission-row')]
    .find(candidate => candidate.querySelector('.ok-row__label')?.textContent === 'Screen Recording')!;
  expect(row().querySelector('.ok-row__desc')?.textContent).toBe('Extend this Mac’s desktop to a Windows PC');
  // Every listed grant counts: the page does not move on while this one is open.
  await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
  expect(props.onDone).not.toHaveBeenCalled();
  expect(screen.getByRole('button', { name: 'Skip' })).toBeTruthy();
  fireEvent.click(within(row()).getByRole('button', { name: 'Grant permission' }));
  await waitFor(() => expect(props.onGrant).toHaveBeenCalledExactlyOnceWith('screen'));
  // macOS applies the grant only to a Meldow started after it.
  await waitFor(() => expect(row().querySelector('.ok-row__desc')?.textContent)
    .toBe('Allow Meldow to record the screen in System Settings, then reopen Meldow when macOS asks.'));
  props.perms = { ...granted, screen: 'granted' }; rerender(view());
  expect(row().querySelector('.ok-row__desc')?.textContent).toBe('Extend this Mac’s desktop to a Windows PC');
  expect(screen.getByText('All permissions granted')).toBeTruthy();
});
