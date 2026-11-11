/** Length of one presented-frame sampling window. */
export const PRESENTED_WINDOW_MS = 10_000;

/** Frames the viewer actually presented during one window, measured by the page clock. */
export interface PresentedRate {
  window_ms: number;
  presented_frames: number;
  dropped_frames: number;
  width: number;
  height: number;
}

/**
 * Counts presented frames from requestVideoFrameCallback metadata. Windows
 * start at the first presented frame, so connection setup is not reported as
 * a slow window; a stalled stream still closes its window with what it showed.
 */
export function presentedSampler() {
  let base: { at: number; presented: number; dropped: number } | null = null;
  let latest = { presented: 0, dropped: 0, width: 0, height: 0 };
  let callbacks = 0;
  return {
    frame(at: number, presentedFrames: number | undefined, dropped: number, width: number, height: number) {
      callbacks += 1;
      latest = { presented: presentedFrames ?? callbacks, dropped, width, height };
      base ??= { at, presented: latest.presented, dropped };
    },
    flush(at: number): PresentedRate | null {
      if (!base || at <= base.at) return null;
      const rate = {
        window_ms: at - base.at,
        presented_frames: Math.max(0, latest.presented - base.presented),
        dropped_frames: Math.max(0, latest.dropped - base.dropped),
        width: latest.width,
        height: latest.height,
      };
      base = { at, presented: latest.presented, dropped: latest.dropped };
      return rate;
    },
  };
}
