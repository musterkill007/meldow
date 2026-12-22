import { Wordmark } from '../brand/Brand';
import { useEffect, useRef, useState } from 'react';
import { Button, Icon, Tag } from 'oink-ui';
import { AppIcon } from './DesktopWindow';
import type { Platform, StageSize } from './DesktopWindow';
import { shell } from '../api/client';
import { inTauri } from '../api/transport';
import { tr, useLanguage, type Language } from '../i18n';
// Says what Meldow does. Where it came from is a legal notice and stands in
// the line below the copyright, which the license terms require to stay.
const summary = {
  'zh-Hans': 'Mac 和 Windows 共用一套键盘和鼠标，Windows 电脑还能当 Mac 的扩展屏。',
  en: 'One keyboard and mouse across Mac and Windows, and a Windows PC as a second display for your Mac.',
  ja: '1 組のキーボードとマウスを Mac と Windows で共有。Windows PC は Mac の拡張ディスプレイにもなります。',
  ko: '키보드와 마우스 한 세트를 Mac과 Windows에서 함께 쓰고, Windows PC를 Mac의 확장 디스플레이로 쓸 수 있습니다.',
} satisfies Record<Language, string>;

const sourceFiles = {
  'zh-Hans': ['Meldow 源码与声明', '请在本版本安装包旁获取同一构建的 Meldow 源码包、依赖锁文件和构建脚本。'],
  en: ['Meldow source and notices', 'The source archive for this build, dependency lockfiles and build scripts accompany the Meldow installer.'],
  ja: ['Meldow のソースと表示事項', 'このビルドのソース、依存関係のロックファイル、ビルドスクリプトは Meldow のインストーラーに付属します。'],
  ko: ['Meldow 소스 및 고지', '이 빌드의 소스, 종속성 잠금 파일, 빌드 스크립트는 Meldow 설치 프로그램과 함께 제공됩니다.'],
} satisfies Record<Language, [string, string]>;

const REPO = 'https://github.com/musterkill007/meldow';
interface LicenseComponent {
    id: string;
    name: string;
    version: string;
    build?: string | null;
    ecosystem: string;
    repository: string | null;
    licenseExpression: string;
    selectedLicense: string;
    copyright: string[];
    licenseFiles: {
        path: string;
        sha256: string;
    }[];
    scope: string[];
}
interface Inventory {
    schemaVersion: 1;
    components: LicenseComponent[];
}
const GITHUB = 'M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27.68 0 1.36.09 2 .27 1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.013 8.013 0 0016 8c0-4.42-3.58-8-8-8z';
function Doodle() {
    return (
      <svg className="about__doodle" viewBox="0 0 360 92" aria-hidden>
        <g strokeWidth="1.6">
          <path strokeDasharray="1 6" d="M23 75H337" />
          <rect className="about__fill" x="65" y="34" width="58" height="36" rx="4" />
          <path className="about__fill" d="M59 70H129Q128 75 121 75H67Q60 75 59 70Z" />
          <path d="M172 63V74M187 63V74M163 75H196" />
          <rect className="about__fill" x="137" y="12" width="85" height="51" rx="5" />
          <rect className="about__fill" x="236" y="31" width="62" height="38" rx="4" />
          <path d="M267 69V75M253 75H281" />
          <path stroke="var(--ok-accent)" d="M92 53H157M151 47L157 53L151 59M202 46H267M261 40L267 46L261 52" />
          <path d="M173 32V48L177 44L180 51L184 49L181 42H187Z" fill="var(--ok-text)" stroke="none" />
        </g>
      </svg>
    );
}

export function AboutWindow({ platform, open, front, version, build, stage, onFront, onClose }: {
    platform: Platform;
    open: boolean;
    front: boolean;
    version: string;
    build?: string | null;
    stage: StageSize;
    onFront: () => void;
    onClose: () => void;
}) {
  const language = useLanguage();
  const close = (
    platform === 'mac' ? (
      <div className="mac-lights">
        <button type="button" className="mac-light" data-kind="close" aria-label={tr('关闭')} onClick={onClose}>
          <svg viewBox="0 0 12 12" aria-hidden><path d="M3.5 3.5l5 5M8.5 3.5l-5 5" /></svg>
        </button>
        <button type="button" className="mac-light" data-kind="min" aria-label={tr('最小化')} disabled><svg viewBox="0 0 12 12" aria-hidden /></button>
        <button type="button" className="mac-light" data-kind="zoom" aria-label={tr('全屏')} disabled><svg viewBox="0 0 12 12" aria-hidden /></button>
      </div>
    ) : (
      <div className="win-caps">
        <button type="button" className="win-cap" data-kind="close" aria-label={tr('关闭')} onClick={onClose}>
          <svg viewBox="0 0 10 10" aria-hidden><path d="M.5.5l9 9M9.5.5l-9 9" /></svg>
        </button>
      </div>
    )
  );

    const [page, setPage] = useState<'main' | 'licenses'>('main');
    const [inventory, setInventory] = useState<Inventory | null>(null);
    const [selected, setSelected] = useState<string | null>(null);
    const [terms, setTerms] = useState<string>('');
    const [error, setError] = useState(false);
    const termsGeneration = useRef(0);
    useEffect(() => {
        if (!open)
            return;
        void shell.attribution('third-party-licenses.json').then(text => {
            const parsed = JSON.parse(text) as Inventory;
            if (parsed.schemaVersion !== 1 || !Array.isArray(parsed.components))
                throw new Error('schema');
            setInventory(parsed);
        }).catch(() => setError(true));
    }, [open]);
    const showTerms = async (component: LicenseComponent) => {
        const generation = ++termsGeneration.current;
        setSelected(component.id);
        setTerms('');
        setError(false);
        try {
            const texts = await Promise.all(component.licenseFiles.map(file => shell.attribution(file.path)));
            if (termsGeneration.current === generation) setTerms([...component.copyright, ...texts].join('\n\n'));
        }
        catch {
            if (termsGeneration.current === generation) setError(true);
        }
    };
    const showDocuments = async (id: 'product' | 'source', files: string[]) => {
        const generation = ++termsGeneration.current;
        setPage('licenses');
        setSelected(id);
        setError(false);
        setTerms('');
        try {
            const texts = await Promise.all(files.map(path => shell.attribution(path)));
            if (termsGeneration.current === generation) setTerms(texts.join('\n\n'));
        } catch {
            if (termsGeneration.current === generation) setError(true);
        }
    };
    void stage;
    return <div className="win about" data-platform={platform} data-active={front ? '' : undefined} data-front="" role="dialog" aria-label={tr('关于 Meldow')} style={{ left: 0, top: 0, width: '100%', height: '100%' }} onPointerDownCapture={onFront} onKeyDown={e => { if (e.key === 'Escape')
        onClose(); }}>
    <div className="win__titlebar about__bar" data-tauri-drag-region>
      <span hidden={inTauri && platform === 'win'} style={inTauri && platform === 'mac' ? {visibility:'hidden',pointerEvents:'none'} : undefined}>{close}</span>
      {page === 'licenses' && <span className="about__crumb"><Button variant="ghost" size="sm" iconOnly aria-label={tr('返回')} onClick={() => { termsGeneration.current++; if (selected === 'source' || selected === 'product') {
            setSelected(null); setPage('main'); setError(false);
        } else if (selected)
        setSelected(null);
    else
        setPage('main'); }}><Icon name="arrow-left"/></Button><span>{tr('开源软件引用')}</span></span>}
    </div>
    {page === 'main' ? <div className="about__main ok-scroll">
      <AppIcon platform={platform} size={58}/><Wordmark className="about__word" /><p className="about__ver">{build==null?tr('版本 {0}', version):tr('版本 {0} ({1})', version, build)}</p>
      <p className="about__origin">{summary[language]}</p>
      <p className="about__copy">Meldow © 2026 musterkill007</p>
      <p className="about__copy">Modified from Oink © 2026 Hachiwii · 4101114</p>
      <Button className="about__repo" variant="ghost" size="sm" onClick={() => { void shell.openUrl(REPO); }} leading={<svg className="about__gh" viewBox="0 0 16 16" aria-hidden><path d={GITHUB}/></svg>}>musterkill007/meldow</Button>
      <Button className="about__oss" variant="ghost" size="sm" trailing={<Icon name="chevron-right"/>} onClick={() => setPage('licenses')}>{tr('开源软件引用')}</Button>
      <Button variant="ghost" size="sm" onClick={() => void showDocuments('source', ['NOTICE'])}>{sourceFiles[language][0]}</Button>
      <Button variant="ghost" size="sm" onClick={() => void showDocuments('product', ['LICENSE', 'LICENSE-ADDITIONAL-TERMS.md'])}>GPL-3.0-only · {tr('附加条款')}</Button>
      <Doodle />
    </div> : <div className="about__licenses ok-scroll">
      {selected === 'source' && <p className="about__lead">{sourceFiles[language][1]}</p>}
      {error && <p role="alert">{tr('无法读取许可文件')}</p>}
      {selected ? <pre className="license-text">{terms || tr('正在读取…')}</pre> : <><p className="about__lead">{tr('Meldow 使用了以下开源软件，感谢它们的作者。')}</p>
        {!inventory && <p role="status">{tr('正在读取…')}</p>}
        <ul>{inventory?.components.map(l => <li key={l.id}>
          <button type="button" className="about__license-link ok-focusable" onClick={() => { void showTerms(l); }}><span className="about__lic-name">{l.name}<span className="about__lic-ver">{l.version}</span></span><span className="about__lic-note">{l.copyright.join(' · ') || l.name} · {l.scope.join(', ')}</span></button>
          <Tag className="about__lic-tag" size="sm">{l.licenseExpression}</Tag>
          {l.repository && /^https?:\/\//.test(l.repository) && <Button size="sm" variant="ghost" iconOnly aria-label={tr('项目主页')} onClick={() => { void shell.openUrl(l.repository!); }}><Icon name="external"/></Button>}
        </li>)}</ul></>}
    </div>}
  </div>;
}
