import { fingerprint } from '../api/identity';
import type { Language } from '../i18n';

const zh = {
  title: '屏幕排列',
  extend: '扩展屏', show: '显示 Mac 桌面', stop: '停止扩展',
  destination: '选择显示设备', source: '选择桌面来源', live: '键鼠与共享',
  pauseDevice: '暂停本机共享', resumeDevice: '恢复本机共享', pauseGroup: '暂停整个设备组',
  paused: '已暂停', delivery: '暂停指令送达情况', unknown: '未确认', done: '已确认',
  pending: '等待回复', offline: '无法连接', stopped: '部分操作仍在结束中',
  unavailable: '操作未完成，请检查设备连接', saving: '正在应用排列', waiting: '正在连接扩展屏',
  independent: '单独移动屏幕', enable: '允许单独移动', disable: '改为整机移动',
  nativeHint: '开启后，拖动单块屏幕会更改这台电脑的系统显示器排列。双击屏幕可选中整台电脑。',
  moveHint: '拖动调整位置，双击选中整台电脑', extensionHint: '可单独拖动扩展屏',
  extensionLink: '扩展桌面', restricted: '正在同步屏幕位置',
  pointer: '指针', playback: '音频出口', primary: '主屏幕',
  empty: '添加电脑后即可跨设备共享',
  setup: '连接 Windows 设备后，可将 Mac 桌面扩展到它的屏幕。',
  setupSource: '连接 Mac 后，可在本机显示它的扩展桌面。',
  pauseError: '未能暂停设备组',
};
type Copy = Record<keyof typeof zh, string>;
export const labels: Record<Language, Copy> = {
  'zh-Hans': zh,
  en: {
    title: 'Display layout',
    extend: 'Extend display', show: 'Show Mac desktop', stop: 'Stop extending',
    destination: 'Choose a viewing device', source: 'Choose the desktop source', live: 'Input and sharing',
    pauseDevice: 'Pause sharing on this device', resumeDevice: 'Resume sharing on this device', pauseGroup: 'Pause the whole group',
    paused: 'Paused', delivery: 'Group pause status', unknown: 'Unconfirmed', done: 'Confirmed',
    pending: 'Waiting', offline: 'Unreachable', stopped: 'Some operations are still closing',
    unavailable: 'Check the device connection and try again', saving: 'Applying layout', waiting: 'Connecting display',
    independent: 'Move displays separately', enable: 'Move separately', disable: 'Move together',
    nativeHint: 'When enabled, dragging a display changes the system layout on this computer. Double-click to select the entire computer.',
    moveHint: 'Drag to arrange. Double-click to select a computer.', extensionHint: 'Drag the extended display independently',
    extensionLink: 'Extended desktop', restricted: 'Syncing display position',
    pointer: 'Pointer', playback: 'Audio output', primary: 'Main display',
    empty: 'Add a computer to start sharing',
    setup: 'Connect a Windows computer to extend your Mac desktop to it.',
    setupSource: 'Connect a Mac to show its extended desktop here.',
    pauseError: 'Could not pause the device group',
  },
  ja: {
    title: '画面の配置',
    extend: '画面を拡張', show: 'Mac の画面を表示', stop: '拡張を停止',
    destination: '表示するデバイスを選択', source: 'デスクトップの共有元を選択', live: '入力と共有',
    pauseDevice: 'このデバイスの共有を一時停止', resumeDevice: 'このデバイスの共有を再開', pauseGroup: 'グループ全体を一時停止',
    paused: '一時停止中', delivery: '一時停止の状態', unknown: '未確認', done: '確認済み',
    pending: '応答待ち', offline: '接続不可', stopped: '終了処理中の操作があります',
    unavailable: 'デバイスの接続を確認してもう一度お試しください', saving: '配置を適用中', waiting: '拡張画面に接続中',
    independent: '画面を個別に移動', enable: '個別に移動', disable: 'まとめて移動',
    nativeHint: 'オンにすると、画面のドラッグでこのコンピューターのディスプレイ配置を変更できます。ダブルクリックでコンピューター全体を選択します。',
    moveHint: 'ドラッグで移動、ダブルクリックでコンピューターを選択', extensionHint: '拡張画面を個別にドラッグできます',
    extensionLink: '拡張デスクトップ', restricted: '画面の位置を同期中',
    pointer: 'ポインター', playback: '音声出力', primary: 'メイン画面',
    empty: 'コンピューターを追加して共有を開始',
    setup: 'Windows デバイスを接続すると、Mac のデスクトップを拡張できます。',
    setupSource: 'Mac を接続すると、拡張デスクトップをここに表示できます。',
    pauseError: 'グループを一時停止できません',
  },
  ko: {
    title: '화면 배치',
    extend: '화면 확장', show: 'Mac 화면 표시', stop: '확장 중지',
    destination: '표시할 기기 선택', source: '데스크톱 제공 기기 선택', live: '입력 및 공유',
    pauseDevice: '이 기기 공유 일시 중지', resumeDevice: '이 기기 공유 재개', pauseGroup: '그룹 전체 일시 중지',
    paused: '일시 중지됨', delivery: '일시 중지 전달 상태', unknown: '미확인', done: '확인됨',
    pending: '응답 대기 중', offline: '연결할 수 없음', stopped: '일부 작업을 종료하는 중입니다',
    unavailable: '기기 연결을 확인한 후 다시 시도하세요', saving: '배치 적용 중', waiting: '확장 화면 연결 중',
    independent: '화면 개별 이동', enable: '개별 이동 허용', disable: '함께 이동',
    nativeHint: '켜면 화면을 드래그할 때 이 컴퓨터의 시스템 디스플레이 배치가 변경됩니다. 두 번 클릭하면 컴퓨터 전체가 선택됩니다.',
    moveHint: '드래그하여 배치하고 두 번 클릭하여 컴퓨터 선택', extensionHint: '확장 화면을 따로 드래그할 수 있습니다',
    extensionLink: '확장 데스크톱', restricted: '화면 위치 동기화 중',
    pointer: '포인터', playback: '오디오 출력', primary: '주 화면',
    empty: '컴퓨터를 추가하여 공유 시작',
    setup: 'Windows 기기를 연결해 Mac 데스크톱을 확장하세요.',
    setupSource: 'Mac을 연결하면 확장된 데스크톱이 여기에 표시됩니다.',
    pauseError: '그룹을 일시 중지하지 못했습니다',
  },
};

export function inventory(language: Language, devices: number, displays: number) {
  switch (language) {
    case 'zh-Hans': return devices + ' 台设备 · ' + displays + ' 块屏幕';
    case 'ja': return 'デバイス ' + devices + ' 台 · 画面 ' + displays + ' 台';
    case 'ko': return '기기 ' + devices + '대 · 화면 ' + displays + '개';
    case 'en': return devices + (devices === 1 ? ' device · ' : ' devices · ') + displays + (displays === 1 ? ' display' : ' displays');
  }
}

export function deviceLabel(devices: readonly { id: string; name: string }[], id: string) {
  const device = devices.find(item => item.id === id);
  if (!device) return id.slice(0, 8);
  if (!devices.some(item => item.id !== id && item.name === device.name)) return device.name;
  const key = fingerprint(id);
  return device.name + ' · ' + (key === '—' ? id.slice(0, 8) : key);
}

// Apply this to a view only. The backend remains the authority on device names.
export function distinguishDevices<T extends { id: string; name: string }>(devices: T[]): T[] {
  return devices.map(d => {
    const name = deviceLabel(devices, d.id);
    return name === d.name ? d : { ...d, name };
  });
}
