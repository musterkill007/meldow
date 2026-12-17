import { tr, useLanguage } from '../i18n';
import type { Language, MessageKey } from '../i18n';
import type { Platform } from '../window/DesktopWindow';
import type { OnboardingStep } from './Onboarding';
import { WelcomeLogo } from './WelcomeLogo';

const intro = {
  'zh-Hans': {
    title: 'Mac 和 Windows 协同工作',
    text: '一套键鼠控制多台电脑，跨屏拖放文件、共享音频。还可以把 Mac 桌面扩展到 Windows 屏幕。',
  },
  en: {
    title: 'Mac and Windows together',
    text: 'Use one keyboard and mouse across computers, drag files between screens, and share audio. Extend your Mac desktop to a Windows display.',
  },
  ja: {
    title: 'Mac と Windows を連携',
    text: '1 組のキーボードとマウスで複数のパソコンを操作し、画面間でファイルをドラッグしたり、音声を共有したりできます。Mac のデスクトップを Windows の画面に拡張することもできます。',
  },
  ko: {
    title: 'Mac과 Windows 연결',
    text: '키보드와 마우스 한 세트로 여러 컴퓨터를 제어하고 화면 간에 파일을 끌어 놓거나 오디오를 공유하세요. Mac 데스크탑을 Windows 화면으로 확장할 수도 있습니다.',
  },
} satisfies Record<Language, { title: string; text: string }>;

const stepLabel = { welcome: '外观', perms: '权限', telemetry: '隐私', connect: '添加设备' } satisfies Record<OnboardingStep, MessageKey>;
const setupSteps: Record<Platform, readonly OnboardingStep[]> = {
  mac: ['welcome', 'perms', 'telemetry', 'connect'],
  win: ['welcome', 'telemetry', 'connect'],
};

/** A build that cannot send reports has no report page. A page that is already open stays in the list. */
export function stepsFor(platform: Platform, reports: boolean, current: OnboardingStep): readonly OnboardingStep[] {
  return setupSteps[platform].filter(step => step !== 'telemetry' || reports || step === current);
}

export function WorkspaceIntro({ step, platform, connected, version, reports }: {
  step: OnboardingStep; platform: Platform; connected: boolean; version: string; reports: boolean;
}) {
  const copy = intro[useLanguage()];
  const all = stepsFor(platform, reports, step);
  const steps = connected && step !== 'connect' ? all.slice(0, -1) : all;
  const current = steps.indexOf(step) + 1;
  const label = tr(stepLabel[step]);
  return (
    <aside className="ob-side">
      <div className="ob-brand">
        <WelcomeLogo />
        <span className="ob-ver">v{version}</span>
      </div>
      <div className="ob-intro">
        <WorkspaceScene />
        <h2>{copy.title}</h2>
        <p>{copy.text}</p>
      </div>
      <div className="ob-progress" role="progressbar" aria-label={tr('欢迎使用 Meldow')}
        aria-valuenow={current} aria-valuemin={1} aria-valuemax={steps.length} aria-valuetext={label + ' ' + current + ' / ' + steps.length}>
        <span className="ob-progress__steps" aria-hidden>
          {steps.map((name, index) => <span key={name} data-filled={index < current || undefined} />)}
        </span>
        <span className="ob-progress__count">{current} / {steps.length}</span>
        <span>{label}</span>
      </div>
    </aside>
  );
}

function WorkspaceScene() {
  return (
    <svg className="ob-scene" viewBox="0 0 356 215" fill="none" aria-hidden="true" focusable="false">
      <g strokeLinecap="round" strokeLinejoin="round">
        <ellipse cx="244" cy="178" rx="83" ry="5" fill="currentColor" opacity=".06"/>
        <ellipse cx="108" cy="199" rx="94" ry="5" fill="currentColor" opacity=".07"/>
        <g className="ob-scene__extension">
          <rect x="38" y="19" width="117" height="69" rx="7" fill="currentColor" fillOpacity=".045"
            stroke="currentColor" strokeWidth="1.55" strokeDasharray="4 5"/>
          <path d="M155 52h17m-76 36v19" stroke="currentColor" strokeWidth="1.5" strokeDasharray="2 4"/>
          <circle cx="96" cy="53" r="13" fill="currentColor" fillOpacity=".12"/>
          <path d="M90 53h12m-6-6v12" stroke="currentColor" strokeWidth="2"/>
        </g>
        <path d="M237 136h29l2 31 14 5v3h-62v-3l15-5Z" fill="var(--ob-metal)" stroke="var(--ob-frame)" strokeWidth="1.6"/>
        <path d="M236 159l1-14h30l1 14Z" fill="var(--ob-frame)" opacity=".4"/>
        <rect x="168" y="36" width="173" height="113" rx="8" fill="var(--ob-frame)"/>
        <rect x="173" y="41" width="163" height="97" rx="4" fill="var(--ob-screen)"/>
        <path d="M173 101c53-41 93 20 163-19v52a4 4 0 0 1-4 4H177a4 4 0 0 1-4-4Z" fill="var(--ok-accent)" opacity=".18"/>
        <path d="M173 115c51 18 93-24 163-6v25a4 4 0 0 1-4 4H177a4 4 0 0 1-4-4Z" fill="var(--ok-accent)" opacity=".34"/>
        <circle cx="254" cy="143.5" r="1.3" fill="var(--ob-metal)"/>
        <g transform="translate(269 57)">
          <rect width="48" height="28" rx="6" fill="var(--ob-window)" stroke="var(--ob-outline)"/>
          <path d="M9 13v2m5-5v8m5-12v16m5-11v6m5-10v14m5-11v8m5-5v2" stroke="var(--ok-accent)" strokeWidth="2.6"/>
        </g>
        <rect x="24" y="102" width="156" height="91" rx="7" fill="var(--ob-frame)"/>
        <rect x="29" y="107" width="146" height="79" rx="3" fill="var(--ob-screen)"/>
        <path d="M29 145q32-15 65 2t81-8v44a3 3 0 0 1-3 3H32a3 3 0 0 1-3-3Z" fill="var(--ok-accent)" opacity=".19"/>
        <path d="M29 158q27 17 70 3t76 7v15a3 3 0 0 1-3 3H32a3 3 0 0 1-3-3Z" fill="var(--ok-accent)" opacity=".32"/>
        <path d="M13 190h178q-2 7-12 7H25q-10 0-12-7Z" fill="var(--ob-metal)" stroke="var(--ob-frame)" strokeWidth="1.7"/>
        <path d="M87 191h30q-1 3-4 3H91q-3 0-4-3Z" fill="var(--ob-frame)" opacity=".55"/>
        <g transform="translate(50 120)">
          <rect width="62" height="44" rx="5" fill="var(--ob-window)" stroke="var(--ob-outline)"/>
          <path d="M0 10h62M16 10v34" stroke="var(--ob-outline)"/>
          <path d="M6 5h1m4 0h1m4 0h1" stroke="var(--ob-frame)" opacity=".55" strokeWidth="2.5"/>
          <path d="M26 20h19m-19 6h25m-25 6h13" stroke="var(--ob-outline)" strokeWidth="3"/>
        </g>
        <path d="M99 156c67 21 117-22 140-58" stroke="var(--ob-frame)" strokeWidth="2" strokeDasharray="3 5"/>
        <circle cx="99" cy="156" r="4" fill="var(--ok-accent)" stroke="var(--ob-window)" strokeWidth="2"/>
        <g className="ob-scene__carry">
          <path d="M244 98h16l8 8v19h-24Z" fill="var(--ob-window)" stroke="var(--ob-frame)" strokeWidth="1.7"/>
          <path d="M260 98v8h8m-18 6h11m-11 5h7" stroke="var(--ob-frame)" strokeWidth="1.4"/>
          <path d="M225 79l7 31 6-8 7 11 5-3-7-11 10-1Z" fill="var(--ok-accent)" stroke="var(--ob-frame)" strokeWidth="4"/>
          <path d="M225 79l7 31 6-8 7 11 5-3-7-11 10-1Z" fill="var(--ok-accent)" stroke="var(--ob-window)" strokeWidth="1.8"/>
        </g>
      </g>
    </svg>
  );
}
