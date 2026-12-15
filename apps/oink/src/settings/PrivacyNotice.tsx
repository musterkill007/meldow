import { useRef, useState } from 'react';
import { Button, Dialog, type DialogProps } from 'oink-ui';
import { tr, useLanguage, type Language } from '../i18n';
import en from '../../../../PRIVACY.md?raw';
import zh from '../../../../PRIVACY.zh-CN.md?raw';
import ja from '../../../../PRIVACY.ja.md?raw';
import ko from '../../../../PRIVACY.ko.md?raw';
import './privacy.css';

// Keep the packaged notice readable offline. The document is text, never HTML.
const notices: Record<Language, string> = { en, 'zh-Hans': zh, ja, ko };

function NoticeText() {
  const language = useLanguage();
  const paragraphs = notices[language].trim().replace(/\r\n/g, '\n').split(/\n{2,}/);
  return (
    <article key={language} lang={language} className="privacy-notice ok-scroll ok-focusable" tabIndex={0} aria-label={tr('隐私政策')}>
      {paragraphs.map((block, index) => {
        if (/^#+ /.test(block)) return <h3 key={index}>{block.replace(/^#+ /, '')}</h3>;
        if (block.startsWith('- ')) return (
          <ul key={index}>{block.slice(2).split(/\n- /).map((line, i) => <li key={i}>{line}</li>)}</ul>
        );
        return <p key={index}>{block}</p>;
      })}
    </article>
  );
}

export function PrivacyNotice({ label }: { label: string }) {
  const trigger = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  return <>
    <button ref={trigger} type="button" className="privacy-link ok-focusable" aria-haspopup="dialog"
      onClick={() => setOpen(true)}>{label}</button>
    <Dialog {...({ contained: true } as Partial<DialogProps>)} open={open} onOpenChange={setOpen}
      container={trigger.current?.closest<HTMLElement>('.win') ?? null} size={500} title={tr('隐私政策')}
      actions={<Button onClick={() => setOpen(false)}>{tr('关闭')}</Button>}>
      <NoticeText />
    </Dialog>
  </>;
}
