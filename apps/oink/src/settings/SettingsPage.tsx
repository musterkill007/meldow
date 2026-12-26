import { LANGUAGES, formatNumber, secondaryName, tr, useLanguage } from '../i18n';
import { useEffect, useId, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import { Accordion, Button, ColorSwatches, DropdownMenu, MenuItem, Group, Icon, Input, Row, Segmented, Select, Switch, toast, useOink } from 'oink-ui';
import type { MotionMode, ThemeMode } from 'oink-ui';
import type { Platform } from '../window/DesktopWindow';
import { ACCENT_SWATCHES, DEFAULT_ACCENT } from './appearance';
import type { ReceivedFilesCleanup } from '../api/types';
import { api as backend, shell } from '../api/client';
import { agent, useAgent } from '../api/store';
import { MicrophoneInput } from './MicrophoneInput';
import { DeviceRoles } from './DeviceRoles';
import { ScreenPointerGains } from './ScreenPointerGains';
import { VirtualMicrophoneDescription, VirtualMicrophone, MicrophonePermission } from './VirtualMicrophone';
import { GainControl } from './GainControl';
import { KeyMapControl } from './KeyMap';
import { AudioQualityChart } from './AudioQualityChart';
import { ChartSpanToggle, LatencyChart, spanDescription, useChartSpan } from './LatencyChart';
import { PermissionRow } from '../permissions/PermissionRow';
import { PermissionControl, permissionProblem } from '../permissions/PermissionControl';
import { PermissionGlyph } from '../permissions/PermissionGlyph';
import { launchUnavailableReason } from './launchAtLogin';
import { useGrant } from './useGrant';
import { UninstallControl } from './UninstallControl';
import { canEnableReports, PrivacyNotice, reportChoiceOffered } from './PrivacyNotice';
import { UpdateCheck, UpdatePreferences, manualUpdates } from './UpdatePreferences';
import { ShortcutRecorder, spokenKeys } from './Shortcuts';
import type { ShortcutId } from './Shortcuts';
import type { LogLevel, PermissionId, Prefs, PrefsApi } from './prefs';
import { settingsIndex, text } from './schema';
import { useSponsorItems } from '../sponsor/Sponsor';
import { settingsText } from './organization';
import { LayoutProfileFailure } from '../api/layoutProfiles';
import { profileErrorText } from '../arrange/snapshot';
import { openNotificationSettings } from '../window-share/useDisplayWorkspace';
import type { ItemMeta, SectionId } from './schema';
export type PermState = 'granted' | 'denied' | 'not_granted' | 'not_determined' | 'unknown' | 'unsupported' | 'not_required' | 'restart_required';
export interface SettingsJump {
    section: SectionId;
    item?: string;
    n: number;
}
function hl(s: string, q: string): ReactNode {
    const k = q.trim();
    if (!k)
        return s;
    const i = s.toLowerCase().indexOf(k.toLowerCase());
    if (i < 0)
        return s;
    return <>{s.slice(0, i)}<mark className="setp__hit">{s.slice(i, i + k.length)}</mark>{s.slice(i + k.length)}</>;
}
const formatSize = (b: number) => {
    const units = ['B', 'KB', 'MB', 'GB'];
    let i = 0;
    let v = b;
    while (v >= 1000 && i < units.length - 1) {
        v /= 1000;
        i++;
    }
    return `${i === 0 ? v : v.toFixed(1)} ${units[i]}`;
};
export function SettingsPage({ open, platform, api, capsIme, query, jump, onActive, version, perms, onGrant, onOpenPermissionSettings, onLog, onAbout, onBlocklist, layoutProfiles, onOnboarding, }: {
    open: boolean;
    platform: Platform;
    api: PrefsApi;
    capsIme: boolean | null;
    query: string;
    jump: SettingsJump | null;
    onActive: (id: SectionId) => void;
    version: string;
    upgrade: {
        available: boolean;
        next: string;
    };
    perms: Record<PermissionId, PermState>;
    onGrant: (id: PermissionId) => void | Promise<void>;
    onOpenPermissionSettings?: (id: PermissionId) => void | Promise<void>;
    onLog: (text: string, tone?: 'neutral' | 'info' | 'success' | 'warning' | 'danger') => void;
    onAbout: () => void;
    onBlocklist: () => void;
    /** Settings › Layout's profile list (create, rename, delete), owned by the app. */
    layoutProfiles?: ReactNode;
    onOnboarding?: () => void;
}) {
    const { prefs, set } = api;
    const [logDraft,setLogDraft] = useState(prefs.logMaxMb);
    useEffect(()=>setLogDraft(prefs.logMaxMb),[prefs.logMaxMb]);
    const agentState = useAgent();
    const { theme, setTheme, accent, setAccent, motion, setMotion } = useOink();
    const scroller = useRef<HTMLDivElement | null>(null);
    const uid = useId();
    useLanguage();
    const sponsor = useSponsorItems().items.length > 0;
    const { shortcuts, entries, arrangement } = settingsIndex(platform, query, agentState, perms.network !== 'not_required', { sponsor, reports: reportChoiceOffered(api.report) });
    const [syncPending, setSyncPending] = useState(false);
    const contactsAvailable = agentState.input?.contacts_injection_available === true;
    const setSync = async (enabled: boolean, label: string) => {
        if (!arrangement) return;
        setSyncPending(true);
        try {
            agent.adoptProfiles(await backend.setSyncSystemArrangement({ request_id: crypto.randomUUID(), device: arrangement.device, expected_preference_token: arrangement.preference_token, enabled }));
            onLog(`${label}：${enabled ? tr('开') : tr('关')}`);
        } catch (e) {
            toast.danger({ title: tr('无法更改「{0}」', label), description: e instanceof LayoutProfileFailure ? profileErrorText(e.problem) : tr('不可用') });
        } finally { setSyncPending(false); }
    };
    const shown = entries.filter(section => section.matched);
    const lockUntil = useRef(0);
    const spy = () => {
        const el = scroller.current;
        if (!el)
            return;
        const now = performance.now();
        if (now < lockUntil.current) {
            // A jump keeps its section until its own scrolling has ended,
            // which takes longer the farther it goes.
            lockUntil.current = Math.max(lockUntil.current, now + 150);
            return;
        }
        const secs = Array.from(el.querySelectorAll<HTMLElement>('[data-section]'));
        if (!secs.length)
            return;
        const top = el.getBoundingClientRect().top;
        const atEnd = el.scrollTop + el.clientHeight >= el.scrollHeight - 2;
        let cur = secs[0];
        for (const s of secs)
            if (s.getBoundingClientRect().top - top <= 32)
                cur = s;
        if (atEnd && el.scrollTop > 0)
            cur = secs[secs.length - 1];
        onActive(cur.dataset.section as SectionId);
    };
    useEffect(() => {
        lockUntil.current = 0;
        scroller.current?.scrollTo({ top: 0 });
        spy();
    }, [query]);
    const [flash, setFlash] = useState<{
        id: string;
        n: number;
    } | null>(null);
    useEffect(() => {
        if (!jump || !scroller.current)
            return;
        const el = scroller.current;
        const target = el.querySelector<HTMLElement>(jump.item ? `[data-item="${jump.item}"]` : `[data-section="${jump.section}"]`);
        if (!target)
            return;
        const smooth = open && motion !== 'reduced' && !(motion === 'auto' && window.matchMedia('(prefers-reduced-motion: reduce)').matches);
        // Measure from the rows' own box: it carries the entry rise, so a
        // jump that opens the page lands where the row settles.
        const inner = target.closest<HTMLElement>('.setp__inner')!;
        const header = target.closest('section')?.querySelector<HTMLElement>('.setp__heading');
        const inset = jump.item ? (header?.offsetHeight ?? 48) + 12 : 0;
        const y = target.getBoundingClientRect().top - inner.getBoundingClientRect().top + inner.offsetTop - inset;
        lockUntil.current = performance.now() + (smooth ? 900 : 0);
        el.scrollTo({ top: Math.max(0, y), behavior: smooth ? 'smooth' : 'auto' });
        onActive(jump.section);
        if (jump.item)
            setFlash({ id: jump.item, n: jump.n });
    }, [jump?.n]);
    const grant = useGrant(onGrant, onOpenPermissionSettings);
    useEffect(()=>{
        if(!open) return;
        let active=true;
        const before=agentState.receivedFiles;
        void backend.receivedFilesUsage().then(value=>{if(active && agent.get().receivedFiles===before) agent.adopt('receivedFiles',value);}).catch(()=>{});
        return ()=>{active=false;};
    },[open]);
    const received=agentState.receivedFiles;
    const [receivedSaving,setReceivedSaving]=useState(false);
    const openReceived=()=>{void backend.openReceivedFiles().catch(()=>agent.fail('unavailable'));};
    const setReceivedCleanup=async(value:ReceivedFilesCleanup)=>{
        if(receivedSaving) return;
        setReceivedSaving(true);
        try {await backend.setReceivedFilesCleanup(value);agent.adopt('receivedFiles',await backend.receivedFilesUsage());}
        catch {agent.fail('unavailable');}
        finally {setReceivedSaving(false);}
    };
    const [cacheBytes, setCacheBytes] = useState<number | null>(null);
    const [cacheNote, setCacheNote] = useState('');
    const [clearing, setClearing] = useState(false);
    useEffect(() => {
        if (open)
            void backend.cacheUsage().then(rows => {
                const self = agentState.overview?.this_device.id;
                const usage = rows.find(row => row.device === self)?.usage;
                if (usage) {
                    setCacheBytes(usage.total_bytes);
                    setCacheNote('');
                }
            }).catch(() => { });
    }, [open]);
    const clearCache = async () => {
        setClearing(true);
        try {
            const result = await backend.clearCache();
            setCacheBytes(result.result.usage.total_bytes);
            setCacheNote(tr('保留 {0}', formatSize(result.result.kept_bytes)));
        }
        catch {
            agent.fail('unavailable');
        }
        finally {
            setClearing(false);
        }
    };
    const [scError, setScError] = useState<{
        id: ShortcutId;
        text: string;
    } | null>(null);
    useEffect(() => {
        if (!scError)
            return;
        const t = window.setTimeout(() => setScError(null), 3000);
        return () => window.clearTimeout(t);
    }, [scError]);
    const [saving, setSaving] = useState(false);
    // Each chart keeps its own window while the app runs; not persisted.
    const [latencySpan, setLatencySpan] = useChartSpan('latency');
    const [audioSpan, setAudioSpan] = useChartSpan('audioQuality');
    const openDir = () => { void shell.openDiagnosticsFolder().catch(() => agent.fail('unavailable')); };
    const saveBundle = async (minutes: number | null) => {
        setSaving(true);
        try {
            const result = await backend.exportDiagnostics(minutes);
            toast({ title: result.cutoff_complete === false || (result.missing_device_count ?? 0) > 0 ? tr('诊断包已保存，部分设备缺失') : tr('诊断包已保存'), action: { label: tr('打开'), onClick: openDir } });
        }
        catch {
            toast.danger({ title: tr('诊断包保存失败'), action: { label: tr('打开'), onClick: openDir } });
        }
        finally {
            setSaving(false);
        }
    };
    const toggle = (k: keyof Prefs, label: string) => (v: boolean) => { set(k, v as never); onLog(`${label}：${v ? tr('开') : tr('关')}`); };
    const control = (item: ItemMeta, label: string): {
        node: ReactNode;
        stack?: boolean;
        desc?: ReactNode;
        /** Show the control inside a collapsed disclosure under the label. */
        panel?: boolean;
        className?: string;
    } => {
        const sw = (k: keyof Prefs) => ({ node: <Switch aria-label={label} checked={prefs[k] as boolean} onChange={toggle(k, label)}/> });
        switch (item.id) {
            case 'crashReports': {
                // An existing grant can still be withdrawn when delivery is paused.
                return {
                    desc: <PrivacyNotice label={tr('隐私政策')} report={api.report}/>,
                    node: <Switch aria-label={label} checked={prefs.crashReports}
                        disabled={!canEnableReports(api.report) && !prefs.crashReports} onChange={toggle('crashReports', label)}/>,
                };
            }
            case 'launchAtLogin': {
                // Windows: launch at login also runs Meldow at the sign-in screen with this
                // user's device identity; that machine-level part may still need approval.
                const machine = api.launchStatus?.state === 'enabled' ? api.launchStatus.prelogin?.state : undefined;
                const machineDesc = machine === 'off' ? tr('登录前可用需要管理员授权') : machine === 'other_user' ? tr('登录前可用正在使用另一位用户的身份') : undefined;
                return { desc: api.launchStatus?.state === 'requires_approval' ? tr('需要在系统设置中批准登录项') : launchUnavailableReason(api.launchStatus) ?? machineDesc, node:<span className="setp__btns">{api.launchStatus?.state === 'requires_approval' && <Button size="sm" onClick={()=>{void backend.openLaunchAtLoginSettings().catch(()=>agent.fail('unavailable'));}}>{tr('打开设置')}</Button>}{machineDesc && <Button size="sm" onClick={()=>{void api.confirmLaunchAtLogin(true).catch(()=>toast.danger({ title: tr('无法更改「{0}」', label), description: tr('不可用') }));}}>{tr('授权')}</Button>}<Switch aria-label={label} checked={prefs.launchAtLogin} onChange={toggle('launchAtLogin',label)} disabled={api.launchStatus?.state === 'unavailable'}/></span> };
            }
            case 'showInMenuBar':
            case 'confirmQuit':
            case 'escStop':
            case 'scrollInvertMac':
            case 'scrollInvertWin':
            case 'forwardWheelByLines':
            case 'forwardInjectedInput':
            case 'takeForegroundOnLeave':
            case 'keepAwake':
            case 'pointerTrail':
            case 'keepLocalPlayback':
            case 'diagnostics':
            case 'removeDsStore':
            case 'clipReceive':
            case 'clipSend':
                return sw(item.id);
            case 'touchpadInject': return {
                desc: !contactsAvailable ? <>{text(item.desc, platform)} · {tr('原生触摸板注入暂不可用')}</> : undefined,
                node: <Switch aria-label={label} checked={prefs.touchpadInject} onChange={toggle('touchpadInject',label)} disabled={!contactsAvailable}/>,
            };
            case 'nativeMultifinger': return { node: <Switch aria-label={label} checked={prefs.nativeMultifinger} onChange={toggle('nativeMultifinger',label)} disabled={!contactsAvailable || !prefs.touchpadInject}/> };
            case 'macScrollFeel': return { node: <Switch aria-label={label} checked={prefs.macScrollFeel} onChange={toggle('macScrollFeel',label)} disabled={!contactsAvailable || !prefs.touchpadInject}/> };
            case 'hideSponsor': return { node: <Switch aria-label={label} checked={api.presentation?.hide_sponsor ?? false} onChange={v => api.savePresentation({ hide_sponsor: v })}/> };
            case 'onboarding': return { node: <Button size="sm" onClick={onOnboarding}>{tr('显示')}</Button> };
            case 'uninstall': return { node: <UninstallControl/> };
            case 'blocklist':
                return { node: <Button size="sm" onClick={onBlocklist}>{tr('管理')}</Button> };
            case 'syncSystemArrangement': {
                const ready = agentState.layoutProfiles?.readiness === 'ready' && arrangement?.availability === 'ready';
                return {
                    desc: arrangement?.availability === 'unavailable' ? <>{text(item.desc, platform)} · {tr('暂时读不到系统屏幕排列')}</> : undefined,
                    node: <Switch aria-label={label} checked={arrangement?.sync_system_arrangement ?? false} disabled={!ready || syncPending} onChange={v => { void setSync(v, label); }}/>,
                };
            }
            case 'manageLayouts':
                return { node: layoutProfiles ?? null, stack: true };
            case 'receivedFiles': return {node:<>
                <span className="setp__size">{received ? `${received.incomplete ? '≥ ' : ''}${formatSize(received.materialized_bytes)}` : '—'}</span>
                <Button size="sm" leading={<Icon name="folder"/>} onClick={openReceived}>{tr('管理')}</Button>
            </>};
            case 'receivedCleanup': return {node:<Select size="sm" aria-label={label} value={received?.cleanup ?? 'never'} disabled={!received || receivedSaving} onChange={value=>{void setReceivedCleanup(value as ReceivedFilesCleanup);}} options={[
                {value:'days7',label:received?.time_basis==='last_used' ? tr('7 天未使用') : tr('收到 7 天后')},
                {value:'days30',label:received?.time_basis==='last_used' ? tr('30 天未使用') : tr('收到 30 天后')},
                {value:'never',label:tr('从不')},
            ]}/>};
            case 'cache':
                return {
                    desc: cacheNote ? <>{text(item.desc, platform)} · {cacheNote}</> : undefined,
                    node: (<span className="setp__btns">
              <span className="setp__size">{cacheBytes === null ? '—' : cacheBytes === 0 ? tr('没有缓存') : formatSize(cacheBytes)}</span>
              <Button size="sm" loading={clearing} disabled={cacheBytes === 0} onClick={clearCache}>{tr('清空缓存')}</Button>
            </span>),
                };
            case 'version':
                return {
                    desc: <span className="setp__mono">v{version}</span>,
                    node: <UpdateCheck status={agentState.update} open={open}/>,
                };
            case 'updates': return { desc: manualUpdates(agentState.update) ? tr('将本机适用的 Meldow 安装包拖入主窗口，核对版本后再安装。') : undefined, node: <UpdatePreferences status={agentState.update} label={label}/> };
            case 'about':
                // The notice stays within reach in a build that has no report switch to carry it.
                return {
                    desc: <PrivacyNotice label={tr('隐私政策')} report={api.report} lead={<>{hl(text(item.desc, platform), query)} ·</>}/>,
                    node: <Button size="sm" onClick={onAbout}>{tr('查看')}</Button>,
                };
            case 'language':
                return {
                    node: (<Select size="sm" aria-label={label} value={prefs.language} onChange={(v) => { set('language', v); onLog(tr('语言 → {0}', v === 'auto' ? tr('自动') : LANGUAGES.find((l) => l.id === v)?.autonym)); }} options={[
                            { value: 'auto', get label() {
                                    return tr('自动');
                                }, meta: tr('跟随系统') },
                            { get label() {
                                    return tr('语言');
                                }, options: LANGUAGES.map((l) => ({ value: l.id, label: <span lang={l.id}>{l.autonym}</span>, textValue: l.autonym, meta: secondaryName(l) })) },
                        ]}/>),
                };
            case 'accent':
                return { node: <ColorSwatches aria-label={label} size="sm" colors={ACCENT_SWATCHES} value={accent} onChange={(v) => { setAccent(v as typeof accent); void api.saveLocal({ theme_accent: { light: ACCENT_SWATCHES.find(c => c.value === v)?.color ?? DEFAULT_ACCENT.color, dark: ACCENT_SWATCHES.find(c => c.value === v)?.dark ?? DEFAULT_ACCENT.dark } }).catch(() => {setAccent(accent);agent.fail('unavailable');}); onLog(tr('主题色 → {0}', ACCENT_SWATCHES.find((c) => c.value === v)?.label)); }}/> };
            case 'theme':
                return {
                    node: (<Segmented<ThemeMode> size="sm" aria-label={label} value={theme} onChange={(v) => { setTheme(v); void api.saveLocal({ theme_mode: v }).catch(() => {setTheme(theme);agent.fail('unavailable');}); onLog(tr('模式 → {0}', { system: tr('跟随系统'), light: tr('浅色'), dark: tr('深色') }[v])); }} options={[
                            { value: 'system', get label() {
                                    return tr('跟随系统');
                                }, icon: <Icon name="monitor"/> },
                            { value: 'light', get label() {
                                    return tr('浅色');
                                }, icon: <Icon name="sun"/> },
                            { value: 'dark', get label() {
                                    return tr('深色');
                                }, icon: <Icon name="moon"/> },
                        ]}/>),
                };
            case 'motion':
                return {
                    node: (<Segmented<MotionMode> size="sm" aria-label={label} value={motion} onChange={(v) => { setMotion(v); api.savePresentation({ motion: v }); onLog(tr('减少动画效果 → {0}', { auto: tr('跟随系统'), reduced: tr('开启'), full: tr('state|关闭') }[v])); }} options={[{ value: 'auto', get label() {
                                return tr('跟随系统');
                            } }, { value: 'reduced', get label() {
                                return tr('开启');
                            } }, { value: 'full', get label() {
                                return tr('state|关闭');
                            } }]}/>),
                };
            case 'keymap':
                return { desc: api.hasOverrides ? tr('有按设备设置的覆盖') : undefined, node: <KeyMapControl platform={platform} api={api} capsIme={capsIme} label={label} onLog={onLog}/>, stack: true };
            case 'pollLimit':
                return {
                    node: (<Segmented<Prefs['pollLimit']> size="sm" aria-label={label} value={prefs.pollLimit} onChange={(v) => { set('pollLimit', v); onLog(tr('指针事件频率上限 → {0}', v === '125' ? '125 Hz' : tr('不限制'))); }} options={[{ value: '125', label: '125 Hz' }, { value: 'none', get label() {
                                return tr('不限制');
                            } }]}/>),
                };
            case 'screenPointerGains': return { node: <ScreenPointerGains/>, panel: true };
            case 'pointerGain':
                return { node: <GainControl label={label} value={prefs.pointerGain} onChange={(v) => set('pointerGain', v)} onCommit={(v) => onLog(tr('被控时指针速度增益 → {0}x', v.toFixed(2)))}/> };
            case 'virtualMicrophone': return {desc:<VirtualMicrophoneDescription windows={platform==='win'}/>,node:<VirtualMicrophone windows={platform==='win'} active={open}/>};
            case 'microphoneInput': return {node:<MicrophoneInput/>};
            case 'microphonePermission': return {node:<MicrophonePermission/>};
            case 'audioEncodingQuality': return {node:<Select size="sm" aria-label={label} value={prefs.audioEncodingQuality} onChange={(v) => set('audioEncodingQuality', v as Prefs['audioEncodingQuality'])} options={[{value:'smooth',label:tr('流畅')},{value:'quality',label:tr('质量')},{value:'lossless',label:tr('无损')}]}/>};
            case 'audioDevice': {
                const local = agentState.overview?.this_device.id;
                const entry = agentState.audio?.devices?.find(d => d.device.map(v => v.toString(16).padStart(2, '0')).join('') === local);
                const list = entry?.outputs ?? [];
                const chosen = list.find(d => prefs.audioDevice === 'default' ? d.is_default : d.id === prefs.audioDevice);
                const missing = !!entry && !chosen && prefs.audioDevice !== 'default';
                return {
                    node: (<Select size="sm" aria-label={label} title={chosen?.name} placeholder={tr('正在读取…')}
                        value={entry || prefs.audioDevice === 'default' ? prefs.audioDevice : null}
                        onChange={v => { set('audioDevice', v); onLog(tr('音频输出设备 → {0}', list.find(d => d.id === v)?.name ?? tr('默认输出设备'))); }} options={[
                            { value: 'default', get label() {
                                    return tr('默认输出设备');
                                }, meta: list.find(d => d.is_default)?.name },
                            { get label() {
                                    return tr('输出设备');
                                }, options: list.map((d) => ({ value: d.id, label: d.name })) },
                            ...(missing ? [{ value: prefs.audioDevice, label: tr('音频输出设备不可用'), disabled: true }] : []),
                        ]}/>),
                };
            }
            case 'notificationLevel':
                return { node: <Select size="sm" aria-label={label} value={prefs.notificationLevel} onChange={v => set('notificationLevel', v as Prefs['notificationLevel'])} options={[
                    {value:'disabled',label:tr('notifications|禁用')}, {value:'minimal',label:tr('notifications|精简')},
                    {value:'default',label:tr('notifications|默认')}, {value:'verbose',label:tr('notifications|详细')},
                ]}/> };
            case 'displayNotifications':
                return { node: <Button size="sm" onClick={openNotificationSettings}>{tr('打开设置')}</Button> };
            case 'logLevel':
                return {
                    node: (<Select size="sm" aria-label={label} value={prefs.logLevel} onChange={(v) => { set('logLevel', v as LogLevel); onLog(tr('日志级别 → {0}', v)); }} options={[
                            { value: 'error', get label() {
                                    return tr('错误');
                                }, meta: 'error' },
                            { value: 'warn', get label() {
                                    return tr('警告');
                                }, meta: 'warn' },
                            { value: 'info', get label() {
                                    return tr('信息');
                                }, meta: 'info' },
                            { value: 'debug', get label() {
                                    return tr('调试');
                                }, meta: 'debug' },
                            { value: 'trace', get label() {
                                    return tr('跟踪');
                                }, meta: 'trace' },
                        ]}/>),
                };
            case 'logMaxMb':
                return { node: <Input size="sm" className="setp__mb" aria-label={label} inputMode="numeric" suffix="MB" value={logDraft} invalid={!/^\d+$/.test(logDraft) || Number(logDraft) < 1} onChange={v => setLogDraft(v.replace(/\D/g,''))} onBlur={()=>{ if(/^\d+$/.test(logDraft) && Number(logDraft) >= 1) set('logMaxMb',logDraft); }}/> };
            case 'bundle':
                return {
                    node: (<span className="setp__btns">
                      <Button size="sm" leading={<Icon name="folder"/>} onClick={openDir}>{tr('打开')}</Button>
                      <DropdownMenu placement="bottom-end" matchTriggerWidth={false}
                        trigger={<Button size="sm" loading={saving} disabled={saving} trailing={<Icon name="chevron-down"/>}>{tr('保存')}</Button>}>
                        <MenuItem onSelect={() => { void saveBundle(30); }}>{tr('最近 30 分钟')}</MenuItem>
                        <MenuItem onSelect={() => { void saveBundle(120); }}>{tr('最近 2 小时')}</MenuItem>
                        <MenuItem onSelect={() => { void saveBundle(null); }}>{tr('全部')}</MenuItem>
                      </DropdownMenu>
                    </span>),
                };
            case 'audioQuality':
                return { desc: hl(spanDescription('audioQuality', audioSpan), query), className: 'setp__row--chart', stack: true,
                    node: <><ChartSpanToggle label={label} value={audioSpan} onChange={setAudioSpan}/><AudioQualityChart active={open} span={audioSpan}/></> };
            case 'latency':
                return { desc: hl(spanDescription('latency', latencySpan), query), className: 'setp__row--chart', stack: true,
                    node: <><ChartSpanToggle label={label} value={latencySpan} onChange={setLatencySpan}/><LatencyChart active={open} span={latencySpan}/></> };
        }
        if (item.id.startsWith('sc-')) {
            const id = item.id.slice(3) as ShortcutId;
            const readOnly = id === 'keyboardRelease';
            const sc = readOnly
                ? { on: true, keys: (agentState.input?.keyboard_release_keys ?? []).map(key => key === 'Ctrl' ? 'Control' : key).join('+') }
                : prefs.shortcuts[id] ?? {on:false, keys:''};
            const clash = !readOnly && sc.on && sc.keys ? shortcuts.find((o) => o.id !== id && prefs.shortcuts[o.id]?.on && prefs.shortcuts[o.id]?.keys === sc.keys) : undefined;
            const err = scError?.id === id ? scError.text : clash ? tr('和「{0}」的快捷键重复', clash.label) : null;
            const setSc = (patch: Partial<typeof sc>) => set('shortcuts', { ...prefs.shortcuts, [id]: { ...sc, ...patch } });
            return {
                desc: err
                    ? <span className="setp__sc-err"><Icon name="alert"/>{err}</span>
                    : hl(text(item.desc, platform), query),
                node: (<span className="setp__sc">
            <ShortcutRecorder singleKey={id === 'lockEscape'} platform={platform} label={label} value={sc.keys} disabled={readOnly || !sc.on} invalid={!!clash} onChange={(v) => { setScError(null); setSc({ keys: v }); onLog(tr('快捷键「{0}」→ {1}', label, spokenKeys(platform, v))); }} onReject={(reason) => setScError({ id, text: reason })}/>
            <Switch disabled={readOnly} aria-label={tr('启用「{0}」快捷键', label)} checked={sc.on} onChange={readOnly ? undefined : (v) => { setSc({ on: v }); onLog(tr('快捷键「{0}」：{1}', label, v ? tr('开') : tr('关'))); }}/>
          </span>),
            };
        }
        if (item.id.startsWith('perm-')) {
            const id = item.id.slice(5) as PermissionId;
            return { desc: permissionProblem(id, perms[id]) ?? (id === 'network' ? tr('系统设置 › 隐私与安全性 › 本地网络') : undefined),
                node: <PermissionControl id={id} state={perms[id]} grant={grant}/> };
        }
        return { node: null };
    };
    const renderItem = (i: ItemMeta) => {
        const label = i.id === 'updates' && manualUpdates(agentState.update)
            ? tr('手动更新') : text(i.label, platform);
        const c = control(i, label);
        const desc = c.desc ?? (i.desc ? hl(text(i.desc, platform), query) : undefined);
        const node = api.canEdit(i.id) || ['touchpadInject','nativeMultifinger','macScrollFeel'].includes(i.id) ? c.node : <span className="setp__note">{tr('不可用')}</span>;
        const marks = { id: i.id === 'virtualMicrophone' ? 'settings-virtual-microphone' : undefined, 'data-item': i.id, 'data-parent': i.parent, 'data-flash': flash?.id === i.id ? flash.n : undefined, onAnimationEnd: () => setFlash(null) };
        if (c.panel)
            return (<Accordion key={i.id} {...marks} variant="plain" headingLevel={4} className="setp__row setp__acc" items={[{ value: i.id, content: node,
                title: <span className="ok-row__text"><span className="ok-row__label">{hl(label, query)}</span>{desc && <span className="ok-row__desc">{desc}</span>}</span> }]}/>);
        const permission = i.id === 'microphonePermission' ? 'microphone' : i.id.startsWith('perm-') ? i.id.slice(5) as PermissionId : null;
        const ItemRow = permission ? PermissionRow : Row;
        return (<ItemRow key={i.id} {...marks} className={c.className ? `setp__row ${c.className}` : 'setp__row'}
          leading={permission ? <PermissionGlyph id={permission}/> : undefined}
          label={hl(label, query)} description={desc} stack={c.stack}>
          {node}
        </ItemRow>);
    };
    const deviceName = agentState.overview?.this_device.name;
    return (
      <div className="setp ok-scroll" data-open={open ? '' : undefined}
        ref={el => { scroller.current = el; if (el) el.inert = !open; }}
        onScroll={spy} onWheel={() => { lockUntil.current = 0; }} aria-hidden={!open || undefined}>
        <div className="setp__inner">
          {!!query.trim() && shown.length > 0 && (
            <div role="status" className="setp__results">
              <Icon name="search"/>
              {settingsText('results')}
              <span>{formatNumber(shown.reduce((total, section) => total + section.count, 0))}</span>
            </div>
          )}
          {shown.map(section => {
            const titleId = `${uid}-${section.id}`;
            return <section key={section.id} className="setp__sec" data-section={section.id} aria-labelledby={titleId}>
              <header className="setp__heading">
                <span className="setp__glyph" aria-hidden="true">{section.icon}</span>
                <h2 className="setp__title" id={titleId}>{hl(section.title, query)}</h2>
                {deviceName && ['general', 'permissions', 'audio', 'input'].includes(section.id) && (
                  <span className="setp__device" title={deviceName}>
                    <Icon name="monitor"/><bdi>{deviceName}</bdi>
                  </span>
                )}
              </header>
              {(section.id === 'audio' || section.id === 'input') && <DeviceRoles section={section.id} view={agentState.cards}/>}
              {section.id === 'permissions' && <p className="setp__lead">{tr('这里显示本机的系统权限。请为需要的共享功能授权。')}</p>}
              {section.groups.map((group, index) => {
                const subtitleId = `${titleId}-${index}`;
                return <div key={group.items[0].id} className="setp__group" data-group={group.id}>
                  <h3 id={subtitleId} className="setp__subtitle">{hl(group.title, query)}</h3>
                  <Group className="setp__card" role="group" aria-labelledby={subtitleId} aria-busy={api.pending}>
                    {group.items.map(renderItem)}
                  </Group>
                </div>;
              })}
              {!section.groups.length && <p className="setp__none">{tr('暂无可调整的设置')}</p>}
            </section>;
          })}
          {!shown.length && <div className="setp__empty" role="status">
            <Icon name="search"/>
            <p>{tr('没有找到与“{0}”相关的设置', query.trim())}</p>
          </div>}
        </div>
      </div>
    );
}
