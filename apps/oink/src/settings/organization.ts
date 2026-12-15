import { currentLanguage, type Language } from '../i18n';
import type { ItemMeta, SectionId, SectionMeta } from './schema';

// Section titles and control labels come from the main catalog. These are the
// short divider titles used by the two settings columns.
const captions = {
  application: ['应用', 'Application', 'アプリ', '앱'],
  workspace: ['工作空间', 'Workspace', 'ワークスペース', '작업 공간'],
  system: ['系统', 'System', 'システム', '시스템'],
  startup: ['启动与通知', 'Startup & notifications', '起動と通知', '시작 및 알림'],
  safety: ['操作与安全', 'Behavior & safety', '動作と安全性', '동작 및 안전'],
  updates: ['版本与更新', 'Version & updates', 'バージョンと更新', '버전 및 업데이트'],
  interface: ['界面', 'Interface', 'インターフェイス', '인터페이스'],
  colors: ['颜色与动效', 'Color & motion', '色とアニメーション', '색상 및 동작'],
  displays: ['显示器', 'Displays', 'ディスプレイ', '디스플레이'],
  remotePointer: ['远程指针', 'Remote pointer', 'リモートポインタ', '원격 포인터'],
  keys: ['键盘映射', 'Key mapping', 'キー割り当て', '키 매핑'],
  pointer: ['指针与滚动', 'Pointer & scrolling', 'ポインタとスクロール', '포인터 및 스크롤'],
  trackpad: ['触控板', 'Trackpad', 'トラックパッド', '트랙패드'],
  direction: ['共享方向', 'Sharing direction', '共有する方向', '공유 방향'],
  storage: ['文件与存储', 'Files & storage', 'ファイルとストレージ', '파일 및 저장 공간'],
  sound: ['系统声音', 'System audio', 'システム音声', '시스템 오디오'],
  microphone: ['麦克风', 'Microphone', 'マイク', '마이크'],
  commands: ['本机操作', 'Local controls', 'このデバイスの操作', '이 기기 제어'],
  sharing: ['设备组共享', 'Group sharing', 'グループ共有', '그룹 공유'],
  move: ['移动到设备', 'Move to device', 'デバイスに移動', '기기로 이동'],
  input: ['键鼠控制', 'Keyboard & mouse', 'キーボードとマウス', '키보드 및 마우스'],
  files: ['连接与文件', 'Connections & files', '接続とファイル', '연결 및 파일'],
  audio: ['声音与录制', 'Audio & recording', '音声と録音', '오디오 및 녹음'],
  logs: ['本机日志', 'Local logs', 'ローカルログ', '로컬 로그'],
  reports: ['诊断报告', 'Reports', '診断レポート', '진단 보고서'],
  quality: ['连接与音质', 'Connection & audio', '接続と音質', '연결 및 음질'],
  results: ['搜索结果', 'Search results', '検索結果', '검색 결과'],
  clear: ['清除搜索', 'Clear search', '検索をクリア', '검색 지우기'],
  outputRole: ['设备组音频出口', 'Group audio output', 'グループの音声出力先', '그룹 오디오 출력 기기'],
  sourceRole: ['共享麦克风来源', 'Shared microphone source', '共有マイクの提供元', '공유 마이크 제공 기기'],
  localOutput: ['本机播放设备', 'Playback on this device', 'このデバイスの再生先', '이 기기의 재생 장치'],
  localMic: ['本机麦克风输入', 'Microphone on this device', 'このデバイスのマイク入力', '이 기기의 마이크 입력'],
  localMicHint: ['本机提供麦克风时，组内接收设备会听到这个输入的声音。', 'When this device shares its microphone, other devices in the group receive audio from this input.', 'このデバイスがマイクを共有すると、グループ内の受信デバイスにこの入力の音声が届きます。', '이 기기의 마이크를 공유하면 그룹 내 수신 기기에 이 입력의 소리가 전달됩니다.'],
  senders: ['声音来源', 'Audio sources', '音声の送信元', '오디오 전송 기기'],
  muted: ['已静音', 'Muted', 'ミュート中', '음소거됨'],
  focus: ['指针所在设备', 'Pointer location', 'ポインタのあるデバイス', '포인터가 있는 기기'],
  locked: ['指针锁定设备', 'Pointer locked to', 'ポインタのロック先', '포인터가 고정된 기기'],
  localControls: ['本机键鼠', 'Local keyboard & mouse', 'このデバイスのキーボードとマウス', '이 기기의 키보드 및 마우스'],
  pointerCue: ['指针提示', 'Pointer visibility', 'ポインタの表示', '포인터 표시'],
} as const satisfies Record<string, readonly [string, string, string, string]>;

type Caption = keyof typeof captions;
const languageIndex: Record<Language, number> = { 'zh-Hans': 0, en: 1, ja: 2, ko: 3 };
export const settingsText = (id: Caption) => captions[id][languageIndex[currentLanguage()]];

export const navigationGroups = [
  { label: 'application', sections: ['general', 'appearance'] },
  { label: 'workspace', sections: ['layout', 'input', 'clipboard', 'audio', 'shortcuts'] },
  { label: 'system', sections: ['permissions', 'diagnostics'] },
] satisfies Array<{ label: Caption; sections: SectionId[] }>;

const firstGroup = {
  general: 'startup', appearance: 'interface', layout: 'displays', input: 'keys',
  clipboard: 'direction', audio: 'sound', shortcuts: 'commands', permissions: 'input', diagnostics: 'logs',
} satisfies Record<SectionId, Caption>;

const startGroup: Partial<Record<string, Caption>> = {
  keepAwake: 'safety', version: 'updates', accent: 'colors', pointerGain: 'remotePointer',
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
