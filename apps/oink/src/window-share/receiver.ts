export interface Receiver {
  close(): void;
}

/** One native viewer owns one receiver; signaling stays on Meldow's paired link. */
export async function receiveWindow(
  offer: string,
  signal: AbortSignal,
  onStream: (stream: MediaStream) => void,
  onFailure: (error: Error) => void,
  answer: (sdp: string) => Promise<void>,
): Promise<Receiver> {
  const peer = new RTCPeerConnection({ iceServers: [] });
  let closed = false;
  const close = () => {
    if (closed) return;
    closed = true;
    signal.removeEventListener('abort', close);
    peer.ontrack = null;
    peer.onconnectionstatechange = null;
    peer.close();
  };
  if (signal.aborted) { close(); throw new DOMException('Cancelled', 'AbortError'); }
  signal.addEventListener('abort', close, { once: true });
  peer.ontrack = event => {
    if (closed || event.track.kind !== 'video') return;
    onStream(event.streams[0] ?? new MediaStream([event.track]));
  };
  peer.onconnectionstatechange = () => {
    if (!closed && peer.connectionState === 'failed') {
      onFailure(new Error('connection_failed'));
      close();
    }
  };
  try {
    await peer.setRemoteDescription({ type: 'offer', sdp: offer });
    if (signal.aborted) throw new DOMException('Cancelled', 'AbortError');
    await peer.setLocalDescription(await peer.createAnswer());
    await completeIce(peer, signal);
    if (signal.aborted) throw new DOMException('Cancelled', 'AbortError');
    const sdp = peer.localDescription?.sdp;
    if (!sdp || new TextEncoder().encode(sdp).byteLength > 8192) throw new Error('answer_too_large');
    await answer(sdp);
    if (signal.aborted) throw new DOMException('Cancelled', 'AbortError');
    return { close };
  } catch (error) {
    close();
    throw error;
  }
}

function completeIce(peer: RTCPeerConnection, signal: AbortSignal): Promise<void> {
  if (peer.iceGatheringState === 'complete') return Promise.resolve();
  return new Promise((resolve, reject) => {
    const finish = (error?: Error) => {
      clearTimeout(timeout);
      peer.removeEventListener('icegatheringstatechange', changed);
      signal.removeEventListener('abort', aborted);
      if (error) reject(error); else resolve();
    };
    const changed = () => { if (peer.iceGatheringState === 'complete') finish(); };
    const aborted = () => finish(new DOMException('Cancelled', 'AbortError'));
    const timeout = setTimeout(() => finish(new Error('ice_timeout')), 15_000);
    peer.addEventListener('icegatheringstatechange', changed);
    signal.addEventListener('abort', aborted, { once: true });
    if (signal.aborted) aborted(); else changed();
  });
}
