import { afterEach, expect, it, vi } from 'vitest';
import { receiveWindow } from './receiver';

class Peer extends EventTarget {
  static last: Peer;
  iceGatheringState = 'gathering';
  connectionState = 'new';
  localDescription: RTCSessionDescriptionInit | null = null;
  ontrack: ((event: RTCTrackEvent) => void) | null = null;
  onconnectionstatechange: (() => void) | null = null;
  close = vi.fn();
  constructor() { super(); Peer.last = this; }
  async setRemoteDescription() {}
  async createAnswer() { return { type: 'answer', sdp: 'answer' }; }
  async setLocalDescription(description: RTCSessionDescriptionInit) { this.localDescription = description; }
  complete() { this.iceGatheringState = 'complete'; this.dispatchEvent(new Event('icegatheringstatechange')); }
}
afterEach(() => { vi.unstubAllGlobals(); vi.useRealTimers(); });
async function ready() { for (let i = 0; i < 8; i++) await Promise.resolve(); }

it('sends the complete answer once and closes the receiver on native-window teardown', async () => {
  vi.stubGlobal('RTCPeerConnection', Peer);
  const controller = new AbortController(), answer = vi.fn(async () => {});
  const receiving = receiveWindow('offer', controller.signal, vi.fn(), vi.fn(), answer);
  await ready();
  expect(answer).not.toHaveBeenCalled();
  Peer.last.complete();
  const receiver = await receiving;
  expect(answer).toHaveBeenCalledExactlyOnceWith('answer');
  controller.abort(); receiver.close();
  expect(Peer.last.close).toHaveBeenCalledOnce();
});

it('aborting while ICE is pending cancels signaling and releases the peer', async () => {
  vi.stubGlobal('RTCPeerConnection', Peer);
  const controller = new AbortController(), answer = vi.fn(async () => {});
  const receiving = receiveWindow('offer', controller.signal, vi.fn(), vi.fn(), answer);
  const result = expect(receiving).rejects.toMatchObject({ name: 'AbortError' });
  await ready(); controller.abort(); await result;
  expect(answer).not.toHaveBeenCalled();
  expect(Peer.last.close).toHaveBeenCalledOnce();
});

it('a failed connection releases the peer and reports a single failure', async () => {
  vi.stubGlobal('RTCPeerConnection', Peer);
  const failure = vi.fn(), controller = new AbortController();
  const receiving = receiveWindow('offer', controller.signal, vi.fn(), failure, async () => {});
  await ready(); Peer.last.complete(); await receiving;
  Peer.last.connectionState = 'failed'; Peer.last.onconnectionstatechange?.();
  expect(failure).toHaveBeenCalledOnce();
  expect(Peer.last.close).toHaveBeenCalledOnce();
});
