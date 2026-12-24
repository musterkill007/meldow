import { currentLanguage, type Language } from '../i18n';
import type { ItemMeta, SectionId, SectionMeta } from './schema';

// Section titles and control labels come from the main catalog. These are the
// short divider titles used by the two settings columns.
const captions = {
  application: ['应用', 'Application'],
  workspace: ['工作空间', 'Workspace'],
  system: ['系统', 'System'],
  startup: ['启动与通知', 'Startup & notifications'],
  safety: ['操作与安全', 'Behavior & safety'],
  updates: ['版本与更新', 'Version & updates'],
  interface: ['界面', 'Interface'],
  colors: ['颜色与动效', 'Color & motion'],
  displays: ['显示器', 'Displays'],
  remotePointer: ['远程指针', 'Remote pointer'],
  keys: ['键盘映射', 'Key mapping'],
  pointer: ['指针与滚动', 'Pointer & scrolling'],
  trackpad: ['触控板', 'Trackpad'],
  direction: ['共享方向', 'Sharing direction'],
  storage: ['文件与存储', 'Files & storage'],
  sound: ['系统声音', 'System audio'],
  microphone: ['麦克风', 'Microphone'],
  commands: ['本机操作', 'Local controls'],
  sharing: ['设备组共享', 'Group sharing'],
  move: ['移动到设备', 'Move to device'],
  input: ['键鼠控制', 'Keyboard & mouse'],
  files: ['连接与文件', 'Connections & files'],
  audio: ['声音与录制', 'Audio & recording'],
  logs: ['本机日志', 'Local logs'],
  reports: ['诊断报告', 'Reports'],
  quality: ['连接与音质', 'Connection & audio'],
  results: ['搜索结果', 'Search results'],
  clear: ['清除搜索', 'Clear search'],
  outputRole: ['设备组音频出口', 'Group audio output'],
  sourceRole: ['共享麦克风来源', 'Shared microphone source'],
  localOutput: ['本机播放设备', 'Playback on this device'],
  localMic: ['本机麦克风输入', 'Microphone on this device'],
  localMicHint: ['本机提供麦克风时，组内接收设备会听到这个输入的声音。', 'When this device shares its microphone, other devices in the group receive audio from this input.'],
  senders: ['声音来源', 'Audio sources'],
  muted: ['已静音', 'Muted'],
  focus: ['指针所在设备', 'Pointer location'],
  locked: ['指针锁定设备', 'Pointer locked to'],
  localControls: ['本机键鼠', 'Local keyboard & mouse'],
  pointerCue: ['指针提示', 'Pointer visibility'],
} as const satisfies Record<string, readonly [string, string]>;

type Caption = keyof typeof captions;
const languageIndex: Record<Language, number> = { 'zh-Hans': 0, en: 1 };
export const settingsText = (id: Caption) => captions[id][languageIndex[currentLanguage()]];

export const navigationGroups = [
  { label: 'application', sections: ['general', 'appearance'] },
  { label: 'workspace', sections: ['layout', 'input', 'clipboard', 'audio', 'shortcuts'] },
  { label: 'system', sections: ['permissions', 'diagnostics', 'about'] },
] satisfies Array<{ label: Caption; sections: SectionId[] }>;

const firstGroup = {
  general: 'startup', appearance: 'interface', layout: 'displays', input: 'keys',
  clipboard: 'direction', audio: 'sound', shortcuts: 'commands', permissions: 'input', diagnostics: 'logs', about: 'updates',
} satisfies Record<SectionId, Caption>;

const startGroup: Partial<Record<string, Caption>> = {
  keepAwake: 'safety', accent: 'colors', pointerGain: 'remotePointer',
  takeForegroundOnLeave: 'pointer', pollLimit: 'pointer', touchpadInject: 'trackpad', pointerTrail: 'pointerCue',
  receivedFiles: 'storage', virtualMicrophone: 'microphone', 'sc-pauseSelf': 'sharing',
  'perm-network': 'files', 'perm-files': 'files', microphonePermission: 'audio',
  crashReports: 'reports', latency: 'quality',
};

export interface SettingsGroup {
  id: Caption;
  title: string;
  items: ItemMeta[];
}

// Resolve the section boundaries before filtering, so searching for a single
// control doesn't move it to a different group or disturb the native row order.
export function groupsFor(section: SectionMeta): SettingsGroup[] {
  const groups: SettingsGroup[] = [];
  let id: Caption = firstGroup[section.id];
  for (const item of section.items) {
    id = item.id.startsWith('sc-move:') ? 'move' : startGroup[item.id] ?? id;
    if (groups.at(-1)?.id !== id) groups.push({ id, title: settingsText(id), items: [] });
    groups.at(-1)!.items.push(item);
  }
  return groups;
}
