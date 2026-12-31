// @vitest-environment jsdom
import { cleanup, render } from '@testing-library/react';
import { afterEach, expect, it } from 'vitest';
import { PhoneQr } from './PhoneQr';
import { phoneQrMatrix } from './phoneQrMatrix';

afterEach(cleanup);

const example = 'http://192.0.2.100:65535/#' + 'aB4_-'.repeat(8) + 'xYz';

it('protects each pairing link as a version 5-M symbol with both format copies', () => {
  for (const value of [example, 'x'.repeat(84)]) {
    const rows = phoneQrMatrix(value);
    expect(rows).toHaveLength(37);
    expect(rows.every(row => /^[01]{37}$/.test(row))).toBe(true);
    expect(rows[0]).toMatch(/^11111110.*01111111$/);
    expect(rows[6].slice(8, 29)).toBe('101010101010101010101');
    expect(rows[30].slice(28, 33)).toBe('10101');
    expect(rows[29][8]).toBe('1');
    const vertical = rows.map(row => row[8]).join('');
    const first = rows[8].slice(0, 6) + rows[8].slice(7, 9) + vertical[7] + [...vertical.slice(0, 6)].reverse().join('');
    const second = [...vertical.slice(-7)].reverse().join('') + rows[8].slice(-8);
    expect(first).toBe(second);
    expect([0x5412, 0x5125, 0x5e7c, 0x5b4b, 0x45f9, 0x40ce, 0x4f97, 0x4aa0]).toContain(parseInt(first, 2));
  }
});

it('rejects excess bytes without putting a secret in the error', () => {
  expect(() => phoneQrMatrix('x'.repeat(85))).toThrow(/^Pairing URL exceeds QR capacity$/);
});

it('renders only local paths with a white quiet zone and refreshes on key rotation', () => {
  const view = render(<PhoneQr value={example}/>);
  const svg = view.getByRole('img');
  expect(svg.getAttribute('viewBox')).toBe('-4 -4 45 45');
  expect(svg.querySelector('rect')?.getAttribute('fill')).toBe('#fff');
  expect(svg.querySelector('image, a, use')).toBeNull();
  expect(svg.outerHTML).not.toContain(example);
  const old = svg.querySelector('path')?.getAttribute('d');
  expect(old).toBeTruthy();
  view.rerender(<PhoneQr value={example.slice(0, -1) + 'A'}/>);
  expect(svg.querySelector('path')?.getAttribute('d')).not.toBe(old);
});
