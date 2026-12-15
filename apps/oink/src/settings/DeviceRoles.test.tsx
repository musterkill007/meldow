// @vitest-environment jsdom
import { afterEach, expect, it } from 'vitest';
import { cleanup, render, screen } from '@testing-library/react';
import type { DeviceCardsView } from '../api/cards';
import { setLanguage, tr } from '../i18n';
import { DeviceRoles } from './DeviceRoles';
import { searchSections, sectionsFor } from './schema';

afterEach(cleanup);

const cards = () => ({
  exitVolume: { receiverDevice: 'speaker', receiverName: 'Media PC', outputName: 'Studio Monitors', condition: 'ready', muted: false },
  cards: [
    { section: 'this_device', device: 'self', name: 'Local Mac', status: {
      cursor: { context: 'group', focusDevice: 'focus', focusName: 'Laptop', lockedDevice: null },
      microphone: { sourceDevice: 'mic', sourceName: 'Recording Mac', mode: 'receiver' },
      keyboard: { icon: 'shared' }, mouse: { icon: 'local' },
    } },
    { section: 'online', device: 'speaker', name: 'Media PC', status: { speaker: { activeSources: 3 } } },
    { section: 'online', device: 'mic', name: 'Recording Mac', status: null },
    { section: 'online', device: 'focus', name: 'Laptop', status: null },
  ],
} as unknown as DeviceCardsView);

it.each([
  ['zh-Hans', '设备组音频出口', '共享麦克风来源', '本机播放设备', '本机麦克风输入'],
  ['en', 'Group audio output', 'Shared microphone source', 'Playback on this device', 'Microphone on this device'],
  ['ja', 'グループの音声出力先', '共有マイクの提供元', 'このデバイスの再生先', 'このデバイスのマイク入力'],
  ['ko', '그룹 오디오 출력 기기', '공유 마이크 제공 기기', '이 기기의 재생 장치', '이 기기의 마이크 입력'],
] as const)('distinguishes audio owners from local hardware in %s', (language, output, microphone, hardware, input) => {
  setLanguage(language);
  render(<DeviceRoles section="audio" view={cards()}/>);
  const exit = screen.getByText(output).nextElementSibling!;
  const mic = screen.getByText(microphone).nextElementSibling!;
  expect(exit.textContent).toContain('Media PC');
  expect(exit.textContent).toContain('Studio Monitors');
  expect(exit.textContent).toContain('3');
  expect(mic.textContent).toBe('Recording Mac');
  expect(screen.queryByRole('button')).toBeNull();
  const section = sectionsFor('mac').find(s => s.id === 'audio')!;
  expect(section.items.find(item => item.id === 'audioDevice')?.label).toBe(hardware);
  expect(section.items.find(item => item.id === 'microphoneInput')?.label).toBe(input);
  for (const [query, id] of [[output, 'audioDevice'], [microphone, 'microphoneInput'],
    [tr('音频输出设备'), 'audioDevice'], [tr('共享的麦克风'), 'microphoneInput']]) {
    const matches = searchSections('win', query).get('audio');
    expect(matches === 'all' || matches?.has(id)).toBe(true);
  }
});

it('shows the last selected exit as offline and never substitutes a local default or stale output', () => {
  setLanguage('en');
  const view = cards();
  view.exitVolume!.condition = 'offline';
  const { rerender } = render(<DeviceRoles section="audio" view={view}/>);
  expect(screen.getByText('Media PC')).toBeTruthy();
  expect(screen.getByText('Offline')).toBeTruthy();
  expect(screen.queryByText('Studio Monitors')).toBeNull();
  view.exitVolume = null;
  view.cards[0].status!.microphone = undefined;
  rerender(<DeviceRoles section="audio" view={view}/>);
  expect(screen.getByText('Not set')).toBeTruthy();
  expect(screen.getByText('Status unknown')).toBeTruthy();
  expect(screen.queryByText('Media PC')).toBeNull();
});

it('follows group pointer focus, lock and pause without inferring who controls local input', () => {
  setLanguage('en');
  const view = cards();
  const { rerender } = render(<DeviceRoles section="input" view={view}/>);
  expect(screen.getByText('Laptop')).toBeTruthy();
  expect(screen.getByText('Keyboard · Shared')).toBeTruthy();
  expect(screen.getByText('Mouse · Local')).toBeTruthy();
  const cursor = view.cards[0].status!.cursor;
  cursor.lockedDevice = cursor.focusDevice;
  rerender(<DeviceRoles section="input" view={view}/>);
  expect(screen.getByText('Pointer locked to')).toBeTruthy();
  cursor.context = 'local_paused';
  rerender(<DeviceRoles section="input" view={view}/>);
  expect(screen.queryByText('Laptop')).toBeNull();
  expect(screen.getAllByText('Sharing paused')).toHaveLength(2);
});
