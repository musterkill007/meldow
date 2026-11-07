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
    RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use rtc::sansio::Protocol;
use std::collections::VecDeque;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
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
const MAX_ACCESS_UNIT_BYTES: usize = 4 * 1024 * 1024;
const SIGNAL_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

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
    signaling: tokio::sync::Mutex<Signaling>,
    runtime: tokio::runtime::Handle,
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
        let bind = super::route::media_bind_address(peer_address).context("cannot select a route for window video")?;
        tracing::info!(%peer_address, requested_bind = %bind, "window video route selected");
        let sender = Self::new(bind, on_geometry, on_error).await?;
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
        let registry = register_default_interceptors(Registry::new(), &mut media_engine)?.with(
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
        let task = tokio::spawn(run_media(MediaTask {
            connection: Arc::clone(&connection),
            state: Arc::clone(&state),
            capture: Arc::clone(&capture),
            frames: Arc::clone(&frames),
            track,
            rtp_sender,
            ssrc,
            markers,
        }));
        Ok(Self {
            connection,
            state,
            capture,
            frames,
            task: Mutex::new(Some(task)),
            signaling: tokio::sync::Mutex::new(Signaling::default()),
            runtime,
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
        self.frames.recover();
        Ok(())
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
    } = task;
    if let Err(error) = send_frames(&state, &capture, &frames, &track, &rtp_sender, ssrc, &markers).await {
        state.fail(error.to_string());
    }
    log_selected_pair_summary(connection.as_ref()).await;
    frames.close();
    stop_capture(&capture).await;
    let _ = connection.close().await;
}

async fn send_frames(
    state: &State,
    capture: &CaptureOwner,
    frames: &FrameQueue,
    track: &TrackLocalStaticSample,
    rtp_sender: &Arc<dyn RtpSender>,
    ssrc: u32,
    markers: &FrameMarkers,
) -> Result<()> {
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
    let codec = rtp_sender
        .get_parameters()
        .await?
        .rtp_parameters
        .codecs
        .into_iter()
        .find(|codec| codec.rtp_codec.mime_type.eq_ignore_ascii_case(MIME_TYPE_H264))
        .context("the receiver did not negotiate H.264 video")?;
    ensure!(
        codec.rtp_codec.clock_rate == 90_000,
        "unexpected window video clock rate"
    );
    validate_h264_answer(&codec.rtp_codec.sdp_fmtp_line)?;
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

fn validate_h264_answer(fmtp: &str) -> Result<()> {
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
    Ok(())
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
            state.skipped_duration = state.skipped_duration.saturating_add(frame.duration);
            self.request_keyframe.store(true, Ordering::Release);
        } else {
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

    fn handle_write(&mut self, packet: TaggedPacket) -> std::result::Result<(), Self::Error> {
        if let Packet::Rtp(rtp) = &packet.message.packet
            && rtp.header.ssrc == self.ssrc
            && !packet.message.has(&Attribute::Retransmission)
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
