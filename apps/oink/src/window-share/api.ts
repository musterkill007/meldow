import { call } from '../api/client';
import { transport } from '../api/transport';
import type { DisplayDirections } from './extendScreen';
import type { PresentedRate } from './presented';
import type { NativeStatus, SharedWindow, SharedWindowIcon, ViewerBounds, WindowSession } from './types';

export interface DisplayAccess { peer: string; scope: string; allowed: boolean }

export const windowShare = {
  access: () => call<DisplayAccess[]>('window_display_access'),
  setAccess: (peer: string, scope: string, allowed: boolean) =>
    call<DisplayAccess[]>('set_window_display_access', { peer, scope, allowed }),
  directions: () => call<DisplayDirections[]>('window_share_directions'),
  request: (peer: string) => call<WindowSession>('window_share_request', { peer }),
  /** Opens an empty extended display shown on `peer`. */
  start: (peer: string) => call<WindowSession>('window_share_start', { peer }),
  independentPeers: () => call<string[]>('independent_peers'),
  independentStart: (peer: string) => call<WindowSession>('independent_start', { peer }),
  independentStopEmpty: (sessionId: string) => call<boolean>('independent_stop_empty', { session_id: sessionId }),
  independentWindows: () => call<SharedWindow[]>('independent_windows'),
  independentWindowIcons: (windows: readonly Pick<SharedWindow, 'id' | 'pid'>[]) =>
    transport.shell<SharedWindowIcon[]>('independent_window_icons', { windows: windows.map(({ id, pid }) => ({ id, pid })) }),
  independentSend: (peer: string, { id, pid }: SharedWindow) =>
    call<null>('independent_send', { peer, id, pid }),
  sessions: () => call<WindowSession[]>('window_share_sessions'),
  /** Moves the running extended display to `monitor`, a display key of the computer that shows it. */
  showOn: (sessionId: string, monitor: string) => call<null>('window_share_show_on', { session_id: sessionId, monitor }),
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
  /** The window returns to full screen by itself; this page keeps its layout meanwhile. */
  minimize: () => transport.shell<void>('viewer_minimize', { generation: generation() }),
  stats: (rate: PresentedRate) => transport.shell<void>('viewer_stats', { generation: generation(), rate }),
  /** Opens the list in System Settings where a person lets this Mac's Meldow use the local network. */
  networkSettings: () => transport.shell<void>('viewer_network_settings', { generation: generation() }),
};
