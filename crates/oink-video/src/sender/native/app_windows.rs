//! A single WebRTC connection with four stable, send-only H.264 transceivers.
//! Opening a window starts capture on a vacant slot. The packetizer stays alive
//! when the slot is vacated, so sequence numbers and RTP timestamps never reset.

use super::*;
use crate::receiver::{WINDOW_READY_LABEL, WINDOW_READY_MESSAGE};
use oink_foundation::window_share::WindowInfo;
use rtc::rtp_transceiver::{RTCRtpTransceiverDirection, RTCRtpTransceiverInit};
use std::sync::atomic::AtomicUsize;

const SLOTS: usize = 4;
const NO_FOCUS: usize = SLOTS;
/// A blinking caret or a one-off resize does not compete with motion.
const MOTION_FPS: f64 = 12.;
const RECONNECT_GRACE: Duration = Duration::from_secs(5);
const PRESSURE_EXPIRY: Duration = Duration::from_secs(6);
type WindowGeometryCallback = Arc<dyn Fn(usize, WindowGeometry) + Send + Sync>;
type WindowErrorCallback = Arc<dyn Fn(Option<usize>, String) + Send + Sync>;

/// The first revision identifies one lifetime of a slot. Subsequent geometry
/// revisions are strictly increasing even when a different window reuses it.
#[derive(Default)]
struct Lease {
    first: Option<u64>,
    revision: u64,
    visible: bool,
    published: bool,
    reduced: bool,
    interrupted: bool,
    // A restored viewer can explicitly request its first fresh image.
    resumed: Option<(Instant, u64)>,
    // A closed RTCP subscriber or a partially written access unit cannot
    // safely be reused for another window on this same transceiver.
    retired: bool,
}

impl Lease {
    fn open(&mut self, geometry: WindowGeometry) -> Result<()> {
        ensure!(!self.retired, "window video track has ended");
        ensure!(self.first.is_none(), "window slot already in use");
        ensure!(
            geometry.valid() && geometry.revision > self.revision,
            "invalid or stale window geometry"
        );
        self.first = Some(geometry.revision);
        self.revision = geometry.revision;
        self.visible = true;
        self.published = false;
        self.reduced = false;
        self.resumed = None;
        Ok(())
    }

    fn current(&self, revision: u64) -> bool {
        !self.retired && self.first.is_some() && self.revision == revision
    }

    fn accepts(&self, revision: u64) -> bool {
        !self.interrupted && self.visible && self.current(revision)
    }

    fn budget_requests(&mut self, before: u64, after: u64, now: Instant) -> u64 {
        if !self.published || !self.accepts(self.revision) {
            return 0;
        }
        let Some((resumed, baseline)) = self.resumed else {
            return after.saturating_sub(before);
        };
        let requests = after.saturating_sub(before.max(baseline));
        let expired = now.saturating_duration_since(resumed) >= FEEDBACK_WINDOW * 2;
        if expired || requests > 0 {
            self.resumed = None;
        }
        requests.saturating_sub(u64::from(!expired))
    }
}

struct WindowSlot {
    // Native teardown waits for capture callbacks. Those callbacks only take
    // the lease, never the control lock or the native capture lock.
    control: Mutex<()>,
    lease: Arc<Mutex<Lease>>,
    capture: CaptureOwner,
    frames: Arc<FrameQueue>,
    track: Arc<TrackLocalStaticSample>,
    sender: Arc<dyn RtpSender>,
    ssrc: u32,
    markers: Arc<FrameMarkers>,
    playout_delay_id: Arc<AtomicU8>,
    fail: ErrorCallback,
}

impl WindowSlot {
    fn stop(&self) {
        let _control = lock(&self.control);
        {
            let mut lease = lock(&self.lease);
            lease.first = None;
            lease.published = false;
            lease.visible = false;
            self.frames.restart();
        }
        let old = lock(&self.capture).take();
        drop(old);
    }

    fn next(&self) -> Option<QueuedFrame> {
        let lease = lock(&self.lease);
        if lease.retired || lease.interrupted || !lease.published || !lease.visible {
            return None;
        }
        let queued = self
            .frames
            .pop()
            .filter(|frame| lease.accepts(frame.frame.geometry.revision));
        let capture = if queued.is_none() {
            lock(&self.capture).clone()
        } else {
            None
        };
        drop(lease);
        if let Some(capture) = capture
            && self.frames.take_keyframe_request()
        {
            capture.request_keyframe();
        }
        queued
    }

    /// Drop cadence under sustained pressure, retaining full pixels. Avoid
    /// configuring the shared encoder queue while holding the callback lock.
    fn reduce_background(&self, reduce: bool) {
        let mut lease = lock(&self.lease);
        if lease.retired || !lease.published || (!lease.visible && reduce) || lease.reduced == reduce {
            return;
        }
        let Some(capture) = lock(&self.capture).clone() else {
            return;
        };
        let token = lease.first;
        lease.reduced = reduce;
        drop(lease);
        let fps = if reduce {
            DEFAULT_FRAME_RATE / 2
        } else {
            DEFAULT_FRAME_RATE
        };
        if let Err(error) = capture.set_frame_rate(fps) {
            let mut lease = lock(&self.lease);
            if lease.first == token {
                lease.reduced = !reduce;
            }
            tracing::warn!(%error, "independent window rate change rejected");
        }
    }

    fn media<'a>(&'a self, state: &'a State) -> Media<'a> {
        Media {
            state,
            capture: &self.capture,
            frames: &self.frames,
            track: &self.track,
            rtp_sender: &self.sender,
            ssrc: self.ssrc,
            markers: &self.markers,
            playout_delay_id: &self.playout_delay_id,
        }
    }

    fn link_changed(&self, interrupted: bool) {
        let mut lease = lock(&self.lease);
        lease.interrupted = interrupted;
        if !lease.retired && lease.first.is_some() && lease.visible && lease.published {
            if !interrupted {
                lease.resumed = Some((Instant::now(), self.frames.keyframe_requests.load(Ordering::Relaxed)));
            }
            // Invalidate stale deltas on loss. Recovery wakes a static source
            // for a new IDR, even if there was no new capture during the gap.
            self.frames.recover();
        }
    }

    async fn write(&self, state: &State, payload: u8) -> Result<()> {
        loop {
            if let Some(frame) = self.next() {
                self.media(state).write_frame(payload, frame).await?;
                // Let feedback and siblings run even if the driver accepts
                // every packet synchronously and the producer stays busy.
                tokio::task::yield_now().await;
            } else {
                self.frames.changed.notified().await;
            }
        }
    }

    async fn run(&self, state: &State, payload: u8) {
        let result = tokio::select! {
            _ = state.closed() => return,
            result = self.feedback() => result,
            result = self.write(state, payload) => result,
        };
        if let Err(error) = result
            && !state.closed.load(Ordering::Acquire)
        {
            (self.fail)(error.to_string());
        }
    }

    async fn feedback(&self) -> Result<()> {
        loop {
            handle_feedback(self.track.poll().await, &self.frames)?;
            self.frames.changed.notify_one();
        }
    }
}

struct Group {
    state: Arc<State>,
    slots: [WindowSlot; SLOTS],
    foreground: AtomicUsize,
    moving: AtomicUsize,
    competing: AtomicBool,
    pressure: Mutex<PlaybackPressure>,
}

/// A group of independently captured windows on a single authenticated route.
/// The caller must authenticate both the offer and the answer.
pub struct WindowSender {
    group: Arc<Group>,
    transport: Transport,
    on_error: WindowErrorCallback,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for WindowSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowSender")
            .field("closed", &self.transport.state.closed.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl WindowSender {
    pub async fn new(
        peer_address: SocketAddr,
        on_geometry: WindowGeometryCallback,
        on_error: WindowErrorCallback,
    ) -> Result<Self> {
        Self::open(crate::route::media_bind_address(peer_address)?, on_geometry, on_error).await
    }

    async fn open(
        bind: SocketAddr,
        on_geometry: WindowGeometryCallback,
        on_error: WindowErrorCallback,
    ) -> Result<Self> {
        let mut tracks = Vec::with_capacity(SLOTS);
        let mut observers = Vec::with_capacity(SLOTS);
        for index in 0..SLOTS {
            // The peer can identify a slot before any of the others have
            // sent media. Reserve the low two bits for the negotiated slot.
            let ssrc = (new_ssrc()?.max(4) & !3) | index as u32;
            let track = video_track(ssrc, format!("meldow-slot-{index}"))?;
            let lease = Arc::new(Mutex::new(Lease::default()));
            let current = Arc::clone(&lease);
            let notify = Arc::clone(&on_geometry);
            // Each writer needs its own wake-up, including for one-shot static frames.
            let frames = Arc::new(FrameQueue::default());
            let mut observer = ObservedTrack::new(
                ssrc,
                Arc::clone(&frames),
                Arc::new(move |geometry| {
                    // A minimize can race the first packet. Still announce its
                    // anchor so restoring a static window never needs a new revision.
                    if lock(&current).current(geometry.revision) {
                        notify(index, geometry);
                    }
                }),
            );
            let fail: ErrorCallback = {
                let lease = Arc::clone(&lease);
                let frames = Arc::clone(&frames);
                let notify = Arc::clone(&on_error);
                Arc::new(move |error| {
                    let active = {
                        let mut lease = lock(&lease);
                        if lease.retired {
                            return;
                        }
                        lease.retired = true;
                        lease.first.is_some()
                    };
                    frames.close();
                    tracing::warn!(slot = index, active, "independent window video track ended");
                    if active {
                        notify(Some(index), error);
                    }
                })
            };
            observer.on_track_error = Some(Arc::clone(&fail));
            tracks.push((
                fail,
                lease,
                frames,
                track,
                ssrc,
                Arc::clone(&observer.markers),
                Arc::clone(&observer.playout_delay_id),
            ));
            observers.push(observer);
        }
        let fail = Arc::clone(&on_error);
        let transport = Transport::new(bind, Arc::new(move |error| fail(None, error)), observers).await?;
        let mut slots = Vec::with_capacity(SLOTS);
        for (fail, lease, frames, track, ssrc, markers, playout_delay_id) in tracks {
            let transceiver = transport
                .connection
                .add_transceiver_from_track(
                    Arc::clone(&track) as Arc<dyn TrackLocal>,
                    Some(RTCRtpTransceiverInit {
                        direction: RTCRtpTransceiverDirection::Sendonly,
                        ..Default::default()
                    }),
                )
                .await?;
            let sender = transceiver.sender().await?.context("missing window video sender")?;
            slots.push(WindowSlot {
                fail,
                control: Mutex::new(()),
                lease,
                frames,
                track,
                sender,
                ssrc,
                markers,
                playout_delay_id,
                capture: Arc::default(),
            });
        }
        // An idle app can produce exactly one IDR. A locally connected
        // transport can start before the peer's SRTP path is ready to
        // create its first track, in which case even PLI is unavailable.
        let ready = transport
            .connection
            .create_data_channel(WINDOW_READY_LABEL, None)
            .await?;
        let group = Arc::new(Group {
            state: Arc::clone(&transport.state),
            slots: slots.try_into().map_err(|_| anyhow!("incomplete window track set"))?,
            foreground: AtomicUsize::new(NO_FOCUS),
            moving: AtomicUsize::new(0),
            competing: AtomicBool::new(false),
            pressure: Mutex::default(),
        });
        let worker = Arc::clone(&group);
        let task = tokio::spawn(async move {
            if let Err(error) = worker.run(ready).await {
                worker.state.fail(error.to_string());
            }
            for slot in &worker.slots {
                stop_capture(&slot.capture).await;
            }
        });
        Ok(Self {
            group,
            transport,
            on_error,
            task: Mutex::new(Some(task)),
        })
    }

    pub async fn offer(&self) -> Result<String> {
        self.transport.offer().await
    }

    pub async fn answer(&self, sdp: String) -> Result<()> {
        self.transport.answer(sdp).await
    }

    fn slot(&self, index: usize) -> Result<&WindowSlot> {
        self.group.state.check_open()?;
        self.group.slots.get(index).context("invalid window slot")
    }

    /// Blocking: call away from the UI or media runtime thread.
    pub fn start_slot(&self, index: usize, window: &WindowInfo, geometry: WindowGeometry) -> Result<()> {
        let slot = self.slot(index)?;
        let _control = lock(&slot.control);
        ensure!(window.valid(), "invalid window identity");
        lock(&slot.lease).open(geometry)?;
        slot.frames.restart();
        let lease = Arc::clone(&slot.lease);
        let notify_error = Arc::clone(&self.on_error);
        let token = geometry.revision;
        let failure: capture::ErrorCallback = Arc::new(move |error| {
            if lock(&lease).first == Some(token) {
                notify_error(Some(index), error);
            }
        });
        let notify_error = Arc::clone(&failure);
        let lease = Arc::clone(&slot.lease);
        let frames = Arc::clone(&slot.frames);
        let callback = Arc::new(move |frame: EncodedFrame| {
            let current = lock(&lease);
            if current.first == Some(token) && current.accepts(frame.geometry.revision) {
                let result = frames.push(frame);
                drop(current);
                if let Err(error) = result {
                    notify_error(error);
                }
            }
        });
        let result = capture::start_window(window, geometry, callback, failure);
        match result {
            Ok(session) => {
                let mut owner = lock(&slot.capture);
                self.group.state.check_open()?;
                *owner = Some(Arc::new(session));
                slot.frames.changed.notify_one();
                Ok(())
            }
            Err(error) => {
                lock(&slot.lease).first = None;
                slot.frames.restart();
                Err(error)
            }
        }
    }

    /// Only publish after the owner has rechecked consent and sent the
    /// new window identity on the reliable control stream. A static picture
    /// captured during startup stays queued until this point.
    pub fn publish_slot(&self, index: usize) {
        let Ok(slot) = self.slot(index) else { return };
        let mut lease = lock(&slot.lease);
        if lease.first.is_some() {
            lease.published = true;
            slot.frames.changed.notify_one();
        }
    }

    /// A stop withdraws the slot before draining its native callbacks.
    pub fn stop_slot(&self, index: usize) {
        if let Some(slot) = self.group.slots.get(index) {
            self.blur(index);
            slot.stop();
        }
    }

    /// Vacant slots on a live connection, excluding dead transceivers.
    pub fn available(&self, index: usize) -> bool {
        self.slot(index).is_ok_and(|slot| {
            let lease = lock(&slot.lease);
            !lease.retired && lease.first.is_none()
        })
    }

    /// A delayed blur for a sibling must not clear a newer focus.
    pub fn blur(&self, index: usize) {
        let _ = self
            .group
            .foreground
            .compare_exchange(index, NO_FOCUS, Ordering::AcqRel, Ordering::Relaxed);
    }

    /// Tracks with sustained updates in the last one-second observation.
    pub fn active_count(&self) -> usize {
        self.group.moving.load(Ordering::Acquire)
    }

    /// Share the motion signal across this peer's media connections.
    pub fn set_competing(&self, competing: bool) {
        self.group.competing.store(competing, Ordering::Release);
    }

    pub fn focus(&self, index: usize) {
        if let Some(slot) = self.group.slots.get(index) {
            self.group.foreground.store(index, Ordering::Release);
            slot.reduce_background(false);
        }
    }

    pub fn set_visible(&self, index: usize, visible: bool) {
        let Ok(slot) = self.slot(index) else { return };
        let _control = lock(&slot.control);
        let mut lease = lock(&slot.lease);
        if lease.first.is_none() || lease.visible == visible {
            return;
        }
        lease.visible = visible;
        if visible {
            lease.resumed = Some((Instant::now(), slot.frames.keyframe_requests.load(Ordering::Relaxed)));
        }
        slot.frames.recover();
        drop(lease);
        if let Some(capture) = lock(&slot.capture).as_ref() {
            capture.set_window_visible(visible);
        }
    }

    /// Something may open over the window from now on, for that long: a menu or a sheet.
    pub fn look(&self, index: usize, time: Duration) {
        if let Ok(slot) = self.slot(index)
            && let Some(capture) = lock(&slot.capture).as_ref()
        {
            capture.look(time);
        }
    }

    pub fn resize_slot(&self, index: usize, geometry: WindowGeometry) -> Result<()> {
        let slot = self.slot(index)?;
        let _control = lock(&slot.control);
        let mut lease = lock(&slot.lease);
        ensure!(
            lease.first.is_some() && geometry.valid() && geometry.revision > lease.revision,
            "invalid window resize revision"
        );
        let capture = lock(&slot.capture).clone().context("window is not being captured")?;
        // Retire the old geometry before allowing the native callback to
        // enqueue the new one. Serialize resize with removal, but do not
        // hold the callback's lease across a native operation.
        let previous = lease.revision;
        lease.revision = geometry.revision;
        slot.frames.recover();
        drop(lease);
        if let Err(error) = capture.resize(geometry) {
            lock(&slot.lease).revision = previous;
            return Err(error);
        }
        Ok(())
    }

    pub fn counters(&self, index: usize) -> Option<VideoCounters> {
        let slot = self.group.slots.get(index)?;
        Some(counters(&self.group.state, &slot.capture, &slot.frames))
    }

    pub async fn close(&self) {
        self.group.state.stop();
        let task = lock(&self.task).take();
        if let Some(task) = task {
            let _ = task.await;
        }
        let _ = self.transport.connection.close().await;
    }

    /// Test fixtures use the same RTP senders, shared pacer and receiver
    /// feedback, without requiring screen recording or a physical display.
    #[cfg(feature = "test-support")]
    pub async fn from_encoded(on_geometry: WindowGeometryCallback, on_error: WindowErrorCallback) -> Result<Self> {
        Self::open(SocketAddr::from(([127, 0, 0, 1], 0)), on_geometry, on_error).await
    }

    #[cfg(feature = "test-support")]
    pub fn push_encoded(&self, index: usize, frame: EncodedFrame) -> Result<()> {
        let slot = self.slot(index)?;
        let mut lease = lock(&slot.lease);
        if lease.first.is_none() {
            lease.open(frame.geometry)?;
            lease.published = true;
        } else if frame.geometry.revision > lease.revision {
            lease.revision = frame.geometry.revision;
            slot.frames.recover();
        }
        if lease.accepts(frame.geometry.revision) {
            slot.frames.push(frame).map_err(|e| anyhow!(e))?;
        }
        Ok(())
    }

    /// Like [`EncodedInput::lose_packets`], for all windows together.
    #[cfg(feature = "test-support")]
    pub fn lose_packets(&self, count: u64) {
        self.transport.wire_loss.store(count, Ordering::Release);
    }
}

impl Drop for WindowSender {
    fn drop(&mut self) {
        self.group.state.stop();
        if let Some(task) = lock(&self.task).take() {
            task.abort();
        }
        for slot in &self.group.slots {
            slot.frames.close();
        }
    }
}

async fn wait_ready(channel: &dyn DataChannel) -> Result<()> {
    while let Some(event) = channel.poll().await {
        match event {
            DataChannelEvent::OnMessage(message)
                if !message.is_string && message.data.as_ref() == WINDOW_READY_MESSAGE =>
            {
                return Ok(());
            }
            DataChannelEvent::OnClosing | DataChannelEvent::OnClose => break,
            _ => {}
        }
    }
    bail!("window video receiver closed before it was ready")
}

impl Group {
    async fn run(&self, ready: Arc<dyn DataChannel>) -> Result<()> {
        tokio::select! {
            _ = self.state.closed() => Ok(()),
            result = self.connectivity() => result,
            result = self.media(ready) => result,
        }
    }

    async fn connectivity(&self) -> Result<()> {
        let mut changes = self
            .state
            .interrupted_at
            .as_ref()
            .context("missing window transport state")?
            .subscribe();
        let mut first = true;
        loop {
            let lost = *changes.borrow_and_update();
            // A very short interruption and its recovery can coalesce into
            // one change notification. It still needs an IDR after the gap.
            if !first || lost.is_some() {
                for slot in &self.slots {
                    slot.link_changed(lost.is_some());
                }
            }
            first = false;
            if let Some(since) = lost {
                tracing::info!("waiting for independent video to reconnect");
                if tokio::time::timeout_at(since + RECONNECT_GRACE, changes.changed())
                    .await
                    .is_err()
                    && *changes.borrow() == Some(since)
                {
                    bail!("independent video did not reconnect");
                }
            } else {
                changes.changed().await?;
            }
        }
    }

    async fn media(&self, ready: Arc<dyn DataChannel>) -> Result<()> {
        if !wait_connected(&self.state, CONNECT_TIMEOUT).await? {
            return Ok(());
        }
        tokio::select! {
            _ = self.state.closed() => return Ok(()),
            result = tokio::time::timeout(SIGNAL_TIMEOUT, wait_ready(ready.as_ref())) => {
                result.context("window video receiver readiness timed out")??;
            }
        }
        let mut payloads = [0; SLOTS];
        for (i, slot) in self.slots.iter().enumerate() {
            payloads[i] = negotiate_payload(&self.state, &slot.sender, &slot.playout_delay_id).await?;
        }
        // Driver back-pressure awaits individual RTP writes. Keep each
        // track ordered without making another window wait for its whole
        // access unit. The connection's pacer still owns aggregate traffic.
        let [a, b, c, d] = &self.slots;
        let send = async {
            tokio::join!(
                a.run(&self.state, payloads[0]),
                b.run(&self.state, payloads[1]),
                c.run(&self.state, payloads[2]),
                d.run(&self.state, payloads[3]),
            );
            bail!("all window video tracks have ended")
        };
        tokio::select! {
            _ = self.state.closed() => Ok(()),
            result = send => result,
            result = self.playback_reports(ready.as_ref()) => result,
            result = self.monitor() => result,
        }
    }

    async fn playback_reports(&self, channel: &dyn DataChannel) -> Result<()> {
        while let Some(event) = channel.poll().await {
            match event {
                DataChannelEvent::OnMessage(message) if !message.is_string => {
                    self.viewer_report(message.data.as_ref());
                }
                DataChannelEvent::OnClosing | DataChannelEvent::OnClose => break,
                _ => {}
            }
        }
        // Reports are optional once the initial readiness handshake succeeded.
        // Losing that channel must not stop working video or cause a spin.
        std::future::pending().await
    }

    fn viewer_report(&self, data: &[u8]) {
        if let [b'X', index] = data {
            // OnEnded is terminal for this SSRC, even when the viewer
            // detached before its notification reached us. fail is idempotent.
            if let Some(slot) = self.slots.get(usize::from(*index)) {
                (slot.fail)("the receiver's window video track ended".into());
            }
        } else {
            lock(&self.pressure).update(data, Instant::now());
        }
    }

    async fn monitor(&self) -> Result<()> {
        let mut last = [VideoCounters::default(); SLOTS];
        let mut previous = Instant::now();
        let mut load = GroupLoad::default();
        let mut budget = VideoBudget::new();
        let mut prior_motion = 0u8;
        loop {
            tokio::time::sleep(FEEDBACK_WINDOW).await;
            let current = Instant::now();
            let elapsed = current.duration_since(previous);
            previous = current;
            let mut totals = load.last;
            let mut busy = false;
            let mut motion = 0u8;
            for (index, slot) in self.slots.iter().enumerate() {
                let now = counters(&self.state, &slot.capture, &slot.frames);
                let old = std::mem::replace(&mut last[index], now);
                let charged = lock(&slot.lease).budget_requests(old.keyframe_requests, now.keyframe_requests, current);
                accumulate_traffic(&mut totals, old, now, charged);
                let sent = now.sent.saturating_sub(old.sent);
                if rate(old.sent, now.sent, elapsed).round() >= MOTION_FPS {
                    motion |= 1 << index;
                }
                let requests = now.keyframe_requests.saturating_sub(old.keyframe_requests);
                let dropped = now.capture.encoder_dropped.saturating_sub(old.capture.encoder_dropped);
                let waited = now.capture.encoder_busy.saturating_sub(old.capture.encoder_busy);
                busy |= dropped >= 2 || waited >= 5;
                if sent != 0 || requests != 0 || dropped != 0 {
                    tracing::info!(
                        slot = index, foreground = index == self.foreground.load(Ordering::Acquire),
                        sent_fps = %format!("{:.1}", rate(old.sent, now.sent, elapsed)),
                        mbit_per_s = %format!("{:.2}", rate(old.sent_bytes, now.sent_bytes, elapsed)*8e-6),
                        idr = now.sent_keyframes.saturating_sub(old.sent_keyframes),
                        skipped = now.skipped.saturating_sub(old.skipped),
                        encoder_dropped = dropped, encoder_busy = waited,
                        packets = now.packets.saturating_sub(old.packets),
                        repairs = now.repairs.saturating_sub(old.repairs),
                        target_fps = now.capture.target_fps, target_bps = now.capture.target_bps,
                        idle_repeats = now.capture.repeated.saturating_sub(old.capture.repeated),
                        mean_encode_us = mean_encode_us(old, now), requests, "independent window video"
                    );
                }
            }

            let moving = motion.count_ones() as usize;
            self.moving.store(moving, Ordering::Release);
            let competing = moving > 1 || self.competing.load(Ordering::Acquire);
            let pressure = window_budget(&mut budget, load.last, totals);
            let reduced = load.observe(totals, elapsed, busy || budget.percent < 100);
            let pressure_mask = if reduced {
                u8::MAX
            } else {
                lock(&self.pressure).current(current)
            };
            let limited = background_mask(
                motion,
                prior_motion,
                competing,
                pressure_mask,
                self.foreground.load(Ordering::Acquire),
            );
            if let Some(percent) = pressure {
                // Under sustained loss, keep headroom for recovery IDRs.
                let bps = BASE_PACING_BPS * u64::from(percent.max(75)) / 100;
                self.slots[0].frames.pacing_update.store(bps, Ordering::Release);
                tracing::info!(percent, pacing_bps = bps, moving, "adjusting independent video bitrate");
            }
            for (index, slot) in self.slots.iter().enumerate() {
                slot.reduce_background(limited & (1 << index) != 0);
                if let Some(percent) = pressure
                    && let Some(capture) = lock(&slot.capture).as_ref()
                    && let Err(error) = capture.set_bitrate_percent(percent)
                {
                    tracing::warn!(%error, index, "independent window bitrate change rejected");
                }
            }
            prior_motion = motion;
        }
    }
}

/// Keep the budget monotonic across visibility changes. A hidden track
/// waiting for a keyframe cannot supply evidence of congestion on its peers.
fn accumulate_traffic(totals: &mut VideoCounters, old: VideoCounters, now: VideoCounters, charged: u64) {
    let packets = now.packets.saturating_sub(old.packets);
    totals.packets += packets;
    totals.repairs += now.repairs.saturating_sub(old.repairs);
    totals.sent_bytes += now.sent_bytes.saturating_sub(old.sent_bytes);
    totals.overflows += now.overflows.saturating_sub(old.overflows);
    if packets > 0 {
        totals.keyframe_requests += charged;
    }
}

/// Only moving background windows can yield capacity. A static title bar,
/// a newly activated window and a single animated surface keep full cadence.
fn background_mask(motion: u8, previous: u8, competing: bool, pressure: u8, foreground: usize) -> u8 {
    if !competing {
        return 0;
    }
    motion & previous & pressure & !(1 << foreground)
}

#[derive(Default)]
struct PlaybackPressure {
    latest: Option<(u8, Instant)>,
}

impl PlaybackPressure {
    fn update(&mut self, data: &[u8], now: Instant) {
        if let [b'P', mask] = data
            && *mask < (1 << SLOTS)
        {
            self.latest = (*mask != 0).then_some((*mask, now));
        }
    }

    fn current(&self, now: Instant) -> u8 {
        self.latest
            .filter(|(_, at)| now.saturating_duration_since(*at) < PRESSURE_EXPIRY)
            .map_or(0, |(mask, _)| mask)
    }
}

/// A large repair burst followed by a request to abandon that picture
/// already constitutes two independent signs of pressure. Ordinary isolated
/// NACKs and a lone resize IDR still require a second stressed interval.
fn window_budget(budget: &mut VideoBudget, previous: VideoCounters, now: VideoCounters) -> Option<u32> {
    let packets = now.packets.saturating_sub(previous.packets);
    let repairs = now.repairs.saturating_sub(previous.repairs);
    if packets >= 100 && repairs >= 64 && repairs * 10 >= packets && now.keyframe_requests > previous.keyframe_requests
    {
        budget.pressure = budget.pressure.max(1);
    }
    budget.observe(previous, now)
}

/// Apply the existing 4K60 desktop bitrate target to the aggregate traffic.
/// It is a sustained-load signal, not a hard limit or an idle per-slot charge.
#[derive(Default)]
struct GroupLoad {
    last: VideoCounters,
    stressed: u8,
    quiet: u8,
    reduced: bool,
}

impl GroupLoad {
    fn observe(&mut self, now: VideoCounters, elapsed: Duration, busy: bool) -> bool {
        let bps = rate(self.last.sent_bytes, now.sent_bytes, elapsed) * 8.0;
        self.last = now;
        if busy || bps > 45_000_000.0 {
            self.quiet = 0;
            self.stressed = self.stressed.saturating_add(1);
            if self.stressed >= 2 {
                self.reduced = true;
            }
        } else {
            self.stressed = 0;
            self.quiet = self.quiet.saturating_add(1);
            if self.quiet >= 8 {
                self.reduced = false;
            }
        }
        self.reduced
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oink_foundation::window_share::WindowRect;

    fn geometry(revision: u64) -> WindowGeometry {
        WindowGeometry {
            revision,
            rtp_timestamp: None,
            rect: WindowRect {
                x: 0.0,
                y: 0.0,
                width: 640.0,
                height: 360.0,
            },
            width: 640,
            height: 360,
        }
    }

    #[test]
    fn stale_capture_cannot_reopen_a_slot_or_publish_its_anchor() {
        let mut lease = Lease::default();
        lease.open(geometry(4)).unwrap();
        assert!(lease.accepts(4));
        assert!(lease.open(geometry(5)).is_err());
        lease.visible = false;
        assert!(!lease.accepts(4));
        assert!(lease.current(4), "a pending first anchor survives minimizing");
        lease.first = None;
        assert!(!lease.current(4));
        assert!(lease.open(geometry(4)).is_err());
        lease.open(geometry(5)).unwrap();
        assert!(!lease.accepts(4));
        assert!(lease.accepts(5));
    }

    #[cfg(feature = "test-support")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn early_static_frame_is_retained_and_minimized_slots_are_quiet() -> Result<()> {
        use crate::receiver::WindowReceiver;
        use tokio::sync::mpsc::unbounded_channel;

        let fixture = include_bytes!("../../../tests/fixtures/extended-display-640x360.h264");
        let end = fixture
            .windows(5)
            .enumerate()
            .find(|(i, bytes)| *i > 0 && *bytes == [0, 0, 0, 1, 9])
            .context("fixture needs a second access unit")?
            .0;
        let frame = |revision| EncodedFrame {
            data: fixture[6..end].to_vec(),
            timestamp: Instant::now(),
            duration: Duration::from_micros(16_667),
            geometry: geometry(revision),
        };
        let (anchors, mut points) = unbounded_channel();
        let (frames, mut pictures) = unbounded_channel();
        let (errors, mut failed) = unbounded_channel();
        let sender = WindowSender::from_encoded(
            Arc::new(move |index, geometry| {
                let _ = anchors.send((index, geometry));
            }),
            Arc::new(move |slot, _| {
                let _ = errors.send(slot);
            }),
        )
        .await?;
        // An already open static window may have no later frame after ICE.
        lock(&sender.slot(3)?.lease).open(geometry(4))?;
        sender.push_encoded(3, frame(4))?;
        assert!(sender.slot(3)?.next().is_none(), "a pending window cannot send yet");
        sender.focus(3);
        sender.blur(1);
        assert_eq!(sender.group.foreground.load(Ordering::Acquire), 3);
        assert!(!sender.available(3));
        assert!(sender.available(0));
        let offer = sender.offer().await?;
        assert_eq!(offer.matches("a=sendonly").count(), SLOTS);
        let (receiver, answer) = WindowReceiver::answer(&offer, Arc::new(|_| {})).await?;
        let track = receiver.attach(
            3,
            None,
            Arc::new(move |picture| {
                let _ = frames.send(picture);
            }),
        )?;
        sender.answer(answer).await?;
        sender.publish_slot(3);
        let (index, first) = tokio::time::timeout(Duration::from_secs(5), points.recv())
            .await
            .with_context(|| {
                format!(
                    "no anchor; sender {:?}; receiver {:?}",
                    sender.counters(3),
                    track.counters()
                )
            })?
            .context("no anchor")?;
        assert_eq!((index, first.revision), (3, 4));
        track.update_anchor(first.rtp_timestamp.context("missing timestamp")?);
        let picture = tokio::time::timeout(Duration::from_secs(5), pictures.recv())
            .await
            .with_context(|| {
                format!(
                    "no static picture; sender {:?}; receiver {:?}",
                    sender.counters(3),
                    track.counters()
                )
            })?
            .context("no static picture")?;
        assert!(picture.keyframe);
        assert_eq!(Some(picture.rtp_timestamp), first.rtp_timestamp);

        // Deliberately overflow only slot zero's per-picture metadata.
        // The other track must still wake for its next single static frame.
        let markers = &sender.slot(0)?.markers;
        while markers.push(geometry(1)).is_ok() {}
        sender.push_encoded(0, frame(1))?;
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), failed.recv()).await?,
            Some(Some(0))
        );
        sender.stop_slot(0);
        assert!(!sender.available(0));
        assert!(sender.available(1));
        assert!(!sender.available(SLOTS));
        assert!(sender.push_encoded(0, frame(2)).is_err());

        sender.set_visible(3, false);
        sender.push_encoded(3, frame(4))?;
        assert_eq!(sender.counters(3).unwrap().queued, 1);
        sender.set_visible(3, true);
        sender.push_encoded(3, frame(4))?;
        let next = tokio::time::timeout(Duration::from_secs(5), pictures.recv())
            .await
            .with_context(|| {
                format!(
                    "no restored picture; sender {:?}; receiver {:?}",
                    sender.counters(3),
                    track.counters()
                )
            })?
            .context("no restored picture")?;
        assert!(next.keyframe);
        assert_ne!(next.rtp_timestamp, picture.rtp_timestamp);
        // Drop a few packets from a multi-packet IDR. The shared repair
        // pacer must still meet the frame assembler's recovery deadline.
        let before = track.counters().assembly.recovered_packets;
        sender.transport.wire_loss.store(3, Ordering::Release);
        sender.push_encoded(3, frame(4))?;
        let repaired = tokio::time::timeout(Duration::from_secs(3), pictures.recv())
            .await?
            .context("no repaired picture")?;
        assert_eq!(repaired.data, next.data);
        assert!(track.counters().assembly.recovered_packets >= before + 3);
        assert!(failed.try_recv().is_err());
        sender.stop_slot(3);
        assert!(sender.available(3));
        assert_eq!(sender.group.foreground.load(Ordering::Acquire), NO_FOCUS);
        assert!(sender.push_encoded(3, frame(4)).is_err());
        sender.close().await;
        receiver.close().await;
        Ok(())
    }

    #[test]
    fn pressure_yields_only_competing_background_motion() {
        assert_eq!(background_mask(4, 4, false, 4, NO_FOCUS), 0);
        assert_eq!(background_mask(4, 4, true, 4, NO_FOCUS), 4);
        assert_eq!(background_mask(15, 15, true, 4, 2), 0);
        assert_eq!(background_mask(15, 15, true, 4, 1), 4);
        assert_eq!(background_mask(7, 3, true, 15, 0), 2);
        assert_eq!(background_mask(15, 15, true, 0, 0), 0);
    }

    #[cfg(feature = "test-support")]
    #[tokio::test]
    async fn terminal_receiver_report_retires_one_transceiver_once() -> Result<()> {
        let (failed, mut errors) = tokio::sync::mpsc::unbounded_channel();
        let sender = WindowSender::from_encoded(
            Arc::new(|_, _| {}),
            Arc::new(move |index, _| {
                let _ = failed.send(index);
            }),
        )
        .await?;
        for index in [1, 3] {
            lock(&sender.slot(index)?.lease).open(geometry(1))?;
            sender.publish_slot(index);
        }
        for malformed in [&[b'X', 4][..], b"X", &[b'X', 3, 0], &[b'P', 8]] {
            sender.group.viewer_report(malformed);
        }
        assert!(errors.try_recv().is_err());
        for _ in 0..3 {
            sender.group.viewer_report(&[b'X', 3]);
        }
        assert_eq!(errors.try_recv(), Ok(Some(3)));
        assert!(errors.try_recv().is_err());
        sender.stop_slot(3);
        assert!(!sender.available(3));
        assert!(lock(&sender.slot(1)?.lease).accepts(1));
        // A notification arriving after close still prevents slot reuse.
        sender.group.viewer_report(&[b'X', 2]);
        assert!(!sender.available(2));
        assert!(sender.available(0));
        assert!(errors.try_recv().is_err());
        sender.close().await;
        Ok(())
    }

    #[cfg(feature = "test-support")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn receiver_reports_pressure_for_just_its_live_track() -> Result<()> {
        use crate::receiver::WindowReceiver;
        let sender = WindowSender::from_encoded(Arc::new(|_, _| {}), Arc::new(|_, _| {})).await?;
        let offer = sender.offer().await?;
        let (receiver, answer) = WindowReceiver::answer(&offer, Arc::new(|_| {})).await?;
        let track = receiver.attach(2, None, Arc::new(|_| {}))?;
        track.set_playback_pressure(true);
        sender.answer(answer).await?;
        async fn wait_for(sender: &WindowSender, expected: u8) -> Result<()> {
            tokio::time::timeout(Duration::from_secs(5), async {
                while lock(&sender.group.pressure).current(Instant::now()) != expected {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .context("window pressure report did not arrive")
        }
        wait_for(&sender, 4).await?;
        track.detach();
        // A five-second deadline is shorter than expiry and requires
        // receipt of the receiver's explicit pressure-clear message.
        wait_for(&sender, 0).await?;
        sender.close().await;
        receiver.close().await;
        Ok(())
    }

    #[test]
    fn pressure_reports_expire_release_and_ignore_malformed_masks() {
        let t = Instant::now();
        let mut reports = PlaybackPressure::default();
        reports.update(&[b'P', 0b1010], t);
        for malformed in [&[b'X', 0][..], &[b'P', 16], b"P", &[b'P', 15, 0]] {
            reports.update(malformed, t + Duration::from_secs(3));
        }
        assert_eq!(reports.current(t + Duration::from_secs(5)), 0b1010);
        assert_eq!(reports.current(t + PRESSURE_EXPIRY), 0);
        reports.update(&[b'P', 0b0101], t);
        reports.update(&[b'P', 0], t);
        assert_eq!(reports.current(t), 0);
    }

    #[cfg(feature = "test-support")]
    #[tokio::test]
    async fn temporary_disconnect_rearms_only_visible_windows_and_does_not_extend_the_grace_period() -> Result<()> {
        let (failed, mut errors) = tokio::sync::mpsc::unbounded_channel();
        let sender = WindowSender::from_encoded(
            Arc::new(|_, _| {}),
            Arc::new(move |index, _| {
                let _ = failed.send(index);
            }),
        )
        .await?;
        for i in 0..2 {
            lock(&sender.slot(i)?.lease).open(geometry(1))?;
            sender.publish_slot(i);
            lock(&sender.slot(i)?.frames.state).chain = Chain::Ready;
        }
        lock(&sender.slot(1)?.lease).visible = false;
        let handler = Handler(Arc::clone(&sender.group.state));
        let health = sender.group.state.interrupted_at.as_ref().unwrap();
        handler
            .on_connection_state_change(RTCPeerConnectionState::Disconnected)
            .await;
        let since = health.borrow().expect("outage has a start");
        tokio::task::yield_now().await;
        assert!(lock(&sender.slot(0)?.lease).interrupted);
        handler
            .on_connection_state_change(RTCPeerConnectionState::Disconnected)
            .await;
        assert_eq!(*health.borrow(), Some(since));
        handler
            .on_connection_state_change(RTCPeerConnectionState::Connected)
            .await;
        tokio::task::yield_now().await;
        assert!(!lock(&sender.slot(0)?.lease).interrupted);
        assert!(sender.slot(0)?.frames.take_keyframe_request());
        assert!(!sender.slot(1)?.frames.take_keyframe_request());
        assert!(errors.try_recv().is_err());
        // Simulate expiry without sleeping for five wall-clock seconds.
        health.send_replace(Some(tokio::time::Instant::now() - RECONNECT_GRACE));
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), errors.recv()).await?,
            Some(None)
        );
        sender.close().await;
        Ok(())
    }

    #[test]
    fn silent_tracks_do_not_charge_other_windows_for_keyframe_requests() {
        let mut total = VideoCounters::default();
        let blank = VideoCounters::default();
        let busy = VideoCounters { packets: 1200, ..blank };
        let idle = VideoCounters {
            keyframe_requests: 4,
            ..blank
        };
        accumulate_traffic(&mut total, blank, busy, 0);
        accumulate_traffic(&mut total, blank, idle, 4);
        assert_eq!(total.keyframe_requests, 0);
        assert_eq!(window_budget(&mut VideoBudget::new(), blank, total), None);
        let resumed = VideoCounters {
            packets: 20,
            keyframe_requests: 5,
            ..idle
        };
        accumulate_traffic(&mut total, idle, resumed, 1);
        assert_eq!(total.packets, 1220);
        assert_eq!(total.keyframe_requests, 1);
    }

    #[test]
    fn only_one_fresh_picture_request_per_restore_is_outside_the_budget() {
        let mut lease = Lease::default();
        lease.open(geometry(1)).unwrap();
        lease.published = true;
        let t = Instant::now();
        lease.visible = false;
        assert_eq!(lease.budget_requests(0, 7, t), 0);
        lease.visible = true;
        lease.resumed = Some((t, 7));
        assert_eq!(lease.budget_requests(2, 7, t), 0);
        assert_eq!(lease.budget_requests(7, 8, t), 0);
        assert_eq!(lease.budget_requests(8, 10, t), 2);
        lease.resumed = Some((t, 10));
        assert_eq!(lease.budget_requests(10, 13, t), 2);
        lease.resumed = Some((t, 13));
        assert_eq!(lease.budget_requests(13, 14, t + FEEDBACK_WINDOW * 3), 1);
    }

    #[test]
    fn heavy_loss_with_pli_reacts_at_once_and_restores_full_quality() {
        let mut budget = VideoBudget::new();
        let mut now = VideoCounters {
            packets: 1700,
            repairs: 341,
            ..Default::default()
        };
        assert_eq!(window_budget(&mut budget, VideoCounters::default(), now), None);
        let mut budget = VideoBudget::new();
        now.keyframe_requests = 1;
        assert_eq!(window_budget(&mut budget, VideoCounters::default(), now), Some(80));
        for _ in 0..12 {
            window_budget(&mut budget, now, now);
        }
        assert_eq!(budget.percent, 100);
    }

    #[test]
    fn one_keyframe_burst_does_not_lower_background_cadence() {
        let mut load = GroupLoad::default();
        let mut sample = VideoCounters::default();
        sample.sent_bytes += 6_000_000;
        assert!(!load.observe(sample, FEEDBACK_WINDOW, false));
        assert!(!load.observe(sample, FEEDBACK_WINDOW, false));
        sample.sent_bytes += 6_000_000;
        assert!(!load.observe(sample, FEEDBACK_WINDOW, false));
        sample.sent_bytes += 6_000_000;
        assert!(load.observe(sample, FEEDBACK_WINDOW, false));
        for _ in 0..7 {
            assert!(load.observe(sample, FEEDBACK_WINDOW, false));
        }
        assert!(!load.observe(sample, FEEDBACK_WINDOW, false));
        assert!(!load.observe(sample, FEEDBACK_WINDOW, true));
        assert!(load.observe(sample, FEEDBACK_WINDOW, true));
    }
}
