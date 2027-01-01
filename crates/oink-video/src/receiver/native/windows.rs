//! A single answer reserves four video tracks. Tracks belong to the connection;
//! windows can attach and detach without renegotiating or disturbing the others.
use super::{ErrorCallback, FrameCallback, ReceivedFrame, Receiver, ReceiverCounters, Slot, lock};
use anyhow::{Context, Result, ensure};
use oink_foundation::window_share::MAX_SDP_BYTES;
use std::sync::{Arc, Mutex, atomic::Ordering};

const TRACKS: usize = 4;

#[derive(Debug)]
pub struct WindowReceiver(Receiver);

impl WindowReceiver {
    /// Accept only the four tracks of a paired independent-window offer.
    pub async fn answer(offer: &str, on_error: ErrorCallback) -> Result<(Self, String)> {
        let slots = sources(offer)?
            .into_iter()
            .map(|ssrc| {
                Arc::new(Slot::new(Target::Window {
                    ssrc,
                    binding: Mutex::default(),
                }))
            })
            .collect();
        let (receiver, answer) = Receiver::open(offer, slots, on_error, None).await?;
        Ok((Self(receiver), answer))
    }

    /// The slot is not usable until its own first RTP timestamp arrives on the
    /// authenticated control stream. An earlier occupant may still have packets
    /// in flight on this same SSRC.
    pub fn attach(
        &self,
        slot: usize,
        first_rtp_timestamp: Option<u32>,
        on_frame: FrameCallback,
    ) -> Result<WindowTrack> {
        self.attach_with_error(slot, first_rtp_timestamp, on_frame, Arc::new(|_| {}))
    }

    /// End a single subscription if its own reader dies. The connection's
    /// error callback remains reserved for a failure of the whole transport.
    pub fn attach_with_error(
        &self,
        slot: usize,
        first_rtp_timestamp: Option<u32>,
        on_frame: FrameCallback,
        on_error: ErrorCallback,
    ) -> Result<WindowTrack> {
        let slot = self.0.state.slots.get(slot).context("invalid window video slot")?;
        let token = Arc::new(());
        {
            let mut binding = lock(slot.target.binding());
            ensure!(
                !self.0.state.closed.load(Ordering::Acquire),
                "window video receiver closed"
            );
            ensure!(!binding.ended, "window video track has ended");
            ensure!(binding.owner.is_none(), "window video slot already attached");
            binding.owner = Some(Owner {
                token: Arc::clone(&token),
                anchor: first_rtp_timestamp,
                passed: None,
                behind: false,
                overloaded: false,
                hidden: false,
                on_frame,
                on_error,
            });
        }
        slot.changed.notify_one();
        Ok(WindowTrack {
            slot: Arc::clone(slot),
            token,
        })
    }

    pub async fn close(&self) {
        self.0.close().await;
    }
}

/// A lease on a single track. Releasing an old lease cannot release the
/// replacement, even when the renderer is still shutting down in another task.
pub struct WindowTrack {
    slot: Arc<Slot>,
    token: Arc<()>,
}

impl std::fmt::Debug for WindowTrack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowTrack")
            .field("counters", &self.counters())
            .finish_non_exhaustive()
    }
}

impl WindowTrack {
    /// The first anchor opens the gate. A later one belongs to a regular geometry
    /// change: pictures go on meanwhile, and this only tells that one is missing.
    pub fn update_anchor(&self, timestamp: u32) {
        let mut binding = lock(self.slot.target.binding());
        if let Some(owner) = binding.owner.as_mut()
            && Arc::ptr_eq(&owner.token, &self.token)
            && owner.anchor != Some(timestamp)
        {
            owner.anchor = Some(timestamp);
            owner.behind = owner.passed.is_some_and(|passed| !reached(timestamp, passed));
            self.slot.changed.notify_one();
        }
    }

    pub fn detach(&self) {
        let mut binding = lock(self.slot.target.binding());
        if binding.owns(&self.token) {
            *binding = Binding::default();
            self.slot.changed.notify_one();
        }
    }

    pub fn request_keyframe(&self) {
        if lock(self.slot.target.binding()).owns(&self.token) {
            self.slot.keyframe_wanted.notify_one();
        }
    }

    /// A minimized or paused sender deliberately stops producing pictures.
    /// Stop asking for repairs until this same attachment is visible again.
    pub fn set_visible(&self, visible: bool) {
        let mut binding = lock(self.slot.target.binding());
        if let Some(owner) = binding.owner.as_mut()
            && Arc::ptr_eq(&owner.token, &self.token)
            && owner.hidden == visible
        {
            owner.hidden = !visible;
            owner.overloaded = false;
            self.slot.changed.notify_one();
        }
    }

    /// Playback overload belongs to this attachment only. A closing
    /// decoder must not throttle a new window that reused the same track.
    pub fn set_playback_pressure(&self, overloaded: bool) {
        let mut binding = lock(self.slot.target.binding());
        if let Some(owner) = binding.owner.as_mut()
            && Arc::ptr_eq(&owner.token, &self.token)
        {
            owner.overloaded = overloaded;
        }
    }

    /// Cumulative for this slot over the lifetime of the connection.
    pub fn counters(&self) -> ReceiverCounters {
        *lock(&self.slot.counters)
    }
}

impl Drop for WindowTrack {
    fn drop(&mut self) {
        self.detach();
    }
}

pub(super) enum Target {
    Display(FrameCallback),
    Window { ssrc: u32, binding: Mutex<Binding> },
}

impl Target {
    fn binding(&self) -> &Mutex<Binding> {
        match self {
            Self::Window { binding, .. } => binding,
            Self::Display(_) => unreachable!("a display has no window leases"),
        }
    }

    pub(super) fn ended(&self) -> bool {
        matches!(self, Self::Window { binding, .. } if lock(binding).ended)
    }

    /// Bad frame data retires only the current subscriber, not the underlying
    /// RTP reader. Only a permanent track end prevents a new attachment.
    pub(super) fn end(&self, permanent: bool) {
        let owner = {
            let mut binding = lock(self.binding());
            binding.ended |= permanent;
            binding.pending = None;
            binding.owner.take()
        };
        if let Some(owner) = owner {
            (owner.on_error)("window video track ended".into());
        }
    }

    pub(super) fn hidden(&self) -> bool {
        matches!(self,Self::Window{binding,..} if lock(binding).owner.as_ref().is_some_and(|o|o.hidden))
    }

    /// A later anchor was told, and its picture is not here yet.
    pub(super) fn behind(&self) -> bool {
        matches!(self,Self::Window{binding,..} if lock(binding).owner.as_ref().is_some_and(|o|!o.hidden && o.behind))
    }

    pub(super) fn overloaded(&self) -> bool {
        matches!(self, Self::Window{binding,..} if lock(binding).owner.as_ref().is_some_and(|o|!o.hidden && o.overloaded))
    }

    pub(super) fn accepts(&self, track: u32) -> bool {
        match self {
            Self::Display(_) => true,
            Self::Window { ssrc, .. } => *ssrc == track,
        }
    }

    /// Called only on the track reader, so an IDR waiting for its anchor is
    /// delivered before the next P-frame. Never call the renderer under lock.
    pub(super) fn update(&self, incoming: Option<ReceivedFrame>) -> Delivery {
        match self {
            Self::Display(callback) => {
                if let Some(frame) = incoming {
                    callback(frame);
                }
                Delivery::Playing
            }
            Self::Window { binding, .. } => {
                let (delivery, output) = lock(binding).update(incoming);
                if let Some((callback, frame)) = output {
                    callback(frame);
                }
                delivery
            }
        }
    }
}

struct Owner {
    token: Arc<()>,
    anchor: Option<u32>,
    /// The last picture that was passed on.
    passed: Option<u32>,
    behind: bool,
    overloaded: bool,
    hidden: bool,
    on_frame: FrameCallback,
    on_error: ErrorCallback,
}

/// RTP's 32-bit clock wraps.
fn reached(anchor: u32, timestamp: u32) -> bool {
    timestamp.wrapping_sub(anchor) < 0x8000_0000
}

#[derive(Default)]
pub(super) struct Binding {
    owner: Option<Owner>,
    ended: bool,
    // A static application may have sent its only frame before its viewer
    // opens. Keep it only as long as no newer picture has superseded it.
    pending: Option<ReceivedFrame>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Delivery {
    Idle,
    Waiting,
    Playing,
}

impl Binding {
    fn owns(&self, token: &Arc<()>) -> bool {
        self.owner
            .as_ref()
            .is_some_and(|owner| Arc::ptr_eq(&owner.token, token))
    }

    fn update(&mut self, frame: Option<ReceivedFrame>) -> (Delivery, Option<(FrameCallback, ReceivedFrame)>) {
        let frame = frame.or_else(|| self.pending.take());
        let Some((owner, anchor)) = self.owner.as_mut().and_then(|owner| owner.anchor.map(|ts| (owner, ts))) else {
            self.pending = frame.filter(|f| f.keyframe);
            return (Delivery::Idle, None);
        };
        self.pending = None;
        let frame = frame.filter(|f| owner.passed.is_some() || (f.keyframe && reached(anchor, f.rtp_timestamp)));
        if let Some(frame) = &frame {
            owner.passed = Some(frame.rtp_timestamp);
            owner.behind &= !reached(anchor, frame.rtp_timestamp);
        }
        let delivery = if owner.passed.is_some() {
            Delivery::Playing
        } else {
            Delivery::Waiting
        };
        (delivery, frame.map(|frame| (Arc::clone(&owner.on_frame), frame)))
    }
}

/// Each source advertises one primary SSRC per video section. The low two
/// bits identify its slot; neither SDP section order nor track arrival order
/// determines which of the user's local windows receives the picture.
fn sources(offer: &str) -> Result<[u32; TRACKS]> {
    ensure!(offer.len() <= MAX_SDP_BYTES, "invalid window video offer size");
    let mut slots = [0; TRACKS];
    let mut count = 0;
    let mut ready = false;
    let mut video = false;
    let mut current = None;
    for line in offer.lines() {
        if super::data_media_section(line) {
            ensure!(!ready, "duplicate window control channel");
            ready = true;
            video = false;
        } else if let Some(media) = line.strip_prefix("m=") {
            video = true;
            let mut fields = media.split_ascii_whitespace();
            ensure!(
                fields.next() == Some("video") && fields.next().is_some_and(|port| port != "0"),
                "expected an active video track"
            );
            current = None;
            count += 1;
        } else if let Some(value) = line.strip_prefix("a=ssrc:") {
            ensure!(video, "unexpected source outside a video section");
            let ssrc = value
                .split_ascii_whitespace()
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .filter(|s| *s != 0)
                .context("invalid window source")?;
            if current == Some(ssrc) {
                continue;
            }
            let slot = ssrc as usize & (TRACKS - 1);
            ensure!(current.is_none() && slots[slot] == 0, "ambiguous window source");
            current = Some(ssrc);
            slots[slot] = ssrc;
        }
    }
    ensure!(
        ready && count == TRACKS && !slots.contains(&0),
        "incomplete window video offer"
    );
    Ok(slots)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn source_order_does_not_assign_windows_and_each_source_is_required_once() {
        let offer = [11, 9, 8, 10]
            .map(|id| {
                format!("m=video 9 UDP/TLS/RTP/SAVPF 102\r\na=ssrc:{id} cname:video\r\na=ssrc:{id} msid:slot\r\n")
            })
            .join("");
        assert!(sources(&offer).is_err(), "the readiness channel is required");
        let offer = offer + "m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n";
        assert_eq!(sources(&offer).unwrap(), [8, 9, 10, 11]);
        assert!(sources(&offer.replace("ssrc:8 ", "ssrc:9 ")).is_err());
        assert!(sources(&offer.replace("ssrc:9 ", "ssrc:13 ").replace("ssrc:10 ", "ssrc:17 ")).is_err());
        assert!(sources(&offer.replacen("m=video", "m=audio", 1)).is_err());
        assert!(sources(&offer.replacen("m=video 9", "m=video 0", 1)).is_err());
        assert!(sources(&offer.replacen("ssrc:10 ", "ssrc:14 ", 1)).is_err());
        assert!(sources(&offer.replace("ssrc:11 ", "ssrc:0 ")).is_err());
    }

    fn received(timestamp: u32, keyframe: bool) -> ReceivedFrame {
        ReceivedFrame {
            data: vec![1],
            rtp_timestamp: timestamp,
            keyframe,
            width: 640,
            height: 360,
            first_packet: Instant::now(),
            completed: Instant::now(),
        }
    }

    fn owner(anchor: Option<u32>) -> Owner {
        Owner {
            token: Arc::new(()),
            anchor,
            passed: None,
            behind: false,
            overloaded: false,
            hidden: false,
            on_frame: Arc::new(|_| {}),
            on_error: Arc::new(|_| {}),
        }
    }

    #[test]
    fn late_pressure_cannot_slow_down_the_next_owner_of_a_reused_track() {
        let first = owner(Some(123));
        let token = Arc::clone(&first.token);
        let slot = Arc::new(Slot::new(Target::Window {
            ssrc: 1,
            binding: Mutex::new(Binding {
                owner: Some(first),
                ..Default::default()
            }),
        }));
        let track = WindowTrack {
            slot: Arc::clone(&slot),
            token,
        };
        track.set_playback_pressure(true);
        assert!(slot.target.overloaded());
        track.set_visible(false);
        assert!(slot.target.hidden());
        assert!(!slot.target.overloaded());
        track.set_visible(true);
        assert!(!slot.target.hidden());
        track.detach();
        assert!(!slot.target.overloaded());
        lock(slot.target.binding()).owner = Some(owner(Some(456)));
        track.set_playback_pressure(true);
        assert!(!slot.target.overloaded());
    }

    #[test]
    fn a_dead_track_only_notifies_its_current_owner_once() {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let sink = Arc::clone(&count);
        let mut live = owner(Some(1));
        live.on_error = Arc::new(move |_| {
            sink.fetch_add(1, Ordering::Relaxed);
        });
        let target = Target::Window {
            ssrc: 1,
            binding: Mutex::new(Binding {
                owner: Some(live),
                ..Default::default()
            }),
        };
        let sibling = Target::Window {
            ssrc: 2,
            binding: Mutex::new(Binding {
                owner: Some(owner(Some(1))),
                ..Default::default()
            }),
        };
        target.end(true);
        target.end(true);
        assert_eq!(count.load(Ordering::Relaxed), 1);
        assert!(lock(target.binding()).ended);
        assert_eq!(sibling.update(Some(received(1, true))), Delivery::Playing);
    }

    #[test]
    fn damaged_frames_do_not_consume_a_track_forever() {
        let target = Target::Window {
            ssrc: 1,
            binding: Mutex::new(Binding {
                owner: Some(owner(Some(1))),
                ..Default::default()
            }),
        };
        target.end(false);
        assert!(!target.ended());
        assert!(lock(target.binding()).owner.is_none());
        lock(target.binding()).owner = Some(owner(Some(333)));
        assert_eq!(target.update(Some(received(222, true))), Delivery::Waiting);
        assert_eq!(target.update(Some(received(333, true))), Delivery::Playing);
    }

    #[test]
    fn a_late_anchor_delivers_a_static_picture_but_not_a_broken_reference_chain() {
        let mut binding = Binding::default();
        assert_eq!(binding.update(Some(received(120, true))).0, Delivery::Idle);
        binding.owner = Some(owner(None));
        assert_eq!(binding.update(None).0, Delivery::Idle);
        binding.owner.as_mut().unwrap().anchor = Some(120);
        assert_eq!(binding.update(None).1.unwrap().1.rtp_timestamp, 120);
        assert!(binding.update(None).1.is_none());
        assert!(binding.update(Some(received(150, false))).1.is_some());

        let mut binding = Binding::default();
        binding.update(Some(received(200, true)));
        binding.update(Some(received(201, false)));
        binding.owner = Some(owner(Some(200)));
        assert_eq!(binding.update(None).0, Delivery::Waiting);
        assert!(binding.update(Some(received(202, false))).1.is_none());
        assert!(binding.update(Some(received(203, true))).1.is_some());
    }

    #[test]
    fn a_later_anchor_misses_its_picture_until_it_is_here_and_then_never_again() {
        let first = owner(Some(100));
        let token = Arc::clone(&first.token);
        let slot = Arc::new(Slot::new(Target::Window {
            ssrc: 1,
            binding: Mutex::new(Binding {
                owner: Some(first),
                ..Default::default()
            }),
        }));
        let track = WindowTrack {
            slot: Arc::clone(&slot),
            token,
        };
        let passes = |frame| lock(slot.target.binding()).update(Some(frame)).1.is_some();
        assert_eq!(slot.target.update(None), Delivery::Waiting);
        assert!(!slot.target.behind(), "the first picture has its own wait");
        assert!(passes(received(100, true)));
        track.update_anchor(200);
        assert!(slot.target.behind());
        assert!(passes(received(150, false)), "earlier ones go on");
        assert!(slot.target.behind());
        track.set_visible(false);
        assert!(!slot.target.behind(), "a hidden window sends none");
        track.set_visible(true);
        assert!(passes(received(200, true)));
        assert!(!slot.target.behind());
        // Hours later the clock has turned by half.
        let late = 200 + 0x8000_0000;
        assert!(passes(received(late, false)));
        track.update_anchor(200);
        assert!(!slot.target.behind());
        // The picture can be faster than the message that names it.
        assert!(passes(received(late + 100, true)));
        track.update_anchor(late + 100);
        assert!(!slot.target.behind());
        assert_eq!(slot.target.update(None), Delivery::Playing);
    }

    #[test]
    fn reused_slot_rejects_old_pictures_across_timestamp_wrap() {
        let mut binding = Binding::default();
        binding.update(Some(received(u32::MAX - 1, true)));
        binding.owner = Some(owner(Some(2)));
        assert_eq!(binding.update(None).0, Delivery::Waiting);
        assert!(binding.update(Some(received(u32::MAX, true))).1.is_none());
        assert!(binding.update(Some(received(3, false))).1.is_none());
        assert!(binding.update(Some(received(4, true))).1.is_some());
        binding.owner = Some(owner(Some(u32::MAX - 1)));
        assert!(binding.update(Some(received(1, true))).1.is_some());
    }
}
