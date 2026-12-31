import { useMemo } from 'react';
import { phoneQrMatrix } from './phoneQrMatrix';

export function PhoneQr({ value }: { value: string }) {
  const path = useMemo(() => {
    const runs: string[] = [];
    phoneQrMatrix(value).forEach((row, y) => {
      for (const match of row.matchAll(/1+/g)) {
        const width = match[0].length;
        runs.push(`M${match.index} ${y}h${width}v1h-${width}z`);
      }
    });
    return runs.join('');
  }, [value]);

  // Reserve four white modules on all sides, including in dark mode.
  return <svg width="196" height="196" viewBox="-4 -4 45 45" shapeRendering="crispEdges"
    role="img" aria-label="QR" xmlns="http://www.w3.org/2000/svg">
    <rect x="-4" y="-4" width="45" height="45" fill="#fff"/>
    <path d={path} fill="#000"/>
  </svg>;
}
