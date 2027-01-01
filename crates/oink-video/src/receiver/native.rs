//! The WebRTC side of the receiver: answers the source's offer and turns the
//! video track's packets into frames.

mod windows;
use super::assembly::{Assembler, AssemblyCounters, Frame, Output, Packet};
use super::{CURSOR_SDP_HINT, WINDOW_READY_LABEL, WINDOW_READY_MESSAGE, h264};
use crate::cursor::{BACKLOG_TIMEOUT, CHANNEL_LABEL, CursorInbox, CursorMessage, CursorSample};
use anyhow::{Context, Result, anyhow, bail, ensure};
use oink_foundation::window_share::MAX_SDP_BYTES;
use rtc::ice::mdns::MulticastDnsMode;
use rtc::interceptor::Registry;
use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
use rtc::peer_connection::configuration::media_engine::{MIME_TYPE_H264, MediaEngine};
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::rtcp::transport_feedbacks::transport_layer_nack::{TransportLayerNack, nack_pairs_from_sequence_numbers};
use rtc::rtp_transceiver::rtp_sender::{RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RtpCodecKind};
use rtc::rtp_transceiver::{RTCRtpTransceiverDirection, RTCRtpTransceiverInit};
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCIceGatheringState, RTCPeerConnectionState,
    RTCSessionDescription, SettingEngineBuilder,
};
use windows::{Delivery, Target};
pub use windows::{WindowReceiver, WindowTrack};

const SIGNAL_TIMEOUT: Duration = Duration::from_secs(10);
/// Match rtc-interceptor's NACK send history. This H.264 track has no RTX
/// SSRC, so repairs use their original sequence numbers. A single desktop
/// frame can advance the default 64-packet SRTP window past a missing packet.
const SRTP_REPLAY_WINDOW: usize = 1024;
/// The source opens with a keyframe by itself; ask only if none has arrived by then.
const FIRST_KEYFRAME_GRACE: Duration = Duration::from_millis(500);
/// Ask again while no keyframe has arrived. Each request makes the source
/// encode a fresh one, so this stays well above one round trip plus one frame.
const KEYFRAME_RETRY: Duration = Duration::from_millis(250);
/// The sender's SSRC in feedback from a receiver that sends no media.
const FEEDBACK_SSRC: u32 = 1;
const CURSOR_READY_RETRY: Duration = Duration::from_millis(35);

/// One complete frame, in decoding order after the previous one.
#[derive(Clone, Debug)]
pub struct ReceivedFrame {
    /// An Annex-B access unit; a keyframe carries its parameter sets.
    pub data: Vec<u8>,
    pub rtp_timestamp: u32,
    pub keyframe: bool,
    /// Picture size declared by the stream's latest keyframe.
    pub width: u32,
    pub height: u32,
    /// Arrival of the frame's first and last packets.
    pub first_packet: Instant,
    pub completed: Instant,
}

/// Cumulative counts since the receiver started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReceiverCounters {
    pub assembly: AssemblyCounters,
    /// Keyframes asked of the source.
    pub keyframe_requests: u64,
    pub packets: u64,
    pub bytes: u64,
}

pub type FrameCallback = Arc<dyn Fn(ReceivedFrame) + Send + Sync>;
pub type ErrorCallback = Arc<dyn Fn(String) + Send + Sync>;
/// The newest cursor sample in its source geometry, or `None` to clear the overlay.
pub type CursorCallback = Arc<dyn Fn(Option<(u64, CursorSample)>) + Send + Sync>;

struct State {
    closed: AtomicBool,
    stopping: Notify,
    gathering: watch::Sender<bool>,
    slots: Vec<Arc<Slot>>,
    on_error: ErrorCallback,
    on_cursor: Option<CursorCallback>,
    playback_pressure: watch::Sender<bool>,
    /// Cancel a transient disconnect when this exact connection recovers.
    recovery: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    ended_track: Notify,
    channel_reader: Mutex<Option<JoinHandle<()>>>,
}

struct Slot {
    target: Target,
    changed: Notify,
    /// The decoder cannot continue from the frames it was given.
    keyframe_wanted: Notify,
    counters: Mutex<ReceiverCounters>,
    reader: Mutex<Option<JoinHandle<()>>>,
}

impl Slot {
    fn new(target: Target) -> Self {
        Self {
            target,
            changed: Notify::new(),
            keyframe_wanted: Notify::new(),
            counters: Mutex::default(),
            reader: Mutex::new(None),
        }
    }
}

impl State {
    fn fail(&self, error: impl Into<String>) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let error = error.into();
            tracing::warn!(reason = %error, "window video receiver failed");
            self.stopping.notify_waiters();
            (self.on_error)(error);
        }
    }
}

struct Handler(Arc<State>);

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            self.0.gathering.send_replace(true);
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        tracing::info!(?state, "window video receiver connection state");
        match state {
            // An extended display lasts until the library gives up. Its next packet shows what is missing.
            RTCPeerConnectionState::Disconnected if self.0.slots.len() > 1 => {
                // A brief route change is not a closed peer. Retain all current
                // pictures while ICE checks the existing authenticated route.
                let mut recovery = lock(&self.0.recovery);
                if recovery.is_none() {
                    let (cancel, stop) = tokio::sync::oneshot::channel();
                    *recovery = Some(cancel);
                    let state = Arc::downgrade(&self.0);
                    tokio::spawn(async move {
                        if tokio::time::timeout(Duration::from_secs(5), stop).await.is_err()
                            && let Some(state) = state.upgrade()
                            && lock(&state.recovery).take_if(|sender| sender.is_closed()).is_some()
                        {
                            state.fail("window video connection did not recover");
                        }
                    });
                }
            }
            RTCPeerConnectionState::Connected if lock(&self.0.recovery).take().is_some() => {
                tracing::info!("independent video connection recovered");
                for slot in &self.0.slots {
                    slot.keyframe_wanted.notify_one();
                }
            }
            RTCPeerConnectionState::Failed => {
                self.0.fail("window video connection was interrupted");
            }
            RTCPeerConnectionState::Closed => self.0.fail("window video connection closed"),
            _ => {}
        }
    }

    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        if track.kind().await != RtpCodecKind::Video || self.0.closed.load(Ordering::Acquire) {
            return;
        }
        let state = Arc::clone(&self.0);
        let ssrc = track.ssrcs().await.first().copied().unwrap_or_default();
        let Some(index) = state.slots.iter().position(|slot| slot.target.accepts(ssrc)) else {
            state.fail("unknown window video track");
            return;
        };
        let mut reader = lock(&self.0.slots[index].reader);
        if reader.is_none() && !state.closed.load(Ordering::Acquire) {
            *reader = Some(tokio::spawn(async move {
                let slot = &state.slots[index];
                read_track(&state, slot, track, ssrc).await;
                if !state.closed.load(Ordering::Acquire) {
                    if matches!(slot.target, Target::Window { .. }) {
                        tracing::warn!(index, "independent video track ended");
                        slot.target.end(true);
                        state.ended_track.notify_one();
                    } else {
                        state.fail("window video track ended");
                    }
                }
            }));
        }
    }

    async fn on_data_channel(&self, channel: Arc<dyn DataChannel>) {
        // The driver dispatches OnOpen after this callback returns.
        let Ok(label) = channel.label().await else { return };
        let mut reader = lock(&self.0.channel_reader);
        if reader.is_some() || self.0.closed.load(Ordering::Acquire) {
            return;
        }
        if self.0.slots.len() > 1 && label == WINDOW_READY_LABEL {
            *reader = Some(tokio::spawn(announce_ready(Arc::clone(&self.0), channel)));
        } else if label == CHANNEL_LABEL
            && let Some(on_cursor) = self.0.on_cursor.clone()
        {
            *reader = Some(tokio::spawn(read_cursor(Arc::clone(&self.0), channel, on_cursor)));
        }
    }
}

// A sender can finish ICE before this side can receive SRTP. The reliable
// channel proves readiness in both directions, including when the tracks are
// still silent and there is no TrackRemote on which to send RTCP feedback.
async fn announce_ready(state: Arc<State>, channel: Arc<dyn DataChannel>) {
    let mut open = false;
    let mut previous = 0;
    let mut retired = 0u8;
    let mut report = tokio::time::interval(Duration::from_secs(2));
    report.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    while !state.closed.load(Ordering::Acquire) {
        tokio::select! {
            _ = state.stopping.notified() => break,
            _ = state.ended_track.notified(), if open => report.reset_immediately(),
            _ = report.tick(), if open => {
                let mut mask=0u8;
                for (i,slot) in state.slots.iter().enumerate() {
                    if slot.target.overloaded() {mask|=1<<i;}
                    if retired&(1<<i)==0 && slot.target.ended() {
                        let message=[b'X',i as u8];
                        if channel.try_send(message.as_slice().into()).await.is_ok(){retired|=1<<i;}
                    }
                }
                // Periodic samples expire on the sender. Never queue feedback
                // behind media or fail a viewer because a hint was lost.
                if mask!=0 || previous!=0 {
                    let sample=[b'P',mask];
                    if channel.try_send(sample.as_slice().into()).await.is_ok(){previous=mask;}
                }
            }
            event = channel.poll() => match event {
                Some(DataChannelEvent::OnOpen) => {
                    if channel.send(WINDOW_READY_MESSAGE.into()).await.is_err() {
                        state.fail("could not confirm window receiver readiness");
                        break;
                    }
                    open=true;
                    report.reset();
                }
                Some(DataChannelEvent::OnClose | DataChannelEvent::OnClosing) | None => break,
                _ => {}
            }
        }
    }
}

async fn read_cursor(state: Arc<State>, channel: Arc<dyn DataChannel>, on_cursor: CursorCallback) {
    let mut retry = tokio::time::interval(CURSOR_READY_RETRY);
    retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut inbox = CursorInbox::default();
    let mut pressure = state.playback_pressure.subscribe();
    let mut sequence = 0u32;
    let mut open = false;
    let mut active = false;
    // The source repeats the position all the time, even while the cursor rests.
    let mut heard = None;
    while !state.closed.load(Ordering::Acquire) {
        let silent = heard.map(|at: Instant| at + BACKLOG_TIMEOUT);
        tokio::select! {
            _ = state.stopping.notified() => break,
            _ = tokio::time::sleep_until(silent.unwrap_or_else(Instant::now).into()), if silent.is_some() => {
                heard = None;
                on_cursor(None);
            }
            event = channel.poll() => match event {
                Some(DataChannelEvent::OnOpen) => {
                    open = true;
                    retry.reset_immediately();
                }
                Some(DataChannelEvent::OnMessage(message)) if !message.is_string => {
                    if let Some(message) = CursorMessage::decode(&message.data) {
                        // An ACK lost on the unordered channel is safe to repeat.
                        if let CursorMessage::Image { id, .. } = &message {
                            let ack = CursorMessage::ImageAck { id: *id }.encode();
                            let _ = channel.try_send(ack.as_slice().into()).await;
                        }
                        match message {
                            CursorMessage::Disabled => break,
                            CursorMessage::Ready | CursorMessage::ImageAck { .. } | CursorMessage::PlaybackPressure { .. } => {}
                            message => {
                                active = true;
                                heard = Some(Instant::now());
                                if let Some(sample) = inbox.update(message) {
                                    on_cursor(Some(sample));
                                }
                            }
                        }
                    }
                }
                Some(DataChannelEvent::OnClose | DataChannelEvent::OnClosing) | None => break,
                _ => {}
            },
            _ = retry.tick(), if open && !active => {
                let ready = CursorMessage::Ready.encode();
                if channel.try_send(ready.as_slice().into()).await.is_err() {
                    break;
                }
            }
            Ok(()) = pressure.changed(), if open && active => {
                sequence = sequence.wrapping_add(1);
                let overloaded = *pressure.borrow_and_update();
                let report = CursorMessage::PlaybackPressure { sequence, overloaded }.encode();
                // A lost sample must not block cursor ACKs or close the cursor channel.
                let _ = channel.try_send(report.as_slice().into()).await;
            }
        }
    }
    on_cursor(None);
}

/// Call this before answering `offer`. It returns once macOS lets this program
/// send to the source, or fails with `LocalNetworkBlocked`. `tell` runs once if
/// that takes longer than a moment, because macOS may be asking the person.
#[cfg(target_os = "macos")]
pub async fn wait_for_local_network(offer: &str, tell: impl FnOnce()) -> Result<()> {
    let (bind, source) = route(offer)?;
    super::local_network::wait_for_access(bind, source, tell).await?;
    Ok(())
}

/// Receives the single video track of one extended display. SDP strings are
/// plain SDP; callers must authenticate the peer before exchanging them.
pub struct Receiver {
    connection: Arc<dyn PeerConnection>,
    state: Arc<State>,
    runtime: tokio::runtime::Handle,
}

impl fmt::Debug for Receiver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Receiver")
            .field("closed", &self.state.closed.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl Receiver {
    /// Answers `offer` and returns the complete, non-trickle answer. Frames
    /// start arriving once the source has applied it. `on_frame` runs on the
    /// receive task: it must hand the frame on and return.
    pub async fn answer(offer: &str, on_frame: FrameCallback, on_error: ErrorCallback) -> Result<(Self, String)> {
        Self::answer_with_optional_cursor(offer, on_frame, on_error, None).await
    }

    /// Answers an offer with an independent cursor overlay available to the receiver.
    pub async fn answer_with_cursor(
        offer: &str,
        on_frame: FrameCallback,
        on_error: ErrorCallback,
        on_cursor: CursorCallback,
    ) -> Result<(Self, String)> {
        Self::answer_with_optional_cursor(offer, on_frame, on_error, Some(on_cursor)).await
    }

    async fn answer_with_optional_cursor(
        offer: &str,
        on_frame: FrameCallback,
        on_error: ErrorCallback,
        on_cursor: Option<CursorCallback>,
    ) -> Result<(Self, String)> {
        let slots = vec![Arc::new(Slot::new(Target::Display(on_frame)))];
        Self::open(offer, slots, on_error, on_cursor).await
    }

    async fn open(
        offer: &str,
        slots: Vec<Arc<Slot>>,
        on_error: ErrorCallback,
        on_cursor: Option<CursorCallback>,
    ) -> Result<(Self, String)> {
        ensure!(
            !offer.is_empty() && offer.len() <= MAX_SDP_BYTES,
            "invalid window video offer size"
        );
        let runtime = tokio::runtime::Handle::try_current().context("window video needs an async runtime")?;
        let (bind, _) = route(offer)?;
        let (gathering, _) = watch::channel(false);
        let state = Arc::new(State {
            closed: AtomicBool::new(false),
            stopping: Notify::new(),
            gathering,
            slots,
            on_error,
            on_cursor,
            playback_pressure: watch::channel(false).0,
            recovery: Mutex::default(),
            ended_track: Notify::new(),
            channel_reader: Mutex::new(None),
        });
        let mut media_engine = MediaEngine::default();
        media_engine.register_codec(
            RTCRtpCodecParameters {
                rtp_codec: RTCRtpCodec {
                    mime_type: MIME_TYPE_H264.to_owned(),
                    clock_rate: 90_000,
                    channels: 0,
                    // The source's own offer; this stack answers with the offered level.
                    sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f".into(),
                    rtcp_feedback: vec![RTCPFeedback {
                        typ: "ccm".into(),
                        parameter: "fir".into(),
                    }],
                },
                payload_type: 102,
            },
            RtpCodecKind::Video,
        )?;
        let registry = register_default_interceptors(Registry::new(), &mut media_engine)?;
        let connection: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_runtime(Arc::new(super::runtime::ViewerRuntime))
                .with_media_engine(media_engine)
                .with_interceptor_registry(registry)
                .with_handler(Arc::new(Handler(Arc::clone(&state))))
                .with_setting_engine(
                    // Both ends exchange concrete addresses over the paired link.
                    SettingEngineBuilder::new()
                        .with_multicast_dns_mode(MulticastDnsMode::Disabled)
                        .with_srtp_replay_protection_window(SRTP_REPLAY_WINDOW)
                        .build(),
                )
                // One kernel-selected route to the authenticated source; never
                // wildcard binds across unrelated VPN or virtual interfaces.
                .with_udp_addrs(vec![bind])
                .build()
                .await?,
        );
        let receiver = Self {
            connection,
            state,
            runtime,
        };
        match receiver.negotiate(offer).await {
            Ok(answer) => Ok((receiver, answer)),
            Err(error) => {
                receiver.close().await;
                Err(error)
            }
        }
    }

    async fn negotiate(&self, offer: &str) -> Result<String> {
        let advertise_cursor = self.state.on_cursor.is_some() && offer.lines().any(data_media_section);
        for _ in &self.state.slots {
            self.connection
                .add_transceiver_from_kind(
                    RtpCodecKind::Video,
                    Some(RTCRtpTransceiverInit {
                        direction: RTCRtpTransceiverDirection::Recvonly,
                        ..Default::default()
                    }),
                )
                .await?;
        }
        let offer = RTCSessionDescription::offer(offer.to_owned()).context("invalid window video offer")?;
        self.connection.set_remote_description(offer).await?;
        let answer = self.connection.create_answer(None).await?;
        self.connection.set_local_description(answer).await?;
        let mut gathering = self.state.gathering.subscribe();
        tokio::time::timeout(SIGNAL_TIMEOUT, async {
            while !*gathering.borrow_and_update() {
                gathering.changed().await.context("video candidate gathering stopped")?;
            }
            Ok::<(), anyhow::Error>(())
        })
        .await
        .context("window video candidate gathering timed out")??;
        let mut answer = self
            .connection
            .local_description()
            .await
            .context("video answer is unavailable")?
            .sdp;
        ensure!(
            answer.len() <= MAX_SDP_BYTES,
            "window video answer exceeds the signaling limit"
        );
        ensure!(
            answer.lines().any(|line| line.starts_with("a=candidate:")),
            "window video answer has no address"
        );
        if advertise_cursor
            && answer.lines().any(data_media_section)
            && answer.len() + CURSOR_SDP_HINT.len() + 4 <= MAX_SDP_BYTES
        {
            if !answer.ends_with('\n') {
                answer.push_str("\r\n");
            }
            answer.push_str(CURSOR_SDP_HINT);
            answer.push_str("\r\n");
        }
        Ok(answer)
    }

    /// The decoder cannot continue: drop what is held and ask for a keyframe.
    pub fn request_keyframe(&self) {
        self.state.slots[0].keyframe_wanted.notify_one();
    }

    /// Report each completed playback window, even if the state is unchanged.
    /// Older peers and sessions without the independent cursor need no reply.
    pub fn set_playback_pressure(&self, overloaded: bool) {
        self.state.playback_pressure.send_replace(overloaded);
    }

    pub fn counters(&self) -> ReceiverCounters {
        *lock(&self.state.slots[0].counters)
    }

    /// Stops receiving and closes the peer connection. No error is reported for it.
    pub async fn close(&self) {
        self.state.closed.store(true, Ordering::Release);
        self.state.stopping.notify_waiters();
        for slot in &self.state.slots {
            let reader = lock(&slot.reader).take();
            if let Some(reader) = reader {
                reader.abort();
                let _ = reader.await;
            }
        }
        let channel_reader = lock(&self.state.channel_reader).take();
        if let Some(reader) = channel_reader {
            reader.abort();
            let _ = reader.await;
            if let Some(on_cursor) = &self.state.on_cursor {
                on_cursor(None);
            }
        }
        let _ = self.connection.close().await;
    }
}

fn data_media_section(line: &str) -> bool {
    let mut media = line.split_ascii_whitespace();
    matches!(media.next(), Some("m=application"))
        && media.next().is_some_and(|port| port != "0")
        && matches!(media.last(), Some("webrtc-datachannel"))
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.state.closed.store(true, Ordering::Release);
        for slot in &self.state.slots {
            if let Some(reader) = lock(&slot.reader).take() {
                reader.abort();
            }
        }
        if let Some(reader) = lock(&self.state.channel_reader).take() {
            reader.abort();
        }
        let connection = Arc::clone(&self.connection);
        self.runtime.spawn(async move {
            let _ = connection.close().await;
        });
    }
}

/// This machine's address for the way to the source, and the source's own.
fn route(offer: &str) -> Result<(SocketAddr, SocketAddr)> {
    let source = offered_host(offer).context("the window video offer has no usable address")?;
    let bind = crate::route::media_bind_address(source).context("cannot select a route for window video")?;
    Ok((bind, source))
}

/// The first concrete host address the source offered.
fn offered_host(offer: &str) -> Result<SocketAddr> {
    for line in offer
        .lines()
        .filter_map(|line| line.trim().strip_prefix("a=candidate:"))
    {
        let fields: Vec<_> = line.split_whitespace().take(8).collect();
        if fields.len() == 8
            && fields[2].eq_ignore_ascii_case("udp")
            && fields[6] == "typ"
            && fields[7] == "host"
            && let (Ok(address), Ok(port)) = (fields[4].parse::<IpAddr>(), fields[5].parse::<u16>())
            && port != 0
        {
            return Ok(SocketAddr::new(address, port));
        }
    }
    bail!("no numeric UDP host candidate")
}

async fn read_track(state: &State, slot: &Slot, track: Arc<dyn TrackRemote>, media_ssrc: u32) {
    let mut delivery = slot.target.update(None);
    let mut assembler = Assembler::new();
    let mut counters = ReceiverCounters::default();
    let mut size = (0, 0);
    let mut asked_at: Option<Instant> = None;
    let mut rejected = 0u8;
    let started = Instant::now();
    let mut heard = started;
    let stopping = state.stopping.notified();
    tokio::pin!(stopping);
    loop {
        if state.closed.load(Ordering::Acquire) {
            return;
        }
        let keyframe_due = (!slot.target.hidden()
            && (delivery == Delivery::Waiting || (delivery == Delivery::Playing && assembler.waiting_for_keyframe())))
        .then(|| asked_at.map_or(started + FIRST_KEYFRAME_GRACE, |asked| asked + KEYFRAME_RETRY));
        // The loss of a picture's end shows only in a later packet, and a still window sends none.
        let quiet = (slot.target.behind() && !assembler.waiting_for_keyframe()).then(|| heard + KEYFRAME_RETRY);
        let wake = assembler.deadline().into_iter().chain(keyframe_due).chain(quiet).min();
        let mut outputs = tokio::select! {
            _ = &mut stopping => return,
            event = track.poll() => match event {
                Some(TrackRemoteEvent::OnRtpPacket(packet)) => {
                    heard = Instant::now();
                    counters.packets += 1;
                    counters.bytes += packet.payload.len() as u64;
                    assembler.push(
                        Packet {
                            sequence: packet.header.sequence_number,
                            timestamp: packet.header.timestamp,
                            marker: packet.header.marker,
                            payload: packet.payload,
                        },
                        heard,
                    )
                }
                Some(TrackRemoteEvent::OnEnded) | None => return,
                Some(_) => continue,
            },
            _ = tokio::time::sleep_until(wake.unwrap_or(started).into()), if wake.is_some() => {
                let now = Instant::now();
                if quiet.is_some_and(|due| now >= due) {
                    assembler.require_keyframe();
                }
                assembler.poll(now)
            }
            _ = slot.changed.notified() => {
                // The anchor can arrive in the middle of the first IDR of a
                // reused track. Do not flush the packets already assembled.
                delivery = slot.target.update(None);
                heard = Instant::now();
                if delivery == Delivery::Waiting {
                    asked_at = Some(heard);
                }
                continue;
            }
            _ = slot.keyframe_wanted.notified() => {
                // A second decoder notification must not discard the new IDR
                // already coming in. The retry timer covers a lost response.
                if assembler.waiting_for_keyframe() {
                    continue;
                }
                assembler.require_keyframe();
                vec![Output::KeyframeNeeded]
            }
        };
        let now = Instant::now();
        if (delivery == Delivery::Waiting || assembler.waiting_for_keyframe())
            && keyframe_due.is_some_and(|due| now >= due)
            && !outputs.iter().any(|output| matches!(output, Output::KeyframeNeeded))
        {
            outputs.push(Output::KeyframeNeeded);
        }
        for output in outputs {
            let feedback: Box<dyn rtc::rtcp::Packet> = match output {
                Output::Frame(frame) => {
                    match convert(frame, &mut size) {
                        Ok(frame) => {
                            rejected = 0;
                            delivery = slot.target.update(Some(frame));
                        }
                        Err(error) if matches!(slot.target, Target::Window { .. }) => {
                            rejected += 1;
                            tracing::warn!(rejected, %error, "independent frame rejected");
                            if rejected >= 3 {
                                slot.target.end(false);
                                delivery = Delivery::Idle;
                                rejected = 0;
                            }
                            // A damaged recovery frame must never end a sibling's stream.
                            assembler.require_keyframe();
                            if delivery != Delivery::Idle {
                                asked_at = None;
                            }
                            break;
                        }
                        Err(error) => {
                            state.fail(error.to_string());
                            return;
                        }
                    }
                    continue;
                }
                Output::Retransmit(mut sequences) => {
                    if slot.target.hidden() {
                        continue;
                    }
                    sequences.sort_unstable();
                    Box::new(TransportLayerNack {
                        sender_ssrc: FEEDBACK_SSRC,
                        media_ssrc,
                        nacks: nack_pairs_from_sequence_numbers(&sequences),
                    })
                }
                Output::KeyframeNeeded => {
                    if delivery == Delivery::Idle || slot.target.hidden() {
                        continue;
                    }
                    asked_at = Some(now);
                    counters.keyframe_requests += 1;
                    Box::new(PictureLossIndication {
                        sender_ssrc: FEEDBACK_SSRC,
                        media_ssrc,
                    })
                }
            };
            if track.write_rtcp(vec![feedback]).await.is_err() {
                return;
            }
        }
        counters.assembly = assembler.counters();
        *lock(&slot.counters) = counters;
    }
}

fn convert(frame: Frame, size: &mut (u32, u32)) -> Result<ReceivedFrame> {
    let Frame {
        mut unit,
        rtp_timestamp,
        keyframe,
        first_packet,
        completed,
    } = frame;
    if keyframe {
        let sps = unit.sps().context("keyframe without a sequence parameter set")?;
        let (sps, immediate) = h264::inspect_sps(sps).ok_or_else(|| anyhow!("unsupported H.264 parameter set"))?;
        *size = (sps.width, sps.height);
        if let Some(immediate) = immediate {
            unit.replace_sps(&immediate);
        }
    }
    Ok(ReceivedFrame {
        data: unit.data,
        rtp_timestamp,
        keyframe,
        width: size.0,
        height: size.1,
        first_packet,
        completed,
    })
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_display_waits_while_the_library_still_looks_for_its_source() {
        let failures = Arc::new(Mutex::new(Vec::new()));
        let reported = Arc::clone(&failures);
        let state = Arc::new(State {
            closed: AtomicBool::new(false),
            stopping: Notify::new(),
            gathering: watch::channel(false).0,
            slots: vec![Arc::new(Slot::new(Target::Display(Arc::new(|_| {}))))],
            on_error: Arc::new(move |error| lock(&reported).push(error)),
            on_cursor: None,
            playback_pressure: watch::channel(false).0,
            recovery: Mutex::default(),
            ended_track: Notify::new(),
            channel_reader: Mutex::new(None),
        });
        let handler = Handler(Arc::clone(&state));
        for (now, ended) in [
            (RTCPeerConnectionState::Connected, false),
            (RTCPeerConnectionState::Disconnected, false),
            (RTCPeerConnectionState::Connected, false),
            (RTCPeerConnectionState::Disconnected, false),
            (RTCPeerConnectionState::Failed, true),
        ] {
            handler.on_connection_state_change(now).await;
            assert_eq!(state.closed.load(Ordering::Acquire), ended, "{now:?}");
        }
        assert_eq!(*lock(&failures), ["window video connection was interrupted"]);
    }

    #[test]
    fn srtp_accepts_a_late_repair_once_across_sequence_wrap() {
        let factory = rtc::srtp::option::srtp_replay_protection(SRTP_REPLAY_WINDOW);
        let mut detector = factory();
        let latest = 900_u16;
        let oldest = latest.wrapping_sub(SRTP_REPLAY_WINDOW as u16 - 1);
        assert!(detector.check(u64::from(latest)));
        detector.accept();
        assert!(!detector.check(u64::from(oldest.wrapping_sub(1))));
        assert!(detector.check(u64::from(oldest)));
        detector.accept();
        assert!(!detector.check(u64::from(oldest)));
        assert!(!detector.check(u64::from(latest)));
    }

    #[test]
    fn the_route_follows_the_sources_first_numeric_udp_host_candidate() {
        let offer = concat!(
            "v=0\r\n",
            "a=candidate:1 1 udp 2130706431 hidden-name.local 5000 typ host\r\n",
            "a=candidate:2 1 tcp 1671430143 192.0.2.9 9 typ host tcptype active\r\n",
            "a=candidate:3 1 udp 1694498815 198.51.100.4 5001 typ srflx raddr 0.0.0.0 rport 0\r\n",
            "a=candidate:4 1 UDP 2130706431 192.0.2.7 50123 typ host\r\n",
            "a=candidate:5 1 udp 2130706431 2001:db8::7 50124 typ host\r\n",
        );
        assert_eq!(
            offered_host(offer).unwrap(),
            "192.0.2.7:50123".parse::<SocketAddr>().unwrap()
        );
        assert!(offered_host("v=0\r\na=candidate:1 1 udp 1 hidden.local 5000 typ host\r\n").is_err());
        assert!(offered_host("v=0\r\na=candidate:1 1 udp 1 192.0.2.7 0 typ host\r\n").is_err());
    }
}
