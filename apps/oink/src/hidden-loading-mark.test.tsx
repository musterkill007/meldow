// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { cleanup, render } from '@testing-library/react';
import { Button, OinkProvider } from 'oink-ui';
import { afterEach, beforeAll, expect, it } from 'vitest';

beforeAll(() => {
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: true, addEventListener() {}, removeEventListener() {} }) });
});
afterEach(cleanup);

/** The mark of a button that can load, with every element inside it. */
function mark(loading: boolean) {
  const { container } = render(<OinkProvider><Button loading={loading}>Save</Button></OinkProvider>);
  const tail = container.querySelector('.ok-btn__status .ok-tail');
  expect(tail, 'oink-ui keeps the loading mark in the page').not.toBeNull();
  return [tail!, ...tail!.querySelectorAll('*')];
}

/** oink-ui animates the hidden mark without end, and WebKit then paints the
 *  window on every frame. app.css stops it unless the button is loading. */
it('animates the loading mark of a button only while the button is loading', () => {
  const css = readFileSync('src/app.css', 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
  const rule = [...css.matchAll(/([^{}]+)\{([^}]*)\}/g)]
    .find(([, selector, body]) => selector.includes('.ok-btn__status') && /(^|;)\s*animation:\s*none/.test(body));
  expect(rule, 'app.css stops the hidden loading mark').toBeDefined();
  const selector = rule![1].trim();

  const idle = mark(false);
  expect(idle.length).toBeGreaterThan(1);
  expect(idle.map(node => node.matches(selector))).toEqual(idle.map(() => true));
  cleanup();
  const loading = mark(true);
  expect(loading.map(node => node.matches(selector))).toEqual(loading.map(() => false));
});
