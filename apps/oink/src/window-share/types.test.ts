import { expect, it } from 'vitest';
import { frameMatchesGeometry, pictureRect, type WindowGeometry } from './types';

it('maps only the picture inside horizontal and vertical letterboxing', () => {
  expect(pictureRect({ x: 10, y: 40, width: 800, height: 600 }, 1280, 720))
    .toEqual({ x: 10, y: 115, width: 800, height: 450 });
  expect(pictureRect({ x: 0, y: 0, width: 800, height: 400 }, 400, 400))
    .toEqual({ x: 200, y: 0, width: 400, height: 400 });
});

it('waits for the actual RTP frame belonging to the new geometry, including clock wrap', () => {
  const geometry: WindowGeometry = { revision: 2, rect: { x: 0, y: 0, width: 2000, height: 1125 }, width: 1280, height: 720, rtp_timestamp: 0xfffffff0 };
  expect(frameMatchesGeometry(geometry, { width: 1280, height: 720, rtpTimestamp: 0xffffffe0 })).toBe(false);
  expect(frameMatchesGeometry(geometry, { width: 1280, height: 720, rtpTimestamp: 0xfffffff0 })).toBe(true);
  expect(frameMatchesGeometry(geometry, { width: 1280, height: 720, rtpTimestamp: 20 })).toBe(true);
  expect(frameMatchesGeometry(geometry, { width: 640, height: 360, rtpTimestamp: 20 })).toBe(false);
  expect(frameMatchesGeometry(geometry, { width: 1280, height: 720 })).toBe(false);
  expect(frameMatchesGeometry({ ...geometry, rtp_timestamp: null }, { width: 1280, height: 720, rtpTimestamp: 20 })).toBe(false);
});
it('does not create an input surface before there is valid picture geometry', () => {
  expect(pictureRect({ x: 0, y: 0, width: 0, height: 400 }, 1280, 720)).toBeNull();
  expect(pictureRect({ x: 0, y: 0, width: 800, height: 400 }, NaN, 720)).toBeNull();
});
