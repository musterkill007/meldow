import { fingerprint } from '../api/identity';
import type { Language } from '../i18n';

const zh = {
  title: '屏幕排列',
  extend: '扩展屏', show: '显示扩展桌面', stop: '停止扩展',
  live: '键鼠与共享',
  pauseDevice: '暂停本机共享', resumeDevice: '恢复本机共享', pauseGroup: '暂停整个设备组',
  paused: '已暂停', delivery: '暂停指令送达情况', unknown: '未确认', done: '已确认',
  pending: '等待回复', offline: '无法连接', stopped: '部分操作仍在结束中',
  unavailable: '操作未完成，请检查设备连接', saving: '正在应用排列', waiting: '正在连接扩展屏',
  independent: '单独移动屏幕', enable: '允许单独移动', disable: '改为整机移动',
  nativeHint: '开启后，拖动单块屏幕会更改这台电脑的系统显示器排列。双击屏幕可选中整台电脑。',
  moveHint: '拖动调整位置，双击选中整台电脑', extensionHint: '可单独拖动扩展屏',
  extensionLink: '扩展桌面',
  moveDisplay: '扩展屏移到这里',
  pointer: '指针', playback: '音频出口', primary: '主屏幕',
  empty: '添加电脑后即可跨设备共享',
  setup: '连接另一台电脑后，即可选择扩展屏的方向。',
  pauseError: '未能暂停设备组',
};
type Copy = Record<keyof typeof zh, string>;
export const labels: Record<Language, Copy> = {
  'zh-Hans': zh,
  en: {
    title: 'Display layout',
    extend: 'Extend display', show: 'Show desktop', stop: 'Stop extending',
    live: 'Input and sharing',
    pauseDevice: 'Pause sharing on this device', resumeDevice: 'Resume sharing on this device', pauseGroup: 'Pause the whole group',
    paused: 'Paused', delivery: 'Group pause status', unknown: 'Unconfirmed', done: 'Confirmed',
    pending: 'Waiting', offline: 'Unreachable', stopped: 'Some operations are still closing',
    unavailable: 'Check the device connection and try again', saving: 'Applying layout', waiting: 'Connecting display',
    independent: 'Move displays separately', enable: 'Move separately', disable: 'Move together',
    nativeHint: 'When enabled, dragging a display changes the system layout on this computer. Double-click to select the entire computer.',
    moveHint: 'Drag to arrange. Double-click to select a computer.', extensionHint: 'Drag the extended display independently',
    extensionLink: 'Extended desktop',
    moveDisplay: 'Move the extended display here',
    pointer: 'Pointer', playback: 'Audio output', primary: 'Main display',
    empty: 'Add a computer to start sharing',
    setup: 'Connect another computer to choose where to extend the desktop.',
    pauseError: 'Could not pause the device group',
  },
};

export function inventory(language: Language, devices: number, displays: number) {
  switch (language) {
    case 'zh-Hans': return devices + ' 台设备 · ' + displays + ' 块屏幕';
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
