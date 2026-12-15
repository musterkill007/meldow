export interface WindowRect { x: number; y: number; width: number; height: number }
export interface SharedWindow {
  id: number;
  pid: number;
  app_name: string;
  title: string;
  rect: WindowRect;
}
export interface WindowGeometry {
  revision: number;
  rect: WindowRect;
  width: number;
  height: number;
  rtp_timestamp?: number | null;
}
export interface WindowSession {
  id: string;
  peer: string;
  source_window: SharedWindow;
  geometry: WindowGeometry;
  direction: 'source' | 'viewer';
  state: 'connecting' | 'ready' | 'closed' | 'failed';
  offer_sdp: string | null;
  error: string | null;
  /** The source Mac's whole extended display; false for one window from an older Mac. */
  display: boolean;
  /** System display UUID on the desktop source, valid for this live session only. */
  source_display_key?: string | null;
}
export interface ViewerBounds {
  rect: WindowRect;
  viewport_width: number;
  viewport_height: number;
  geometry_revision: number;
  media_ready: boolean;
  /** The whole picture area in CSS pixels; the Mac's extended display follows it. */
  stage_width: number;
  stage_height: number;
  /** Bottom controls covering the stage in full screen, in CSS pixels. */
  overlay_height: number;
  transport: ViewerTransport;
}
/**
 * The native picture of a session that the viewer window receives and shows
 * itself, in place of this page's receiver and video element.
 */
export interface NativeStatus {
  /** Counts the changes; statuses can arrive out of order, and the highest one is current. */
  sequence: number;
  /** A picture has been presented. */
  playing: boolean;
  /** The geometry revision the presented picture belongs to, 0 if none. */
  presented_revision: number;
  /** Why presentation ended. */
  error: string | null;
}
/** Follow this window's picture area and DPI, or keep a 1920×1080 stream whatever the window does. */
export type ViewerTransport = 'follow' | 'fixed_1080p';
export type WindowShareEvent = { type: 'window_share'; data: { session: WindowSession } };

/** Return the actual picture rectangle, excluding object-fit letterboxing. */
export function pictureRect(box: WindowRect, width: number, height: number): WindowRect | null {
  if (![box.x, box.y, box.width, box.height, width, height].every(Number.isFinite)
      || box.width <= 0 || box.height <= 0 || width <= 0 || height <= 0) return null;
  const scale = Math.min(box.width / width, box.height / height);
  const w = width * scale, h = height * scale;
  return { x: box.x + (box.width - w) / 2, y: box.y + (box.height - h) / 2, width: w, height: h };
}

/** RTP's 32-bit clock wraps; an older frame must not unlock new source geometry. */
export function frameMatchesGeometry(geometry: WindowGeometry, frame: { width: number; height: number; rtpTimestamp?: number }): boolean {
  const anchor = geometry.rtp_timestamp;
  const timestamp = frame.rtpTimestamp;
  if (anchor === null || anchor === undefined || timestamp === undefined
      || !Number.isInteger(anchor) || !Number.isInteger(timestamp)
      || anchor < 0 || anchor > 0xffffffff || timestamp < 0 || timestamp > 0xffffffff) return false;
  return frame.width === geometry.width && frame.height === geometry.height
    && ((timestamp - anchor) >>> 0) < 0x80000000;
}

/** The more recent of two native statuses. */
export function newerNativeStatus(current: NativeStatus | null, next: NativeStatus): NativeStatus {
  return current && current.sequence >= next.sequence ? current : next;
}
