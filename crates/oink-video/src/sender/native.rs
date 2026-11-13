use crate::capture::{self, CaptureSession, EncodedFrame};
use anyhow::{Context, Result, anyhow, bail, ensure};
use oink_foundation::window_share::{MAX_SDP_BYTES, WindowGeometry};
use rtc::ice::mdns::MulticastDnsMode;
use rtc::interceptor::{Attribute, Interceptor, Packet, Registry, Slot, StreamInfo, TaggedPacket};
use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
use rtc::peer_connection::configuration::media_engine::{MIME_TYPE_H264, MediaEngine};
use rtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::rtp_transceiver::rtp_sender::{
    RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters,
    RTCRtpHeaderExtensionCapability, RtpCodecKind,
};
use rtc::sansio::Protocol;
use std::collections::VecDeque;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_local::{TrackLocal, TrackLocalEvent};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCIceConnectionState, RTCIceGatheringState,
    RTCPeerConnectionIceErrorEvent, RTCPeerConnectionIceEvent, RTCPeerConnectionState, RTCSessionDescription,
    RTCStatsReportEntry, SettingEngine, SettingEngineBuilder, StatsSelector,
};
use webrtc::rtp_transceiver::RtpSender;

const FRAME_QUEUE_LIMIT: usize = 2;
/// Header extension that tells a browser receiver how long to hold frames.
const PLAYOUT_DELAY_URI: &str = "http://www.webrtc.org/experiments/rtp-hdrext/playout-delay";
/// Minimum and maximum playout delay of zero: decode and show each frame as
/// soon as it is complete. On loopback this cut Chrome's jitter buffer from
/// 10 ms to 1 ms; with a 20 ms maximum Chrome presented only 240 to 260 of
/// every 300 frames.
const PLAYOUT_DELAY_NONE: [u8; 3] = [0, 0, 0];
const MAX_ACCESS_UNIT_BYTES: usize = 4 * 1024 * 1024;
const SIGNAL_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Measured rates are logged once per window while the sender runs.
const RATE_WINDOW: Duration = Duration::from_secs(10);
/// The capture and encoder target (`OINK_FRAME_RATE` natively); never reported as a measurement.
const FRAME_RATE: u32 = 60;

type ErrorCallback = Arc<dyn Fn(String) + Send + Sync>;
type GeometryCallback = Arc<dyn Fn(WindowGeometry) + Send + Sync>;
type CaptureOwner = Arc<Mutex<Option<CaptureSession>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConnectionState {
    Pending,
    Connected,
    Closed,
}

struct State {
    closed: AtomicBool,
    connection: watch::Sender<ConnectionState>,
    gathering: watch::Sender<bool>,
    on_error: ErrorCallback,
    /// The receiver's declared H.264 `level_idc`, 0 until negotiated.
    negotiated_level: AtomicU8,
    /// Encoded picture size, for level checks and the rate log.
    size: Mutex<(u32, u32)>,
}

impl State {
    fn stop(&self) {
        self.closed.store(true, Ordering::Release);
        self.connection.send_replace(ConnectionState::Closed);
    }

    fn fail(&self, error: impl Into<String>) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let error = error.into();
            tracing::warn!(reason = %error, "window video sender failed");
            self.connection.send_replace(ConnectionState::Closed);
            (self.on_error)(error);
        }
    }

    fn check_open(&self) -> Result<()> {
        ensure!(!self.closed.load(Ordering::Acquire), "window video sender is closed");
        Ok(())
    }

    async fn closed(&self) {
        let mut state = self.connection.subscribe();
        loop {
            if *state.borrow_and_update() == ConnectionState::Closed {
                return;
            }
            if state.changed().await.is_err() {
                return;
            }
        }
    }
}

struct Handler(Arc<State>);

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        if let Ok(address) = event.candidate.address.parse::<IpAddr>() {
            tracing::info!(%address, port = event.candidate.port, kind = ?event.candidate.typ,
                "window video local candidate bound");
        }
    }

    async fn on_ice_candidate_error(&self, event: RTCPeerConnectionIceErrorEvent) {
        tracing::warn!(code = event.error_code, "window video candidate gathering error");
    }

    async fn on_ice_connection_state_change(&self, state: RTCIceConnectionState) {
        tracing::info!(?state, "window video ICE state");
    }

    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        tracing::info!(?state, "window video gathering state");
        if state == RTCIceGatheringState::Complete {
            self.0.gathering.send_replace(true);
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        tracing::info!(?state, "window video connection state");
        match state {
            RTCPeerConnectionState::Connected if !self.0.closed.load(Ordering::Acquire) => {
                self.0.connection.send_replace(ConnectionState::Connected);
            }
            RTCPeerConnectionState::Disconnected | RTCPeerConnectionState::Failed => {
                self.0.fail("window video connection was interrupted");
            }
            RTCPeerConnectionState::Closed => {
                self.0.fail("window video connection closed");
            }
            _ => {}
        }
    }
}

/// Owns capture, one video track, and its media task. SDP strings are plain SDP,
/// not JSON descriptions. Callers must authenticate the peer before exchanging them.
pub struct Sender {
    connection: Arc<dyn PeerConnection>,
    state: Arc<State>,
    capture: CaptureOwner,
    frames: Arc<FrameQueue>,
    task: Mutex<Option<JoinHandle<()>>>,
    reporter: Mutex<Option<JoinHandle<()>>>,
    signaling: tokio::sync::Mutex<Signaling>,
    runtime: tokio::runtime::Handle,
    #[cfg(feature = "test-support")]
    wire_loss: Arc<AtomicU64>,
}

impl fmt::Debug for Sender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sender")
            .field("closed", &self.state.closed.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Signaling {
    offer: Option<String>,
    answer: Option<String>,
}

impl Sender {
    /// Captures display `display` at `geometry` (its global rectangle and encoded size).
    pub async fn start(
        display: u32,
        geometry: WindowGeometry,
        peer_address: SocketAddr,
        on_geometry: GeometryCallback,
        on_error: ErrorCallback,
    ) -> Result<Self> {
        let bind = crate::route::media_bind_address(peer_address).context("cannot select a route for window video")?;
        tracing::info!(%peer_address, requested_bind = %bind, "window video route selected");
        let sender = Self::new(bind, on_geometry, on_error).await?;
        *lock(&sender.state.size) = (geometry.width, geometry.height);
        let frames = Arc::clone(&sender.frames);
        let state = Arc::clone(&sender.state);
        let capture_state = Arc::clone(&state);
        let started = tokio::task::spawn_blocking(move || {
            capture::start_display(
                display,
                geometry,
                Arc::new(move |frame| {
                    if !state.closed.load(Ordering::Acquire)
                        && let Err(error) = frames.push(frame)
                    {
                        state.fail(error);
                    }
                }),
                Arc::new(move |error| capture_state.fail(error)),
            )
        })
        .await
        .context("display capture worker failed")?;

        match started {
            Ok(capture) => {
                let mut pending = Some(capture);
                {
                    let mut owner = lock(&sender.capture);
                    if !sender.state.closed.load(Ordering::Acquire) {
                        *owner = pending.take();
                    }
                }
                if let Some(capture) = pending {
                    tokio::task::spawn_blocking(move || drop(capture)).await.ok();
                    sender.close().await;
                    bail!("display capture ended while starting");
                }
                Ok(sender)
            }
            Err(error) => {
                sender.close().await;
                Err(error)
            }
        }
    }

    async fn new(bind: SocketAddr, on_geometry: GeometryCallback, on_error: ErrorCallback) -> Result<Self> {
        let runtime = tokio::runtime::Handle::try_current().context("window video needs the agent runtime")?;
        let (connection_state, _) = watch::channel(ConnectionState::Pending);
        let (gathering, _) = watch::channel(false);
        let state = Arc::new(State {
            closed: AtomicBool::new(false),
            connection: connection_state,
            gathering,
            on_error,
            negotiated_level: AtomicU8::new(0),
            size: Mutex::new((0, 0)),
        });
        let mut random = [0_u8; 4];
        getrandom::fill(&mut random).map_err(|error| anyhow!("cannot generate video stream identity: {error}"))?;
        let ssrc = u32::from_ne_bytes(random).max(1);
        let markers = Arc::new(FrameMarkers::default());
        let codec = RTCRtpCodecParameters {
            rtp_codec: RTCRtpCodec {
                mime_type: MIME_TYPE_H264.to_owned(),
                clock_rate: 90_000,
                channels: 0,
                sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f".into(),
                rtcp_feedback: vec![RTCPFeedback {
                    typ: "ccm".into(),
                    parameter: "fir".into(),
                }],
            },
            payload_type: 102,
        };
        let mut media_engine = MediaEngine::default();
        media_engine.register_codec(codec.clone(), RtpCodecKind::Video)?;
        media_engine.register_header_extension(
            RTCRtpHeaderExtensionCapability {
                uri: PLAYOUT_DELAY_URI.to_owned(),
            },
            RtpCodecKind::Video,
            None,
        )?;
        let playout_delay_id = Arc::new(AtomicU8::new(0));
        let registry = register_default_interceptors(Registry::new(), &mut media_engine)?;
        #[cfg(feature = "test-support")]
        let wire_loss = Arc::new(AtomicU64::new(0));
        // Wire-most: packets are dropped after the retransmission buffer kept them.
        #[cfg(feature = "test-support")]
        let registry = registry.with(
            Slot::from(500),
            WireLoss {
                read: VecDeque::new(),
                write: VecDeque::new(),
                remaining: Arc::clone(&wire_loss),
            },
        );
        let registry = registry.with(
            Slot::from(14_000),
            MediaObserver {
                read: VecDeque::new(),
                write: VecDeque::new(),
                ssrc,
                last_timestamp: None,
                last_geometry: None,
                markers: Arc::clone(&markers),
                on_geometry,
                state: Arc::clone(&state),
                playout_delay_id: Arc::clone(&playout_delay_id),
            },
        );
        let connection: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_media_engine(media_engine)
                .with_interceptor_registry(registry)
                .with_handler(Arc::new(Handler(Arc::clone(&state))))
                .with_setting_engine(media_settings())
                // One kernel-selected route to the authenticated peer; never expand
                // wildcard binds across unrelated VPN or virtual interfaces.
                .with_udp_addrs(vec![bind])
                .build()
                .await?,
        );
        let track = match TrackLocalStaticSample::new(
            Instant::now(),
            MediaStreamTrack::new(
                format!("oink-window-{ssrc:08x}"),
                format!("window-video-{ssrc:08x}"),
                "Oink shared window".to_owned(),
                RtpCodecKind::Video,
                vec![RTCRtpEncodingParameters {
                    rtp_coding_parameters: RTCRtpCodingParameters {
                        ssrc: Some(ssrc),
                        ..Default::default()
                    },
                    codec: codec.rtp_codec,
                    ..Default::default()
                }],
            ),
        ) {
            Ok(track) => Arc::new(track),
            Err(error) => {
                let _ = connection.close().await;
                return Err(error.into());
            }
        };
        let rtp_sender = match connection.add_track(Arc::clone(&track) as Arc<dyn TrackLocal>).await {
            Ok(sender) => sender,
            Err(error) => {
                let _ = connection.close().await;
                return Err(error.into());
            }
        };
        let frames = Arc::new(FrameQueue::default());
        let capture: CaptureOwner = Arc::new(Mutex::new(None));
        let reporter = tokio::spawn(report_rates(
            Arc::clone(&state),
            Arc::clone(&capture),
            Arc::clone(&frames),
        ));
        let task = tokio::spawn(run_media(MediaTask {
            connection: Arc::clone(&connection),
            state: Arc::clone(&state),
            capture: Arc::clone(&capture),
            frames: Arc::clone(&frames),
            track,
            rtp_sender,
            ssrc,
            markers,
            playout_delay_id,
        }));
        Ok(Self {
            connection,
            state,
            capture,
            frames,
            task: Mutex::new(Some(task)),
            reporter: Mutex::new(Some(reporter)),
            signaling: tokio::sync::Mutex::new(Signaling::default()),
            runtime,
            #[cfg(feature = "test-support")]
            wire_loss,
        })
    }

    /// Returns a complete, non-trickle offer after host-candidate gathering.
    pub async fn offer(&self) -> Result<String> {
        let mut signaling = self.signaling.lock().await;
        self.state.check_open()?;
        if let Some(offer) = &signaling.offer {
            return Ok(offer.clone());
        }
        let offer = self.connection.create_offer(None).await?;
        self.connection.set_local_description(offer).await?;
        let mut gathering = self.state.gathering.subscribe();
        let wait = async {
            loop {
                if *gathering.borrow_and_update() {
                    return Ok::<(), anyhow::Error>(());
                }
                gathering.changed().await.context("video candidate gathering stopped")?;
            }
        };
        tokio::select! {
            _ = self.state.closed() => bail!("window video sender closed while gathering candidates"),
            result = tokio::time::timeout(SIGNAL_TIMEOUT, wait) => {
                result.context("window video candidate gathering timed out")??;
            }
        }
        let offer = self
            .connection
            .local_description()
            .await
            .context("video offer is unavailable")?
            .sdp;
        ensure!(
            offer.len() <= MAX_SDP_BYTES,
            "window video offer exceeds the signaling limit"
        );
        tracing::info!(candidates = ?candidate_summary(&offer), "window video offer gathered");
        signaling.offer = Some(offer.clone());
        Ok(offer)
    }

    /// Applies one authenticated receiver answer. Identical retransmits are safe.
    pub async fn answer(&self, sdp: String) -> Result<()> {
        ensure!(
            !sdp.is_empty() && sdp.len() <= MAX_SDP_BYTES,
            "invalid window video answer size"
        );
        let mut signaling = self.signaling.lock().await;
        self.state.check_open()?;
        ensure!(signaling.offer.is_some(), "window video offer has not been sent");
        if let Some(previous) = &signaling.answer {
            ensure!(previous == &sdp, "window video was already answered");
            return Ok(());
        }
        let answer = RTCSessionDescription::answer(sdp.clone()).context("invalid window video answer")?;
        self.connection.set_remote_description(answer).await?;
        tracing::info!(candidates = ?candidate_summary(&sdp), "window video answer applied");
        signaling.answer = Some(sdp);
        Ok(())
    }

    /// Applies a new display rectangle and/or encoded size. Queued frames of the
    /// previous geometry are dropped; the next sent frame is a keyframe.
    pub fn resize(&self, geometry: WindowGeometry) -> Result<()> {
        self.state.check_open()?;
        {
            let capture = lock(&self.capture);
            capture
                .as_ref()
                .context("display capture is not running")?
                .resize(geometry)?;
        }
        *lock(&self.state.size) = (geometry.width, geometry.height);
        self.frames.recover();
        Ok(())
    }

    /// Cumulative counts from screen capture to sent frames, for measuring rates.
    pub fn counters(&self) -> VideoCounters {
        counters(&self.state, &self.capture, &self.frames)
    }

    /// Stops capture and waits for the media task and peer connection to close.
    pub async fn close(&self) {
        self.state.stop();
        self.frames.close();
        let task = lock(&self.task).take();
        if let Some(task) = task {
            let _ = task.await;
        }
        stop_capture(&self.capture).await;
        let _ = self.connection.close().await;
    }

    /// Supplies real encoded fixtures to the same WebRTC sender, without opening
    /// screen capture. Available only to explicitly enabled verification tools.
    #[cfg(feature = "test-support")]
    pub async fn from_encoded(on_geometry: GeometryCallback, on_error: ErrorCallback) -> Result<(Self, EncodedInput)> {
        let sender = Self::new(SocketAddr::from(([127, 0, 0, 1], 0)), on_geometry, on_error).await?;
        let input = EncodedInput {
            frames: Arc::clone(&sender.frames),
            state: Arc::clone(&sender.state),
            wire_loss: Arc::clone(&sender.wire_loss),
        };
        Ok((sender, input))
    }
}

fn media_settings() -> SettingEngine {
    // The browser receives our concrete, routed host candidate and initiates
    // authenticated checks. Learn its actual source as a peer-reflexive candidate
    // rather than trusting this dependency's incomplete A/AAAA mDNS resolver.
    SettingEngineBuilder::new()
        .with_multicast_dns_mode(MulticastDnsMode::Disabled)
        .build()
}

#[derive(Debug, Default, PartialEq, Eq)]
struct CandidateSummary {
    total: usize,
    host: usize,
    srflx: usize,
    prflx: usize,
    relay: usize,
    ipv4: usize,
    ipv6: usize,
    mdns: usize,
}

fn candidate_summary(sdp: &str) -> CandidateSummary {
    let mut result = CandidateSummary::default();
    for line in sdp.lines().filter_map(|line| line.strip_prefix("a=candidate:")) {
        let fields: Vec<_> = line.split_whitespace().take(8).collect();
        if fields.len() != 8 || fields[6] != "typ" {
            continue;
        }
        result.total += 1;
        match fields[7] {
            "host" => result.host += 1,
            "srflx" => result.srflx += 1,
            "prflx" => result.prflx += 1,
            "relay" => result.relay += 1,
            _ => {}
        }
        match fields[4].parse::<IpAddr>() {
            Ok(IpAddr::V4(_)) => result.ipv4 += 1,
            Ok(IpAddr::V6(_)) => result.ipv6 += 1,
            Err(_) if fields[4].trim_end_matches('.').to_ascii_lowercase().ends_with(".local") => result.mdns += 1,
            Err(_) => {}
        }
    }
    result
}

async fn log_selected_pair_summary(connection: &dyn PeerConnection) {
    let Ok(report) = tokio::time::timeout(
        Duration::from_millis(500),
        connection.get_stats(Instant::now(), StatsSelector::None),
    )
    .await
    else {
        tracing::info!("window video final statistics unavailable");
        return;
    };
    let mut selected_pairs = 0;
    for entry in report.iter() {
        if let RTCStatsReportEntry::IceCandidatePair(pair) = entry {
            selected_pairs += 1;
            if selected_pairs <= 4 {
                tracing::info!(state = ?pair.state, nominated = pair.nominated,
                    requests_sent = pair.requests_sent, responses_received = pair.responses_received,
                    bytes_sent = pair.bytes_sent, bytes_received = pair.bytes_received,
                    "window video selected ICE pair statistics");
            }
        }
    }
    // rtc 0.21.1 exposes pair statistics only after selection. Zero entries do
    // not imply that no connectivity checks were sent during Checking.
    tracing::info!(selected_pairs, "window video terminal selected-pair summary");
}

impl Drop for Sender {
    fn drop(&mut self) {
        self.state.stop();
        self.frames.close();
        if let Some(task) = lock(&self.task).take() {
            task.abort();
        }
        if let Some(reporter) = lock(&self.reporter).take() {
            reporter.abort();
        }
        // Native Drop revokes and drains callbacks before freeing their context.
        // Never call this from a capture callback; callbacks only post owner events.
        drop(lock(&self.capture).take());
        let connection = Arc::clone(&self.connection);
        self.runtime.spawn(async move {
            let _ = connection.close().await;
        });
    }
}

#[cfg(feature = "test-support")]
#[derive(Clone)]
pub struct EncodedInput {
    frames: Arc<FrameQueue>,
    state: Arc<State>,
    wire_loss: Arc<AtomicU64>,
}

#[cfg(feature = "test-support")]
impl fmt::Debug for EncodedInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncodedInput").finish_non_exhaustive()
    }
}

#[cfg(feature = "test-support")]
impl EncodedInput {
    pub fn push(&self, frame: EncodedFrame) -> Result<()> {
        self.state.check_open()?;
        self.frames.push(frame).map_err(|error| anyhow!(error))
    }

    /// Drops the next `count` media packets on their way to the network, after
    /// the sender has kept them for retransmission: what a lossy link does.
    pub fn lose_packets(&self, count: u64) {
        self.wire_loss.store(count, Ordering::Release);
    }
}

/// Test-only packet loss at the network edge of the sender.
#[cfg(feature = "test-support")]
struct WireLoss {
    read: VecDeque<TaggedPacket>,
    write: VecDeque<TaggedPacket>,
    remaining: Arc<AtomicU64>,
}

#[cfg(feature = "test-support")]
impl Protocol<TaggedPacket, TaggedPacket, ()> for WireLoss {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = rtc::shared::error::Error;
    type Time = Instant;

    fn handle_read(&mut self, packet: TaggedPacket) -> std::result::Result<(), Self::Error> {
        self.read.push_back(packet);
        Ok(())
    }

    fn poll_read(&mut self) -> Option<Self::Rout> {
        self.read.pop_front()
    }

    fn handle_write(&mut self, packet: TaggedPacket) -> std::result::Result<(), Self::Error> {
        let lost = matches!(packet.message.packet, Packet::Rtp(_))
            && self
                .remaining
                .try_update(Ordering::AcqRel, Ordering::Acquire, |left| left.checked_sub(1))
                .is_ok();
        if !lost {
            self.write.push_back(packet);
        }
        Ok(())
    }

    fn poll_write(&mut self) -> Option<Self::Wout> {
        self.write.pop_front()
    }
}

#[cfg(feature = "test-support")]
impl Interceptor for WireLoss {
    fn bind_local_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_local_stream(&mut self, _info: &StreamInfo) {}
    fn bind_remote_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, _info: &StreamInfo) {}
}

struct MediaTask {
    connection: Arc<dyn PeerConnection>,
    state: Arc<State>,
    capture: CaptureOwner,
    frames: Arc<FrameQueue>,
    track: Arc<TrackLocalStaticSample>,
    rtp_sender: Arc<dyn RtpSender>,
    ssrc: u32,
    markers: Arc<FrameMarkers>,
    playout_delay_id: Arc<AtomicU8>,
}

async fn run_media(task: MediaTask) {
    let MediaTask {
        connection,
        state,
        capture,
        frames,
        track,
        rtp_sender,
        ssrc,
        markers,
        playout_delay_id,
    } = task;
    let media = Media {
        state: &state,
        capture: &capture,
        frames: &frames,
        track: &track,
        rtp_sender: &rtp_sender,
        ssrc,
        markers: &markers,
        playout_delay_id: &playout_delay_id,
    };
    if let Err(error) = send_frames(media).await {
        state.fail(error.to_string());
    }
    log_selected_pair_summary(connection.as_ref()).await;
    frames.close();
    stop_capture(&capture).await;
    let _ = connection.close().await;
}

struct Media<'a> {
    state: &'a State,
    capture: &'a CaptureOwner,
    frames: &'a FrameQueue,
    track: &'a TrackLocalStaticSample,
    rtp_sender: &'a Arc<dyn RtpSender>,
    ssrc: u32,
    markers: &'a FrameMarkers,
    playout_delay_id: &'a AtomicU8,
}

async fn send_frames(media: Media<'_>) -> Result<()> {
    let Media {
        state,
        capture,
        frames,
        track,
        rtp_sender,
        ssrc,
        markers,
        playout_delay_id,
    } = media;
    let mut connection = state.connection.subscribe();
    let connected = tokio::time::timeout(CONNECT_TIMEOUT, async {
        loop {
            match *connection.borrow_and_update() {
                ConnectionState::Connected => return true,
                ConnectionState::Closed => return false,
                ConnectionState::Pending => {}
            }
            if connection.changed().await.is_err() {
                return false;
            }
        }
    })
    .await
    .context("window video connection timed out")?;
    if !connected {
        return Ok(());
    }
    let parameters = rtp_sender.get_parameters().await?.rtp_parameters;
    // Zero while the receiver did not accept the extension; it then buffers as it sees fit.
    let playout_delay = parameters
        .header_extensions
        .iter()
        .find(|extension| extension.uri == PLAYOUT_DELAY_URI)
        .and_then(|extension| u8::try_from(extension.id).ok())
        .filter(|id| (1..=14).contains(id))
        .unwrap_or(0);
    playout_delay_id.store(playout_delay, Ordering::Release);
    tracing::info!(
        immediate_playout = playout_delay != 0,
        "window video receiver playout negotiated"
    );
    let codec = parameters
        .codecs
        .into_iter()
        .find(|codec| codec.rtp_codec.mime_type.eq_ignore_ascii_case(MIME_TYPE_H264))
        .context("the receiver did not negotiate H.264 video")?;
    ensure!(
        codec.rtp_codec.clock_rate == 90_000,
        "unexpected window video clock rate"
    );
    let negotiated = validate_h264_answer(&codec.rtp_codec.sdp_fmtp_line)?;
    state.negotiated_level.store(negotiated, Ordering::Relaxed);
    log_negotiated_level(negotiated, *lock(&state.size));
    let payload_type = codec.payload_type;
    frames.restart();
    loop {
        if state.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        // Feedback must not starve when capture keeps the queue continuously full.
        tokio::select! {
            biased;
            event = track.poll() => handle_feedback(event, frames)?,
            _ = std::future::ready(()) => {}
        }
        if frames.request_keyframe.swap(false, Ordering::AcqRel)
            && let Some(capture) = lock(capture).as_ref()
        {
            capture.request_keyframe();
        }
        if let Some(queued) = frames.pop() {
            let frame = queued.frame;
            if !queued.skipped_duration.is_zero() {
                // The pinned H.264 packetizer advances its clock for an empty
                // sample without generating packets or sequence-number holes.
                // Advance before the recovery IDR, not on the following frame.
                let skipped = Sample {
                    duration: queued.skipped_duration,
                    ..Sample::new(frame.timestamp)
                };
                track.sample_writer(ssrc, payload_type).write_sample(&skipped).await?;
            }
            markers.push(frame.geometry)?;
            let sample = Sample {
                data: frame.data.into(),
                duration: frame.duration,
                ..Sample::new(frame.timestamp)
            };
            tokio::select! {
                _ = state.closed() => return Ok(()),
                result = tokio::time::timeout(WRITE_TIMEOUT, track.sample_writer(ssrc, payload_type).write_sample(&sample)) => {
                    result.context("window video send timed out")??;
                    frames.sent.fetch_add(1, Ordering::Relaxed);
                }
            }
            continue;
        }
        tokio::select! {
            _ = state.closed() => return Ok(()),
            _ = frames.changed.notified() => {}
            event = track.poll() => handle_feedback(event, frames)?,
        }
    }
}

fn handle_feedback(event: Option<TrackLocalEvent>, frames: &FrameQueue) -> Result<()> {
    match event {
        Some(TrackLocalEvent::OnRtcpPacket(packets))
            if packets.iter().any(|packet| is_keyframe_request(packet.as_ref())) =>
        {
            frames.recover();
        }
        Some(_) => {}
        None => bail!("window video track ended"),
    }
    Ok(())
}

/// Checks the receiver's H.264 parameters and returns its declared `level_idc`.
fn validate_h264_answer(fmtp: &str) -> Result<u8> {
    let value = |name: &str| {
        fmtp.split(';').find_map(|item| {
            let (key, value) = item.trim().split_once('=')?;
            key.eq_ignore_ascii_case(name).then_some(value.trim())
        })
    };
    ensure!(
        value("packetization-mode") == Some("1"),
        "receiver requires unsupported H.264 packetization"
    );
    let profile = value("profile-level-id").unwrap_or("42e01f");
    ensure!(
        profile.len() == 6 && profile.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "invalid negotiated H.264 profile"
    );
    let profile = u32::from_str_radix(profile, 16)?;
    ensure!(
        profile >> 16 == 0x42 && ((profile >> 8) & 0x4f) == 0x40,
        "receiver did not negotiate constrained-baseline H.264"
    );
    ensure!(
        profile & 0xff >= 0x1f,
        "receiver's H.264 level cannot display 720p video"
    );
    Ok((profile & 0xff) as u8)
}

/// Lowest H.264 `level_idc` whose frame size and macroblock rate limits
/// (ITU-T H.264 Table A-1) cover `width × height` at `fps`; 0 if none does.
fn h264_level_for(width: u32, height: u32, fps: u32) -> u8 {
    const LEVELS: [(u8, u64, u64); 8] = [
        (31, 108_000, 3_600),
        (32, 216_000, 5_120),
        (40, 245_760, 8_192),
        (41, 245_760, 8_192),
        (42, 522_240, 8_704),
        (50, 589_824, 22_080),
        (51, 983_040, 36_864),
        (52, 2_073_600, 36_864),
    ];
    let macroblocks = u64::from(width.div_ceil(16)) * u64::from(height.div_ceil(16));
    let rate = macroblocks * u64::from(fps);
    LEVELS
        .iter()
        .find(|(_, max_rate, max_size)| macroblocks <= *max_size && rate <= *max_rate)
        .map_or(0, |(level, _, _)| *level)
}

fn level_text(level_idc: u64) -> String {
    if level_idc == 0 {
        "-".into()
    } else {
        format!("{}.{}", level_idc / 10, level_idc % 10)
    }
}

/// The offer keeps WebRTC's common 42e01f; with level-asymmetry-allowed the
/// answer's level is what the receiver declares it can decode. Chromium and
/// WebView2 typically declare 3.1 while decoding higher levels. Report a gap
/// plainly instead of treating the declaration as proof of 60 fps playback.
fn log_negotiated_level(negotiated: u8, (width, height): (u32, u32)) {
    let required = h264_level_for(width, height, FRAME_RATE);
    tracing::info!(
        negotiated_level = %level_text(negotiated.into()),
        required_level = %level_text(required.into()),
        width,
        height,
        fps = FRAME_RATE,
        "window video H.264 negotiated"
    );
    if required == 0 || negotiated < required {
        tracing::warn!(
            negotiated_level = %level_text(negotiated.into()),
            required_level = %level_text(required.into()),
            width,
            height,
            fps = FRAME_RATE,
            "receiver declared a lower H.264 level than this stream needs; playback relies on decoding beyond the declaration"
        );
    }
}

async fn stop_capture(capture: &CaptureOwner) {
    let owned = lock(capture).take();
    if let Some(owned) = owned {
        let _ = tokio::task::spawn_blocking(move || drop(owned)).await;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Default)]
struct FrameQueue {
    state: Mutex<Frames>,
    changed: Notify,
    request_keyframe: AtomicBool,
    /// Encoded frames queued for sending.
    queued: AtomicU64,
    /// Encoded frames never sent: superseded while waiting for a keyframe, or
    /// flushed for recovery, overflow or a restart.
    skipped: AtomicU64,
    /// Frames handed to the peer connection.
    sent: AtomicU64,
}

struct Frames {
    frames: VecDeque<QueuedFrame>,
    awaiting_idr: bool,
    closed: bool,
    skipped_duration: Duration,
}

struct QueuedFrame {
    frame: EncodedFrame,
    skipped_duration: Duration,
}

impl Default for Frames {
    fn default() -> Self {
        Self {
            frames: VecDeque::new(),
            awaiting_idr: true,
            closed: false,
            skipped_duration: Duration::ZERO,
        }
    }
}

impl FrameQueue {
    fn push(&self, frame: EncodedFrame) -> std::result::Result<(), String> {
        if frame.data.is_empty() || frame.data.len() > MAX_ACCESS_UNIT_BYTES || !frame.geometry.valid() {
            return Err("invalid window video frame".into());
        }
        if frame.duration.is_zero() || frame.duration > Duration::from_secs(10) {
            return Err("invalid window video frame duration".into());
        }
        let idr = contains_idr(&frame.data);
        let mut state = lock(&self.state);
        if state.closed {
            return Ok(());
        }
        if state.frames.len() == FRAME_QUEUE_LIMIT {
            self.skipped.fetch_add(state.frames.len() as u64, Ordering::Relaxed);
            while let Some(old) = state.frames.pop_front() {
                state.skipped_duration = state
                    .skipped_duration
                    .saturating_add(old.frame.duration)
                    .saturating_add(old.skipped_duration);
            }
            state.awaiting_idr = true;
            self.request_keyframe.store(true, Ordering::Release);
        }
        if state.awaiting_idr && !idr {
            self.skipped.fetch_add(1, Ordering::Relaxed);
            state.skipped_duration = state.skipped_duration.saturating_add(frame.duration);
            self.request_keyframe.store(true, Ordering::Release);
        } else {
            self.queued.fetch_add(1, Ordering::Relaxed);
            state.awaiting_idr = false;
            let skipped_duration = state.skipped_duration;
            state.skipped_duration = Duration::ZERO;
            state.frames.push_back(QueuedFrame {
                frame,
                skipped_duration,
            });
        }
        drop(state);
        self.changed.notify_one();
        Ok(())
    }

    fn pop(&self) -> Option<QueuedFrame> {
        lock(&self.state).frames.pop_front()
    }

    fn recover(&self) {
        let mut state = lock(&self.state);
        self.skipped.fetch_add(state.frames.len() as u64, Ordering::Relaxed);
        while let Some(old) = state.frames.pop_front() {
            state.skipped_duration = state
                .skipped_duration
                .saturating_add(old.frame.duration)
                .saturating_add(old.skipped_duration);
        }
        state.awaiting_idr = true;
        self.request_keyframe.store(true, Ordering::Release);
        drop(state);
        self.changed.notify_one();
    }

    fn restart(&self) {
        let mut state = lock(&self.state);
        self.skipped.fetch_add(state.frames.len() as u64, Ordering::Relaxed);
        state.frames.clear();
        state.skipped_duration = Duration::ZERO;
        state.awaiting_idr = true;
        self.request_keyframe.store(true, Ordering::Release);
        drop(state);
        self.changed.notify_one();
    }

    fn close(&self) {
        let mut state = lock(&self.state);
        state.closed = true;
        state.frames.clear();
        drop(state);
        self.changed.notify_waiters();
    }
}

/// Cumulative counts along the pipeline: screen capture and encoding (native),
/// then queueing and sending (this sender).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VideoCounters {
    pub capture: capture::CaptureCounters,
    pub queued: u64,
    pub skipped: u64,
    pub sent: u64,
    /// The receiver's declared H.264 `level_idc`, 0 until negotiated.
    pub negotiated_level: u8,
}

fn counters(state: &State, capture: &CaptureOwner, frames: &FrameQueue) -> VideoCounters {
    VideoCounters {
        capture: lock(capture).as_ref().map(CaptureSession::counters).unwrap_or_default(),
        queued: frames.queued.load(Ordering::Relaxed),
        skipped: frames.skipped.load(Ordering::Relaxed),
        sent: frames.sent.load(Ordering::Relaxed),
        negotiated_level: state.negotiated_level.load(Ordering::Relaxed),
    }
}

/// Frames per second of one pipeline stage over a monotonic interval.
fn rate(previous: u64, current: u64, elapsed: Duration) -> f64 {
    let seconds = elapsed.as_secs_f64();
    if seconds <= 0.0 {
        return 0.0;
    }
    current.saturating_sub(previous) as f64 / seconds
}

/// Logs measured rates once per window: screen updates, encoded frames and
/// sent frames are counted separately, and none of them is the configured target.
async fn report_rates(state: Arc<State>, capture: CaptureOwner, frames: Arc<FrameQueue>) {
    let mut previous = (Instant::now(), counters(&state, &capture, &frames));
    loop {
        tokio::select! {
            _ = state.closed() => return,
            _ = tokio::time::sleep(RATE_WINDOW) => {}
        }
        let current = (Instant::now(), counters(&state, &capture, &frames));
        let elapsed = current.0.duration_since(previous.0);
        let (a, b) = (previous.1, current.1);
        let (width, height) = *lock(&state.size);
        tracing::info!(
            window_ms = elapsed.as_millis() as u64,
            width,
            height,
            screen_fps = %format!("{:.1}", rate(a.capture.screen_frames, b.capture.screen_frames, elapsed)),
            source_encoded_fps = %format!(
                "{:.1}",
                rate(
                    a.capture.submitted - a.capture.repeated,
                    b.capture.submitted - b.capture.repeated,
                    elapsed
                )
            ),
            encoded_fps = %format!("{:.1}", rate(a.capture.encoded, b.capture.encoded, elapsed)),
            sent_fps = %format!("{:.1}", rate(a.sent, b.sent, elapsed)),
            screen_frames = b.capture.screen_frames.saturating_sub(a.capture.screen_frames),
            idle_repeats = b.capture.repeated.saturating_sub(a.capture.repeated),
            encoded = b.capture.encoded.saturating_sub(a.capture.encoded),
            sent = b.sent.saturating_sub(a.sent),
            skipped = b.skipped.saturating_sub(a.skipped),
            encoder_dropped = b.capture.encoder_dropped.saturating_sub(a.capture.encoder_dropped),
            encoder_busy = b.capture.encoder_busy.saturating_sub(a.capture.encoder_busy),
            sps_level = %level_text(b.capture.sps_level),
            required_level = %level_text(h264_level_for(width, height, FRAME_RATE).into()),
            negotiated_level = %level_text(b.negotiated_level.into()),
            "window video rate"
        );
        previous = current;
    }
}

fn contains_idr(data: &[u8]) -> bool {
    data.windows(4)
        .any(|window| window[..3] == [0, 0, 1] && window[3] & 0x1f == 5)
}

fn is_keyframe_request(packet: &dyn rtc::rtcp::Packet) -> bool {
    packet.as_any().is::<PictureLossIndication>() || packet.as_any().is::<FullIntraRequest>()
}

/// The final interceptor lets PLI/FIR reach the encoder after the built-in
/// interceptors have consumed statistics, NACK and transport feedback.
struct MediaObserver {
    read: VecDeque<TaggedPacket>,
    write: VecDeque<TaggedPacket>,
    ssrc: u32,
    last_timestamp: Option<u32>,
    last_geometry: Option<WindowGeometry>,
    markers: Arc<FrameMarkers>,
    on_geometry: GeometryCallback,
    state: Arc<State>,
    /// The negotiated playout-delay extension ID, 0 while there is none.
    playout_delay_id: Arc<AtomicU8>,
}

impl Protocol<TaggedPacket, TaggedPacket, ()> for MediaObserver {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = rtc::shared::error::Error;
    type Time = Instant;

    fn handle_read(&mut self, mut packet: TaggedPacket) -> std::result::Result<(), Self::Error> {
        if let Packet::Rtcp(packets) = &mut packet.message.packet {
            packets.retain(|packet| is_keyframe_request(packet.as_ref()));
            if packets.is_empty() {
                return Ok(());
            }
            packet.message.add(Attribute::DeliverToApplication);
        }
        self.read.push_back(packet);
        Ok(())
    }

    fn poll_read(&mut self) -> Option<Self::Rout> {
        self.read.pop_front()
    }

    fn handle_write(&mut self, mut packet: TaggedPacket) -> std::result::Result<(), Self::Error> {
        let retransmission = packet.message.has(&Attribute::Retransmission);
        let playout_delay_id = self.playout_delay_id.load(Ordering::Acquire);
        if playout_delay_id != 0
            && !retransmission
            && let Packet::Rtp(rtp) = &mut packet.message.packet
            && rtp.header.ssrc == self.ssrc
        {
            rtp.header
                .set_extension(playout_delay_id, PLAYOUT_DELAY_NONE.to_vec().into())?;
        }
        if let Packet::Rtp(rtp) = &packet.message.packet
            && rtp.header.ssrc == self.ssrc
            && !retransmission
            && self.last_timestamp != Some(rtp.header.timestamp)
        {
            let Some(geometry) = lock(&self.markers.0).pop_front() else {
                self.state.fail("window video frame lost its presentation metadata");
                return Ok(());
            };
            self.last_timestamp = Some(rtp.header.timestamp);
            if self.last_geometry != Some(geometry) {
                self.last_geometry = Some(geometry);
                let mut anchored = geometry;
                anchored.rtp_timestamp = Some(rtp.header.timestamp);
                (self.on_geometry)(anchored);
            }
        }
        self.write.push_back(packet);
        Ok(())
    }

    fn poll_write(&mut self) -> Option<Self::Wout> {
        self.write.pop_front()
    }
}

impl Interceptor for MediaObserver {
    fn bind_local_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_local_stream(&mut self, _info: &StreamInfo) {}
    fn bind_remote_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, _info: &StreamInfo) {}
}

/// One marker is enqueued before each complete access unit. The last outbound
/// application-side interceptor observes its actual timestamp after packetizing;
/// retransmissions originate farther toward the wire and cannot consume markers.
#[derive(Default)]
struct FrameMarkers(Mutex<VecDeque<WindowGeometry>>);

impl FrameMarkers {
    fn push(&self, geometry: WindowGeometry) -> Result<()> {
        let mut markers = lock(&self.0);
        ensure!(markers.len() < 16, "window video presentation metadata fell behind");
        markers.push_back(geometry);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_h264_level_covers_size_and_60_fps() {
        assert_eq!(h264_level_for(1280, 720, 30), 31);
        assert_eq!(h264_level_for(1280, 720, 60), 32);
        assert_eq!(h264_level_for(1600, 900, 60), 42);
        assert_eq!(h264_level_for(1920, 1080, 60), 42);
        assert_eq!(h264_level_for(2560, 1438, 60), 51);
        assert_eq!(h264_level_for(2560, 1440, 60), 51);
        assert_eq!(h264_level_for(3840, 2160, 60), 52);
        assert_eq!(h264_level_for(7680, 4320, 60), 0);
        assert_eq!((level_text(42), level_text(0)), ("4.2".to_string(), "-".to_string()));
    }

    #[test]
    fn answer_validation_returns_the_receivers_declared_level() {
        let fmtp = |level: &str| format!("level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e0{level}");
        assert_eq!(validate_h264_answer(&fmtp("1f")).unwrap(), 31);
        assert_eq!(validate_h264_answer(&fmtp("34")).unwrap(), 52);
        assert!(validate_h264_answer(&fmtp("1e")).is_err());
        assert!(validate_h264_answer("packetization-mode=0;profile-level-id=42e01f").is_err());
    }

    #[test]
    fn rates_count_frames_over_the_measured_interval_only() {
        assert_eq!(rate(100, 700, Duration::from_secs(10)), 60.0);
        assert_eq!(rate(100, 400, Duration::from_millis(5000)), 60.0);
        // A restarted capture session never yields a negative rate.
        assert_eq!(rate(500, 20, Duration::from_secs(10)), 0.0);
        assert_eq!(rate(0, 60, Duration::ZERO), 0.0);
    }

    #[test]
    fn queue_counts_queued_and_never_sent_frames() {
        let queue = FrameQueue::default();
        let frame = |idr: bool| EncodedFrame {
            data: if idr {
                vec![0, 0, 0, 1, 0x65, 0]
            } else {
                vec![0, 0, 0, 1, 0x41, 0]
            },
            duration: Duration::from_micros(16_666),
            timestamp: Instant::now(),
            geometry: WindowGeometry {
                revision: 1,
                rtp_timestamp: None,
                rect: oink_foundation::window_share::WindowRect {
                    x: 0.,
                    y: 0.,
                    width: 1920.,
                    height: 1080.,
                },
                width: 1920,
                height: 1080,
            },
        };
        queue.push(frame(false)).unwrap(); // waiting for a keyframe: skipped
        queue.push(frame(true)).unwrap();
        queue.push(frame(false)).unwrap();
        assert_eq!(
            (
                queue.queued.load(Ordering::Relaxed),
                queue.skipped.load(Ordering::Relaxed)
            ),
            (2, 1)
        );
        queue.recover(); // both queued frames are flushed unsent
        assert_eq!(queue.skipped.load(Ordering::Relaxed), 3);
    }
    use oink_foundation::window_share::WindowRect;

    #[test]
    fn candidate_summary_counts_types_without_retaining_signaling_secrets() {
        let summary = candidate_summary(concat!(
            "a=ice-ufrag:private-ufrag\r\n",
            "a=ice-pwd:private-password\r\n",
            "a=candidate:1 1 udp 1 192.0.2.1 5000 typ host ufrag private-ufrag\r\n",
            "a=candidate:2 1 udp 1 hidden-name.local 5001 typ host\r\n",
            "a=candidate:3 1 udp 1 2001:db8::1 5002 typ srflx\r\n",
            "a=candidate:4 1 udp 1 192.0.2.2 5003 typ relay\r\n",
        ));
        assert_eq!(
            (summary.total, summary.host, summary.srflx, summary.relay),
            (4, 2, 1, 1)
        );
        assert_eq!((summary.ipv4, summary.ipv6, summary.mdns), (2, 1, 1));
        let logged = format!("{summary:?}");
        for secret in ["private-ufrag", "private-password", "hidden-name.local", "192.0.2.1"] {
            assert!(!logged.contains(secret));
        }
    }

    #[test]
    fn malformed_candidate_lines_do_not_enter_the_summary() {
        let summary = candidate_summary("a=candidate:short\na=candidate:1 1 udp 1 192.0.2.1 5000 invalid host\n");
        assert_eq!(summary, CandidateSummary::default());
    }

    async fn loopback_peer() -> Result<(Arc<dyn PeerConnection>, Arc<State>)> {
        let state = Arc::new(State {
            closed: AtomicBool::new(false),
            connection: watch::channel(ConnectionState::Pending).0,
            gathering: watch::channel(false).0,
            on_error: Arc::new(|_| {}),
            negotiated_level: AtomicU8::new(0),
            size: Mutex::new((0, 0)),
        });
        let connection: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_setting_engine(media_settings())
                .with_handler(Arc::new(Handler(Arc::clone(&state))))
                .with_udp_addrs(vec![SocketAddr::from(([127, 0, 0, 1], 0))])
                .build()
                .await?,
        );
        Ok((connection, state))
    }

    async fn gathered(connection: &dyn PeerConnection, state: &State) -> Result<RTCSessionDescription> {
        let mut changed = state.gathering.subscribe();
        while !*changed.borrow_and_update() {
            changed.changed().await?;
        }
        connection
            .local_description()
            .await
            .context("local test description unavailable")
    }

    async fn wait_connected(state: &State) -> Result<()> {
        let mut changed = state.connection.subscribe();
        loop {
            match *changed.borrow_and_update() {
                ConnectionState::Connected => return Ok(()),
                ConnectionState::Closed => bail!("loopback connection closed before connecting"),
                ConnectionState::Pending => {}
            }
            changed.changed().await?;
        }
    }

    #[tokio::test]
    async fn mdns_only_answer_connects_through_authenticated_peer_reflexive_checks() -> Result<()> {
        mdns_only_answer_roundtrip(Duration::ZERO).await
    }

    #[tokio::test]
    async fn early_peer_reflexive_checks_survive_delayed_remote_answer() -> Result<()> {
        mdns_only_answer_roundtrip(Duration::from_millis(500)).await
    }

    async fn print_test_transport(label: &str, connection: &dyn PeerConnection) {
        let stats = connection.get_stats(Instant::now(), StatsSelector::None).await;
        if let Some(transport) = stats.transport() {
            eprintln!(
                "{label}: received_packets={} received_bytes={} sent_packets={} sent_bytes={} role={:?} ice={:?} dtls={:?} selected_pair_changes={}",
                transport.packets_received,
                transport.bytes_received,
                transport.packets_sent,
                transport.bytes_sent,
                transport.ice_role,
                transport.ice_state,
                transport.dtls_state,
                transport.selected_candidate_pair_changes,
            );
        }
    }

    async fn mdns_only_answer_roundtrip(answer_delay: Duration) -> Result<()> {
        // Real loopback ICE/DTLS, without screen capture, external hosts, mDNS,
        // or any pre-signaled numeric remote candidate on the offerer.
        let (offerer, offer_state) = loopback_peer().await?;
        let (answerer, answer_state) = loopback_peer().await?;
        let result = tokio::time::timeout(Duration::from_secs(10), async {
            let _channel = offerer.create_data_channel("route-test", None).await?;
            offerer.set_local_description(offerer.create_offer(None).await?).await?;
            answerer
                .set_remote_description(gathered(offerer.as_ref(), &offer_state).await?)
                .await?;
            answerer
                .set_local_description(answerer.create_answer(None).await?)
                .await?;
            let answer = gathered(answerer.as_ref(), &answer_state).await?;
            let masked = answer
                .sdp
                .lines()
                .map(|line| {
                    if line.starts_with("a=candidate:") {
                        let mut fields: Vec<_> = line.split_whitespace().collect();
                        if fields.len() >= 8 {
                            fields[4] = "browser-window.local";
                        }
                        fields.join(" ")
                    } else {
                        line.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join("\r\n")
                + "\r\n";
            let summary = candidate_summary(&masked);
            ensure!(
                summary.total > 0 && summary.mdns == summary.total,
                "test answer must contain only mDNS candidates"
            );
            if !answer_delay.is_zero() {
                // Match WebView2's full-gathering/signaling gap: checks reach
                // the sender before it has the answer's remote credentials.
                tokio::time::sleep(answer_delay).await;
                let stats = offerer.get_stats(Instant::now(), StatsSelector::None).await;
                let early_packets = stats.transport().map_or(0, |transport| transport.packets_received);
                ensure!(
                    early_packets > 0,
                    "test did not exercise checks arriving before the answer"
                );
                eprintln!("early packets received before applying answer: {early_packets}");
            }
            offerer
                .set_remote_description(RTCSessionDescription::answer(masked)?)
                .await?;
            tokio::try_join!(wait_connected(&offer_state), wait_connected(&answer_state))?;
            let stats = offerer.get_stats(Instant::now(), StatsSelector::None).await;
            ensure!(
                stats
                    .iter()
                    .any(|entry| matches!(entry, RTCStatsReportEntry::IceCandidatePair(pair) if pair.nominated)),
                "controlling offerer must nominate the learned pair"
            );
            Ok::<(), anyhow::Error>(())
        })
        .await;
        if !matches!(&result, Ok(Ok(()))) {
            print_test_transport("offerer", offerer.as_ref()).await;
            print_test_transport("answerer", answerer.as_ref()).await;
        }
        let _ = offerer.close().await;
        let _ = answerer.close().await;
        result.context("peer-reflexive loopback connection timed out")??;
        Ok(())
    }

    fn frame(idr: bool) -> EncodedFrame {
        EncodedFrame {
            data: vec![0, 0, 0, 1, if idr { 0x65 } else { 0x41 }, 0x80],
            duration: Duration::from_nanos(33_333_333),
            timestamp: Instant::now(),
            geometry: WindowGeometry {
                revision: 1,
                rect: WindowRect {
                    x: 0.,
                    y: 0.,
                    width: 640.,
                    height: 360.,
                },
                width: 640,
                height: 360,
                rtp_timestamp: None,
            },
        }
    }

    #[test]
    fn starts_on_idr_and_does_not_forward_a_broken_prediction_chain() {
        let queue = FrameQueue::default();
        queue.push(frame(false)).unwrap();
        assert!(queue.pop().is_none());
        assert!(queue.request_keyframe.load(Ordering::Acquire));
        queue.push(frame(true)).unwrap();
        queue.push(frame(false)).unwrap();
        queue.push(frame(false)).unwrap();
        assert!(
            queue.pop().is_none(),
            "overflow drops dependent frames until recovery IDR"
        );
        queue.push(frame(false)).unwrap();
        assert!(queue.pop().is_none());
        queue.push(frame(true)).unwrap();
        let recovered = queue.pop().unwrap();
        assert!(contains_idr(&recovered.frame.data));
        assert_eq!(recovered.frame.duration, Duration::from_nanos(33_333_333));
        assert_eq!(recovered.skipped_duration, Duration::from_nanos(33_333_333) * 5);
    }

    #[test]
    fn accepts_three_and_four_byte_annex_b_prefixes() {
        assert!(contains_idr(&[0, 0, 1, 0x65]));
        assert!(contains_idr(&[0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x65]));
        assert!(!contains_idr(&[0, 0, 1, 0x41, 0x65]));
        assert!(!contains_idr(&[0, 0, 1]));
    }

    #[test]
    fn close_discards_buffer_and_rejects_new_media_work() {
        let queue = FrameQueue::default();
        queue.push(frame(true)).unwrap();
        queue.close();
        queue.push(frame(true)).unwrap();
        assert!(queue.pop().is_none());
    }

    #[test]
    fn connection_start_discards_preconnection_time() {
        let queue = FrameQueue::default();
        for _ in 0..200 {
            queue.push(frame(false)).unwrap();
        }
        queue.restart();
        queue.push(frame(true)).unwrap();
        assert_eq!(queue.pop().unwrap().skipped_duration, Duration::ZERO);
    }

    #[test]
    fn negotiated_codec_must_accept_the_encoders_profile_and_level() {
        assert!(validate_h264_answer("packetization-mode=1;profile-level-id=42e01f").is_ok());
        assert!(validate_h264_answer("packetization-mode=1;profile-level-id=42c02a").is_ok());
        assert!(validate_h264_answer("packetization-mode=1;profile-level-id=42e01e").is_err());
        assert!(validate_h264_answer("packetization-mode=1;profile-level-id=64001f").is_err());
        assert!(validate_h264_answer("packetization-mode=0;profile-level-id=42e01f").is_err());
    }
}
