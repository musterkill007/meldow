import { call } from '../api/client';
import { transport } from '../api/transport';
import type { PresentedRate } from './presented';
import type { NativeStatus, ViewerBounds, WindowSession } from './types';

export interface DisplayAccess { peer: string; scope: string; allowed: boolean }

export const windowShare = {
  access: () => call<DisplayAccess[]>('window_display_access'),
  setAccess: (peer: string, scope: string, allowed: boolean) =>
    call<DisplayAccess[]>('set_window_display_access', { peer, scope, allowed }),
  /** Paired devices that can show this Mac's extended display. */
  peers: () => call<string[]>('window_share_peers'),
  sources: () => call<string[]>('window_share_sources'),
  request: (peer: string) => call<WindowSession>('window_share_request', { peer }),
  /** Opens an empty extended display shown on `peer`. */
  start: (peer: string) => call<WindowSession>('window_share_start', { peer }),
  sessions: () => call<WindowSession[]>('window_share_sessions'),
  stop: (sessionId: string) => call<null>('window_share_stop', { session_id: sessionId }),
};

const generation = () => (window as Window & { __OINK_WINDOW_GENERATION__?: number }).__OINK_WINDOW_GENERATION__ ?? 0;
export const viewer = {
  /** `native` is set when the window shows the stream itself and has already answered the offer. */
  attach: () => transport.shell<{ session: WindowSession; language: string; native?: NativeStatus | null }>(
    'viewer_attach', { generation: generation() }),
  answer: (sdp: string) => transport.shell<void>('viewer_answer', { generation: generation(), sdp }),
  bounds: (bounds: ViewerBounds) => transport.shell<void>('viewer_bounds', { generation: generation(), bounds }),
  stop: (closeWindow = true) => transport.shell<void>('viewer_stop', { generation: generation(), closeWindow }),
  fullscreen: (fullscreen: boolean) => transport.shell<void>('viewer_fullscreen', { generation: generation(), fullscreen }),
  stats: (rate: PresentedRate) => transport.shell<void>('viewer_stats', { generation: generation(), rate }),
};
