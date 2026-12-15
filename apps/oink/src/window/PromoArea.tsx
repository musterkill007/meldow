import { tr, useLanguage } from '../i18n';
import { useState } from 'react';
import { CoffeeIcon, SponsorQrDialog, useSponsorItems } from '../sponsor/Sponsor';
import { localized, type SponsorItem } from '../sponsor/list';
import { Button, DropdownMenu, MenuItem } from 'oink-ui';
import { shell } from '../api/client';
import { agent } from '../api/store';
export function PromoArea({ sponsor = true, container = null }: { sponsor?: boolean; container?: HTMLElement | null }) {
    const [qr, setQr] = useState<SponsorItem | null>(null);
    const { items, showFallback } = useSponsorItems();
    const language = useLanguage();
    const imageError = () => { showFallback(); setQr(null); };
    const select = (item: SponsorItem) => {
      if (item.action.type === 'qr') setQr(item);
      else if (new URL(item.action.url).protocol === 'https:') {
        void shell.openUrl(item.action.url).catch(() => agent.fail('unavailable'));
      }
    };
    if (!sponsor || !items.length) return null;
    return (<div className="win__promo" role="group" aria-label={tr('推广')}>
      <DropdownMenu placement="bottom-end" matchTriggerWidth={false}
        trigger={<Button variant="ghost" size="sm" className="win__promo-sponsor" leading={<CoffeeIcon />}>{tr('赞助')}</Button>}>
        {items.map(item => <MenuItem key={item.id}
          icon={<img className="sponsor-mark" src={item.icon} alt="" width={20} height={20} onError={imageError} />}
          onSelect={() => select(item)}>{localized(item.name, language)}</MenuItem>)}
      </DropdownMenu>
      <SponsorQrDialog item={qr} onOpenChange={open => { if (!open) setQr(null); }} container={container} onImageError={imageError} />
    </div>);
}
