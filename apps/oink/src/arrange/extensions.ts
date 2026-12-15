import type { Device } from '../devices/types';
import type { WindowSession } from '../window-share/types';
import type { Screen } from './geometry';

type Session = Pick<WindowSession, 'id' | 'peer' | 'direction' | 'display' | 'state' | 'source_display_key'>;

export interface DisplaySessions {
  localDeviceId?: string;
  sessions: readonly Session[];
}

export interface DisplayExtension {
  sessionId: string;
  sourceId: string;
  sourceName: string;
  viewerId: string;
  viewerName: string;
  state: 'connecting' | 'ready';
}

type Card = Pick<Device, 'id' | 'name' | 'group'>;

/** A display key is local to its source. A session without an unambiguous
 * native tile does not get to create one, borrow a physical screen, or infer
 * ownership from a display's title, size, wallpaper or desktop coordinates. */
export function displayExtensions(
  screens: readonly Screen[],
  cards: ReadonlyMap<string, Card>,
  live?: DisplaySessions,
): ReadonlyMap<Screen, DisplayExtension | null> {
  const bound = new Map<Screen, DisplayExtension | null>();
  const local = live?.localDeviceId && cards.get(live.localDeviceId);
  if (!live || !local || local.group !== 'self') return bound;

  const active = live.sessions.filter(s => s.display === true && (s.state === 'connecting' || s.state === 'ready'));
  for (const session of active) {
    const key = session.source_display_key;
    const peer = cards.get(session.peer);
    if (!peer || peer.group !== 'online' || !session.id || typeof key !== 'string' || !key.trim()) continue;
    if (session.direction !== 'source' && session.direction !== 'viewer') continue;
    const [source, viewer] = session.direction === 'source' ? [local, peer] : [peer, local];
    const candidates = screens.filter(s => s.device === source.id && s.displayKey === key);
    const screen = candidates[0];
    if (candidates.length !== 1 || !screen.virtual) continue;

    // A conflicting claim invalidates the first one as well. The order of
    // events from different peers never decides who can move a screen.
    if (bound.has(screen) || active.some(other => other !== session && other.id === session.id)) {
      bound.set(screen, null);
      continue;
    }
    bound.set(screen, {
      sessionId: session.id,
      sourceId: source.id, sourceName: source.name,
      viewerId: viewer.id, viewerName: viewer.name,
      state: session.state === 'ready' ? 'ready' : 'connecting',
    });
  }
  return bound;
}

/** Names may change during a drag. A change of owner or session may not. */
export function sameDisplaySession(a?: DisplayExtension, b?: DisplayExtension): boolean {
  return a?.sessionId === b?.sessionId && a?.sourceId === b?.sourceId
    && a?.viewerId === b?.viewerId && a?.state === b?.state;
}
