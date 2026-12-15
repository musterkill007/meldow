import { Icon } from 'oink-ui';
import type { DeviceCard, DeviceCardsView } from '../api/cards';
import { formatNumber, tr } from '../i18n';
import { settingsText } from './organization';

function AudioRoles({ view, local }: { view: DeviceCardsView; local: DeviceCard }) {
  // Group ownership is independent of this machine's selected hardware.
  // A stale or offline receiver still owns its role until the group changes it.
  const exit = view.exitVolume;
  const receiver = exit && view.cards.find(c => c.device === exit.receiverDevice);
  const mic = local.status?.microphone;
  const source = mic?.sourceDevice && view.cards.find(c => c.device === mic.sourceDevice);
  const sourceName = mic?.sourceDevice && (mic.sourceName || (source && source.name));
  const count = receiver?.status?.speaker?.activeSources;
  const exitOffline = exit?.condition === 'offline' || receiver?.section === 'offline';
  const microphone = sourceName || (!mic || mic.sourceDevice || mic.mode === 'unavailable' ? tr('状态未知') : tr('未设置'));
  return <dl className="setp__roles">
    <div>
      <dt>
        <Icon><path d="M3 7h3l4-3v12l-4-3H3zM13 7a4 4 0 0 1 0 6M15.5 4.5a7.5 7.5 0 0 1 0 11"/></Icon>
        {settingsText('outputRole')}
      </dt>
      <dd>
        <bdi>{exit?.receiverName || (exit ? tr('状态未知') : tr('未设置'))}</bdi>
        {exit?.receiverDevice === local.device && <span>{tr('本机')}</span>}
        {exitOffline ? <span>{tr('离线')}</span> : <>
          {exit?.condition === 'ready' && exit.outputName && <span><bdi>{exit.outputName}</bdi></span>}
          {exit?.muted === true && <span>{settingsText('muted')}</span>}
          {count != null && count > 0 && <span>{settingsText('senders')} {formatNumber(count)}</span>}
        </>}
      </dd>
    </div>
    <div>
      <dt>
        <Icon><rect x="7" y="2.5" width="6" height="10" rx="3"/><path d="M4 9a6 6 0 0 0 12 0M10 15v2.5M7 17.5h6"/></Icon>
        {settingsText('sourceRole')}
      </dt>
      <dd>
        <bdi>{microphone}</bdi>
        {mic?.sourceDevice === local.device && <span>{tr('本机')}</span>}
        {source && source.section === 'offline' && <span>{tr('离线')}</span>}
      </dd>
    </div>
  </dl>;
}

function inputMode(mode?: string) {
  if (mode === 'shared') return tr('共享');
  if (mode === 'local') return tr('本地');
  if (mode === 'disabled') return tr('禁用');
  if (mode === 'fault') return tr('不可用');
  return tr('状态未知');
}

function InputRoles({ local }: { local: DeviceCard }) {
  const status = local.status;
  const cursor = status?.cursor;
  if (!cursor || !status) return null;
  const paused = local.pause?.paused || cursor.context === 'local_paused';
  const locked = !!cursor.lockedDevice && cursor.lockedDevice === cursor.focusDevice;
  return <dl className="setp__roles">
    <div>
      <dt>
        <Icon><path d="m4.5 3 12 7-5.3 1.2-2.3 5.3z"/></Icon>
        {settingsText(locked ? 'locked' : 'focus')}
      </dt>
      <dd>
        {paused ? tr('共享已暂停') : cursor.context === 'independent' ? tr('本机') :
          <bdi>{cursor.focusName || tr('状态未知')}</bdi>}
        {!paused && cursor.context === 'group' && cursor.focusDevice === local.device && <span>{tr('本机')}</span>}
      </dd>
    </div>
    <div>
      <dt><Icon name="sliders"/>{settingsText('localControls')}</dt>
      <dd>
        {paused ? tr('共享已暂停') : <>
          <bdi>{tr('键盘')} · {inputMode(status.keyboard?.icon)}</bdi>
          <bdi>{tr('鼠标')} · {inputMode(status.mouse?.icon)}</bdi>
        </>}
      </dd>
    </div>
  </dl>;
}

export function DeviceRoles({ section, view }: { section: 'audio' | 'input'; view: DeviceCardsView | null }) {
  const local = view?.cards.find(c => c.section === 'this_device');
  if (!view || !local) return null;
  return section === 'audio' ? <AudioRoles view={view} local={local}/> : <InputRoles local={local}/>;
}
