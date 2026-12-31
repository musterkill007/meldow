//! W0 is a paired, capability-gated reliable control lane. Old input and SDP
//! are never replayed on a new stream. Independent windows may revalidate.
use super::{
    StreamModule,
    machine::{Admit, InboundOrdinal},
};
use crate::{
    agent_api::parse_os,
    api::{DisplayAvailability, DisplayDirections, DisplayReason, Os},
    config_module::ConfigModule,
    window_share::wire::{self, Action},
};
use oink_foundation::{DeviceId, session::Boot, window_share as display};
use oink_network::link::{
    InboundLow, InboundStream, LinkEntry, LinkId, LinkLayer, LinkLost, LinkPath, LinkState, PostError, QueueSpec,
    RecvStream, SendStream, StreamClosed, StreamDir, StreamId,
};
use oink_protocol::{
    frame::{StreamCode, StreamKind, StreamTag},
    v1,
};
use std::{collections::HashMap, sync::Arc};

pub const KINDS: &[StreamKind] = &[StreamKind::WindowShare];

/// A release must opt in to an unverified direction. Both ends of a
/// connection negotiate the same capability IDs, whichever one initiates.
#[derive(Clone, Copy)]
struct DisplayPolicy {
    test_build: bool,
    windows_source: bool,
}

fn policy() -> DisplayPolicy {
    DisplayPolicy {
        test_build: env!("OINK_RELEASE_VERSION").ends_with("-test"),
        windows_source: true,
    }
}

impl DisplayPolicy {
    fn offered(self, source: Os, viewer: Os) -> bool {
        match (source, viewer) {
            (Os::Macos, Os::Windows) => true,
            (Os::Macos, Os::Macos) => self.test_build,
            (Os::Windows, Os::Windows | Os::Macos) => self.test_build && self.windows_source,
            _ => false,
        }
    }

    fn supports(self, source: Os, viewer: Os, agreement: &v1::admission::Agreement) -> bool {
        self.offered(source, viewer)
            && agreement.contains(display::CAPABILITY)
            && agreement.contains(display::DISPLAY_CAPABILITY)
            && (viewer != Os::Macos || agreement.contains(display::MAC_VIEWER_CAPABILITY))
            && (source != Os::Windows || agreement.contains(display::WINDOWS_SOURCE_CAPABILITY))
    }

    fn gives_windows(self, source: Os) -> bool {
        self.test_build && matches!(source, Os::Macos | Os::Windows)
    }

    fn independent(self, source: Os, viewer: Os, agreement: &v1::admission::Agreement) -> bool {
        self.gives_windows(source)
            && self.supports(source, viewer, agreement)
            && agreement.contains(display::INDEPENDENT_CAPABILITY)
            && (viewer != Os::Macos || agreement.contains(display::INDEPENDENT_MAC_VIEWER_CAPABILITY))
            && (source != Os::Windows || agreement.contains(display::WINDOW_APPS_CAPABILITY))
    }

    fn availability(
        self,
        source: Os,
        viewer: Os,
        link: Option<&LinkEntry>,
        paused: bool,
        request: bool,
    ) -> DisplayAvailability {
        use DisplayAvailability::{ActionRequired, Available, NotOffered};
        if !self.offered(source, viewer) {
            return NotOffered;
        }
        if paused {
            return ActionRequired {
                reason: DisplayReason::Paused,
            };
        }
        let Some(link) = link else {
            return ActionRequired {
                reason: DisplayReason::Unavailable,
            };
        };
        if !self.supports(source, viewer, &link.agreement)
            || (request && !link.agreement.contains(display::DISPLAY_REQUEST_CAPABILITY))
        {
            return ActionRequired {
                reason: DisplayReason::UpdateRequired,
            };
        }
        if link.path != LinkPath::Direct || link.remote_address.is_none() {
            return ActionRequired {
                reason: DisplayReason::DirectRequired,
            };
        }
        Available
    }
}

/// Offline grants follow the build's supported roles. A grant alone can
/// never substitute for negotiation on the current direct connection.
pub(crate) fn direction_offered(source: Os, viewer: Os) -> bool {
    local_source_offered(source) && policy().offered(source, viewer)
}

/// Whether single windows of this computer can go to another one.
pub(crate) fn gives_windows() -> bool {
    let local = parse_os(std::env::consts::OS);
    local_source_offered(local) && policy().gives_windows(local)
}

/// Whether this computer can have the virtual display that it needs to give anything away.
fn local_source_offered(source: Os) -> bool {
    source != Os::Windows || crate::display_driver::supported()
}

fn key_permitted(source: Os, key: &str, agreement: &v1::admission::Agreement) -> bool {
    agreement.contains(display::DISPLAY_KEY_CAPABILITY)
        && match source {
            Os::Windows => {
                agreement.contains(display::WINDOWS_SOURCE_CAPABILITY) && display::valid_windows_display_key(key)
            }
            Os::Macos => !display::valid_windows_display_key(key) && display::valid_source_display_key(key),
            _ => false,
        }
}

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
    local: Os,
    links: LinkLayer,
    config: ConfigModule,
    peers: HashMap<DeviceId, Peer>,
    wake: Arc<tokio::sync::Notify>,
    /// Whose lane has ended, and whether the peer wanted that: it is paused, or its program ends.
    closed: Vec<(DeviceId, bool)>,
    paused: bool,
}
impl WindowStreams {
    pub fn new(links: LinkLayer, config: ConfigModule, local: Os) -> Self {
        Self {
            local,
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
    pub fn show_on(&self, peer: DeviceId) -> bool {
        self.agreed(peer, oink_foundation::window_share::SHOW_ON_CAPABILITY)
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
    fn peer_os(&self, peer: DeviceId) -> Os {
        self.config
            .members()
            .members
            .iter()
            .find(|m| !m.is_self && m.device == peer && m.online)
            .map_or(Os::Other, |m| parse_os(&m.os))
    }

    fn current<'a>(&self, links: &'a oink_network::link::LinkTable, peer: DeviceId) -> Option<&'a LinkEntry> {
        let state = self.peers.get(&peer)?;
        links
            .by_peer(peer)
            .filter(|l| l.link == state.link && l.state == LinkState::Ready)
    }

    /// Both button states are derived from one link snapshot. Retain an
    /// explicit reason even for an old or temporarily unavailable peer.
    pub fn display_directions(&self) -> Vec<DisplayDirections> {
        let local = self.local;
        if local == Os::Windows && crate::display_driver::checking_hardware() {
            // An incomplete snapshot is retried by the UI. Reporting
            // NotOffered here would hide a supported PC until the next link.
            return vec![];
        }
        let can_offer = self.source_supported();
        let links = self.links.links();
        self.config
            .members()
            .members
            .iter()
            .filter(|m| !m.is_self && m.online)
            .map(|member| {
                let remote = parse_os(&member.os);
                let link = self.current(&links, member.device);
                DisplayDirections {
                    peer: member.device.into(),
                    give: if can_offer {
                        policy().availability(local, remote, link, self.paused, false)
                    } else {
                        DisplayAvailability::NotOffered
                    },
                    show: policy().availability(remote, local, link, self.paused, true),
                }
            })
            .collect()
    }

    fn direction_supported(&self, peer: DeviceId, sending: bool) -> bool {
        let local = self.local;
        let remote = self.peer_os(peer);
        let (source, viewer) = if sending { (local, remote) } else { (remote, local) };
        self.current(&self.links.links(), peer)
            .is_some_and(|link| policy().supports(source, viewer, &link.agreement))
    }

    pub fn can_give(&self, peer: DeviceId) -> bool {
        self.direction_supported(peer, true)
    }
    pub fn source_supported(&self) -> bool {
        local_source_offered(self.local)
    }
    pub fn can_show(&self, peer: DeviceId) -> bool {
        self.direction_supported(peer, false)
    }
    pub fn display_source(&self, peer: DeviceId) -> bool {
        self.display_request(peer) && self.can_show(peer)
    }

    pub fn independent(&self, peer: DeviceId, sending: bool) -> bool {
        let (source, viewer) = if sending {
            (self.local, self.peer_os(peer))
        } else {
            (self.peer_os(peer), self.local)
        };
        !self.paused
            && self.current(&self.links.links(), peer).is_some_and(|link| {
                link.path == LinkPath::Direct
                    && link.remote_address.is_some()
                    && policy().independent(source, viewer, &link.agreement)
            })
    }

    fn resumes(&self, peer: DeviceId, capability: &str) -> Option<Boot> {
        self.current(&self.links.links(), peer)
            .filter(|l| l.path == LinkPath::Direct && l.remote_address.is_some() && l.agreement.contains(capability))
            .map(|l| l.peer_boot)
    }
    /// The run of a peer that keeps its single windows while the lane is away.
    pub fn resume_peer(&self, peer: DeviceId) -> Option<Boot> {
        self.resumes(peer, display::WINDOW_RESUME_CAPABILITY)
    }
    /// The same for an extended display. The peer has to be known as online too, or the lane
    /// would refuse the key of the display.
    pub fn display_resume(&self, peer: DeviceId, sending: bool) -> Option<Boot> {
        self.resumes(peer, display::DISPLAY_RESUME_CAPABILITY)
            .filter(|_| self.direction_supported(peer, sending))
    }
    /// A Mac shows every application in a process of its own, and processes cannot share a media
    /// connection.
    pub fn connection_per_application(&self, peer: DeviceId, sending: bool) -> bool {
        let viewer = if sending { self.peer_os(peer) } else { self.local };
        viewer == Os::Macos && self.agreed(peer, display::WINDOW_APPS_CAPABILITY)
    }
    /// How many media connections all single windows together may use.
    pub fn window_groups(&self, peer: DeviceId, sending: bool) -> usize {
        if !self.agreed(peer, display::WINDOW_GROUPS_CAPABILITY) {
            1
        } else if self.connection_per_application(peer, sending) {
            8
        } else {
            display::MAX_INDEPENDENT_WINDOWS / display::WINDOW_SLOTS
        }
    }
    pub fn independent_peers(&self) -> Vec<DeviceId> {
        self.peers
            .keys()
            .copied()
            .filter(|peer| self.source_supported() && self.independent(*peer, true))
            .collect()
    }

    /// The peer takes a window out of a drag, where it follows the pointer, and
    /// the icon of its application.
    pub fn window_carry(&self, peer: DeviceId, sending: bool) -> bool {
        self.independent(peer, sending) && self.agreed(peer, display::WINDOW_CARRY_CAPABILITY)
    }

    fn permits(&self, peer: DeviceId, action: &Action, outbound: bool) -> bool {
        match action {
            // Deliver a disallowed incoming offer or request to its owner so
            // that it can send Close rather than leaving the peer waiting.
            Action::AppOffer { held: Some(_), .. } if outbound => self.window_carry(peer, true),
            Action::AppOffer { .. } => self.independent(peer, outbound),
            Action::AppReleased { .. } | Action::AppIcon { .. } => self.window_carry(peer, outbound),
            Action::AppMinimized { .. } => {
                self.independent(peer, outbound) && self.agreed(peer, display::WINDOW_APPS_CAPABILITY)
            }
            Action::AppResume { .. } => [display::WINDOW_RESUME_CAPABILITY, display::DISPLAY_RESUME_CAPABILITY]
                .into_iter()
                .any(|capability| self.resumes(peer, capability).is_some()),
            Action::AppVisibility { .. } => self.independent(peer, !outbound),
            Action::ViewerPlace { .. } => self.agreed(peer, display::VIEWER_PLACE_CAPABILITY),
            Action::ShowOn { .. } => self.show_on(peer),
            Action::Offer { .. } if outbound => self.can_give(peer),
            Action::RequestDisplay { .. } if outbound => self.display_source(peer),
            Action::RequestDisplay { .. } => self.display_request(peer),
            Action::Geometry {
                source_display_key: Some(key),
                ..
            } => {
                let source = if outbound { self.local } else { self.peer_os(peer) };
                self.direction_supported(peer, outbound)
                    && self
                        .current(&self.links.links(), peer)
                        .is_some_and(|link| key_permitted(source, key, &link.agreement))
            }
            _ => true,
        }
    }
    pub fn flexible_video(&self, peer: DeviceId) -> bool {
        self.agreed(peer, oink_foundation::window_share::FLEXIBLE_VIDEO_CAPABILITY)
    }
    pub fn send(&mut self, peer: DeviceId, action: &Action) -> Result<(), PostError> {
        if self.paused || !self.supported(peer) || !self.permits(peer, action, true) {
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
        if let Err(reason) = result {
            tracing::warn!(?reason, "window control send refused");
            if let Some(tx) = state.tx.take() {
                self.closed.push((peer, tx.is_cancelled()));
                self.links.close_stream(tx.id(), StreamCode::None);
            }
        }
        result
    }
    pub fn poll(&mut self) -> Vec<(DeviceId, Action)> {
        let mut delivered = Vec::new();
        for (&peer, state) in &mut self.peers {
            let mut fault = None;
            if let Some(rx) = state.rx.as_mut() {
                // A stream that has ended says nothing here. The event follows and says why.
                while let Ok(Some(bytes)) = rx.take() {
                    match super::wire::decode(&self.links, state.link, StreamKind::WindowShare, &bytes, wire::decode) {
                        Ok(action) if !self.paused => delivered.push((peer, action)),
                        Ok(_) => {}
                        Err(code) => {
                            fault = Some((rx.id(), code));
                            break;
                        }
                    }
                }
            }
            if let Some((id, code)) = fault {
                tracing::warn!(?code, "window control receive stopped");
                self.links.close_stream(id, code);
                state.rx = None;
                self.closed.push((peer, false));
                delivered.retain(|(p, _)| *p != peer);
            }
        }
        // Optional fields live inside the opaque W0 record, outside the v1
        // decoder. Check its negotiated extensions on this exact live link.
        delivered.retain(|(peer, action)| self.permits(*peer, action, false));
        delivered
    }
    pub fn take_closed(&mut self) -> Vec<(DeviceId, bool)> {
        std::mem::take(&mut self.closed)
    }
}
impl StreamModule for WindowStreams {
    const KINDS: &'static [StreamKind] = KINDS;
    fn link_ready(&mut self, link: LinkId, peer: DeviceId) {
        if self.peers.get(&peer).is_some_and(|current| current.link == link) {
            return;
        }
        if self.peers.contains_key(&peer) {
            self.closed.push((peer, false));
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
    fn link_lost(&mut self, link: LinkId, peer: DeviceId, reason: LinkLost) {
        if self.peers.get(&peer).is_some_and(|p| p.link == link) {
            tracing::info!(?reason, "window control peer disconnected");
            self.peers.remove(&peer);
            self.closed.push((peer, false));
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
            self.closed.push((stream.peer, false));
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
    fn stream_closed(&mut self, stream: StreamId, reason: StreamClosed) {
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
            tracing::warn!(?reason, direction=?stream.dir,"window control lane ended");
            let wanted = reason == StreamClosed::Peer(StreamCode::Cancelled);
            self.closed.push((*peer, wanted));
        }
    }
    fn pause_changed(&mut self, paused: bool) {
        self.paused = paused;
        if paused {
            for (&peer, state) in &mut self.peers {
                if let Some(tx) = state.tx.take() {
                    tx.cancel();
                }
                self.closed.push((peer, false));
            }
        }
    }
    fn facts_changed(&mut self, peer: DeviceId, capabilities_changed: bool) {
        if capabilities_changed && !self.supported(peer) {
            self.closed.push((peer, false));
        }
    }
}
impl Drop for WindowStreams {
    fn drop(&mut self) {
        for state in self.peers.values() {
            state.tx.iter().for_each(SendStream::cancel);
            state.rx.iter().for_each(RecvStream::cancel);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Os::{Linux, Macos, Other, Windows};
    use display::{
        CAPABILITY, DISPLAY_CAPABILITY, DISPLAY_KEY_CAPABILITY, MAC_VIEWER_CAPABILITY, WINDOWS_SOURCE_CAPABILITY,
    };
    use v1::admission::Agreement;

    #[test]
    fn every_platform_pair_requires_its_own_negotiated_roles_and_build() {
        let ids = [
            CAPABILITY,
            DISPLAY_CAPABILITY,
            MAC_VIEWER_CAPABILITY,
            WINDOWS_SOURCE_CAPABILITY,
        ];
        for mask in 0..16 {
            let agreement = Agreement::new(
                ids.iter()
                    .enumerate()
                    .filter(|(index, _)| mask & (1 << index) != 0)
                    .map(|(_, id)| id.to_string()),
            )
            .unwrap();
            for test_build in [false, true] {
                for windows_source in [false, true] {
                    let policy = DisplayPolicy {
                        test_build,
                        windows_source,
                    };
                    for source in [Macos, Windows, Linux, Other] {
                        for viewer in [Macos, Windows, Linux, Other] {
                            let required = match (source, viewer) {
                                (Macos, Windows) => 3,
                                (Macos, Macos) if test_build => 7,
                                (Windows, Macos) if windows_source && test_build => 15,
                                (Windows, Windows) if windows_source && test_build => 11,
                                _ => 16,
                            };
                            assert_eq!(
                                policy.supports(source, viewer, &agreement),
                                mask & required == required,
                                "{source:?} to {viewer:?}, mask {mask}, test {test_build}, source {windows_source}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn independent_windows_require_the_receivers_own_role_on_the_same_link() {
        use display::{INDEPENDENT_CAPABILITY, INDEPENDENT_MAC_VIEWER_CAPABILITY, WINDOW_APPS_CAPABILITY};
        let policy = DisplayPolicy {
            test_build: true,
            windows_source: true,
        };
        let ids = [
            CAPABILITY,
            DISPLAY_CAPABILITY,
            INDEPENDENT_CAPABILITY,
            MAC_VIEWER_CAPABILITY,
            INDEPENDENT_MAC_VIEWER_CAPABILITY,
            WINDOWS_SOURCE_CAPABILITY,
            WINDOW_APPS_CAPABILITY,
        ];
        let agreement = |without: Option<&str>| {
            Agreement::new(ids.iter().copied().filter(|id| Some(*id) != without).map(str::to_owned)).unwrap()
        };
        let all = agreement(None);
        for omitted in ids {
            let link = agreement(Some(omitted));
            for source in [Macos, Windows] {
                for viewer in [Macos, Windows] {
                    assert!(policy.independent(source, viewer, &all));
                    // What only the other system needs in this role may be missing.
                    let spare = match omitted {
                        MAC_VIEWER_CAPABILITY | INDEPENDENT_MAC_VIEWER_CAPABILITY => viewer == Windows,
                        WINDOWS_SOURCE_CAPABILITY | WINDOW_APPS_CAPABILITY => source == Macos,
                        _ => false,
                    };
                    assert_eq!(
                        policy.independent(source, viewer, &link),
                        spare,
                        "{source:?} to {viewer:?}, missing {omitted}"
                    );
                }
            }
        }
        // A send-only Mac from the first trial still supports the ordinary desktop.
        let legacy = agreement(Some(INDEPENDENT_MAC_VIEWER_CAPABILITY));
        assert!(policy.supports(Macos, Macos, &legacy));
        let release = DisplayPolicy {
            test_build: false,
            ..policy
        };
        for one in [Macos, Windows] {
            for other in [Macos, Windows, Linux, Other] {
                assert!(!release.independent(one, other, &all));
            }
            for unknown in [Linux, Other] {
                assert!(!policy.independent(one, unknown, &all));
                assert!(!policy.independent(unknown, one, &all));
            }
        }
    }

    /// A link has only what both computers offer. So each has to offer everything that any direction
    /// between a Mac and a PC needs, whichever end of it that computer is.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn this_build_offers_what_every_direction_needs() {
        let offered = Agreement::new(crate::node::application_profile().capabilities).unwrap();
        for source in [Macos, Windows] {
            for viewer in [Macos, Windows] {
                let (policy, link) = (policy(), (source, viewer));
                let display = policy.supports(source, viewer, &offered);
                assert_eq!(display, policy.offered(source, viewer), "{link:?}");
                let windows = policy.independent(source, viewer, &offered);
                assert_eq!(windows, policy.test_build, "{link:?}");
            }
        }
    }

    #[test]
    fn the_old_display_key_capability_alone_never_allows_a_windows_path() {
        let path = r"\\?\DISPLAY#TEST#1#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
        let uuid = "12345678-90AB-CDEF-0123-456789ABCDEF";
        let old = Agreement::new([DISPLAY_KEY_CAPABILITY.into()]).unwrap();
        let new = Agreement::new([DISPLAY_KEY_CAPABILITY.into(), WINDOWS_SOURCE_CAPABILITY.into()]).unwrap();
        assert!(key_permitted(Macos, uuid, &old));
        assert!(!key_permitted(Windows, path, &old));
        assert!(!key_permitted(Macos, path, &new));
        assert!(!key_permitted(Windows, uuid, &new));
        assert!(key_permitted(Windows, path, &new));
        assert!(!key_permitted(Windows, path, &Agreement::default()));
    }

    #[cfg(all(debug_assertions, target_os = "macos"))]
    #[test]
    fn paired_macs_negotiate_independent_windows_and_retire_only_the_closed_slot() {
        use crate::api::AgentApi;
        use crate::snapshot_tests::{Displays, active, pair, start_with_clip, until};
        use display::{WindowDirection, WindowGeometry, WindowInfo, WindowRect, WindowState};
        crate::test_watchdog::run(module_path!(), "independent Mac viewers", Some(6), async {
            let dir = tempfile::tempdir().unwrap();
            let mac = |name: &str| {
                let mut net = oink_test_support::network_config(dir.path().join(name), name, 0);
                net.os = "macos".into();
                net
            };
            let source = start_with_clip(&mac("source"), &Displays::new("desktop"), None).await;
            let viewer = start_with_clip(&mac("viewer"), &Displays::new("client"), None).await;
            pair(&source, &viewer).await;
            active(&source, &viewer).await;
            let peer = viewer.id();
            let links = source.links().unwrap();
            let table = links.links();
            let link = table.by_peer(peer).unwrap();
            assert_eq!(
                link.agreement.contains(display::INDEPENDENT_MAC_VIEWER_CAPABILITY),
                policy().test_build
            );
            if policy().test_build {
                until("both Macs can initiate an independent session", || {
                    source.independent_peers().unwrap().contains(&peer.into())
                        && viewer.independent_peers().unwrap().contains(&source.id().into())
                })
                .await;
                // Exercise the real W0 lane and receiving owner without starting
                // a virtual display, capturing windows or attaching native input.
                let mut sender = WindowStreams::new(links, source.link_config().unwrap(), Macos);
                sender.link_ready(link.link, peer);
                let id = |slot| format!("af{:022x}000001a{slot}", 77);
                let rect = WindowRect {
                    x: 0.,
                    y: 0.,
                    width: 640.,
                    height: 360.,
                };
                let offer = |slot: u32| Action::AppOffer {
                    id: id(slot),
                    geometry: WindowGeometry {
                        revision: 1,
                        rect,
                        width: 1280,
                        height: 720,
                        rtp_timestamp: None,
                    },
                    window: WindowInfo {
                        id: slot + 1,
                        pid: 1,
                        app_name: "Sample".into(),
                        title: String::new(),
                        rect,
                    },
                    sdp: (slot == 0).then(|| "v=0".into()),
                    held: (slot == 0).then_some(0.25),
                };
                sender.send(peer, &offer(0)).unwrap();
                let sessions = || viewer.window_share_sessions().unwrap();
                until("the first slot carries the offer", || {
                    sessions().iter().any(|s| {
                        s.id == id(0)
                            && s.state == WindowState::Connecting
                            && s.offer_sdp.is_some()
                            && s.held == Some(0.25)
                    })
                })
                .await;
                viewer.window_share_answer(id(0), "v=0".into()).unwrap();
                sender.send(peer, &Action::AppReleased { id: id(0) }).unwrap();
                for slot in 1..4 {
                    sender.send(peer, &offer(slot)).unwrap();
                }
                until("all four slots are Mac viewers", || {
                    let views = sessions();
                    views.len() == 4
                        && views.iter().all(|s| {
                            !s.display
                                && s.peer == source.id()
                                && s.direction == WindowDirection::Viewer
                                && s.state == WindowState::Ready
                                && s.offer_sdp.is_none()
                                && s.held.is_none()
                        })
                })
                .await;
                viewer.window_share_stop(id(0)).unwrap();
                until("closing the first viewer leaves its siblings", || {
                    let views = sessions();
                    views.len() == 3 && views.iter().all(|s| s.id != id(0) && s.state == WindowState::Ready)
                })
                .await;
                for slot in 1..4 {
                    sender
                        .send(
                            peer,
                            &Action::Close {
                                id: id(slot),
                                reason: None,
                            },
                        )
                        .unwrap();
                }
                until("all independent viewers have retired", || sessions().is_empty()).await;
            } else {
                assert!(source.independent_peers().unwrap().is_empty());
                assert!(viewer.independent_peers().unwrap().is_empty());
            }
            source.shutdown().await;
            viewer.shutdown().await;
        });
    }

    #[cfg(debug_assertions)]
    #[test]
    fn paired_viewer_can_request_but_never_start_capture_without_consent() {
        use crate::api::{AgentApi, DisplayAvailability::Available};
        use crate::snapshot_tests::{Displays, active, pair, start_with_clip, until};
        crate::test_watchdog::run(module_path!(), "paired display directions", Some(6), async {
            let dir = tempfile::tempdir().unwrap();
            let mut source_net = oink_test_support::network_config(dir.path().join("source"), "source", 0);
            let mut viewer_net = oink_test_support::network_config(dir.path().join("viewer"), "viewer", 0);
            source_net.os = "macos".into();
            viewer_net.os = "windows".into();
            let source = start_with_clip(&source_net, &Displays::new("desktop"), None).await;
            let viewer = start_with_clip(&viewer_net, &Displays::new("client"), None).await;
            pair(&source, &viewer).await;
            active(&source, &viewer).await;
            until("both sides have the direct display direction", || {
                source
                    .window_share_directions()
                    .unwrap()
                    .iter()
                    .any(|row| row.peer.0 == viewer.id() && row.give == Available)
                    && viewer
                        .window_share_directions()
                        .unwrap()
                        .iter()
                        .any(|row| row.peer.0 == source.id() && row.show == Available)
            })
            .await;
            // In a Test build the same paired control link understands
            // the reverse direction. This fixture has no native driver
            // backend. Its Windows side may receive but must not attach.
            let reverse = source
                .window_share_directions()
                .unwrap()
                .into_iter()
                .find(|row| row.peer.0 == viewer.id())
                .unwrap()
                .show;
            if policy().test_build {
                assert_eq!(reverse, Available);
                let request = source.window_share_request(viewer.id().into()).unwrap();
                until("the simulated PC refuses without touching a monitor", || {
                    source.window_share_sessions().unwrap().iter().any(|session| {
                        session.id == request.id
                            && session
                                .error
                                .as_deref()
                                .is_some_and(|reason| reason.starts_with("display_source_hardware_unsupported"))
                    })
                })
                .await;
                assert!(viewer.window_share_sessions().unwrap().is_empty());
            } else {
                assert_eq!(reverse, DisplayAvailability::NotOffered);
                assert!(source.window_share_request(viewer.id().into()).is_err());
            }
            let grants = source.window_display_access().unwrap();
            assert!(grants.iter().any(|grant| grant.peer.0 == viewer.id() && !grant.allowed));
            let request = viewer.window_share_request(source.id().into()).unwrap();
            until("the source rejects the request over the control stream", || {
                viewer.window_share_sessions().unwrap().iter().any(|session| {
                    session.id == request.id
                        && session
                            .error
                            .as_deref()
                            .is_some_and(|reason| reason.starts_with("display_request_denied"))
                })
            })
            .await;
            assert!(
                !source
                    .window_share_sessions()
                    .unwrap()
                    .iter()
                    .any(|session| session.direction == display::WindowDirection::Source)
            );
            source.shutdown().await;
            viewer.shutdown().await;
        });
    }
}
