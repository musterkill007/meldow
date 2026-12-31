import type { Device } from '../devices/types';
import type { WindowSession } from '../window-share/types';
import type { Screen } from './geometry';

type Session = Pick<WindowSession, 'id' | 'peer' | 'direction' | 'display' | 'state' | 'source_display_key' | 'place'>;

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
type Binding = Pick<Screen, 'extension' | 'shows'>;

/** A display key is local to its source. A session without an unambiguous
 * native tile does not get to create one, borrow a physical screen, or infer
 * ownership from a display's title, size, wallpaper or desktop coordinates.
 *
 * Only a source of an earlier version puts the extended display on the canvas.
 * Otherwise the monitor that shows the picture gets the label and nothing more. */
export function displayExtensions(
  screens: readonly Screen[],
  cards: ReadonlyMap<string, Card>,
  live?: DisplaySessions,
): ReadonlyMap<Screen, Binding> {
  const bound = new Map<Screen, Binding>();
  const local = live?.localDeviceId && cards.get(live.localDeviceId);
  if (!live || !local || local.group !== 'self') return bound;

  const active = live.sessions.filter(s => s.display === true && (s.state === 'connecting' || s.state === 'ready'));
  const tiles = (owner: Card, key?: string | null) => typeof key === 'string' && key.trim()
    ? screens.filter(s => s.device === owner.id && s.displayKey === key) : [];
  for (const session of active) {
    const peer = cards.get(session.peer);
    if (!peer || peer.group !== 'online' || !session.id) continue;
    if (session.direction !== 'source' && session.direction !== 'viewer') continue;
    const [source, viewer] = session.direction === 'source' ? [local, peer] : [peer, local];
    const extension: DisplayExtension = {
      sessionId: session.id,
      sourceId: source.id, sourceName: source.name,
      viewerId: viewer.id, viewerName: viewer.name,
      state: session.state === 'ready' ? 'ready' : 'connecting',
    };
    const candidates = tiles(source, session.source_display_key);
    if (!candidates.length) {
      const [monitor] = tiles(viewer, session.place?.monitor);
      if (monitor) bound.set(monitor, { shows: extension });
      continue;
    }
    const screen = candidates[0];
    if (candidates.length !== 1 || !screen.virtual) continue;

    // A conflicting claim invalidates the first one as well. The order of
    // events from different peers never decides who can move a screen.
    if (bound.has(screen) || active.some(other => other !== session && other.id === session.id)) {
      bound.set(screen, {});
      continue;
    }
    bound.set(screen, { extension });
  }
  return bound;
}

/** What to ask for to see the running extended display on this monitor, which is
 * another one of the computer that shows it. */
export function displayMove(
  screen: Pick<Screen, 'device' | 'displayKey' | 'groupSize'>,
  live: DisplaySessions,
): { sessionId: string; monitor: string } | undefined {
  const session = live.sessions.find(s => s.display && s.state === 'ready'
    && screen.device === (s.direction === 'viewer' ? live.localDeviceId : s.peer));
  const monitor = screen.displayKey;
  if (!session || !monitor || (screen.groupSize ?? 0) < 2 || session.place?.monitor === monitor) return;
  return { sessionId: session.id, monitor };
}

/** Names may change during a drag. A change of owner or session may not. */
export function sameDisplaySession(a?: DisplayExtension, b?: DisplayExtension): boolean {
  return a?.sessionId === b?.sessionId && a?.sourceId === b?.sourceId
    && a?.viewerId === b?.viewerId && a?.state === b?.state;
}
