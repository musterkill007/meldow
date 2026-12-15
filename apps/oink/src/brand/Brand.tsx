// Keep the two strokes independently themeable at menu and welcome sizes.
export function Mark() {
  return (
    <g fill="none" strokeLinecap="round" strokeLinejoin="round" strokeWidth="7.6">
      <path d="M5 17.8 13.9 7.2q2.3-2.7 4.6.1L26 16l7.5-8.7q2.3-2.8 4.6-.1L47 17.8" stroke="var(--ok-accent)" />
      <path d="M5 26.2 13.9 36.8q2.3 2.7 4.6-.1L26 28l7.5 8.7q2.3 2.8 4.6.1L47 26.2" stroke="currentColor" />
    </g>
  );
}

export function Lettering() {
  return (
    <path
      d="M4 38V5L19 26L34 5V38 M45 26H69C69 19 64 14 57 14C50 14 45 19 45 26C45 34 51 39 58 39C62 39 65 38 68 35 M79 4V34Q79 39 84 39 M117 4V38 M117 26.5a12 12 0 1 1-24 0a12 12 0 1 1 24 0 M151 26.5a12 12 0 1 1-24 0a12 12 0 1 1 24 0 M160 15L168 38L176.5 15L185 38L193 15"
      stroke="currentColor" fill="none" strokeWidth="6.6" strokeLinecap="round" strokeLinejoin="round"
    />
  );
}

export function Wordmark({ className }: { className: string }) {
  return (
    <svg className={className} viewBox="0 0 197 43" role="img" aria-label="Meldow">
      <Lettering />
    </svg>
  );
}
