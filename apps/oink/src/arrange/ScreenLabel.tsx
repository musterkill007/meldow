import type { Language } from '../i18n';
import type { Screen } from './geometry';
import './screen-label.css';

interface DisplayCopy {
  virtual: string;
  extended: string;
  connecting: string;
  route(source: string, viewer: string): string;
}

const copy: Record<Language, DisplayCopy> = {
  'zh-Hans': {
    virtual: '虚拟屏', extended: '扩展屏', connecting: '连接中',
    route: (source, viewer) => `「${source}」提供桌面，「${viewer}」显示桌面`,
  },
  en: {
    virtual: 'Virtual display', extended: 'Extended display', connecting: 'Connecting',
    route: (source, viewer) => `${source} provides the desktop. ${viewer} displays it.`,
  },
  ja: {
    virtual: '仮想ディスプレイ', extended: '拡張ディスプレイ', connecting: '接続中',
    route: (source, viewer) => `「${source}」のデスクトップを「${viewer}」に表示します`,
  },
  ko: {
    virtual: '가상 디스플레이', extended: '확장 디스플레이', connecting: '연결 중',
    route: (source, viewer) => `${source} 기기의 데스크톱을 ${viewer} 기기에 표시합니다`,
  },
};

/** The full description is available to assistive technology at every zoom. */
export function displayTitle(screen: Screen, language: Language): string {
  const { extension } = screen;
  const text = copy[language];
  if (!extension) return screen.virtual ? `${screen.name} · ${text.virtual}` : screen.name;
  const state = extension.state === 'connecting' ? ` · ${text.connecting}` : '';
  return `${text.extended}${state} · ${text.route(extension.sourceName, extension.viewerName)}`;
}

export function moveTitle(screen: Screen, language: Language): string {
  return screen.extension ? `${copy[language].extended} · ${screen.extension.viewerName}` : screen.name;
}

export function ScreenLabel({ screen, language, resolution }: {
  screen: Screen;
  language: Language;
  resolution: string;
}) {
  const { extension } = screen;
  const text = copy[language];
  return (
    <span className="scr__label">
      {screen.virtual && (
        <span className="scr__kind" aria-hidden="true">
          <svg viewBox="0 0 20 16" width="18" height="15" fill="none" stroke="currentColor"
            strokeWidth="1.55" strokeLinecap="round" strokeLinejoin="round">
            <rect x="1.5" y="1.5" width="13" height="10" rx="2" />
            {extension
              ? <path d="M18.5 5.5v7a2 2 0 0 1-2 2h-10M5 6.5h6M8.5 4 11 6.5 8.5 9" />
              : <path d="M5 14.5h6M8 12v2.5M5 6.5h6" />}
          </svg>
          <span>{extension ? text.extended : text.virtual}</span>
          {extension?.state === 'connecting' && <span className="scr__connecting">{text.connecting}</span>}
        </span>
      )}
      {extension ? (
        <span className="scr__route" dir="ltr">
          <bdi className="scr__name">{extension.sourceName}</bdi>
          <svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor"
            aria-hidden="true" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <path d="M2 8h12M9 3l5 5-5 5" />
          </svg>
          <bdi className="scr__name">{extension.viewerName}</bdi>
        </span>
      ) : <span className="scr__name">{screen.name}</span>}
      <span className="scr__res">{resolution}</span>
    </span>
  );
}
