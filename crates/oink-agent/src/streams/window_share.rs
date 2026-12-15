//! W0 is a paired, capability-gated reliable control lane. Closing either direction
//! retires its sessions; old input and old SDP are never replayed on a new stream.
use super::{
    StreamModule,
    machine::{Admit, InboundOrdinal},
};
use crate::{
    config_module::ConfigModule,
    window_share::wire::{self, Action},
};
use oink_foundation::DeviceId;
use oink_network::link::{
    InboundLow, InboundStream, LinkId, LinkLayer, LinkLost, PostError, QueueSpec, RecvStream, SendStream, StreamClosed,
    StreamDir, StreamId,
};
use oink_protocol::{
    frame::{StreamCode, StreamKind, StreamTag},
    v1,
};
use std::{collections::HashMap, sync::Arc};

pub const KINDS: &[StreamKind] = &[StreamKind::WindowShare];
#[derive(Debug)]
struct Peer {
    link: LinkId,
    ordinal: u32,
    inbound: InboundOrdinal,
    tx: Option<SendStream>,
    rx: Option<RecvStream>,
}
#[derive(Debug)]
pub(crate) struct WindowStreams {
    links: LinkLayer,
    config: ConfigModule,
    peers: HashMap<DeviceId, Peer>,
    wake: Arc<tokio::sync::Notify>,
    closed: Vec<DeviceId>,
    paused: bool,
}
impl WindowStreams {
    pub fn new(links: LinkLayer, config: ConfigModule) -> Self {
        Self {
            paused: config.applied().paused,
            links,
            config,
            peers: HashMap::new(),
            wake: Default::default(),
            closed: Vec::new(),
        }
    }
    pub fn wake(&self) -> Arc<tokio::sync::Notify> {
        self.wake.clone()
    }
    fn agreed(&self, peer: DeviceId, capability: &str) -> bool {
        self.peers.get(&peer).is_some_and(|state| {
            self.links.links().links.iter().any(|entry| {
                entry.peer == peer
                    && entry.link == state.link
                    && entry.state == oink_network::link::LinkState::Ready
                    && entry.agreement.contains(capability)
            })
        }) && self.config.peer_supports(peer, capability)
    }
    /// The W0 lane: window sessions as first released.
    pub fn supported(&self, peer: DeviceId) -> bool {
        self.agreed(peer, oink_foundation::window_share::CAPABILITY)
    }
    /// The peer also understands extended-display sessions. The old capability
    /// alone never qualifies: such a peer rejects the larger pictures and sizes.
    pub fn extends(&self, peer: DeviceId) -> bool {
        self.supported(peer) && self.agreed(peer, oink_foundation::window_share::DISPLAY_CAPABILITY)
    }
    pub fn display_refresh(&self, peer: DeviceId) -> bool {
        self.agreed(peer, oink_foundation::window_share::REFRESH_CAPABILITY)
    }
    pub fn display_key(&self, peer: DeviceId) -> bool {
        self.extends(peer) && self.agreed(peer, oink_foundation::window_share::DISPLAY_KEY_CAPABILITY)
    }
    pub fn display_request(&self, peer: DeviceId) -> bool {
        !self.paused
            && self.extends(peer)
            && self.agreed(peer, oink_foundation::window_share::DISPLAY_REQUEST_CAPABILITY)
            && self
                .links
                .links()
                .by_peer(peer)
                .is_some_and(|link| link.path == oink_network::link::LinkPath::Direct && link.remote_address.is_some())
    }
    pub fn display_source(&self, peer: DeviceId) -> bool {
        cfg!(windows)
            && self.display_request(peer)
            && self
                .config
                .members()
                .members
                .iter()
                .any(|m| !m.is_self && m.device == peer && m.online && m.os == "macos")
    }
    pub fn display_sources(&self) -> Vec<DeviceId> {
        self.peers.keys().copied().filter(|p| self.display_source(*p)).collect()
    }
    fn permits(&self, peer: DeviceId, action: &Action) -> bool {
        match action {
            Action::RequestDisplay { .. } => self.display_request(peer),
            Action::Geometry {
                source_display_key: Some(_),
                ..
            } => self.display_key(peer),
            _ => true,
        }
    }
    pub fn flexible_video(&self, peer: DeviceId) -> bool {
        self.agreed(peer, oink_foundation::window_share::FLEXIBLE_VIDEO_CAPABILITY)
    }
    /// Peers that can show this Mac's extended display.
    pub fn display_peers(&self) -> Vec<DeviceId> {
        if self.paused {
            return Vec::new();
        }
        self.peers.keys().copied().filter(|p| self.extends(*p)).collect()
    }
    pub fn send(&mut self, peer: DeviceId, action: &Action) -> Result<(), PostError> {
        if self.paused || !self.supported(peer) || !self.permits(peer, action) {
            return Err(PostError::Closed);
        }
        let bytes = v1::frame::encode(
            &wire::encode(action).map_err(|_| PostError::TooLarge)?,
            v1::limits::RELIABLE_FRAME,
        )
        .map_err(|_| PostError::TooLarge)?;
        let state = self.peers.get_mut(&peer).ok_or(PostError::Closed)?;
        if state.tx.is_none() {
            state.ordinal = state.ordinal.checked_add(1).ok_or(PostError::Closed)?;
            let (tx, _) = self
                .links
                .open_stream(
                    state.link,
                    StreamKind::WindowShare.priority(),
                    StreamTag {
                        kind: StreamKind::WindowShare,
                        ordinal: state.ordinal,
                    },
                    QueueSpec::reliable(StreamKind::WindowShare).0,
                    None,
                )
                .map_err(|_| PostError::Closed)?;
            state.tx = Some(tx);
        }
        let result = state.tx.as_ref().ok_or(PostError::Closed)?.post(bytes);
        if result.is_err() {
            if let Some(tx) = state.tx.take() {
                self.links.close_stream(tx.id(), StreamCode::Cancelled);
            }
            self.closed.push(peer);
        }
        result
    }
    pub fn poll(&mut self) -> Vec<(DeviceId, Action)> {
        let mut delivered = Vec::new();
        for (&peer, state) in &mut self.peers {
            let mut fault = None;
            if let Some(rx) = state.rx.as_mut() {
                loop {
                    match rx.take() {
                        Ok(Some(bytes)) => match super::wire::decode(
                            &self.links,
                            state.link,
                            StreamKind::WindowShare,
                            &bytes,
                            wire::decode,
                        ) {
                            Ok(action) if !self.paused => delivered.push((peer, action)),
                            Ok(_) => {}
                            Err(code) => {
                                fault = Some((rx.id(), code));
                                break;
                            }
                        },
                        Ok(None) => break,
                        Err(_) => {
                            fault = Some((rx.id(), StreamCode::Cancelled));
                            break;
                        }
                    }
                }
            }
            if let Some((id, code)) = fault {
                self.links.close_stream(id, code);
                state.rx = None;
                self.closed.push(peer);
                delivered.retain(|(p, _)| *p != peer);
            }
        }
        // Optional fields live inside the opaque W0 record, outside the v1
        // decoder. Check its negotiated extensions on this exact live link.
        delivered.retain(|(peer, action)| self.permits(*peer, action));
        delivered
    }
    pub fn take_closed(&mut self) -> Vec<DeviceId> {
        std::mem::take(&mut self.closed)
    }
}
impl StreamModule for WindowStreams {
    const KINDS: &'static [StreamKind] = KINDS;
    fn link_ready(&mut self, link: LinkId, peer: DeviceId) {
        if self.peers.contains_key(&peer) {
            self.closed.push(peer);
        }
        self.peers.insert(
            peer,
            Peer {
                link,
                ordinal: 0,
                inbound: Default::default(),
                tx: None,
                rx: None,
            },
        );
    }
    fn link_lost(&mut self, link: LinkId, peer: DeviceId, _: LinkLost) {
        if self.peers.get(&peer).is_some_and(|p| p.link == link) {
            self.peers.remove(&peer);
            self.closed.push(peer);
        }
    }
    fn inbound(&mut self, stream: InboundStream) {
        if !self.supported(stream.peer) || stream.tag.kind != StreamKind::WindowShare {
            stream.reject(StreamCode::Unsupported);
            return;
        }
        let Some(state) = self.peers.get_mut(&stream.peer).filter(|p| p.link == stream.link) else {
            stream.reject(StreamCode::NotReady);
            return;
        };
        if matches!(state.inbound.admit(stream.tag.ordinal), Admit::Stale) {
            stream.reject(StreamCode::StaleOrdinal);
            return;
        }
        if let Some(old) = state.rx.take() {
            self.links.close_stream(old.id(), StreamCode::Cancelled);
            self.closed.push(stream.peer);
        }
        let (mut rx, _) = stream.accept(
            QueueSpec::reliable(StreamKind::WindowShare).1,
            QueueSpec::datagram(StreamKind::WindowShare),
        );
        let wake = self.wake.clone();
        rx.set_wake(Arc::new(move || wake.notify_one()));
        self.wake.notify_one();
        state.rx = Some(rx);
    }
    fn inbound_low(&mut self, mut operation: InboundLow) {
        operation.stream.cancel();
    }
    fn stream_closed(&mut self, stream: StreamId, _: StreamClosed) {
        let Some((peer, state)) = self.peers.iter_mut().find(|(_, p)| p.link == stream.link) else {
            return;
        };
        let matched = match stream.dir {
            StreamDir::In if state.rx.as_ref().is_some_and(|s| s.id() == stream) => {
                state.rx = None;
                true
            }
            StreamDir::Out if state.tx.as_ref().is_some_and(|s| s.id() == stream) => {
                state.tx = None;
                true
            }
            _ => false,
        };
        if matched {
            self.closed.push(*peer);
        }
    }
    fn pause_changed(&mut self, paused: bool) {
        self.paused = paused;
        if paused {
            for (&peer, state) in &mut self.peers {
                if let Some(tx) = state.tx.take() {
                    self.links.close_stream(tx.id(), StreamCode::Cancelled);
                }
                self.closed.push(peer);
            }
        }
    }
    fn facts_changed(&mut self, peer: DeviceId, capabilities_changed: bool) {
        if capabilities_changed && !self.supported(peer) {
            self.closed.push(peer);
        }
    }
}
impl Drop for WindowStreams {
    fn drop(&mut self) {
        for state in self.peers.values_mut() {
            for stream in [state.tx.take().map(|s| s.id()), state.rx.take().map(|s| s.id())]
                .into_iter()
                .flatten()
            {
                self.links.close_stream(stream, StreamCode::Cancelled);
            }
        }
    }
}
