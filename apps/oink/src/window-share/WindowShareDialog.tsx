import { useEffect, useRef, useState } from 'react';
import { Button, Dialog } from 'oink-ui';
import type { DialogProps } from 'oink-ui';
import type { Device } from '../devices/types';
import { ApiFailure } from '../api/client';
import { tr } from '../i18n';
import { windowShare } from './api';
import { shareErrorText } from './errors';
import type { SharedWindow } from './types';
import './window-share.css';

export function WindowShareDialog({ device, container, onClose }: {
  device: Device | null; container: HTMLElement | null; onClose: () => void;
}) {
  const [windows, setWindows] = useState<SharedWindow[]>([]);
  const [selected, setSelected] = useState<number | null>(null);
  const [loading, setLoading] = useState(false);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [refresh, setRefresh] = useState(0);
  const last = useRef(device);
  if (device) last.current = device;
  useEffect(() => {
    if (!device) return;
    let active = true;
    setLoading(true); setError(null); setSelected(null); setWindows([]);
    void windowShare.windows().then(rows => {
      if (!active) return;
      setWindows(rows); setSelected(rows[0]?.id ?? null);
    }).catch(error => {
      if (active) setError(error instanceof ApiFailure && error.detail ? error.detail : tr('无法读取可共享窗口，请检查屏幕录制权限。'));
    }).finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [device?.id, refresh]);
  const share = async () => {
    if (!device || selected === null || pending) return;
    setPending(true); setError(null);
    try { await windowShare.start(device.id, selected); onClose(); }
    catch (error) { setError(error instanceof ApiFailure && error.detail ? shareErrorText(error.detail) : tr('无法共享窗口，请确认两台设备均已连接并支持窗口共享。')); }
    finally { setPending(false); }
  };
  const contained = { contained: true } as Partial<DialogProps>;
  return <Dialog {...contained} open={!!device} container={container} size={480}
    title={tr('共享窗口到 {0}', last.current?.name ?? '')}
    onOpenChange={open => { if (!open && !pending) onClose(); }}
    actions={<><Button onClick={onClose} disabled={pending}>{tr('取消')}</Button>
      <Button variant="accent" loading={pending} disabled={pending || loading || selected === null || device?.group !== 'online'} onClick={() => { void share(); }}>{tr('共享窗口')}</Button></>}>
    <div className="window-picker">
      <div className="window-picker__heading"><span>{tr('选择此 Mac 上的窗口')}</span>
        <Button size="sm" disabled={loading || pending} onClick={() => setRefresh(value => value + 1)}>{tr('刷新')}</Button></div>
      {loading && <p role="status">{tr('正在读取窗口…')}</p>}
      {error && <p className="window-picker__error" role="alert">{error}</p>}
      {!loading && !error && windows.length === 0 && <p>{tr('没有可共享的窗口')}</p>}
      <div className="window-picker__list" role="radiogroup" aria-label={tr('选择此 Mac 上的窗口')}>
        {windows.map(window => <label className="window-picker__item" key={window.id} data-selected={selected === window.id || undefined}>
          <input type="radio" name="window-share-source" value={window.id} checked={selected === window.id}
            disabled={pending} onChange={() => setSelected(window.id)}/>
          <span><strong>{window.title || window.app_name}</strong><small>{tr('{0} · {1} × {2}', window.app_name, Math.round(window.rect.width), Math.round(window.rect.height))}</small></span>
        </label>)}
      </div>
    </div>
  </Dialog>;
}
