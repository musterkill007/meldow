import { expect, it } from 'vitest';
import { presentedSampler } from './presented';

it('reports presented frames over the measured window, starting at the first presented frame', () => {
  const sampler = presentedSampler();
  expect(sampler.flush(1_000)).toBeNull();
  sampler.frame(2_000, 50, 0, 1920, 1080);
  for (let n = 1; n <= 600; n++) sampler.frame(2_000 + n * 16.667, 50 + n, 2, 1920, 1080);
  expect(sampler.flush(12_000)).toEqual({
    window_ms: 10_000, presented_frames: 600, dropped_frames: 2, width: 1920, height: 1080,
  });
  // A stalled stream closes its next window with what it actually showed.
  expect(sampler.flush(22_000)).toEqual({
    window_ms: 10_000, presented_frames: 0, dropped_frames: 0, width: 1920, height: 1080,
  });
});

it('counts callbacks when the browser does not report presentedFrames', () => {
  const sampler = presentedSampler();
  for (let n = 0; n < 31; n++) sampler.frame(n * 33.3, undefined, 0, 1280, 720);
  expect(sampler.flush(1_000)?.presented_frames).toBe(30);
});
