const leftWindow = 'M2 24Q2 8 18 8H50C60 8 63 12 64 18C52 22 48 34 45 45C41.5 58 35 65 23 65H19Q2 65 2 48ZM11.5 21.8a3.5 3.5 0 1 0 7 0a3.5 3.5 0 1 0 -7 0ZM22.5 21.8a3.5 3.5 0 1 0 7 0a3.5 3.5 0 1 0 -7 0ZM33.5 21.8a3.5 3.5 0 1 0 7 0a3.5 3.5 0 1 0 -7 0Z';

// The first closed contour omits the window controls at button sizes.
const pane = leftWindow.slice(0, leftWindow.indexOf('Z') + 1);
export const buttonLoadingMark = (
  <svg className="mw-loading" viewBox="0 0 104 88" aria-hidden="true" focusable="false">
    <g>
      <path d={pane} fill="currentColor" stroke="none" />
      <path d={pane} fill="currentColor" stroke="none" transform="rotate(180 52 44)" />
    </g>
  </svg>
);

export function Mark() {
  return (
    <g fill="currentColor" fillRule="evenodd">
      <path d={leftWindow} />
      <path d="M102 64Q102 80 86 80H54C44 80 41 76 40 70C52 66 56 54 59 43C62.5 30 69 23 81 23H85Q102 23 102 40ZM67.91 36.4875H72.932q0.81 0 0.81 0.81v0.405q0 0.81 -0.81 0.81h-5.022q-0.81 0 -0.81 -0.81v-0.405q0 -0.81 0.81 -0.81ZM78.521 34.179H83.381q0.891 0 0.891 0.891v4.86q0 0.891 -0.891 0.891h-4.86q-0.891 0 -0.891 -0.891v-4.86q0 -0.891 0.891 -0.891ZM79.4525 35.88H82.4495q0.1215 0 0.1215 0.1215v2.997q0 0.1215 -0.1215 0.1215h-2.997q-0.1215 0 -0.1215 -0.1215v-2.997q0 -0.1215 0.1215 -0.1215ZM87.35 34.989L88.889 33.45L91.4 35.961L93.911 33.45L95.45 34.989L92.939 37.5L95.45 40.011L93.911 41.55L91.4 39.039L88.889 41.55L87.35 40.011L89.861 37.5Z" />
      <circle cx="15" cy="21.8" r="3.5" fill="#ff655b"/>
      <circle cx="26" cy="21.8" r="3.5" fill="#ffbd39"/>
      <circle cx="37" cy="21.8" r="3.5" fill="#38cf70"/>
    </g>
  );
}

export function Lettering() {
  return (
    <g fill="currentColor" fillRule="evenodd">
      <path d="M2 81V7H20.7L42.5 44.5L64.3 7H83V81H66.5V32.4L46.6 66.1H38.3L18.5 32.4V81Z" />
      <path d="M120.7 82.4C103.2 82.4 91.7 70.8 91.7 53.6C91.7 37.2 103.4 24.8 119.7 24.8C136.4 24.8 146.7 36.1 146.7 53C146.7 55 146.6 56.9 146.3 58.6H107.7C109.1 65.7 113.5 69.5 121.3 69.5C127.2 69.5 131.3 67.1 134.7 63L145 71.4C139 79.1 130.9 82.4 120.7 82.4ZM107.6 48.1H131.3C130.4 41.5 126.1 37.5 119.7 37.5C113.6 37.5 109.1 41.4 107.6 48.1Z" />
      <path d="M154.4 4H170.3V81H154.4Z" />
      <path d="M220.3 4H236.1V81H220.9V74.4C217.4 79.2 211.7 82.4 203.7 82.4C188.8 82.4 178.2 70.4 178.2 53.6C178.2 36.7 188.8 24.8 203.7 24.8C211.4 24.8 217.1 27.8 220.3 32.2ZM207.5 68.5C215.4 68.5 220.9 62.2 220.9 53.6S215.4 38.7 207.5 38.7S194.2 45 194.2 53.6S199.6 68.5 207.5 68.5Z" />
      <path d="M273.1 82.4C256.1 82.4 244 70 244 53.6C244 37.2 256.1 24.8 273.1 24.8S302.2 37.2 302.2 53.6C302.2 70 290.1 82.4 273.1 82.4ZM273.1 68.6C281.1 68.6 286.3 62.2 286.3 53.6S281.1 38.6 273.1 38.6S259.9 45 259.9 53.6S265.1 68.6 273.1 68.6Z" />
      <path d="M303.7 26.2H320L329.8 60.1L340.7 26.2H354.1L365 60.1L374.8 26.2H390.7L372.7 81H357.9L347.2 48.2L336.5 81H321.7Z" />
    </g>
  );
}

export function Wordmark({ className }: { className: string }) {
  return (
    <svg className={className} viewBox="0 0 392 88" role="img" aria-label="Meldow">
      <Lettering />
    </svg>
  );
}
