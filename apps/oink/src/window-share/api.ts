import { call } from '../api/client';
import { transport } from '../api/transport';
import type { PresentedRate } from './presented';
import type { SharedWindow, ViewerBounds, WindowSession } from './types';

export const windowShare = {
  peers: () => call<string[]>('window_share_peers'),
  windows: () => call<SharedWindow[]>('window_share_windows'),
  start: (peer: string, windowId: number) => call<WindowSession>('window_share_start', { peer, window_id: windowId }),
  sessions: () => call<WindowSession[]>('window_share_sessions'),
  stop: (sessionId: string) => call<null>('window_share_stop', { session_id: sessionId }),
};

const generation = () => (window as Window & { __OINK_WINDOW_GENERATION__?: number }).__OINK_WINDOW_GENERATION__ ?? 0;
export const viewer = {
  attach: () => transport.shell<{ session: WindowSession; language: string }>('viewer_attach', { generation: generation() }),
  answer: (sdp: string) => transport.shell<void>('viewer_answer', { generation: generation(), sdp }),
  bounds: (bounds: ViewerBounds) => transport.shell<void>('viewer_bounds', { generation: generation(), bounds }),
  stop: (closeWindow = true) => transport.shell<void>('viewer_stop', { generation: generation(), closeWindow }),
  fullscreen: (fullscreen: boolean) => transport.shell<void>('viewer_fullscreen', { generation: generation(), fullscreen }),
  stats: (rate: PresentedRate) => transport.shell<void>('viewer_stats', { generation: generation(), rate }),
};
