// @vitest-environment jsdom
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, waitFor, within } from '@testing-library/react';
import { OinkProvider, Toaster, toast } from 'oink-ui';
import { agent } from '../api/store';
import type { AudioOutput, AudioStatus, Overview } from '../api/types';
import { api as backend, shell } from '../api/client';
import { setLanguage } from '../i18n';
import { SettingsPage, type PermState } from './SettingsPage';
import { DEFAULT_PREFS, type PermissionId, type PrefsApi } from './prefs';
import { sectionsFor, searchSections } from './schema';
import { createLayoutProfilesFixture } from '../api/layoutProfiles.fixture';
import type { UpdateStatus } from '../api/update';
import { sponsorList } from '../sponsor/remoteList';

vi.mock('../sponsor/remoteList', () => ({ sponsorList: vi.fn(async () => null) }));
beforeAll(() => {
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: true, addEventListener() {}, removeEventListener() {} }) });
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  HTMLElement.prototype.scrollTo = () => {};
  HTMLElement.prototype.scrollIntoView = () => {};
});
afterEach(() => { toast.dismiss(); cleanup(); vi.restoreAllMocks(); agent.adopt('overview', null); agent.adopt('receivedFiles',null); agent.adopt('audio',null); });
const prefs = { prefs: DEFAULT_PREFS, set() {}, canEdit: () => true } as unknown as PrefsApi;
const perms: Record<PermissionId, PermState> = { accessibility: 'granted', network: 'not_required', files: 'granted', audio: 'granted', screen: 'granted' };
const view = (platform: 'mac' | 'win' = 'mac', settings = prefs) => <OinkProvider defaultMotion="reduced"><SettingsPage open platform={platform} api={settings} capsIme={false} query="" jump={null} onActive={() => {}} version="test" upgrade={{available:false,next:''}} perms={perms} onGrant={() => {}} onLog={() => {}} onAbout={() => {}} onBlocklist={() => {}}/><Toaster/></OinkProvider>;
const usage = (total: number) => ({ categories: [], total_bytes: total, incomplete: true });

it.each(['en', 'zh-Hans'] as const)('shows cached files without an incomplete note or an open-folder button in %s', async language => {
  setLanguage(language);
  agent.adopt('overview', { this_device: { id: 'self' } } as unknown as Overview);
  vi.spyOn(backend, 'cacheUsage').mockResolvedValue([{ device: 'self', usage: usage(2000) }]);
  const clear = vi.spyOn(backend, 'clearCache').mockResolvedValue({ device: 'self', result: { removed_bytes: 1000, kept_bytes: 1000, usage: usage(1000) } });
  const { container } = render(view());
  const row = container.querySelector<HTMLElement>('[data-item="cache"]')!;
  await waitFor(() => expect(row.textContent).toContain('2.0 KB'));
  expect(within(row).getAllByRole('button')).toHaveLength(1);
  expect(row.textContent).not.toMatch(/incomplete|统计未完成/);
  fireEvent.click(within(row).getByRole('button'));
  await waitFor(() => expect(clear).toHaveBeenCalledOnce());
  const kept = { en: 'Kept 1.0 KB', 'zh-Hans': '保留 1.0 KB' }[language];
  await waitFor(() => expect(row.querySelector('.ok-row__desc')?.textContent).toContain(kept));
  expect(row.textContent).not.toMatch(/incomplete|统计未完成/);
});

it.each([
  ['en', 'Automatically check for updates', 'Checks once a day and whenever you open Meldow, and lets you know when a new version is available.'],
  ['zh-Hans', '自动检查更新', '每天检查一次，打开 Meldow 时也会检查，有新版本时提示升级'],
] as const)('titles the update row by its switch in %s', (language, title, description) => {
  setLanguage(language);
  const status = { current_build: 1, version: '1', checks_enabled: true, phase: 'idle', candidate: null, checked_at: null, next_check: null, deferred_until: null, blockers: [], progress: null, error: null, scope: 'user', can_change_policy: true } as const;
  agent.adopt('update', status as unknown as UpdateStatus);
  const { container, rerender } = render(view());
  const row = container.querySelector<HTMLElement>('[data-item="updates"]')!;
  expect(row.querySelector('.ok-row__label')?.textContent).toBe(title);
  expect(row.querySelector('.ok-row__desc')?.textContent).toBe(description);
  expect(row.classList.contains('ok-row--fill')).toBe(false);
  expect(within(row).getByRole('switch', { name: title }).closest('.ok-row__text')).toBeNull();
  expect(row.querySelector('label:not(.ok-switch)')).toBeNull();
  agent.adopt('update', { ...status, phase: 'disabled' } as unknown as UpdateStatus);
  rerender(view());
  expect(within(row).queryByRole('switch')).toBeNull();
  expect(row.querySelector('.ok-row__desc')?.textContent).toBe(language === 'en' ? 'Drag the Meldow installer for this computer into the main window. Check the version before installing.' : '将本机适用的 Meldow 安装包拖入主窗口，核对版本后再安装。');
  agent.adopt('update', null);
});

it.each([['en', 'Software updates'], ['en', 'background'], ['zh-Hans', '软件更新']] as const)('finds the update row by %s keyword %s', (language, query) => {
  setLanguage(language);
  const found = searchSections('mac', query).get('about');
  expect(found === 'all' || found?.has('updates')).toBe(true);
});

it('keeps the section of a jump marked until its own scrolling has ended', () => {
  let now = 0;
  vi.spyOn(performance, 'now').mockImplementation(() => now);
  // General stays at the top, so every look at the page would name it.
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
    return { top: this.dataset.section && this.dataset.section !== 'general' ? 1000 : 0 } as DOMRect;
  });
  const onActive = vi.fn();
  const page = (n: number) => <OinkProvider defaultMotion="full"><SettingsPage open platform="mac" api={prefs} capsIme={false} query=""
    jump={n ? { section: 'about', n } : null} onActive={onActive} version="test" upgrade={{ available: false, next: '' }} perms={perms}
    onGrant={() => {}} onLog={() => {}} onAbout={() => {}} onBlocklist={() => {}}/></OinkProvider>;
  const { container, rerender } = render(page(0));
  const scroller = container.querySelector('.setp')!;
  rerender(page(1));
  expect(onActive).toHaveBeenLastCalledWith('about');
  onActive.mockClear();
  for (now = 100; now <= 1400; now += 100) fireEvent.scroll(scroller);
  expect(onActive).not.toHaveBeenCalled();
  // It has ended, so this one is the person's.
  now += 100;
  fireEvent.scroll(scroller);
  expect(onActive).toHaveBeenLastCalledWith('general');
  // The wheel takes over at once.
  rerender(page(2));
  expect(onActive).toHaveBeenLastCalledWith('about');
  fireEvent.wheel(scroller);
  fireEvent.scroll(scroller);
  expect(onActive).toHaveBeenLastCalledWith('general');
});

it('lists the sponsor switch only in a build that shows a sponsor button', async () => {
  setLanguage('en');
  const without = render(view());
  await act(async () => {});
  expect(sponsorList).toHaveBeenCalled();
  expect(without.container.querySelector('[data-item="hideSponsor"]')).toBeNull();
  expect(without.container.querySelector('[data-item="language"]')).not.toBeNull();
  without.unmount();

  vi.mocked(sponsorList).mockResolvedValueOnce([{ id: 'link', name: { default: 'Support' },
    icon: 'data:image/png;base64,aWNvbg==', action: { type: 'link', url: 'https://example.org/support' } }]);
  const { container } = render(view());
  await waitFor(() => expect(container.querySelector('[data-item="hideSponsor"]')).not.toBeNull());
});

it('keeps the per-screen pointer speeds collapsed until the panel is opened', () => {
  setLanguage('en');
  const { container } = render(view());
  const panel = container.querySelector<HTMLElement>('[data-item="screenPointerGains"]')!;
  const head = within(panel).getByRole('button', { name: /Remote pointer speed per screen/ });
  expect(head.getAttribute('aria-expanded')).toBe('false');
  fireEvent.click(head);
  expect(head.getAttribute('aria-expanded')).toBe('true');
  expect(within(panel).getByRole('region').textContent).toContain('Unavailable');
});

it.each([['saves', true], ['fails to save', false]] as const)('offers to open the diagnostics folder when it %s', async (_, ok) => {
  setLanguage('en');
  const open = vi.spyOn(shell, 'openDiagnosticsFolder').mockResolvedValue();
  const save = vi.spyOn(backend, 'exportDiagnostics');
  if (ok) save.mockResolvedValue({ path: 'bundle.zip', bytes: 1, cutoff_complete: true, included_device_count: 2, missing_device_count: 0 });
  else save.mockRejectedValue(new Error('failed'));
  const { container } = render(view());
  const row = container.querySelector<HTMLElement>('[data-item="bundle"]')!;
  expect(within(row).getByRole('button', { name: 'Open' }).querySelector('.ok-icon')).not.toBeNull();
  fireEvent.click(within(row).getByRole('button', { name: 'Save' }));
  fireEvent.click(await within(document.body).findByRole('menuitem', { name: 'Last 30 minutes' }));
  const title = await within(document.body).findByText(ok ? 'Diagnostics saved' : 'Could not save diagnostics');
  const item = title.closest<HTMLElement>('.ok-toast')!;
  fireEvent.click(within(item).getByRole('button', { name: 'Open' }));
  expect(open).toHaveBeenCalledOnce();
});

describe('Layout section', () => {
  const self = 'a'.repeat(64);
  const arrangement = (availability: 'ready' | 'unsupported' | 'unavailable') => {
    const devices = createLayoutProfilesFixture().state().devices.map(d => d.device === self ? { ...d, availability } : d);
    const fixture = createLayoutProfilesFixture({ devices });
    agent.adopt('overview', { this_device: { id: self } } as unknown as Overview);
    agent.adopt('layoutProfiles', fixture.state());
    return fixture;
  };
  afterEach(() => agent.adopt('layoutProfiles', null));

  it('sits directly below Appearance', () => {
    setLanguage('en');
    const { container } = render(view());
    const ids = Array.from(container.querySelectorAll<HTMLElement>('[data-section]'), s => s.dataset.section);
    expect(ids.slice(0, 3)).toEqual(['general', 'appearance', 'layout']);
    const section = container.querySelector<HTMLElement>('[data-section="layout"]')!;
    expect(within(section).getByRole('heading', { level: 2 }).textContent).toBe('Layout');
    expect(Array.from(section.querySelectorAll<HTMLElement>('[data-item]'), i => i.dataset.item)).toEqual(['manageLayouts', 'syncSystemArrangement', 'pointerGain', 'screenPointerGains']);
    const input = container.querySelector<HTMLElement>('[data-section="input"]')!;
    expect(input.querySelector('[data-item="pointerGain"], [data-item="screenPointerGains"]')).toBeNull();
  });

  it('turns system arrangement sync on for this device with its preference token', async () => {
    setLanguage('en');
    const fixture = arrangement('ready');
    const set = vi.spyOn(backend, 'setSyncSystemArrangement').mockImplementation(request => fixture.api.setSyncSystemArrangement(request));
    const { container } = render(view());
    const row = container.querySelector<HTMLElement>('[data-item="syncSystemArrangement"]')!;
    expect(row.querySelector('.ok-row__desc')?.textContent).toBe('When this device has more than one display, changes on the layout page also apply to the system display arrangement');
    expect(row.querySelector('.ok-row__label')?.textContent).toBe("Allow changing this computer's display arrangement");
    const toggle = within(row).getByRole('switch', { name: "Allow changing this computer's display arrangement" }) as HTMLInputElement;
    expect(toggle.checked).toBe(false);
    expect(toggle.disabled).toBe(false);
    fireEvent.click(toggle);
    await waitFor(() => expect(toggle.checked).toBe(true));
    expect(set).toHaveBeenCalledWith(expect.objectContaining({ device: self, enabled: true, expected_preference_token: `preference:${self}:1` }));
  });

  it('hides the switch where the owner cannot write the arrangement and disables it while unavailable', () => {
    setLanguage('en');
    arrangement('unsupported');
    const { container, unmount } = render(view());
    expect(container.querySelector('[data-item="syncSystemArrangement"]')).toBeNull();
    expect(container.querySelector('[data-item="manageLayouts"]')).not.toBeNull();
    unmount();
    arrangement('unavailable');
    const again = render(view()).container.querySelector<HTMLElement>('[data-item="syncSystemArrangement"]')!;
    expect((within(again).getByRole('switch') as HTMLInputElement).disabled).toBe(true);
  });

  it.each([['zh-Hans', '允许修改本机系统屏幕排列'], ['en', "Allow changing this computer's display arrangement"]] as const)('names the arrangement permission row in %s', (language, label) => {
    setLanguage(language);
    arrangement('ready');
    const { container } = render(view());
    expect(container.querySelector('[data-item="syncSystemArrangement"] .ok-row__label')?.textContent).toBe(label);
  });

  // The setting's former name stays a search alias.
  it.each([['zh-Hans', '同步调整系统屏幕排列'], ['en', 'Sync system display arrangement']] as const)('finds the permission row by its former %s name', (language, query) => {
    setLanguage(language);
    expect(searchSections('mac', query).get('layout')).toEqual(new Set(['syncSystemArrangement']));
  });

  it.each([['en', 'system display arrangement'], ['zh-Hans', '系统设置']] as const)('finds the Layout rows by %s keyword %s', (language, query) => {
    setLanguage(language);
    expect(searchSections('mac', query).get('layout')).toBeDefined();
  });
});

it.each(['en','zh-Hans'] as const)('received files have one folder action with an icon and received-time policy in %s',async language=>{
  setLanguage(language);
  vi.spyOn(backend,'receivedFilesUsage').mockResolvedValue({materialized_bytes:2000,incomplete:false,time_basis:'received',cleanup:'never'});
  const open=vi.spyOn(backend,'openReceivedFiles').mockResolvedValue(null);
  vi.spyOn(backend,'cacheUsage').mockResolvedValue([]);
  const {container}=render(view());
  const row=container.querySelector<HTMLElement>('[data-item="receivedFiles"]')!;
  await waitFor(()=>expect(row.textContent).toContain('2.0 KB'));
  const buttons=within(row).getAllByRole('button');expect(buttons).toHaveLength(1);
  expect(buttons[0].querySelector('svg')).not.toBeNull();
  fireEvent.click(buttons[0]);
  await waitFor(()=>expect(open).toHaveBeenCalledTimes(1));
  const policy=container.querySelector<HTMLElement>('[data-item="receivedCleanup"]')!;
  expect(policy).not.toBeNull();
  expect(row.compareDocumentPosition(policy)&Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(policy.compareDocumentPosition(container.querySelector('[data-item="cache"]')!)&Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

it.each([['received','收到 7 天后'],['last_used','7 天未使用']] as const)('received cleanup uses %s age and persists an explicit local choice',async(basis,label)=>{
  setLanguage('zh-Hans');
  const state={materialized_bytes:0,incomplete:false,time_basis:basis,cleanup:'never' as const};
  const usage=vi.spyOn(backend,'receivedFilesUsage').mockResolvedValue(state);
  const save=vi.spyOn(backend,'setReceivedFilesCleanup').mockImplementation(async cleanup=>{usage.mockResolvedValue({...state,cleanup});return null;});
  vi.spyOn(backend,'cacheUsage').mockResolvedValue([]);
  const {container}=render(view());
  const row=container.querySelector<HTMLElement>('[data-item="receivedCleanup"]')!;
  const select=within(row).getByRole('combobox');
  await waitFor(()=>expect((select as HTMLButtonElement).disabled).toBe(false));
  fireEvent.click(select);
  fireEvent.click(await within(document.body).findByRole('option',{name:label}));
  await waitFor(()=>expect(save).toHaveBeenCalledWith('days7'));
  await waitFor(()=>expect(select.textContent).toContain(label));
});
it.each([['en','received files'],['zh-Hans','收到']] as const)('received rows are searchable in %s', (language,query)=>{
 setLanguage(language);const found=searchSections('mac',query).get('clipboard');expect(found==='all'||found?.has('receivedFiles')).toBe(true);
});

it('waits for the local output inventory before marking a saved speaker unavailable', async () => {
  setLanguage('en');
  const set = vi.fn();
  const headset = { id: 'headset', name: 'Studio Headset', is_default: false };
  const speakers = { id: 'builtin', name: 'Built-in speakers', is_default: true };
  const update = (outputs?: AudioOutput[]) => agent.adopt('audio', {
    devices: [
      { device: [1], outputs: [{ ...headset, name: 'Remote Headset' }] },
      ...(outputs ? [{ device: [2], outputs }] : []),
    ],
  } as unknown as AudioStatus);
  update();
  const { container } = render(view('win', { ...prefs, set, prefs: { ...DEFAULT_PREFS, audioDevice: headset.id } }));
  const row = container.querySelector<HTMLElement>('[data-item="audioDevice"]')!;
  const select = within(row).getByRole('combobox', { name: 'Playback on this device' });
  expect(select.textContent).toContain('Loading');
  act(() => agent.adopt('overview', { this_device: { id: '02' } } as unknown as Overview));
  expect(select.textContent).toContain('Loading');
  act(() => update([headset, speakers]));
  expect(select.textContent).toContain(headset.name);
  act(() => update([speakers]));
  expect(select.textContent).toContain('Audio output device unavailable');
  act(() => update([headset, speakers]));
  expect(select.textContent).toContain(headset.name);
  expect(set).not.toHaveBeenCalled();
  fireEvent.click(select);
  const local = await within(document.body).findByRole('option', { name: speakers.name });
  expect(within(document.body).queryByRole('option', { name: 'Remote Headset' })).toBeNull();
  fireEvent.click(local);
  expect(set).toHaveBeenCalledExactlyOnceWith('audioDevice', speakers.id);
});

it('uses a standard microphone row with secondary copy and a stable anchor', async () => {
  setLanguage('zh-Hans');
  vi.spyOn(backend, 'microphonePluginStatus').mockResolvedValue({state:'not_installed',operation:'idle',input_loaded:false,error_kind:null,last_operation_succeeded:null,last_operation:null});
  const { container } = render(view());
  const row = container.querySelector<HTMLElement>('[data-item="virtualMicrophone"]')!;
  expect(row.querySelector('.ok-row__desc')?.textContent).toBe('安装后，在应用中选择 Meldow Microphone，即可使用其他设备共享的麦克风');
  expect(row.id).toBe('settings-virtual-microphone');
  expect(row.classList.contains('ok-row--stack')).toBe(false);
  await waitFor(() => expect(within(row).getByRole('button', {name:'安装'}).hasAttribute('disabled')).toBe(false));
});

it.each(['zh-Hans','en'] as const)('places the default-on DS_Store switch last in macOS Clipboard in %s', language => {
  setLanguage(language);
  const {container} = render(view());
  const section = container.querySelector('[data-section="clipboard"]')!;
  const rows = section.querySelectorAll('[data-item]');
  const row = rows[rows.length - 1];
  expect(row.getAttribute('data-item')).toBe('removeDsStore');
  expect((within(row as HTMLElement).getByRole('switch') as HTMLInputElement).checked).toBe(true);
  expect(row.textContent).toContain('.DS_Store');
  expect(sectionsFor('win').find(section=>section.id==='clipboard')!.items.some(item=>item.id==='removeDsStore')).toBe(false);
  expect(searchSections('win','.DS_Store').get('clipboard')).toBeUndefined();
});

it('does not render the DS_Store switch on Windows',()=>{
  setLanguage('zh-Hans');
  const {container}=render(view('win'));
  expect(container.querySelector('[data-item="removeDsStore"]')).toBeNull();
});

it.each([['zh-Hans','释放磁盘空间。仍在原设备上的文件可以再次下载，其他文件会被删除'],['en','Frees disk space. Files still on the original device can be downloaded again; others are deleted']] as const)('describes received cleanup accurately in %s', (language,copy)=>{
 setLanguage(language);const {container}=render(view());
 expect(container.querySelector('[data-item="receivedCleanup"]')?.textContent).toContain(copy);
});

it.each(['mac','win'] as const)('places the enabled wheel-lines switch directly below the two reverse-wheel switches on %s', platform => {
  setLanguage('zh-Hans');
  const {container}=render(view(platform));
  const input=container.querySelector<HTMLElement>('[data-section="input"]')!;
  const ids=Array.from(input.querySelectorAll<HTMLElement>('[data-item]'),n=>n.dataset.item);
  const reverse=ids.indexOf('scrollInvertMac');
  expect(ids.slice(reverse,reverse+3)).toEqual(['scrollInvertMac','scrollInvertWin','forwardWheelByLines']);
  const row=input.querySelector<HTMLElement>('[data-item="forwardWheelByLines"]')!;
  expect(row.querySelector('.ok-row__desc')?.textContent).toBe('开启时，被控机一次滚动的行数与本机一致；关闭时，受被控机自身滚动设置影响。如部分应用滚动出现异常，请关闭此开关。');
  const toggle=within(row).getByRole('switch',{name:'按行转发滚轮事件'}) as HTMLInputElement;
  expect(toggle.checked).toBe(true);
});

it.each([
  ['en','Forward mouse wheel events by lines'],
] as const)('translates the wheel-lines row in %s', (language,label) => {
  setLanguage(language);
  const {container}=render(view());
  const row=container.querySelector<HTMLElement>('[data-item="forwardWheelByLines"]')!;
  expect(within(row).getByRole('switch',{name:label})).toBeTruthy();
  expect(row.querySelector('.ok-row__desc')?.textContent).not.toContain('开启时');
});


it.each(['mac', 'win'] as const)('renders the window shortcut off and recovery shortcut read-only on %s', platform => {
  setLanguage('en');
  agent.adopt('input', { keyboard_release_keys: ['Ctrl', 'Alt', 'Shift', 'U'], hotkeys: [] } as unknown as import('../api/types').InputSettings);
  const update = vi.spyOn(prefs, 'set');
  const { container } = render(view(platform));
  const windowRow = container.querySelector<HTMLElement>('[data-item="sc-openWindow"]')!;
  expect(windowRow.textContent).toContain('Open the Meldow window');
  expect(windowRow.textContent).toContain('Open or bring up the Meldow window on this device');
  const toggle = within(windowRow).getByRole('switch');
  expect((toggle as HTMLInputElement).checked).toBe(false);
  expect(toggle.hasAttribute('disabled')).toBe(false);
  fireEvent.click(toggle);
  expect(update).toHaveBeenCalledWith('shortcuts', expect.objectContaining({openWindow: {on: true, keys: 'Control+Alt+A'}}));
  update.mockClear();
  const release = container.querySelector<HTMLElement>('[data-item="sc-keyboardRelease"]')!;
  expect(release.textContent).toContain("Re-enable this device's keyboard and mouse");
  expect(release.textContent).toContain('When the keyboard or mouse is disabled, hold for 1 second to re-enable it');
  expect([...release.querySelectorAll('kbd')].map(key => key.textContent)).toEqual(platform === 'mac' ? ['⌃', '⌥', '⇧', 'U'] : ['Ctrl', 'Alt', 'Shift', 'U']);
  const recoveryToggle = within(release).getByRole('switch');
  expect((recoveryToggle as HTMLInputElement).checked).toBe(true);
  expect(recoveryToggle.hasAttribute('disabled')).toBe(true);
  const recorder = within(release).getByRole('button');
  expect(recorder.getAttribute('aria-disabled')).toBe('true');
  fireEvent.click(recoveryToggle);
  fireEvent.click(recorder);
  fireEvent.keyDown(recorder, {key: 'Enter'});
  fireEvent.keyDown(recorder, {key: 'W', code: 'KeyW', ctrlKey: true});
  expect(recorder.getAttribute('aria-pressed')).toBe('false');
  expect(update).not.toHaveBeenCalled();
  agent.adopt('input', null);
});

it.each([
  ['en', 'window', 'sc-openWindow'], ['en', 're-enable', 'sc-keyboardRelease'],
  ['zh-Hans', '主界面', 'sc-openWindow'], ['zh-Hans', '解除', 'sc-keyboardRelease'],
] as const)('finds %s %s in shortcuts', (language, query, id) => {
  setLanguage(language);
  const results = searchSections('mac', query).get('shortcuts');
  expect(results === 'all' || results?.has(id)).toBe(true);
});


it('uses the backend recovery chord directly', () => {
  setLanguage('en');
  agent.adopt('input', {keyboard_release_keys:['Ctrl','Shift','F8'],hotkeys:[]} as unknown as import('../api/types').InputSettings);
  const {container}=render(view());
  const row=container.querySelector('[data-item="sc-keyboardRelease"]')!;
  expect([...row.querySelectorAll('kbd')].map(key=>key.textContent)).toEqual(['⌃','⇧','F8']);
  agent.adopt('input',null);
});

it('opens the page of macOS that silences notifications during an extended display, on a Mac only', () => {
  setLanguage('zh-Hans');
  const open = vi.spyOn(shell, 'openNotificationSettings').mockResolvedValue();
  const { container, unmount } = render(view());
  const rows = Array.from(container.querySelectorAll<HTMLElement>('[data-section="general"] [data-item]'));
  const row = rows[rows.findIndex(item => item.dataset.item === 'notificationLevel') + 1];
  expect(row.dataset.item).toBe('displayNotifications');
  expect(row.querySelector('.ok-row__desc')?.textContent).toContain('当镜像或共享屏幕时');
  fireEvent.click(within(row).getByRole('button', { name: '打开设置' }));
  expect(open).toHaveBeenCalledOnce();
  unmount();
  expect(render(view('win')).container.querySelector('[data-item="displayNotifications"]')).toBeNull();
  expect(searchSections('win', '共享屏幕').get('general')).toBeUndefined();
});

it.each([['zh-Hans', '鼠标滚轮反转'], ['en', 'reverse mouse wheel']] as const)('finds both wheel directions by the old name in %s', (language, query) => {
  setLanguage(language);
  const found = searchSections('win', query).get('input');
  expect(found === 'all' || (found?.has('scrollInvertMac') && found.has('scrollInvertWin'))).toBe(true);
});
