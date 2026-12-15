import { tr } from '../i18n';
import { useId } from 'react';
import type { ThemeMode } from 'oink-ui';

const TONES = {
  light: { desk: '#e8e5de', window: '#fffefa', rail: '#f2f0eb', ink: '#918f88', tile: '#d6d4ce', line: '#dcd8d0' },
  dark: { desk: '#181919', window: '#292a2a', rail: '#212222', ink: '#777977', tile: '#484b4a', line: '#383a39' },
} as const;

function MiniUI({ tone }: { tone: keyof typeof TONES }) {
  const c = TONES[tone];
  return (
    <g>
      <rect width="140" height="88" fill={c.desk} />
      <rect x="9" y="10" width="122" height="68" rx="6" fill={c.window} stroke={c.line} />
      <path d="M15 10.5H49V77.5H15a5.5 5.5 0 0 1-5.5-5.5V16a5.5 5.5 0 0 1 5.5-5.5Z" fill={c.rail} />
      <path d="M16 17h1m3 0h1m3 0h1" stroke={c.ink} strokeWidth="2.5" strokeLinecap="round" />
      {[0, 1, 2].map(i => (
        <g key={i} transform={`translate(15 ${29 + i * 12})`}>
          {i === 0 && <rect x="-2" y="-5" width="32" height="10" rx="3" fill={c.line} />}
          <rect y="-2" width="5" height="4" rx=".7" fill={c.ink} />
          <rect x="8" y="-1.5" width={i === 1 ? 12 : 15} height="2.5" rx="1.25" fill={c.ink} />
          {i === 1 && <circle cx="26" r="1.7" className="ob-mini__accent" />}
        </g>
      ))}
      <path d="M55 18h21" stroke={c.ink} strokeWidth="2.5" strokeLinecap="round" />
      <rect x="60" y="30" width="34" height="22" rx="3.5" fill={c.tile} />
      <rect x="70" y="54" width="23" height="14" rx="3" fill={c.tile} />
      <rect x="97" y="34" width="23" height="17" rx="3" className="ob-mini__sel" />
    </g>
  );
}

function Preview({ mode }: { mode: ThemeMode }) {
  const clip = useId();
  return (
    <svg className="ob-theme__art" viewBox="0 0 140 88" aria-hidden>
      {mode === 'system' ? (
        <>
          <defs><clipPath id={clip}><rect x="70" width="70" height="88" /></clipPath></defs>
          <MiniUI tone="light" />
          <g clipPath={`url(#${clip})`}><MiniUI tone="dark" /></g>
        </>
      ) : <MiniUI tone={mode} />}
    </svg>
  );
}

const MODES: Array<{ value: ThemeMode; label: string }> = [
  { value: 'system', get label() { return tr('跟随系统'); } },
  { value: 'light', get label() { return tr('浅色'); } },
  { value: 'dark', get label() { return tr('深色'); } },
];

export function ThemeCards({ value, onChange, labelledBy, disabled }: { disabled?: boolean; value: ThemeMode; onChange: (v: ThemeMode) => void; labelledBy?: string }) {
  const name = useId();
  return (
    <div className="ob-themes" role="radiogroup" aria-labelledby={labelledBy}>
      {MODES.map((m) => (
        <label key={m.value} className="ob-theme">
          <input
            type="radio" className="ob-theme__input" name={name} value={m.value}
            disabled={disabled} checked={value === m.value} onChange={() => onChange(m.value)}
          />
          <span className="ob-theme__card"><span className="ob-theme__clip"><Preview mode={m.value} /></span></span>
          <span className="ob-theme__label">{m.label}</span>
        </label>
      ))}
    </div>
  );
}
