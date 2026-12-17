import { useRef, useState, type ReactNode } from 'react';
import { Button, Dialog, type DialogProps } from 'oink-ui';
import { tr, useLanguage, type Language } from '../i18n';
import type { ReportStatus } from './model';
import en from '../../../../PRIVACY.md?raw';
import zh from '../../../../PRIVACY.zh-CN.md?raw';
import ja from '../../../../PRIVACY.ja.md?raw';
import ko from '../../../../PRIVACY.ko.md?raw';
import './privacy.css';

// Keep the packaged notice readable offline. The document is text, never HTML.
const notices: Record<Language, string> = { en, 'zh-Hans': zh, ja, ko };

export function canEnableReports(report: ReportStatus | null) {
  return report?.configured === true && report.delivery_disabled === false;
}

/** The report switch has a use when reports can be sent or an earlier consent can be withdrawn. */
export function reportChoiceOffered(report: ReportStatus | null | undefined) {
  return canEnableReports(report ?? null) || report?.consent?.choice === 'granted';
}

function reportDescription(report: ReportStatus | null) {
  if (!report) return tr('暂时无法读取报告设置。');
  const granted = report.consent?.choice === 'granted';
  if (!canEnableReports(report)) {
    const reason = report.configured
      ? tr('报告发送已暂停，目前不会向 Sentry 欧盟数据中心发送报告。')
      : tr('此版本未配置报告接收端，不会发送崩溃或性能报告。');
    return granted ? `${reason} ${tr('你的同意仍然有效，可在设置中关闭开关以撤销。')}` : reason;
  }
  return granted
    ? tr('你已允许 Meldow 向 Sentry 欧盟数据中心发送报告。报告不含按键、屏幕或文件内容。')
    : tr('仅在你同意后，Meldow 才会向 Sentry 欧盟数据中心发送报告。报告不含按键、屏幕或文件内容。');
}

function NoticeText({ status }: { status: string }) {
  const language = useLanguage();
  const paragraphs = notices[language].trim().replace(/\r\n/g, '\n').split(/\n{2,}/);
  return (
    <article key={language} lang={language} className="privacy-notice ok-scroll ok-focusable" tabIndex={0} aria-label={tr('隐私政策')}>
      <p>{status}</p>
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

/** `lead` replaces the report status in front of the link. The notice itself always opens with the status. */
export function PrivacyNotice({ label, report, lead }: { label: string; report: ReportStatus | null; lead?: ReactNode }) {
  const trigger = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const status = reportDescription(report);
  return <>
    {lead ?? status}{' '}
    <button ref={trigger} type="button" className="privacy-link ok-focusable" aria-haspopup="dialog"
      onClick={() => setOpen(true)}>{label}</button>
    <Dialog {...({ contained: true } as Partial<DialogProps>)} open={open} onOpenChange={setOpen}
      container={trigger.current?.closest<HTMLElement>('.win') ?? null} size={500} title={tr('隐私政策')}
      actions={<Button onClick={() => setOpen(false)}>{tr('关闭')}</Button>}>
      <NoticeText status={status} />
    </Dialog>
  </>;
}
