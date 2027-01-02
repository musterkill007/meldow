mod app_windows;
mod phone;
pub use app_windows::WindowSender;
pub use phone::{PhoneChannel, PhoneSender};

use crate::capture::{self, CaptureSession, EncodedFrame};
use crate::cursor::{BACKLOG_TIMEOUT, CHANNEL_LABEL, CursorBitmap, CursorMessage, CursorOwner, CursorSample};
use crate::receiver::CURSOR_SDP_HINT;
use anyhow::{Context, Result, anyhow, bail, ensure};
use oink_foundation::window_share::{MAX_SDP_BYTES, WindowGeometry};
use rtc::ice::mdns::MulticastDnsMode;
use rtc::interceptor::{Attribute, Interceptor, PacerBuilder, Packet, Registry, Slot, StreamInfo, TaggedPacket};
use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
use rtc::peer_connection::configuration::media_engine::{MIME_TYPE_H264, MediaEngine};
use rtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::rtcp::receiver_report::ReceiverReport;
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
use webrtc::data_channel::{DataChannel, DataChannelEvent, RTCDataChannelInit};
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_local::{TrackLocal, TrackLocalEvent};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCIceConnectionState, RTCIceGatheringState,
    RTCPeerConnectionIceErrorEvent, RTCPeerConnectionIceEvent, RTCPeerConnectionState, RTCSessionDescription,
    RTCStatsReportEntry, SettingEngine, SettingEngineBuilder, StatsSelector,
};
use webrtc::rtp_transceiver::RtpSender;

// Drain immediately. One extra slot absorbs a brief stall writing a large
// sample without forcing another IDR. Never let the backlog grow unbounded.
const FRAME_QUEUE_LIMIT: usize = 3;
/// Allow time for an in-flight forced frame before asking the encoder again.
const IDR_RETRY: Duration = Duration::from_millis(100);
/// Header extension that tells a browser receiver how long to hold frames.
const PLAYOUT_DELAY_URI: &str = "http://www.webrtc.org/experiments/rtp-hdrext/playout-delay";
/// Minimum and maximum playout delay of zero: decode and show each frame as
/// soon as it is complete. On loopback this cut Chrome's jitter buffer from
/// 10 ms to 1 ms; with a 20 ms maximum Chrome presented only 240 to 260 of
/// every 300 frames.
const PLAYOUT_DELAY_NONE: [u8; 3] = [0, 0, 0];
const MAX_ACCESS_UNIT_BYTES: usize = 4 * 1024 * 1024;
/// So many packets may leave without a report of the receiver, which comes every second. When more
/// than 32767 in a row are lost it loses count and can never decrypt the stream again.
const UNREPORTED_PACKETS: u64 = 24 * 1024;
/// A last packet that no report has by then leaves again. Reports come every second, those of a
/// browser up to half a second later.
const LAST_PACKET_RETRY: Duration = Duration::from_millis(1500);
const SIGNAL_TIMEOUT: Duration = Duration::from_secs(10);
/// While the network stands still the socket may take nothing. The connection itself gives up earlier.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// The time between two connection checks, as usual for ICE.
const CHECK_INTERVAL: Duration = Duration::from_millis(200);
/// Measured rates are logged once per window while the sender runs.
const RATE_WINDOW: Duration = Duration::from_secs(10);
const FEEDBACK_WINDOW: Duration = Duration::from_secs(1);
// A 2K drag can send 80+ KiB in a single picture. Keep ordinary bursts
// below the viewer socket buffer and budget ~2 ms for a 56 KiB picture.
// This is a peak transport rate, independent of the encoder average.
const BURST_BYTES: usize = 24 * 1024;
const BASE_PACING_BPS: u64 = 128_000_000;
const DEFAULT_FRAME_RATE: u32 = 60;
const CURSOR_STARTUP_GRACE: Duration = Duration::from_secs(2);
const CURSOR_POLL_INTERVAL: Duration = Duration::from_micros(8_333);
const CURSOR_POSITION_REFRESH: Duration = Duration::from_millis(200);
const CURSOR_IMAGE_RETRY: Duration = Duration::from_millis(70);
/// Room for one complete bitmap. Motion has a separate, much lower cap.
const CURSOR_BUFFER_LIMIT: usize = 20 * 1024;
const CURSOR_MOTION_BUFFER_LIMIT: usize = 64;

type ErrorCallback = Arc<dyn Fn(String) + Send + Sync>;
type GeometryCallback = Arc<dyn Fn(WindowGeometry) + Send + Sync>;
type CaptureOwner = Arc<Mutex<Option<Arc<CaptureSession>>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConnectionState {
    Pending,
    Connected,
    Closed,
}

struct State {
    closed: AtomicBool,
    cursor_advertised: AtomicBool,
    connection: watch::Sender<ConnectionState>,
    /// Only for a window group, which has a limit of its own. An extended display lasts until the
    /// library gives up, 25 s after it noticed the interruption.
    interrupted_at: Option<watch::Sender<Option<tokio::time::Instant>>>,
    /// Only for a phone: an interruption ends the connection, and its page makes a new one.
    starts_over: AtomicBool,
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
                if let Some(interrupted) = &self.0.interrupted_at {
                    interrupted.send_if_modified(|at| at.take().is_some());
                }
            }
            RTCPeerConnectionState::Disconnected => {
                if let Some(interrupted) = &self.0.interrupted_at {
                    // Repeated callbacks for the same outage must not extend the grace period.
                    interrupted.send_if_modified(|at| {
                        if at.is_some() {
                            return false;
                        }
                        *at = Some(tokio::time::Instant::now());
                        true
                    });
                } else if self.0.starts_over.load(Ordering::Relaxed) {
                    self.0.fail("window video connection was interrupted");
                }
            }
            RTCPeerConnectionState::Failed => {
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
    transport: Transport,
    capture: CaptureOwner,
    frames: Arc<FrameQueue>,
    cursor_geometry: Option<watch::Sender<WindowGeometry>>,
    task: Mutex<Option<JoinHandle<()>>>,
    reporter: Mutex<Option<JoinHandle<()>>>,
}

/// One authenticated media route, shared by every track in an offer.
struct Transport {
    connection: Arc<dyn PeerConnection>,
    state: Arc<State>,
    signaling: tokio::sync::Mutex<Signaling>,
    runtime: tokio::runtime::Handle,
    #[cfg(feature = "test-support")]
    wire_loss: Arc<AtomicU64>,
}

impl fmt::Debug for Sender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sender")
            .field("closed", &self.transport.state.closed.load(Ordering::Acquire))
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
        owns_cursor_hide: fn() -> bool,
        viewer_pointer: Arc<AtomicBool>,
        on_geometry: GeometryCallback,
        on_error: ErrorCallback,
    ) -> Result<Self> {
        let bind = crate::route::media_bind_address(peer_address).context("cannot select a route for window video")?;
        tracing::info!(%peer_address, requested_bind = %bind, "window video route selected");
        let (cursor_geometry, cursor_rect) = watch::channel(geometry);
        let mut sampler = capture::CursorSampler::new(display);
        let owner = CursorOwner {
            owns_cursor_hide,
            viewer_pointer,
        };
        let cursor = CursorSource {
            owner: owner.clone(),
            rect: cursor_rect,
            sample: Some(Box::new(move |geometry| sampler.sample(geometry))),
            #[cfg(feature = "test-support")]
            fixture: false,
        };
        let mut sender = Self::new(bind, on_geometry, on_error, Some(cursor)).await?;
        sender.cursor_geometry = Some(cursor_geometry);
        *lock(&sender.transport.state.size) = (geometry.width, geometry.height);
        let frames = Arc::clone(&sender.frames);
        let pending = Arc::clone(&frames);
        let state = Arc::clone(&sender.transport.state);
        let capture_state = Arc::clone(&state);
        let started = tokio::task::spawn_blocking(move || {
            capture::start_sender_display(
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
                Arc::new(move || pending.recover()),
                #[cfg(windows)]
                owner,
            )
        })
        .await
        .context("display capture worker failed")?;

        match started {
            Ok(capture) => {
                let mut pending = Some(capture);
                {
                    let mut owner = lock(&sender.capture);
                    if !sender.transport.state.closed.load(Ordering::Acquire) {
                        *owner = pending.take().map(Arc::new);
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

    async fn new(
        bind: SocketAddr,
        on_geometry: GeometryCallback,
        on_error: ErrorCallback,
        cursor: Option<CursorSource>,
    ) -> Result<Self> {
        let ssrc = new_ssrc()?;
        let track = video_track(ssrc, format!("window-video-{ssrc:08x}"))?;
        let frames = Arc::new(FrameQueue::default());
        let observer = ObservedTrack::new(ssrc, Arc::clone(&frames), on_geometry);
        let markers = Arc::clone(&observer.markers);
        let playout_delay_id = Arc::clone(&observer.playout_delay_id);
        let transport = Transport::new(bind, on_error, vec![observer]).await?;
        let connection = Arc::clone(&transport.connection);
        let state = Arc::clone(&transport.state);
        let rtp_sender = match connection.add_track(Arc::clone(&track) as Arc<dyn TrackLocal>).await {
            Ok(sender) => sender,
            Err(error) => {
                let _ = connection.close().await;
                return Err(error.into());
            }
        };
        let cursor = if let Some(source) = cursor {
            let options = RTCDataChannelInit {
                ordered: false,
                max_retransmits: Some(0),
                ..Default::default()
            };
            match connection.create_data_channel(CHANNEL_LABEL, Some(options)).await {
                Ok(channel) => Some(CursorLink { channel, source }),
                Err(error) => {
                    tracing::debug!(%error, "window cursor channel unavailable");
                    None
                }
            }
        } else {
            None
        };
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
            cursor,
        }));
        Ok(Self {
            transport,
            capture,
            frames,
            cursor_geometry: None,
            task: Mutex::new(Some(task)),
            reporter: Mutex::new(Some(reporter)),
        })
    }

    /// Returns the complete, non-trickle offer.
    pub async fn offer(&self) -> Result<String> {
        self.transport.offer().await
    }

    /// Applies one authenticated receiver answer.
    pub async fn answer(&self, sdp: String) -> Result<()> {
        self.transport.answer(sdp).await
    }

    /// A confirmed Mac desktop location, even if the picture size did not change.
    pub fn display_bounds(&self) -> Option<oink_foundation::window_share::WindowRect> {
        lock(&self.capture).as_ref()?.confirmed_bounds()
    }

    /// The viewer's rate ceiling, already fitted to the video dimensions.
    /// Repeated viewport reports must not undo a pressure-induced reduction.
    pub fn set_frame_rate(&self, fps: u32) -> Result<()> {
        ensure!((30..=240).contains(&fps), "display rate must be between 30 and 240 fps");
        self.transport.state.check_open()?;
        let mut cadence = lock(&self.frames.cadence);
        if cadence.requested != fps {
            let session = lock(&self.capture).clone().context("display capture is not running")?;
            session.set_frame_rate(fps)?;
            cadence.reset(fps);
            self.frames.pacing_update.store(pacing_bps(fps), Ordering::Release);
        }
        Ok(())
    }

    /// Applies a new display rectangle and/or encoded size. Queued frames of the
    /// previous geometry are dropped; the next sent frame is a keyframe.
    pub fn resize(&self, geometry: WindowGeometry) -> Result<()> {
        self.transport.state.check_open()?;
        {
            let capture = lock(&self.capture);
            capture
                .as_ref()
                .context("display capture is not running")?
                .resize(geometry)?;
        }
        *lock(&self.transport.state.size) = (geometry.width, geometry.height);
        if let Some(cursor_geometry) = &self.cursor_geometry {
            cursor_geometry.send_replace(geometry);
        }
        self.frames.recover();
        Ok(())
    }

    /// Cumulative counts from screen capture to sent frames, for measuring rates.
    pub fn counters(&self) -> VideoCounters {
        counters(&self.transport.state, &self.capture, &self.frames)
    }

    /// Stops capture and waits for the media task and peer connection to close.
    pub async fn close(&self) {
        self.transport.state.stop();
        self.frames.close();
        let task = lock(&self.task).take();
        if let Some(task) = task {
            let _ = task.await;
        }
        stop_capture(&self.capture).await;
        let _ = self.transport.connection.close().await;
    }

    /// Supplies real encoded fixtures to the same WebRTC sender, without opening
    /// screen capture. Available only to explicitly enabled verification tools.
    #[cfg(feature = "test-support")]
    pub async fn from_encoded(on_geometry: GeometryCallback, on_error: ErrorCallback) -> Result<(Self, EncodedInput)> {
        Self::from_encoded_source(on_geometry, on_error, None).await
    }

    /// Supplies fixture video and a sampled cursor without opening screen capture.
    #[cfg(feature = "test-support")]
    pub async fn from_encoded_with_cursor(
        geometry: WindowGeometry,
        sample: impl FnMut(WindowGeometry) -> Option<CursorSample> + Send + 'static,
        on_geometry: GeometryCallback,
        on_error: ErrorCallback,
    ) -> Result<(Self, EncodedInput)> {
        let (_, rect) = watch::channel(geometry);
        Self::from_encoded_source(
            on_geometry,
            on_error,
            Some(CursorSource {
                owner: CursorOwner {
                    owns_cursor_hide: || false,
                    viewer_pointer: Arc::default(),
                },
                rect,
                sample: Some(Box::new(sample)),
                fixture: true,
            }),
        )
        .await
    }

    #[cfg(feature = "test-support")]
    async fn from_encoded_source(
        on_geometry: GeometryCallback,
        on_error: ErrorCallback,
        cursor: Option<CursorSource>,
    ) -> Result<(Self, EncodedInput)> {
        let sender = Self::new(SocketAddr::from(([127, 0, 0, 1], 0)), on_geometry, on_error, cursor).await?;
        let input = EncodedInput {
            frames: Arc::clone(&sender.frames),
            state: Arc::clone(&sender.transport.state),
            wire_loss: Arc::clone(&sender.transport.wire_loss),
        };
        Ok((sender, input))
    }
}

fn video_codec() -> RTCRtpCodecParameters {
    RTCRtpCodecParameters {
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
    }
}

fn new_ssrc() -> Result<u32> {
    let mut random = [0_u8; 4];
    getrandom::fill(&mut random).map_err(|error| anyhow!("cannot generate video stream identity: {error}"))?;
    Ok(u32::from_ne_bytes(random).max(1))
}

fn video_track(ssrc: u32, id: String) -> Result<Arc<TrackLocalStaticSample>> {
    Ok(Arc::new(TrackLocalStaticSample::new(
        Instant::now(),
        MediaStreamTrack::new(
            format!("oink-window-{ssrc:08x}"),
            id,
            "Meldow shared window".to_owned(),
            RtpCodecKind::Video,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters {
                    ssrc: Some(ssrc),
                    ..Default::default()
                },
                codec: video_codec().rtp_codec,
                ..Default::default()
            }],
        ),
    )?))
}

impl Transport {
    async fn new(bind: SocketAddr, on_error: ErrorCallback, streams: Vec<ObservedTrack>) -> Result<Self> {
        let runtime = tokio::runtime::Handle::try_current().context("window video needs the agent runtime")?;
        let (connection_state, _) = watch::channel(ConnectionState::Pending);
        let (gathering, _) = watch::channel(false);
        let state = Arc::new(State {
            closed: AtomicBool::new(false),
            cursor_advertised: AtomicBool::new(false),
            connection: connection_state,
            interrupted_at: (streams.len() > 1).then(|| watch::channel(None).0),
            starts_over: AtomicBool::new(false),
            gathering,
            on_error,
            negotiated_level: AtomicU8::new(0),
            size: Mutex::new((0, 0)),
        });
        let mut media_engine = MediaEngine::default();
        media_engine.register_codec(video_codec(), RtpCodecKind::Video)?;
        media_engine.register_header_extension(
            RTCRtpHeaderExtensionCapability {
                uri: PLAYOUT_DELAY_URI.to_owned(),
            },
            RtpCodecKind::Video,
            None,
        )?;
        let registry = register_default_interceptors(Registry::new(), &mut media_engine)?;
        #[cfg(feature = "test-support")]
        let wire_loss = Arc::new(AtomicU64::new(0));
        // Keep the existing desktop's repair fast path. In a window group
        // simultaneous NACKs can otherwise release hundreds of repairs in one
        // burst. Meter the combined traffic just after the NACK responder.
        let (pacer_slot, burst_bytes) = if streams.len() > 1 {
            (Slot::Pacer, 16 * 1024)
        } else {
            (Slot::from(4500), BURST_BYTES)
        };
        let registry = registry.with(
            pacer_slot,
            PacerBuilder::new()
                .with_target_bitrate(BASE_PACING_BPS as f64)
                .with_burst_bits((burst_bytes * 8) as f64)
                .with_queue_limit(4096)
                .build(),
        );
        let registry = registry.with(
            Slot::from(500),
            WireObserver {
                streams: streams.iter().map(|s| WireTrack::new(s.ssrc, &s.frames)).collect(),
                read: VecDeque::new(),
                write: VecDeque::new(),
                #[cfg(feature = "test-support")]
                remaining: Arc::clone(&wire_loss),
            },
        );
        let registry = registry.with(
            Slot::from(14_000),
            MediaObserver {
                read: VecDeque::new(),
                write: VecDeque::new(),
                streams,
                state: Arc::clone(&state),
            },
        );
        let connection: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_media_engine(media_engine)
                .with_interceptor_registry(registry)
                .with_handler(Arc::new(Handler(Arc::clone(&state))))
                .with_setting_engine(media_settings())
                .with_data_channel_send_buffer_limit(CURSOR_BUFFER_LIMIT)
                // One kernel-selected route to the authenticated peer; never expand
                // wildcard binds across unrelated VPN or virtual interfaces.
                .with_udp_addrs(vec![bind])
                .build()
                .await?,
        );

        Ok(Self {
            connection,
            state,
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
        // Applying the answer may publish Connected before it returns.
        self.state
            .cursor_advertised
            .store(sdp.lines().any(|line| line == CURSOR_SDP_HINT), Ordering::Release);
        self.connection.set_remote_description(answer).await?;
        tracing::info!(candidates = ?candidate_summary(&sdp), "window video answer applied");
        signaling.answer = Some(sdp);
        Ok(())
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        self.state.stop();
        let connection = Arc::clone(&self.connection);
        self.runtime.spawn(async move {
            let _ = connection.close().await;
        });
    }
}

fn media_settings() -> SettingEngine {
    // The browser receives our concrete, routed host candidate and initiates
    // authenticated checks. Learn its actual source as a peer-reflexive candidate
    // rather than trusting this dependency's incomplete A/AAAA mDNS resolver.
    //
    // Checks usually end after 1.4 s, but the receiver's system can keep it off
    // the network for longer than that. Go on for as long as a session waits
    // for its connection. The receiver answers a late check even if its own
    // have run out.
    let checks = CONNECT_TIMEOUT.as_millis() / CHECK_INTERVAL.as_millis();
    SettingEngineBuilder::new()
        .with_multicast_dns_mode(MulticastDnsMode::Disabled)
        .with_ice_connection_attempts(Some(CHECK_INTERVAL), Some(checks as u16))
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
        self.transport.state.stop();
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

/// Count actual media and repairs after the NACK responder. Tests can
/// simulate wire loss here without deleting the cached originals.
struct WireObserver {
    streams: Vec<WireTrack>,
    read: VecDeque<TaggedPacket>,
    write: VecDeque<TaggedPacket>,
    #[cfg(feature = "test-support")]
    remaining: Arc<AtomicU64>,
}

struct WireTrack {
    ssrc: u32,
    frames: Arc<FrameQueue>,
    /// The last packet and when it left, until a report has it. A still window sends nothing later
    /// that could show its viewer a loss, so this one leaves again and again. Once it is there, the
    /// viewer asks for what is missing before it.
    last: Option<(Instant, u64, rtc::rtp::Packet)>,
}

impl WireTrack {
    fn new(ssrc: u32, frames: &Arc<FrameQueue>) -> Self {
        let (frames, last) = (Arc::clone(frames), None);
        Self { ssrc, frames, last }
    }

    fn reported(&mut self, report: &ReceiverReport) {
        let Some((.., rtp)) = &self.last else { return };
        // The upper half of the number counts how often the lower one has begun again.
        let here = |sequence: u32| sequence as u16 == rtp.header.sequence_number;
        let mut blocks = report.reports.iter();
        if blocks.any(|block| block.ssrc == self.ssrc && here(block.last_sequence_number)) {
            self.last = None;
        }
    }
}

impl Protocol<TaggedPacket, TaggedPacket, ()> for WireObserver {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = rtc::shared::error::Error;
    type Time = Instant;

    fn handle_read(&mut self, mut packet: TaggedPacket) -> std::result::Result<(), Self::Error> {
        // rtc's pacer accepts a local ceiling change on the read leg. Attach
        // it once, before slot 4500. This attribute never goes on the wire.
        let bps = self
            .streams
            .iter()
            .map(|track| track.frames.pacing_update.swap(0, Ordering::AcqRel))
            .max()
            .unwrap_or_default();
        if bps != 0 {
            packet.message.add(Attribute::TargetBitrateChanged {
                bits_per_second: bps as f64,
            });
        }
        // Every report counts, but only a request for a keyframe gets as far as the track.
        if let Packet::Rtcp(packets) = &packet.message.packet {
            for track in &mut self.streams {
                let sent = track.frames.packets.load(Ordering::Relaxed);
                track.frames.reported.store(sent, Ordering::Relaxed);
                let reports = packets
                    .iter()
                    .filter_map(|packet| packet.as_any().downcast_ref::<ReceiverReport>());
                reports.for_each(|report| track.reported(report));
            }
        }
        self.read.push_back(packet);
        Ok(())
    }

    fn poll_read(&mut self) -> Option<Self::Rout> {
        self.read.pop_front()
    }

    fn handle_write(&mut self, packet: TaggedPacket) -> std::result::Result<(), Self::Error> {
        if let Packet::Rtp(rtp) = &packet.message.packet
            && let Some(track) = self.streams.iter_mut().find(|track| track.ssrc == rtp.header.ssrc)
        {
            let index = track.frames.packets.fetch_add(1, Ordering::Relaxed);
            if packet.message.has(&Attribute::Retransmission) {
                track.frames.repairs.fetch_add(1, Ordering::Relaxed);
            } else {
                track.last = Some((packet.now, index, rtp.clone()));
            }
            #[cfg(feature = "test-support")]
            if lost(&self.remaining) {
                return Ok(());
            }
        }
        self.write.push_back(packet);
        Ok(())
    }

    fn poll_write(&mut self) -> Option<Self::Wout> {
        self.write.pop_front()
    }

    fn handle_timeout(&mut self, now: Instant) -> std::result::Result<(), Self::Error> {
        for track in &mut self.streams {
            let Some((left, index, packet)) = &mut track.last else {
                continue;
            };
            if now < *left + LAST_PACKET_RETRY {
                continue;
            }
            if !track.frames.can_repeat(*index) {
                track.last = None;
                continue;
            }
            *left = now;
            #[cfg(feature = "test-support")]
            if lost(&self.remaining) {
                continue;
            }
            self.write.push_back(TaggedPacket {
                now,
                transport: Default::default(),
                message: Packet::Rtp(packet.clone()).into(),
            });
        }
        Ok(())
    }

    fn poll_timeout(&mut self) -> Option<Instant> {
        let last = self.streams.iter().filter_map(|track| track.last.as_ref());
        last.map(|(left, ..)| *left + LAST_PACKET_RETRY).min()
    }
}

#[cfg(feature = "test-support")]
fn lost(remaining: &AtomicU64) -> bool {
    remaining
        .try_update(Ordering::AcqRel, Ordering::Acquire, |left| left.checked_sub(1))
        .is_ok()
}

impl Interceptor for WireObserver {
    fn bind_local_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_local_stream(&mut self, _info: &StreamInfo) {}
    fn bind_remote_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, _info: &StreamInfo) {}
}

type SampleCursor = Box<dyn FnMut(WindowGeometry) -> Option<CursorSample> + Send>;

struct CursorSource {
    owner: CursorOwner,
    rect: watch::Receiver<WindowGeometry>,
    sample: Option<SampleCursor>,
    #[cfg(feature = "test-support")]
    fixture: bool,
}

impl CursorSource {
    async fn sample(&mut self, geometry: WindowGeometry) -> Option<CursorSample> {
        if self.owner.withheld() {
            return Some(CursorSample::Hidden);
        }
        let mut sampler = self.sample.take()?;
        let (sampler, sample) = tokio::task::spawn_blocking(move || {
            let sample = sampler(geometry);
            (sampler, sample)
        })
        .await
        .ok()?;
        self.sample = Some(sampler);
        // Ownership may have changed while the system was loading a bitmap.
        if self.owner.withheld() {
            Some(CursorSample::Hidden)
        } else {
            sample
        }
    }

    async fn set_embedded(&mut self, capture: &CaptureOwner, embedded: bool) -> Result<()> {
        #[cfg(feature = "test-support")]
        if self.fixture {
            return Ok(());
        }
        let session = lock(capture).clone().context("display capture is not running")?;
        tokio::task::spawn_blocking(move || session.set_embedded_cursor(embedded))
            .await
            .context("cursor configuration worker failed")?
    }
}

struct CursorLink {
    channel: Arc<dyn DataChannel>,
    source: CursorSource,
}

impl CursorLink {
    async fn prepare(mut self, state: &State, capture: &CaptureOwner) -> Option<Self> {
        if !state.cursor_advertised.load(Ordering::Acquire) {
            let _ = self.channel.close().await;
            return None;
        }
        let ready = tokio::select! {
            _ = state.closed() => false,
            result = tokio::time::timeout(CURSOR_STARTUP_GRACE, wait_for_cursor_ready(self.channel.as_ref())) => {
                result.unwrap_or(false)
            }
        };
        if ready {
            let geometry = *self.source.rect.borrow();
            if self.source.sample(geometry).await.is_some() {
                match self.source.set_embedded(capture, false).await {
                    Ok(()) => {
                        tracing::info!("window cursor is sent independently of video");
                        return Some(self);
                    }
                    Err(error) => tracing::warn!(%error, "could not enable independent window cursor"),
                }
            }
        }
        let _ = self.channel.close().await;
        None
    }

    async fn publish(mut self, state: &State, capture: &CaptureOwner, frames: &FrameQueue) {
        let mut ticker = tokio::time::interval(CURSOR_POLL_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut latest = CursorPublisher::default();
        let mut embedded = false;
        let mut settled = Instant::now();
        loop {
            tokio::select! {
                _ = state.closed() => return,
                event = self.channel.poll() => match event {
                    Some(DataChannelEvent::OnMessage(message)) if !message.is_string => {
                        match CursorMessage::decode(&message.data) {
                            Some(CursorMessage::ImageAck { id }) => latest.acknowledge_image(id),
                            Some(CursorMessage::PlaybackPressure { sequence, overloaded }) => {
                                lock(&frames.cadence).feedback(sequence, overloaded, Instant::now());
                            }
                            _ => {}
                        }
                    }
                    Some(DataChannelEvent::OnClosing | DataChannelEvent::OnClose) | None => break,
                    _ => {}
                },
                _ = ticker.tick() => {
                    let geometry = *self.source.rect.borrow_and_update();
                    let sent = if embedded {
                        latest.hide(self.channel.as_ref(), geometry.revision).await
                    } else {
                        let Some(sample) = self.source.sample(geometry).await else { break };
                        latest.send(self.channel.as_ref(), geometry.revision, sample).await
                    };
                    let Ok(through) = sent else { break };
                    if through != embedded {
                        settled = Instant::now();
                    } else if settled.elapsed() >= BACKLOG_TIMEOUT {
                        // Nothing got through for a whole second, or everything did again.
                        embedded = !embedded;
                        settled = Instant::now();
                        if !self.embed(embedded, capture, frames).await {
                            break;
                        }
                    }
                }
            }
        }
        let _ = send_cursor(self.channel.as_ref(), &CursorMessage::Disabled).await;
        let _ = self.channel.close().await;
        if !embedded && !state.closed.load(Ordering::Acquire) {
            self.embed(true, capture, frames).await;
        }
    }

    /// Puts the cursor into the video or takes it out. False if that failed.
    async fn embed(&mut self, embedded: bool, capture: &CaptureOwner, frames: &FrameQueue) -> bool {
        if let Err(error) = self.source.set_embedded(capture, embedded).await {
            tracing::warn!(%error, embedded, "could not move the window cursor");
            return false;
        }
        frames.recover();
        if embedded {
            tracing::info!("window cursor returned to video");
        } else {
            tracing::info!("window cursor is sent independently of video");
        }
        true
    }
}

async fn wait_for_cursor_ready(channel: &dyn DataChannel) -> bool {
    while let Some(event) = channel.poll().await {
        match event {
            DataChannelEvent::OnMessage(message)
                if !message.is_string && matches!(CursorMessage::decode(&message.data), Some(CursorMessage::Ready)) =>
            {
                return true;
            }
            DataChannelEvent::OnClosing | DataChannelEvent::OnClose => return false,
            _ => {}
        }
    }
    false
}

type CursorPoint = Option<(u32, u16, u16)>;

#[derive(Default)]
struct CursorPublisher {
    bitmap: Option<Arc<CursorBitmap>>,
    bitmap_id: u32,
    bitmap_sent: Option<Instant>,
    bitmap_acknowledged: bool,
    position: Option<(u64, CursorPoint, Instant)>,
    sequence: u32,
}

impl CursorPublisher {
    fn acknowledge_image(&mut self, id: u32) {
        if self.bitmap_id == id {
            self.bitmap_acknowledged = true;
        }
    }

    /// False means the last unsent update can be replaced by the next sample.
    async fn send(&mut self, channel: &dyn DataChannel, revision: u64, sample: CursorSample) -> Result<bool> {
        if channel.outstanding_bytes().await? >= CURSOR_MOTION_BUFFER_LIMIT {
            return Ok(false);
        }
        let now = Instant::now();
        let point = match sample {
            CursorSample::Hidden => None,
            CursorSample::Visible { x, y, bitmap } => {
                if self.bitmap.as_ref().is_none_or(|old| !Arc::ptr_eq(old, &bitmap)) {
                    self.bitmap = Some(Arc::clone(&bitmap));
                    self.bitmap_id = self.bitmap_id.wrapping_add(1).max(1);
                    self.bitmap_sent = None;
                    self.bitmap_acknowledged = false;
                }
                if !self.bitmap_acknowledged
                    && self
                        .bitmap_sent
                        .is_none_or(|sent| now.duration_since(sent) >= CURSOR_IMAGE_RETRY)
                {
                    let image = CursorMessage::Image {
                        id: self.bitmap_id,
                        bitmap: (*bitmap).clone(),
                    };
                    if !send_cursor(channel, &image).await? {
                        return Ok(false);
                    }
                    self.bitmap_sent = Some(now);
                }
                Some((self.bitmap_id, x, y))
            }
        };
        if self.position.is_some_and(|(last_revision, last_point, sent)| {
            last_revision == revision && last_point == point && now.duration_since(sent) < CURSOR_POSITION_REFRESH
        }) {
            return Ok(true);
        }
        self.send_position(channel, revision, point).await
    }

    /// While the cursor is in the video: takes the viewer's own away and says whether the channel is
    /// free. What a stalled network has lost blocks it for many seconds more, unless the receiver
    /// confirms something newer. So a message is tried now and then all the same.
    async fn hide(&mut self, channel: &dyn DataChannel, revision: u64) -> Result<bool> {
        let free = channel.outstanding_bytes().await? < CURSOR_MOTION_BUFFER_LIMIT;
        if self
            .position
            .is_none_or(|(.., sent)| sent.elapsed() >= CURSOR_POSITION_REFRESH)
        {
            self.send_position(channel, revision, None).await?;
        }
        Ok(free)
    }

    async fn send_position(&mut self, channel: &dyn DataChannel, revision: u64, point: CursorPoint) -> Result<bool> {
        let sequence = self.sequence.wrapping_add(1);
        let message = CursorMessage::Position {
            sequence,
            revision,
            point,
        };
        if !send_cursor(channel, &message).await? {
            return Ok(false);
        }
        self.sequence = sequence;
        self.position = Some((revision, point, Instant::now()));
        Ok(true)
    }
}

async fn send_cursor(channel: &dyn DataChannel, message: &CursorMessage) -> Result<bool> {
    let payload = message.encode();
    match channel.try_send(payload.as_slice().into()).await {
        Ok(()) => Ok(true),
        Err(webrtc::error::Error::ErrSendBufferFull) => Ok(false),
        Err(error) => Err(error.into()),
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
    playout_delay_id: Arc<AtomicU8>,
    cursor: Option<CursorLink>,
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
        cursor,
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
    match wait_connected(&state, CONNECT_TIMEOUT).await {
        Ok(true) => {
            let cursor = match cursor {
                Some(cursor) => cursor.prepare(&state, &capture).await,
                None => None,
            };
            let video = async {
                if let Err(error) = send_frames(media).await {
                    state.fail(error.to_string());
                }
            };
            let cursor = async {
                if let Some(cursor) = cursor {
                    cursor.publish(&state, &capture, &frames).await;
                }
            };
            tokio::join!(video, cursor);
        }
        Ok(false) => {}
        Err(error) => state.fail(error.to_string()),
    }
    log_selected_pair_summary(connection.as_ref()).await;
    frames.close();
    stop_capture(&capture).await;
    let _ = connection.close().await;
}

async fn wait_connected(state: &State, limit: Duration) -> Result<bool> {
    let mut connection = state.connection.subscribe();
    tokio::time::timeout(limit, async {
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
    .context("window video connection timed out")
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

async fn negotiate_payload(state: &State, rtp_sender: &Arc<dyn RtpSender>, playout_delay_id: &AtomicU8) -> Result<u8> {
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

    Ok(codec.payload_type)
}

impl Media<'_> {
    async fn write_frame(&self, payload_type: u8, queued: QueuedFrame) -> Result<()> {
        let Self {
            state,
            track,
            ssrc,
            markers,
            frames,
            ..
        } = *self;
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
                frames.sent_bytes.fetch_add(sample.data.len() as u64, Ordering::Relaxed);
                if queued.idr {
                    frames.sent_keyframes.fetch_add(1, Ordering::Relaxed);
                }
            }
        }

        Ok(())
    }
}

async fn send_frames(media: Media<'_>) -> Result<()> {
    let Media {
        state,
        capture,
        frames,
        track,
        rtp_sender,
        playout_delay_id,
        ..
    } = media;
    let payload_type = negotiate_payload(state, rtp_sender, playout_delay_id).await?;
    log_negotiated_level(
        state.negotiated_level.load(Ordering::Relaxed),
        *lock(&state.size),
        lock(&frames.cadence).target,
    );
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
        if frames.unreported() >= UNREPORTED_PACKETS {
            // A report wakes nobody. The first picture after it must stand for itself.
            tokio::select! {
                _ = state.closed() => return Ok(()),
                _ = tokio::time::sleep(Duration::from_millis(100)) => frames.recover(),
            }
            continue;
        }
        if frames.take_keyframe_request()
            && let Some(capture) = lock(capture).as_ref()
        {
            capture.request_keyframe();
        }
        if let Some(queued) = frames.pop() {
            media.write_frame(payload_type, queued).await?;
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
            frames.on_keyframe_request();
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
/// plainly instead of treating the declaration as proof of smooth playback.
fn log_negotiated_level(negotiated: u8, (width, height): (u32, u32), fps: u32) {
    let required = h264_level_for(width, height, fps);
    tracing::info!(
        negotiated_level = %level_text(negotiated.into()),
        required_level = %level_text(required.into()),
        width,
        height,
        fps,
        "window video H.264 negotiated"
    );
    if required == 0 || negotiated < required {
        tracing::warn!(
            negotiated_level = %level_text(negotiated.into()),
            required_level = %level_text(required.into()),
            width,
            height,
            fps,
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
    phone_pictures: std::sync::OnceLock<Mutex<phone::Pictures>>,
    cadence: Mutex<FrameRate>,
    pacing_update: AtomicU64,
    changed: Arc<Notify>,
    /// Encoded frames queued for sending.
    queued: AtomicU64,
    /// Encoded frames never sent: superseded while waiting for a keyframe, or
    /// flushed for recovery, overflow or a restart.
    skipped: AtomicU64,
    /// Frames handed to the peer connection.
    sent: AtomicU64,
    sent_bytes: AtomicU64,
    packets: AtomicU64,
    /// `packets` when the receiver was last heard.
    reported: AtomicU64,
    repairs: AtomicU64,
    sent_keyframes: AtomicU64,
    overflows: AtomicU64,
    keyframe_requests: AtomicU64,
    skipped_waiting: AtomicU64,
}

#[derive(Default)]
struct Frames {
    frames: VecDeque<QueuedFrame>,
    chain: Chain,
    /// First wire packet index after the last reset. A replacement IDR can make the queue
    /// ready before it reaches the wire, especially when a slot changes hands.
    retry_from: u64,
    closed: bool,
    skipped_duration: Duration,
}

struct QueuedFrame {
    frame: EncodedFrame,
    skipped_duration: Duration,
    idr: bool,
}

#[derive(Default, PartialEq, Eq)]
enum Chain {
    #[default]
    NeedIdr,
    Requested(Instant),
    Ready,
}

impl Frames {
    /// Keep the RTP clock continuous when unsent pictures are abandoned.
    fn discard(&mut self, count: usize) {
        for old in self.frames.drain(..count) {
            self.skipped_duration = self
                .skipped_duration
                .saturating_add(old.frame.duration)
                .saturating_add(old.skipped_duration);
        }
        if let Some(first) = self.frames.front_mut() {
            first.skipped_duration = first.skipped_duration.saturating_add(self.skipped_duration);
            self.skipped_duration = Duration::ZERO;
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
            self.overflows.fetch_add(1, Ordering::Relaxed);
            // Keep the newest decodable suffix if a recovery IDR arrived
            // during the stall. Never drop a P-frame and send its dependants.
            let drop_count = if idr {
                FRAME_QUEUE_LIMIT
            } else {
                state
                    .frames
                    .iter()
                    .rposition(|queued| queued.idr)
                    .filter(|index| *index > 0)
                    .unwrap_or(FRAME_QUEUE_LIMIT)
            };
            if drop_count == FRAME_QUEUE_LIMIT {
                self.invalidate(&mut state);
            } else {
                self.skipped.fetch_add(drop_count as u64, Ordering::Relaxed);
                state.discard(drop_count);
            }
        }
        if state.chain != Chain::Ready && !idr {
            self.skipped.fetch_add(1, Ordering::Relaxed);
            self.skipped_waiting.fetch_add(1, Ordering::Relaxed);
            state.skipped_duration = state.skipped_duration.saturating_add(frame.duration);
        } else {
            self.queued.fetch_add(1, Ordering::Relaxed);
            state.chain = Chain::Ready;
            let skipped_duration = state.skipped_duration;
            state.skipped_duration = Duration::ZERO;
            state.frames.push_back(QueuedFrame {
                frame,
                skipped_duration,
                idr,
            });
        }
        drop(state);
        self.changed.notify_one();
        Ok(())
    }

    fn pop(&self) -> Option<QueuedFrame> {
        lock(&self.state).frames.pop_front()
    }

    fn can_repeat(&self, index: u64) -> bool {
        let state = lock(&self.state);
        index >= state.retry_from && state.chain == Chain::Ready && !state.closed
    }

    /// How many packets have left since the receiver was last heard.
    fn unreported(&self) -> u64 {
        let sent = self.packets.load(Ordering::Relaxed);
        sent.saturating_sub(self.reported.load(Ordering::Relaxed))
    }

    fn take_keyframe_request(&self) -> bool {
        let mut state = lock(&self.state);
        match state.chain {
            Chain::Ready => return false,
            Chain::Requested(at) if at.elapsed() < IDR_RETRY => return false,
            _ => {}
        }
        state.chain = Chain::Requested(Instant::now());
        true
    }

    fn on_keyframe_request(&self) {
        self.keyframe_requests.fetch_add(1, Ordering::Relaxed);
        let mut state = lock(&self.state);
        // PLI/FIR can race a local recovery. An unsent IDR already satisfies
        // the request; keep it and the intact chain that follows.
        if let Some(index) = state.frames.iter().rposition(|queued| queued.idr) {
            self.skipped.fetch_add(index as u64, Ordering::Relaxed);
            state.discard(index);
        } else if state.chain == Chain::Ready {
            self.invalidate(&mut state);
        }
    }

    fn invalidate(&self, state: &mut Frames) {
        let count = state.frames.len();
        self.skipped.fetch_add(count as u64, Ordering::Relaxed);
        state.discard(count);
        state.retry_from = self.packets.load(Ordering::Relaxed);
        state.chain = Chain::NeedIdr;
    }

    fn recover(&self) {
        let mut state = lock(&self.state);
        self.invalidate(&mut state);
        drop(state);
        self.changed.notify_one();
    }

    fn restart(&self) {
        let mut state = lock(&self.state);
        self.invalidate(&mut state);
        state.skipped_duration = Duration::ZERO;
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
    /// Encoded frames skipped while waiting for a decodable reference.
    pub skipped_waiting: u64,
    /// Full send queues, including ones recovered from an IDR already queued.
    pub overflows: u64,
    /// RTCP PLI/FIR events, including duplicates.
    pub keyframe_requests: u64,
    pub sent: u64,
    pub sent_keyframes: u64,
    /// Encoded bytes accepted by WebRTC, before packetization and retransmission.
    pub sent_bytes: u64,
    pub packets: u64,
    pub repairs: u64,
    /// The receiver's declared H.264 `level_idc`, 0 until negotiated.
    pub negotiated_level: u8,
}

fn counters(state: &State, capture: &CaptureOwner, frames: &FrameQueue) -> VideoCounters {
    VideoCounters {
        capture: lock(capture)
            .as_deref()
            .map(CaptureSession::counters)
            .unwrap_or_default(),
        queued: frames.queued.load(Ordering::Relaxed),
        skipped: frames.skipped.load(Ordering::Relaxed),
        skipped_waiting: frames.skipped_waiting.load(Ordering::Relaxed),
        overflows: frames.overflows.load(Ordering::Relaxed),
        keyframe_requests: frames.keyframe_requests.load(Ordering::Relaxed),
        sent: frames.sent.load(Ordering::Relaxed),
        sent_keyframes: frames.sent_keyframes.load(Ordering::Relaxed),
        sent_bytes: frames.sent_bytes.load(Ordering::Relaxed),
        packets: frames.packets.load(Ordering::Relaxed),
        repairs: frames.repairs.load(Ordering::Relaxed),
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

/// Allow a shorter delivery budget at high refresh without enlarging the
/// instantaneous UDP burst. The encoder still governs the average bitrate.
fn pacing_bps(fps: u32) -> u64 {
    BASE_PACING_BPS * u64::from(fps.max(DEFAULT_FRAME_RATE)) / u64::from(DEFAULT_FRAME_RATE)
}

const RATE_STEPS: &[u32] = &[60, 75, 90, 120, 144, 165, 200, 240];
const PLAYBACK_EXPIRY: Duration = Duration::from_secs(5);

struct FrameRate {
    requested: u32,
    target: u32,
    stressed: u8,
    stable: u8,
    playback: Option<(u32, Instant)>,
    overloaded_reports: u8,
}

impl Default for FrameRate {
    fn default() -> Self {
        Self {
            requested: DEFAULT_FRAME_RATE,
            target: DEFAULT_FRAME_RATE,
            stressed: 0,
            stable: 0,
            playback: None,
            overloaded_reports: 0,
        }
    }
}

impl FrameRate {
    fn reset(&mut self, fps: u32) {
        self.requested = fps;
        self.target = fps;
        self.stressed = 0;
        self.stable = 0;
        self.overloaded_reports = 0;
    }

    fn feedback(&mut self, sequence: u32, overloaded: bool, now: Instant) {
        if let Some((last, at)) = self.playback {
            if !crate::cursor::newer(sequence, last) {
                return;
            }
            if sequence != last.wrapping_add(1) || now.duration_since(at) > PLAYBACK_EXPIRY {
                self.overloaded_reports = 0;
            }
        }
        self.playback = Some((sequence, now));
        self.overloaded_reports = if overloaded {
            self.overloaded_reports.saturating_add(1)
        } else {
            0
        };
    }

    /// A moving desktop supplies many more pictures than the encoder may
    /// admit. Only count *failed capacity*, never a low update rate by itself.
    fn observe(
        &mut self,
        a: VideoCounters,
        b: VideoCounters,
        now: Instant,
        interval: Duration,
    ) -> Option<(u32, &'static str)> {
        if self.requested <= DEFAULT_FRAME_RATE {
            return None;
        }
        if self
            .playback
            .is_some_and(|(_, at)| now.saturating_duration_since(at) > PLAYBACK_EXPIRY)
        {
            self.overloaded_reports = 0;
        }
        let pictures = b.capture.screen_frames.saturating_sub(a.capture.screen_frames);
        let busy = b.capture.encoder_busy.saturating_sub(a.capture.encoder_busy);
        let drops = b.capture.encoder_dropped.saturating_sub(a.capture.encoder_dropped);
        let encoded = b.capture.encoded.saturating_sub(a.capture.encoded);
        let repeats = b.capture.repeated.saturating_sub(a.capture.repeated);
        let expected = (interval.as_secs_f64() * self.target as f64).round() as u64;
        let demand = pictures.min(expected);
        // There can be two frames in flight. A long callback alone does not
        // mean the encoder fell behind; require lost throughput as well.
        let behind = encoded.saturating_sub(repeats) * 10 < demand * 9;
        let slow = mean_encode_us(a, b) * u64::from(self.target) > 1_000_000;
        let encoder = drops >= 2 || (behind && (busy * 20 >= demand.max(1) || slow));
        let packets = b.packets.saturating_sub(a.packets);
        let repairs = b.repairs.saturating_sub(a.repairs);
        let network = b.overflows > a.overflows
            || b.keyframe_requests > a.keyframe_requests
            || (repairs >= 10 && repairs * 100 >= packets);
        let active = demand >= 12;
        let reason = if active && self.overloaded_reports >= 2 {
            Some("viewer")
        } else if active && encoder {
            Some("encoder")
        } else if active && network {
            Some("network")
        } else {
            None
        };
        if let Some(reason) = reason {
            self.stable = 0;
            self.stressed += 1;
            // Viewer reports each already represent two seconds. Count two
            // different reports, not a single report sampled twice.
            if self.stressed < 2 && reason != "viewer" {
                return None;
            }
            self.stressed = 0;
            self.overloaded_reports = 0;
            let lower = RATE_STEPS.iter().rev().copied().find(|&fps| fps < self.target)?;
            return Some((lower, reason));
        }
        self.stressed = 0;
        if self.target == self.requested || self.overloaded_reports > 0 {
            self.stable = 0;
            return None;
        }
        // A quiet desktop is a good opportunity to restore headroom. There
        // is no need to generate repeated frames to demonstrate capacity.
        self.stable += 1;
        if self.stable < 8 {
            return None;
        }
        self.stable = 0;
        let next = RATE_STEPS.iter().copied().find(|&fps| fps > self.target)?;
        Some((next.min(self.requested), "recovery"))
    }
}

fn mean_encode_us(a: VideoCounters, b: VideoCounters) -> u64 {
    b.capture
        .encode_time_us
        .saturating_sub(a.capture.encode_time_us)
        .checked_div(b.capture.encoded.saturating_sub(a.capture.encoded))
        .unwrap_or_default()
}

/// Change compression only on sustained recovery pressure. A resize IDR,
/// a single lost packet and an idle desktop are not bandwidth estimates.
struct VideoBudget {
    percent: u32,
    pressure: u32,
    stable: u32,
}

impl VideoBudget {
    fn new() -> Self {
        Self {
            percent: 100,
            pressure: 0,
            stable: 0,
        }
    }

    fn observe(&mut self, a: VideoCounters, b: VideoCounters) -> Option<u32> {
        let packets = b.packets.saturating_sub(a.packets);
        let repairs = b.repairs.saturating_sub(a.repairs);
        let requests = b.keyframe_requests.saturating_sub(a.keyframe_requests);
        let overflow = b.overflows.saturating_sub(a.overflows);
        let active = packets >= 100;
        let stress = requests > 0 || overflow > 0 || (repairs >= 10 && repairs * 100 >= packets);
        let old = self.percent;
        if active && stress {
            self.stable = 0;
            self.pressure += if requests >= 2 || overflow >= 2 { 2 } else { 1 };
            if self.pressure >= 2 {
                self.percent = (self.percent * 4 / 5).max(50);
                self.pressure = 0;
            }
        } else {
            self.pressure = self.pressure.saturating_sub(1);
            if self.percent < 100 && !stress {
                self.stable += 1;
                if self.stable >= 6 {
                    self.percent = (self.percent + 10).min(100);
                    self.stable = 0;
                }
            } else {
                self.stable = 0;
            }
        }
        (old != self.percent).then_some(self.percent)
    }
}

/// Keep the ten-second summary. During motion expose individual seconds so
/// a burst of stalls is not hidden by an unrelated period of inactivity.
async fn report_rates(state: Arc<State>, capture: CaptureOwner, frames: Arc<FrameQueue>) {
    let mut previous = (Instant::now(), counters(&state, &capture, &frames));
    let mut recent = previous;
    let mut budget = VideoBudget::new();
    let mut geometry = None;
    loop {
        tokio::select! {
            _ = state.closed() => return,
            _ = tokio::time::sleep(FEEDBACK_WINDOW) => {}
        }
        let current = (Instant::now(), counters(&state, &capture, &frames));
        let (width, height) = *lock(&state.size);
        let (last, b) = (recent.1, current.1);
        let interval = current.0.duration_since(recent.0);
        recent = current;
        let changed = geometry.replace((width, height)) != Some((width, height));
        if changed {
            budget.pressure = 0;
            budget.stable = 0;
        } else if let Some(percent) = budget.observe(last, b)
            && let Some(session) = lock(&capture).as_ref()
        {
            if let Err(error) = session.set_bitrate_percent(percent) {
                tracing::warn!(%error, percent, "could not schedule display bitrate change");
            } else {
                tracing::info!(percent, width, height, "adjusting display bitrate");
            }
        }
        let (requested_fps, target_fps, reason) = {
            let mut cadence = lock(&frames.cadence);
            let mut reason = "steady";
            let actual = b.capture.target_fps;
            if changed || actual != last.capture.target_fps || actual != u64::from(cadence.target) {
                // The preceding second can contain two modes and a new IDR.
                cadence.stressed = 0;
                cadence.stable = 0;
                cadence.overloaded_reports = 0;
                reason = "configuring";
            } else if let Some((next, why)) = cadence.observe(last, b, current.0, interval)
                && let Some(session) = lock(&capture).as_ref()
            {
                if let Err(error) = session.set_frame_rate(next) {
                    tracing::warn!(%error, next, "could not schedule display rate change");
                } else {
                    cadence.target = next;
                    frames.pacing_update.store(pacing_bps(next), Ordering::Release);
                    reason = why;
                }
            }
            (cadence.requested, cadence.target, reason)
        };
        let requests = b.keyframe_requests.saturating_sub(last.keyframe_requests);
        let repairs = b.repairs.saturating_sub(last.repairs);
        if requested_fps > DEFAULT_FRAME_RATE
            || b.capture.screen_frames.saturating_sub(last.capture.screen_frames) >= 25
            || requests > 0
            || repairs > 0
        {
            tracing::info!(
                requested_fps,
                target_fps,
                capture_target_fps = b.capture.target_fps,
                reason,
                mean_encode_us = mean_encode_us(last, b),
                encoder_busy = b.capture.encoder_busy.saturating_sub(last.capture.encoder_busy),
                encoder_dropped = b.capture.encoder_dropped.saturating_sub(last.capture.encoder_dropped),
                queue_overflows = b.overflows.saturating_sub(last.overflows),
                screen_fps = %format!("{:.1}",rate(last.capture.screen_frames,b.capture.screen_frames,interval)),
                sent_fps = %format!("{:.1}",rate(last.sent,b.sent,interval)),
                idle_repeats = b.capture.repeated.saturating_sub(last.capture.repeated),
                skipped = b.skipped.saturating_sub(last.skipped),
                target_bps = b.capture.target_bps,
                packets = b.packets.saturating_sub(last.packets),
                repairs, requests, "window video motion"
            );
        }
        let elapsed = current.0.duration_since(previous.0);
        if elapsed < RATE_WINDOW {
            continue;
        }
        let a = previous.1;
        tracing::info!(
            window_ms = elapsed.as_millis() as u64,
            width,
            height,
            requested_fps,
            target_fps,
            capture_target_fps = b.capture.target_fps,
            mean_encode_us = mean_encode_us(a, b),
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
            target_bps = b.capture.target_bps,
            packets = b.packets.saturating_sub(a.packets),
            repairs = b.repairs.saturating_sub(a.repairs),
            sent_mbit_per_s = %format!("{:.2}", rate(a.sent_bytes, b.sent_bytes, elapsed) * 8.0 / 1e6),
            screen_frames = b.capture.screen_frames.saturating_sub(a.capture.screen_frames),
            idle_repeats = b.capture.repeated.saturating_sub(a.capture.repeated),
            encoded = b.capture.encoded.saturating_sub(a.capture.encoded),
            sent = b.sent.saturating_sub(a.sent),
            skipped = b.skipped.saturating_sub(a.skipped),
            skipped_waiting = b.skipped_waiting.saturating_sub(a.skipped_waiting),
            queue_overflows = b.overflows.saturating_sub(a.overflows),
            keyframe_requests = b.keyframe_requests.saturating_sub(a.keyframe_requests),
            sent_keyframes = b.sent_keyframes.saturating_sub(a.sent_keyframes),
            encoder_dropped = b.capture.encoder_dropped.saturating_sub(a.capture.encoder_dropped),
            encoder_busy = b.capture.encoder_busy.saturating_sub(a.capture.encoder_busy),
            sps_level = %level_text(b.capture.sps_level),
            required_level = %level_text(h264_level_for(width, height, target_fps).into()),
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
    streams: Vec<ObservedTrack>,
    state: Arc<State>,
}

struct ObservedTrack {
    ssrc: u32,
    frames: Arc<FrameQueue>,
    last_timestamp: Option<u32>,
    last_geometry: Option<WindowGeometry>,
    markers: Arc<FrameMarkers>,
    on_geometry: GeometryCallback,
    /// A shared connection can retire a failed video track on its own.
    on_track_error: Option<ErrorCallback>,
    /// The negotiated playout-delay extension ID, 0 while there is none.
    playout_delay_id: Arc<AtomicU8>,
}

impl ObservedTrack {
    fn new(ssrc: u32, frames: Arc<FrameQueue>, on_geometry: GeometryCallback) -> Self {
        Self {
            ssrc,
            frames,
            last_timestamp: None,
            last_geometry: None,
            markers: Arc::default(),
            on_geometry,
            on_track_error: None,
            playout_delay_id: Arc::default(),
        }
    }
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
        if !packet.message.has(&Attribute::Retransmission)
            && let Packet::Rtp(rtp) = &mut packet.message.packet
            && let Some(stream) = self.streams.iter_mut().find(|s| s.ssrc == rtp.header.ssrc)
        {
            let playout_delay_id = stream.playout_delay_id.load(Ordering::Acquire);
            if playout_delay_id != 0 {
                rtp.header
                    .set_extension(playout_delay_id, PLAYOUT_DELAY_NONE.to_vec().into())?;
            }
            if stream.last_timestamp != Some(rtp.header.timestamp) {
                let geometry = lock(&stream.markers.0).pop_front();
                let Some(geometry) = geometry else {
                    let error = "window video frame lost its presentation metadata";
                    if let Some(fail) = &stream.on_track_error {
                        fail(error.into());
                    } else {
                        self.state.fail(error);
                    }
                    return Ok(());
                };
                stream.last_timestamp = Some(rtp.header.timestamp);
                if let Some(pictures) = stream.frames.phone_pictures.get() {
                    lock(pictures).sent(rtp.header.timestamp, geometry.revision, packet.now);
                }
                if stream.last_geometry != Some(geometry) {
                    stream.last_geometry = Some(geometry);
                    let mut anchored = geometry;
                    anchored.rtp_timestamp = Some(rtp.header.timestamp);
                    (stream.on_geometry)(anchored);
                }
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
        assert_eq!(h264_level_for(2560, 1440, 144), 52);
        assert_eq!(h264_level_for(2560, 1440, 145), 0);
        assert_eq!(h264_level_for(1920, 1080, 240), 52);
        assert_eq!(h264_level_for(3840, 2160, 60), 52);
        assert_eq!(h264_level_for(4096, 2024, 60), 52);
        assert_eq!(h264_level_for(2024, 4096, 60), 52);
        assert_eq!(h264_level_for(7680, 4320, 60), 0);
        assert_eq!((level_text(42), level_text(0)), ("4.2".to_string(), "-".to_string()));
    }

    fn motion(pictures: u64, encoded: u64, busy: u64) -> VideoCounters {
        VideoCounters {
            capture: capture::CaptureCounters {
                screen_frames: pictures,
                encoded,
                encoder_busy: busy,
                // Two pipelined frames can sustain 120 fps even at 9 ms.
                encode_time_us: encoded * 9_000,
                ..Default::default()
            },
            packets: 2_000,
            ..Default::default()
        }
    }

    #[test]
    fn high_rate_pressure_requires_real_demand_and_persistent_loss() {
        let mut control = FrameRate::default();
        let now = Instant::now();
        let sample =
            |state: &mut FrameRate, current| state.observe(VideoCounters::default(), current, now, FEEDBACK_WINDOW);
        assert_eq!(pacing_bps(60), BASE_PACING_BPS);
        assert_eq!(pacing_bps(120), BASE_PACING_BPS * 2);
        assert_eq!(pacing_bps(240), BASE_PACING_BPS * 4);
        for fps in [30, 60] {
            control.reset(fps);
            for _ in 0..12 {
                assert_eq!(sample(&mut control, motion(60, 24, 30)), None);
            }
        }
        control.reset(120);
        for _ in 0..12 {
            assert_eq!(sample(&mut control, motion(120, 120, 0)), None);
            assert_eq!(sample(&mut control, motion(25, 25, 0)), None);
        }
        let slow = motion(120, 82, 34);
        assert_eq!(sample(&mut control, slow), None);
        assert_eq!(sample(&mut control, motion(120, 120, 0)), None);
        assert_eq!(sample(&mut control, slow), None);
        assert_eq!(sample(&mut control, slow), Some((90, "encoder")));
        control.target = 90;
        let loss = VideoCounters {
            repairs: 31,
            ..motion(90, 90, 0)
        };
        assert_eq!(sample(&mut control, loss), None);
        assert_eq!(sample(&mut control, loss), Some((75, "network")));
        control.target = 75;
        let idle = VideoCounters {
            keyframe_requests: 2,
            ..motion(1, 4, 0)
        };
        for _ in 0..7 {
            assert_eq!(sample(&mut control, idle), None);
        }
        assert_eq!(sample(&mut control, motion(8, 8, 0)), Some((90, "recovery")));
    }

    #[test]
    fn viewer_feedback_expires_rejects_replays_and_never_exceeds_the_request() {
        let mut control = FrameRate::default();
        control.reset(100);
        let now = Instant::now();
        let sample = |state: &mut FrameRate, at| {
            state.observe(VideoCounters::default(), motion(100, 100, 0), at, FEEDBACK_WINDOW)
        };
        control.feedback(u32::MAX, true, now);
        control.feedback(u32::MAX, true, now);
        control.feedback(u32::MAX - 1, true, now);
        assert_eq!(sample(&mut control, now), None);
        assert_eq!(sample(&mut control, now), None);
        control.feedback(0, true, now);
        assert_eq!(sample(&mut control, now), Some((90, "viewer")));
        control.target = 90;
        assert_eq!(sample(&mut control, now), None);
        control.feedback(1, true, now);
        control.feedback(3, true, now);
        assert_eq!(sample(&mut control, now), None);
        control.feedback(4, false, now);
        control.feedback(5, true, now);
        assert_eq!(sample(&mut control, now), None);
        let later = now + PLAYBACK_EXPIRY + Duration::from_secs(1);
        for _ in 0..7 {
            assert_eq!(sample(&mut control, later), None);
        }
        assert_eq!(sample(&mut control, later), Some((100, "recovery")));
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
    fn desktop_bitrate_tracks_sustained_recovery_and_returns_to_full_quality() {
        let mut budget = VideoBudget::new();
        let base = VideoCounters::default();
        let clean = VideoCounters {
            packets: 2500,
            repairs: 1,
            ..base
        };
        let damaged = VideoCounters {
            keyframe_requests: 1,
            ..clean
        };
        assert_eq!(budget.observe(base, damaged), None);
        assert_eq!(budget.observe(base, clean), None);
        assert_eq!(budget.observe(base, damaged), None);
        assert_eq!(budget.observe(base, damaged), Some(80));
        let loss = VideoCounters { repairs: 35, ..clean };
        assert_eq!(budget.observe(base, loss), None);
        assert_eq!(budget.observe(base, loss), Some(64));
        let burst = VideoCounters {
            keyframe_requests: 3,
            ..clean
        };
        assert_eq!(budget.observe(base, burst), Some(51));
        assert_eq!(budget.observe(base, burst), Some(50));
        assert_eq!(budget.observe(base, burst), None);
        for _ in 0..5 {
            assert_eq!(budget.observe(base, clean), None);
        }
        assert_eq!(budget.observe(base, clean), Some(60));
        for _ in 0..24 {
            budget.observe(base, clean);
        }
        assert_eq!(budget.percent, 100);
        // Negotiation with no media never cuts the initial picture budget.
        assert_eq!(budget.observe(base, VideoCounters { overflows: 3, ..base }), None);
    }

    fn cursor_geometry() -> WindowGeometry {
        WindowGeometry {
            revision: 1,
            rtp_timestamp: Some(90),
            rect: WindowRect {
                x: -1090.,
                y: -1440.,
                width: 2560.,
                height: 1440.,
            },
            width: 2560,
            height: 1440,
        }
    }

    fn visible_cursor() -> CursorSample {
        CursorSample::Visible {
            x: 10,
            y: 10,
            bitmap: Arc::new(CursorBitmap {
                width: 1,
                height: 1,
                hot_x: 0,
                hot_y: 0,
                bgra: Arc::from([0, 0, 0, 255]),
            }),
        }
    }

    #[tokio::test]
    async fn a_cursor_hidden_by_a_handoff_is_not_shown_to_the_viewer() {
        // The pointer is on another computer and the Mac cursor rests, hidden,
        // inside the extended display.
        static HANDED_OFF: AtomicBool = AtomicBool::new(true);
        let geometry = cursor_geometry();
        let (_, rect) = watch::channel(geometry);
        let mut source = CursorSource {
            owner: CursorOwner {
                owns_cursor_hide: || HANDED_OFF.load(Ordering::Acquire),
                viewer_pointer: Arc::default(),
            },
            rect,
            sample: Some(Box::new(|_| {
                assert!(
                    !HANDED_OFF.load(Ordering::Acquire),
                    "a resting cursor should not be sampled"
                );
                Some(visible_cursor())
            })),
            #[cfg(feature = "test-support")]
            fixture: true,
        };
        assert_eq!(source.sample(geometry).await, Some(CursorSample::Hidden));
        // The pointer came back to this Mac.
        HANDED_OFF.store(false, Ordering::Release);
        assert_eq!(source.sample(geometry).await, Some(visible_cursor()));
        // A handoff that begins while the bitmap loads still wins.
        source.sample = Some(Box::new(|_| {
            HANDED_OFF.store(true, Ordering::Release);
            Some(visible_cursor())
        }));
        assert_eq!(source.sample(geometry).await, Some(CursorSample::Hidden));
    }

    #[test]
    fn video_fallback_removes_the_cursor_when_the_viewer_takes_over() {
        let owner = CursorOwner {
            owns_cursor_hide: || false,
            viewer_pointer: Arc::default(),
        };
        let sample = || Some(visible_cursor());
        assert_eq!(owner.embedded(true, sample), sample());
        assert_eq!(owner.embedded(false, || panic!("independent cursor")), None);
        // Ownership can change while reading the system bitmap.
        assert_eq!(
            owner.embedded(true, || {
                owner.viewer_pointer.store(true, Ordering::Release);
                sample()
            }),
            None
        );
        assert_eq!(owner.embedded(true, || panic!("viewer owns cursor")), None);
        owner.viewer_pointer.store(false, Ordering::Release);
        assert_eq!(owner.embedded(true, sample), sample());
        assert_eq!(owner.embedded(true, || Some(CursorSample::Hidden)), None);
    }

    #[tokio::test]
    async fn viewer_pointer_suppresses_echo_until_the_mac_moves_again() {
        let geometry = cursor_geometry();
        let (_, rect) = watch::channel(geometry);
        let owner = Arc::new(AtomicBool::new(true));
        let sampler_owner = Arc::clone(&owner);
        let mut source = CursorSource {
            owner: CursorOwner {
                owns_cursor_hide: || false,
                viewer_pointer: Arc::clone(&owner),
            },
            rect,
            sample: Some(Box::new(move |_| {
                if sampler_owner.swap(false, Ordering::AcqRel) {
                    panic!("an echoed cursor should not be sampled");
                }
                Some(visible_cursor())
            })),
            #[cfg(feature = "test-support")]
            fixture: true,
        };
        for _ in 0..3 {
            assert_eq!(source.sample(geometry).await, Some(CursorSample::Hidden));
        }
        owner.store(false, Ordering::Release);
        assert!(matches!(
            source.sample(geometry).await,
            Some(CursorSample::Visible { .. })
        ));
        let concurrent = Arc::clone(&owner);
        source.sample = Some(Box::new(move |_| {
            concurrent.store(true, Ordering::Release);
            None
        }));
        assert_eq!(source.sample(geometry).await, Some(CursorSample::Hidden));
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

    async fn loopback_peer(settings: SettingEngine) -> Result<(Arc<dyn PeerConnection>, Arc<State>)> {
        let state = Arc::new(State {
            closed: AtomicBool::new(false),
            cursor_advertised: AtomicBool::new(false),
            connection: watch::channel(ConnectionState::Pending).0,
            interrupted_at: None,
            starts_over: AtomicBool::new(false),
            gathering: watch::channel(false).0,
            on_error: Arc::new(|_| {}),
            negotiated_level: AtomicU8::new(0),
            size: Mutex::new((0, 0)),
        });
        let connection: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_setting_engine(settings)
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

    fn wire(tracks: &[(u32, &Arc<FrameQueue>)]) -> WireObserver {
        WireObserver {
            streams: tracks
                .iter()
                .map(|(ssrc, frames)| WireTrack::new(*ssrc, frames))
                .collect(),
            read: VecDeque::new(),
            write: VecDeque::new(),
            #[cfg(feature = "test-support")]
            remaining: Arc::default(),
        }
    }

    fn tagged(now: Instant, packet: Packet) -> TaggedPacket {
        TaggedPacket {
            now,
            transport: Default::default(),
            message: packet.into(),
        }
    }

    #[test]
    fn a_report_counts_even_if_it_asks_for_nothing() {
        let frames = Arc::new(FrameQueue::default());
        frames.packets.store(UNREPORTED_PACKETS, Ordering::Relaxed);
        let mut wire = wire(&[(1, &frames)]);
        let report = Packet::Rtcp(vec![Box::new(ReceiverReport::default())]);
        wire.handle_read(tagged(Instant::now(), report)).unwrap();
        assert_eq!(frames.unreported(), 0);
    }

    #[test]
    fn a_last_packet_leaves_again_until_a_report_has_it() {
        let frames = [Arc::new(FrameQueue::default()), Arc::new(FrameQueue::default())];
        frames.iter().for_each(|frames| frames.push(frame(true)).unwrap());
        let mut wire = wire(&[(1, &frames[0]), (2, &frames[1])]);
        let began = Instant::now();
        let after = |ms| began + Duration::from_millis(ms);
        let report = |ssrc, last_sequence_number| {
            let block = rtc::rtcp::reception_report::ReceptionReport {
                ssrc,
                last_sequence_number,
                ..Default::default()
            };
            let reports = vec![block];
            Packet::Rtcp(vec![Box::new(ReceiverReport {
                reports,
                ..Default::default()
            })])
        };
        let written = |wire: &mut WireObserver| -> Vec<(u32, u16)> {
            std::iter::from_fn(|| wire.poll_write())
                .map(|packet| match packet.message.packet {
                    Packet::Rtp(rtp) => (rtp.header.ssrc, rtp.header.sequence_number),
                    other => panic!("{other:?}"),
                })
                .collect()
        };
        let leaves = |wire: &mut WireObserver, ms, ssrc, sequence| {
            let mut packet = rtc::rtp::Packet::default();
            (packet.header.ssrc, packet.header.sequence_number) = (ssrc, sequence);
            wire.handle_write(tagged(after(ms), Packet::Rtp(packet))).unwrap();
            assert_eq!(written(wire), [(ssrc, sequence)]);
        };
        assert_eq!(wire.poll_timeout(), None);
        leaves(&mut wire, 0, 1, 6);
        leaves(&mut wire, 10, 1, 7);
        leaves(&mut wire, 100, 2, 7);
        // Each stream has its own time, and an older packet or that of another stream is no answer.
        assert_eq!(wire.poll_timeout(), Some(after(1510)));
        wire.handle_timeout(after(1509)).unwrap();
        assert!(written(&mut wire).is_empty());
        wire.handle_read(tagged(after(1510), report(1, 6))).unwrap();
        wire.handle_timeout(after(1510)).unwrap();
        assert_eq!(written(&mut wire), [(1, 7)]);
        assert_eq!(wire.poll_timeout(), Some(after(1600)));
        wire.handle_timeout(after(3010)).unwrap();
        assert_eq!(written(&mut wire), [(1, 7), (2, 7)]);
        wire.handle_read(tagged(after(3020), report(1, 0x3_0007))).unwrap();
        wire.handle_timeout(after(4510)).unwrap();
        assert_eq!(written(&mut wire), [(2, 7)]);
        wire.handle_read(tagged(after(4520), report(2, 7))).unwrap();
        assert_eq!(wire.poll_timeout(), None);
        // Reopening a window or reusing its slot must not revive the old retry while
        // the next keyframe is queued. The new packet still gets its own retry.
        let mut ms = 5000;
        for (sequence, reset) in (8..).step_by(2).zip([FrameQueue::recover, FrameQueue::restart]) {
            leaves(&mut wire, ms, 1, sequence);
            reset(&frames[0]);
            frames[0].push(frame(true)).unwrap();
            wire.handle_timeout(after(ms + 1500)).unwrap();
            assert!(written(&mut wire).is_empty());
            assert_eq!(wire.poll_timeout(), None);
            leaves(&mut wire, ms + 1600, 1, sequence + 1);
            wire.handle_timeout(after(ms + 3100)).unwrap();
            assert_eq!(written(&mut wire), [(1, sequence + 1)]);
            ms += 3200;
        }
        // A hidden or ended window sends nothing, and an older picture is over once it is there again.
        let given_up: [fn(&FrameQueue); 3] = [FrameQueue::recover, FrameQueue::restart, FrameQueue::close];
        for (sequence, give_up) in (12..).zip(given_up) {
            leaves(&mut wire, ms, 1, sequence);
            give_up(&frames[0]);
            wire.handle_timeout(after(ms + 1500)).unwrap();
            assert!(written(&mut wire).is_empty());
            assert_eq!(wire.poll_timeout(), None);
            frames[0].push(frame(true)).unwrap();
            ms += 1600;
        }
    }

    #[tokio::test]
    async fn a_display_waits_while_the_library_still_looks_for_its_viewer() -> Result<()> {
        let (connection, state) = loopback_peer(media_settings()).await?;
        let handler = Handler(Arc::clone(&state));
        for (now, open) in [
            (RTCPeerConnectionState::Connected, true),
            (RTCPeerConnectionState::Disconnected, true),
            (RTCPeerConnectionState::Connected, true),
            (RTCPeerConnectionState::Disconnected, true),
            (RTCPeerConnectionState::Failed, false),
        ] {
            handler.on_connection_state_change(now).await;
            assert_eq!(state.check_open().is_ok(), open, "{now:?}");
        }
        let _ = connection.close().await;
        Ok(())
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
        let (offerer, offer_state) = loopback_peer(media_settings()).await?;
        let (answerer, answer_state) = loopback_peer(media_settings()).await?;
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

    /// As many checks as a peer sends with the library's own setting.
    const USUAL_CHECKS: u32 = 8;

    /// A source and a receiver that reach each other only through a relay.
    struct RelayedPeers {
        source: Arc<dyn PeerConnection>,
        source_state: Arc<State>,
        receiver: Arc<dyn PeerConnection>,
        receiver_state: Arc<State>,
        /// How many datagrams of the source the relay has dropped.
        dropped: watch::Receiver<u32>,
        relay: JoinHandle<()>,
        _channel: Arc<dyn DataChannel>,
    }

    impl RelayedPeers {
        /// The relay drops everything until it has dropped more than `limit`
        /// datagrams of the source, as if the receiver's system did not let it
        /// into the network before.
        async fn connect(limit: u32) -> Result<Self> {
            let (source, source_state) = loopback_peer(media_settings()).await?;
            // The receiver keeps the usual number of checks.
            let settings = SettingEngineBuilder::new()
                .with_multicast_dns_mode(MulticastDnsMode::Disabled)
                .build();
            let (receiver, receiver_state) = loopback_peer(settings).await?;
            // Each peer takes one of these sockets for the other peer.
            let as_receiver = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;
            let as_source = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;

            let channel = source.create_data_channel("route-test", None).await?;
            source.set_local_description(source.create_offer(None).await?).await?;
            let offer = gathered(source.as_ref(), &source_state).await?;
            let (offer, source_address) = redirected(&offer.sdp, as_source.local_addr()?)?;
            receiver
                .set_remote_description(RTCSessionDescription::offer(offer)?)
                .await?;
            receiver
                .set_local_description(receiver.create_answer(None).await?)
                .await?;
            let answer = gathered(receiver.as_ref(), &receiver_state).await?;
            let (answer, receiver_address) = redirected(&answer.sdp, as_receiver.local_addr()?)?;
            source
                .set_remote_description(RTCSessionDescription::answer(answer)?)
                .await?;

            let (count, dropped) = watch::channel(0);
            let relay = tokio::spawn(async move {
                let (mut from_source, mut from_receiver) = ([0; 2048], [0; 2048]);
                loop {
                    let open = *count.borrow() > limit;
                    tokio::select! {
                        Ok((size, _)) = as_receiver.recv_from(&mut from_source) => {
                            if open {
                                let _ = as_source.send_to(&from_source[..size], receiver_address).await;
                            } else {
                                count.send_modify(|dropped| *dropped += 1);
                            }
                        }
                        Ok((size, _)) = as_source.recv_from(&mut from_receiver) => {
                            if open {
                                let _ = as_receiver.send_to(&from_receiver[..size], source_address).await;
                            }
                        }
                        else => return,
                    }
                }
            });
            Ok(Self {
                source,
                source_state,
                receiver,
                receiver_state,
                dropped,
                relay,
                _channel: channel,
            })
        }

        async fn close(self) {
            let _ = self.source.close().await;
            let _ = self.receiver.close().await;
            self.relay.abort();
        }
    }

    /// Puts `address` in place of the one a description offers, and returns that one.
    fn redirected(sdp: &str, address: SocketAddr) -> Result<(String, SocketAddr)> {
        let (ip, port) = (address.ip().to_string(), address.port().to_string());
        let mut offered = None;
        let mut description = String::new();
        for line in sdp.lines() {
            let mut fields: Vec<&str> = line.split_whitespace().collect();
            if line.starts_with("a=candidate:") && fields.len() >= 8 {
                offered = Some(SocketAddr::new(fields[4].parse()?, fields[5].parse()?));
                fields[4] = &ip;
                fields[5] = &port;
                description.push_str(&fields.join(" "));
            } else {
                description.push_str(line);
            }
            description.push_str("\r\n");
        }
        Ok((description, offered.context("the test description has no candidate")?))
    }

    #[tokio::test]
    async fn a_receiver_that_reaches_the_network_late_still_connects() -> Result<()> {
        // The receiver's own checks have run out by then. A source with the
        // usual number of checks never sends the one that opens the relay.
        let peers = RelayedPeers::connect(USUAL_CHECKS).await?;
        let result = tokio::time::timeout(Duration::from_secs(15), async {
            tokio::try_join!(
                wait_connected(&peers.source_state),
                wait_connected(&peers.receiver_state)
            )
        })
        .await;
        peers.close().await;
        result.context("the source gave up before the receiver reached the network")??;
        Ok(())
    }

    #[tokio::test]
    async fn a_receiver_that_never_answers_ends_the_wait_in_time() -> Result<()> {
        let mut peers = RelayedPeers::connect(u32::MAX).await?;
        let further_check = tokio::time::timeout(
            Duration::from_secs(15),
            peers.dropped.wait_for(|dropped| *dropped > USUAL_CHECKS),
        )
        .await
        .map(|seen| seen.map(drop));
        let result = super::wait_connected(&peers.source_state, Duration::from_millis(100)).await;
        peers.close().await;
        further_check.context("the source gave up before its time")??;
        let error = result.expect_err("nothing answers the source");
        assert_eq!(error.to_string(), "window video connection timed out");
        Ok(())
    }

    pub(super) fn frame(idr: bool) -> EncodedFrame {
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
        assert!(queue.take_keyframe_request());
        queue.push(frame(true)).unwrap();
        for _ in 0..FRAME_QUEUE_LIMIT {
            queue.push(frame(false)).unwrap();
        }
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
        assert_eq!(
            recovered.skipped_duration,
            Duration::from_nanos(33_333_333) * (FRAME_QUEUE_LIMIT as u32 + 3)
        );
        assert_eq!(queue.overflows.load(Ordering::Relaxed), 1);
        assert_eq!(queue.skipped_waiting.load(Ordering::Relaxed), 3);
        assert!(!queue.take_keyframe_request());
    }

    #[test]
    fn feedback_keeps_a_queued_keyframe_and_its_dependants() {
        let queue = FrameQueue::default();
        queue.push(frame(true)).unwrap();
        queue.pop().unwrap();
        queue.push(frame(false)).unwrap();
        queue.push(frame(true)).unwrap();
        queue.push(frame(false)).unwrap();
        queue.on_keyframe_request();
        queue.on_keyframe_request();
        assert!(!queue.take_keyframe_request());
        assert_eq!(queue.keyframe_requests.load(Ordering::Relaxed), 2);
        assert_eq!(queue.skipped.load(Ordering::Relaxed), 1);
        let first = queue.pop().unwrap();
        assert!(first.idr);
        assert_eq!(first.skipped_duration, first.frame.duration);
        assert!(!queue.pop().unwrap().idr);
    }

    #[test]
    fn a_single_request_covers_in_flight_deltas_and_duplicate_feedback() {
        let queue = FrameQueue::default();
        queue.push(frame(true)).unwrap();
        queue.pop().unwrap();
        queue.push(frame(false)).unwrap();
        queue.on_keyframe_request();
        assert!(queue.take_keyframe_request());
        queue.push(frame(false)).unwrap();
        queue.on_keyframe_request();
        assert!(!queue.take_keyframe_request());
        assert!(queue.pop().is_none());
        lock(&queue.state).chain = Chain::Requested(Instant::now() - IDR_RETRY);
        assert!(queue.take_keyframe_request());
        queue.push(frame(true)).unwrap();
        assert!(queue.pop().unwrap().idr);
    }

    #[test]
    fn overflow_keeps_the_latest_unbroken_chain_without_another_request() {
        let queue = FrameQueue::default();
        for idr in [true, false, true, false] {
            queue.push(frame(idr)).unwrap();
        }
        assert_eq!(queue.overflows.load(Ordering::Relaxed), 1);
        assert_eq!(queue.skipped.load(Ordering::Relaxed), 2);
        assert!(!queue.take_keyframe_request());
        let first = queue.pop().unwrap();
        assert!(first.idr);
        assert_eq!(first.skipped_duration, first.frame.duration * 2);
        assert!(!queue.pop().unwrap().idr);
        assert!(queue.pop().is_none());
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
