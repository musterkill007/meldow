import type { Layout, Placement } from '../api/types';
import type { Screen } from './geometry';
import type { Device } from '../devices/types';
import { displayExtensions, type DisplaySessions } from './extensions';

// A fixed renderer scale keeps drag arithmetic precise; API values remain in the ratio plane.
export const RENDER_SCALE = 4096;

/** Draws device transforms over native geometry (live, or a history snapshot's via nativeLayout). */
export function renderLayout(
  layout: Layout,
  wallpapers: Record<string, string>,
  placements?: Placement[],
): Screen[] {
  // New virtual screens must not renumber physical tiles or change their fallback artwork.
  const displays = layout.geometry.screens;
  let physical = 0;
  let virtual = displays.filter(s => !s.display.is_virtual).length;
  return displays.map(screen => {
    const native = screen.display.bounds;
    const saved = placements?.find(placement => placement.device === screen.key.device);
    const origin = saved ? {
      x: saved.origin.x + native.x * saved.scale,
      y: saved.origin.y + native.y * saved.scale,
    } : screen.origin;
    const size = saved ? { w: native.w * saved.scale, h: native.h * saved.scale } : screen.size;
    const id = `${screen.key.device}:${screen.key.display}`;
    return {
      id,
      device: screen.key.device,
      displayKey: screen.key.display === screen.display.key ? screen.key.display : undefined,
      virtual: screen.display.is_virtual,
      name: screen.device_name,
      x: origin.x * RENDER_SCALE,
      y: origin.y * RENDER_SCALE,
      w: size.w * RENDER_SCALE,
      h: size.h * RENDER_SCALE,
      groupSize: layout.geometry.screens.filter(peer => peer.key.device === screen.key.device).length,
      wallpaper: screen.display.is_virtual ? virtual++ : physical++,
      image: wallpapers[id],
      labelWidth: native.w,
      labelHeight: native.h,
      minimumWidth: screen.size.w * RENDER_SCALE * Math.min(1, 640 / native.w),
    };
  });
}

// Resolve card presentation after history so names and connectivity stay live.
export function presentScreens(
  screens: Screen[],
  devices: ReadonlyArray<Pick<Device, 'id' | 'name' | 'group'>>,
  live?: DisplaySessions,
): Screen[] {
  const cards = new Map(devices.map(device => [device.id, device]));
  const extensions = displayExtensions(screens, cards, live);
  return screens.map(screen => {
    const device = cards.get(screen.device ?? '');
    return {
      ...screen,
      name: device?.name ?? screen.name,
      offline: device?.group === 'offline',
      extension: extensions.get(screen) ?? undefined,
    };
  });
}

/** Empty drawing input captures the backend's current group placements. */
export function layoutPlacements(layout: Layout, screens: Screen[]): Placement[] {
  const devices = new Set(layout.geometry.screens.map(screen => screen.key.device));
  return [...devices].map(device => {
    const source = layout.geometry.screens.find(screen => screen.key.device === device)!;
    const next = screens.find(screen => screen.id === `${source.key.device}:${source.key.display}`);
    const scale = (next ? next.w / RENDER_SCALE : source.size.w) / source.display.bounds.w;
    const origin = next ? { x: next.x / RENDER_SCALE, y: next.y / RENDER_SCALE } : source.origin;
    return {
      device,
      origin: {
        x: origin.x - source.display.bounds.x * scale,
        y: origin.y - source.display.bounds.y * scale,
      },
      scale,
    };
  });
}

// Keep offline placements available, but never present default visibility as a live owner decision.
export function hasScreenVisibility(screen: { visibility_pending?: boolean }, group?: Device['group']): boolean {
  return !screen.visibility_pending || group === 'offline';
}

/** View-time exclusion only: keep native geometry, profiles and hidden bits intact.
 * Missing AX also excludes a computer from edit/compaction targets. Permission
 * changes never compact or save; native controllability already gates routing. */
export function visibleScreens(
  screens: Screen[],
  layout: Layout | null,
  devices: ReadonlyArray<Pick<Device, 'id' | 'screenSharing' | 'screen' | 'paused' | 'accessibilityMissing'> & Partial<Pick<Device, 'group'>>>,
): Screen[] {
  return screens.filter(screen => {
    const owner = devices.find(device => device.id === screen.device);
    const backend = layout?.geometry.screens.find(item => `${item.key.device}:${item.key.display}` === screen.id);
    if (backend && !hasScreenVisibility(backend, owner?.group)) return false;
    return !owner?.accessibilityMissing && !owner?.paused && owner?.screenSharing !== false && owner?.screen !== 'disabled' && !backend?.hidden && !backend?.device_disabled;
  });
}
