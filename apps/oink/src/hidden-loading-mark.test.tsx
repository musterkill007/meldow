// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { cleanup, render } from '@testing-library/react';
import { Button, OinkProvider } from 'oink-ui';
import { afterEach, beforeAll, expect, it } from 'vitest';
import { buttonLoadingMark } from './brand/Brand';

beforeAll(() => {
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }) });
  const style = document.createElement('style');
  const buttonCss = createRequire(import.meta.url).resolve('oink-ui/styles/button.css');
  style.textContent = readFileSync(buttonCss, 'utf8') + readFileSync('src/app.css', 'utf8');
  document.head.append(style);
});
afterEach(cleanup);

const button = (loading: boolean, motion: 'full' | 'reduced' = 'full') => (
  <OinkProvider tail={buttonLoadingMark} defaultMotion={motion}>
    <Button loading={loading}>Save</Button>
  </OinkProvider>
);

it('turns both windows together and stops as soon as loading ends', () => {
  const { container, rerender } = render(button(false));
  const mark = container.querySelector('.ok-btn__status .mw-loading')!;
  const windows = mark.querySelector('g')!;
  expect(windows.querySelectorAll('path')).toHaveLength(2);
  expect(mark.getAttribute('aria-hidden')).toBe('true');

  // A hidden infinite animation keeps WebKit painting the window on every frame.
  const animations = () => [mark, ...mark.querySelectorAll('*')]
    .map(node => getComputedStyle(node).animation).filter(value => value && value !== 'none');
  expect(animations()).toEqual([]);
  rerender(button(true));
  expect(getComputedStyle(mark).animation).toBe('none');
  expect(getComputedStyle(windows).animation).toContain('mw-half-turn');
  rerender(button(false));
  expect(animations()).toEqual([]);
  expect(getComputedStyle(mark).transition).toBe('none');
});

it('keeps the loading mark still with reduced motion', () => {
  const { container } = render(button(true, 'reduced'));
  expect(getComputedStyle(container.querySelector('.mw-loading > g')!).animation).toBe('none');
  expect(container.querySelector('button')?.getAttribute('aria-busy')).toBe('true');
});
