//! RTP packets to frames without a jitter buffer. A frame leaves the moment
//! its last packet is in. A missing packet is asked for again at once; if it
//! does not come back in time, the receiver starts over at the next keyframe.
//! Frames are only ever delivered in an unbroken chain from a keyframe, so the
//! decoder never sees a picture whose references it lacks.

use super::h264::{self, AccessUnit};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Ask again for a packet that has not come back yet.
const RETRY_AFTER: Duration = Duration::from_millis(15);
/// Stop waiting for retransmissions. A requested keyframe takes about as long
/// to arrive as two more attempts would, and always ends the wait.
const GIVE_UP_AFTER: Duration = Duration::from_millis(40);
/// More missing packets than this is a burst that retransmission will not
/// fill in time. Large enough for the tail of a keyframe that overflowed the
/// socket's receive buffer (64 KB by default on Windows).
const MAX_MISSING: usize = 256;
/// Bounds on what is held while a frame is incomplete or blocked.
const MAX_HELD_PACKETS: usize = 8192;
const MAX_HELD_BYTES: usize = 16 * 1024 * 1024;

/// One received RTP packet of the video stream.
#[derive(Debug)]
pub(crate) struct Packet<P> {
    pub sequence: u16,
    pub timestamp: u32,
    pub marker: bool,
    pub payload: P,
}

/// One complete access unit, in decoding order after its predecessor.
#[derive(Debug)]
pub(crate) struct Frame {
    pub unit: AccessUnit,
    pub rtp_timestamp: u32,
    pub keyframe: bool,
    /// Arrival of the frame's earliest and last packets.
    pub first_packet: Instant,
    pub completed: Instant,
}

#[derive(Debug)]
pub(crate) enum Output {
    Frame(Frame),
    /// Sequence numbers to ask the sender for again.
    Retransmit(Vec<u16>),
    /// Nothing held can be decoded any more: ask the sender for a keyframe.
    KeyframeNeeded,
}

/// Cumulative counts since the receiver started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AssemblyCounters {
    /// Frames delivered, keyframes included.
    pub frames: u64,
    pub keyframes: u64,
    /// Packets asked for again (each attempt counts).
    pub retransmit_requests: u64,
    /// Missing packets that arrived after being asked for.
    pub recovered_packets: u64,
    /// Times the receiver gave up and started over at a keyframe.
    pub restarts: u64,
    /// Packets that could not be used: before a keyframe, or duplicates.
    pub unused_packets: u64,
}

struct Held<P> {
    timestamp: u32,
    marker: bool,
    payload: P,
    arrived: Instant,
}

struct Missing {
    since: Instant,
    asked: Instant,
}

pub(crate) struct Assembler<P> {
    held: BTreeMap<u64, Held<P>>,
    held_bytes: usize,
    /// The newest packet seen, as an unwrapped sequence number.
    newest: Option<u64>,
    /// The first packet of the next frame; `None` until a keyframe opens.
    next: Option<u64>,
    /// The next delivered frame must be a keyframe.
    needs_keyframe: bool,
    missing: BTreeMap<u64, Missing>,
    counters: AssemblyCounters,
}

impl<P: AsRef<[u8]>> Assembler<P> {
    pub fn new() -> Self {
        Self {
            held: BTreeMap::new(),
            held_bytes: 0,
            newest: None,
            next: None,
            needs_keyframe: true,
            missing: BTreeMap::new(),
            counters: AssemblyCounters::default(),
        }
    }

    pub fn counters(&self) -> AssemblyCounters {
        self.counters
    }

    /// No frame can be delivered before a keyframe arrives.
    pub fn waiting_for_keyframe(&self) -> bool {
        self.needs_keyframe
    }

    /// When [`Self::poll`] next has something to do.
    pub fn deadline(&self) -> Option<Instant> {
        self.missing
            .values()
            .map(|missing| (missing.since + GIVE_UP_AFTER).min(missing.asked + RETRY_AFTER))
            .min()
    }

    pub fn push(&mut self, packet: Packet<P>, now: Instant) -> Vec<Output> {
        let mut outputs = Vec::new();
        let sequence = self.unwrap_sequence(packet.sequence);
        match self.next {
            // Only a keyframe's first packet can open the stream.
            None if !h264::opens_keyframe(packet.payload.as_ref()) => {
                self.counters.unused_packets += 1;
                return outputs;
            }
            None => self.next = Some(sequence),
            Some(next) if sequence < next => {
                self.counters.unused_packets += 1;
                return outputs;
            }
            Some(_) => {}
        }
        let bytes = packet.payload.as_ref().len();
        if self.held.contains_key(&sequence) {
            self.counters.unused_packets += 1;
            return outputs;
        }
        if self.held.len() >= MAX_HELD_PACKETS || self.held_bytes + bytes > MAX_HELD_BYTES {
            self.restart(sequence, now, &mut outputs);
            return outputs;
        }
        self.held.insert(
            sequence,
            Held {
                timestamp: packet.timestamp,
                marker: packet.marker,
                payload: packet.payload,
                arrived: now,
            },
        );
        self.held_bytes += bytes;
        if self.missing.remove(&sequence).is_some() {
            self.counters.recovered_packets += 1;
        }
        self.deliver(now, &mut outputs);
        self.review_missing(now, &mut outputs);
        outputs
    }

    /// Retries or abandons packets that are still missing at `now`.
    pub fn poll(&mut self, now: Instant) -> Vec<Output> {
        let mut outputs = Vec::new();
        self.review_missing(now, &mut outputs);
        outputs
    }

    /// The decoder lost its place: deliver nothing until the next keyframe.
    pub fn require_keyframe(&mut self) {
        self.held.clear();
        self.held_bytes = 0;
        self.missing.clear();
        self.next = None;
        self.needs_keyframe = true;
    }

    fn unwrap_sequence(&mut self, sequence: u16) -> u64 {
        let unwrapped = match self.newest {
            // Leave room below for packets older than the first one seen.
            None => (1 << 32) | u64::from(sequence),
            Some(newest) => {
                let ahead = sequence.wrapping_sub(newest as u16) as i16;
                newest.wrapping_add_signed(i64::from(ahead))
            }
        };
        if self.newest.is_none_or(|newest| unwrapped > newest) {
            self.newest = Some(unwrapped);
        }
        unwrapped
    }

    /// Delivers every frame that is complete and directly follows the last one.
    fn deliver(&mut self, now: Instant, outputs: &mut Vec<Output>) {
        while let Some(next) = self.next {
            let Some(first) = self.held.get(&next) else {
                return;
            };
            let timestamp = first.timestamp;
            let mut last = None;
            let mut sequence = next;
            while let Some(held) = self.held.get(&sequence) {
                if held.timestamp != timestamp {
                    // A new timestamp without a marker in front still ends the frame.
                    last = Some(sequence - 1);
                    break;
                }
                if held.marker {
                    last = Some(sequence);
                    break;
                }
                sequence += 1;
            }
            let Some(last) = last else {
                return;
            };
            let packets: Vec<Held<P>> = (next..=last)
                .map(|sequence| self.held.remove(&sequence).expect("the frame was contiguous"))
                .collect();
            self.held_bytes -= packets.iter().map(|held| held.payload.as_ref().len()).sum::<usize>();
            self.next = Some(last + 1);
            let unit = match h264::depacketize(packets.iter().map(|held| held.payload.as_ref())) {
                Ok(unit) => unit,
                Err(reason) => {
                    tracing::debug!(reason, "received video frame could not be rebuilt");
                    self.restart(last + 1, now, outputs);
                    return;
                }
            };
            let keyframe = unit.is_keyframe();
            if self.needs_keyframe && !keyframe {
                self.restart(last + 1, now, outputs);
                return;
            }
            self.needs_keyframe = false;
            self.counters.frames += 1;
            self.counters.keyframes += u64::from(keyframe);
            outputs.push(Output::Frame(Frame {
                unit,
                rtp_timestamp: timestamp,
                keyframe,
                first_packet: packets.iter().map(|held| held.arrived).min().unwrap_or(now),
                completed: now,
            }));
        }
    }

    fn review_missing(&mut self, now: Instant, outputs: &mut Vec<Output>) {
        let (Some(next), Some(&newest_held)) = (self.next, self.held.keys().next_back()) else {
            self.missing.clear();
            return;
        };
        let span = (newest_held - next + 1) as usize;
        if span == self.held.len() {
            // Everything up to the newest packet is here; the rest is still on its way.
            self.missing.clear();
            return;
        }
        if span - self.held.len() > MAX_MISSING {
            self.restart(next + 1, now, outputs);
            return;
        }
        let absent: Vec<u64> = (next..newest_held)
            .filter(|sequence| !self.held.contains_key(sequence))
            .collect();
        self.missing
            .retain(|sequence, _| absent.binary_search(sequence).is_ok());
        let mut ask = Vec::new();
        for sequence in absent {
            let missing = self.missing.entry(sequence).or_insert_with(|| {
                ask.push(sequence as u16);
                Missing { since: now, asked: now }
            });
            if now.duration_since(missing.since) >= GIVE_UP_AFTER {
                self.restart(next + 1, now, outputs);
                return;
            }
            if now.duration_since(missing.asked) >= RETRY_AFTER {
                missing.asked = now;
                ask.push(sequence as u16);
            }
        }
        if !ask.is_empty() {
            self.counters.retransmit_requests += ask.len() as u64;
            outputs.push(Output::Retransmit(ask));
        }
    }

    /// Abandons the chain. If a keyframe's first packet at or after `from` is
    /// already held, the stream continues there (a resize sends one unasked);
    /// otherwise everything held is dropped and a keyframe is requested.
    fn restart(&mut self, from: u64, now: Instant, outputs: &mut Vec<Output>) {
        self.counters.restarts += 1;
        let resume = self
            .held
            .range(from..)
            .rev()
            .find(|(_, held)| h264::opens_keyframe(held.payload.as_ref()))
            .map(|(&sequence, _)| sequence);
        let Some(resume) = resume else {
            self.require_keyframe();
            outputs.push(Output::KeyframeNeeded);
            return;
        };
        let kept = self.held.split_off(&resume);
        self.held = kept;
        self.held_bytes = self.held.values().map(|held| held.payload.as_ref().len()).sum();
        self.missing.clear();
        self.next = Some(resume);
        self.needs_keyframe = true;
        self.deliver(now, outputs);
        self.review_missing(now, outputs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: u32 = 9_000;

    /// A keyframe as the sender packs it: parameter sets aggregated, then the
    /// IDR slice in `fragments` FU-A packets.
    fn keyframe(first: u16, timestamp: u32, fragments: u16) -> Vec<Packet<Vec<u8>>> {
        let mut packets = vec![Packet {
            sequence: first,
            timestamp,
            marker: false,
            payload: vec![0x78, 0, 2, 0x67, 1, 0, 2, 0x68, 2],
        }];
        for index in 0..fragments {
            let edge = if index == 0 { 0x80 } else { 0 } | if index + 1 == fragments { 0x40 } else { 0 };
            packets.push(Packet {
                sequence: first.wrapping_add(1 + index),
                timestamp,
                marker: index + 1 == fragments,
                payload: vec![0x7c, edge | 5, index as u8],
            });
        }
        packets
    }

    /// A delta frame of `count` single-NAL packets.
    fn delta(first: u16, timestamp: u32, count: u16) -> Vec<Packet<Vec<u8>>> {
        (0..count)
            .map(|index| Packet {
                sequence: first.wrapping_add(index),
                timestamp,
                marker: index + 1 == count,
                payload: vec![0x41, index as u8, (timestamp / 1500) as u8],
            })
            .collect()
    }

    fn frames(outputs: &[Output]) -> Vec<(u32, bool)> {
        outputs
            .iter()
            .filter_map(|output| match output {
                Output::Frame(frame) => Some((frame.rtp_timestamp, frame.keyframe)),
                _ => None,
            })
            .collect()
    }

    fn asked(outputs: &[Output]) -> Vec<u16> {
        outputs
            .iter()
            .filter_map(|output| match output {
                Output::Retransmit(sequences) => Some(sequences.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    fn restarted(outputs: &[Output]) -> bool {
        outputs.iter().any(|output| matches!(output, Output::KeyframeNeeded))
    }

    fn feed(assembler: &mut Assembler<Vec<u8>>, packets: Vec<Packet<Vec<u8>>>, now: Instant) -> Vec<Output> {
        packets
            .into_iter()
            .flat_map(|packet| assembler.push(packet, now))
            .collect()
    }

    #[test]
    fn each_frame_leaves_with_its_last_packet_and_nothing_is_asked_for() {
        let mut assembler = Assembler::new();
        let start = Instant::now();
        let mut key = keyframe(100, KEY, 3);
        let last = key.pop().unwrap();
        let before = feed(&mut assembler, key, start);
        assert!(before.is_empty(), "an incomplete frame is neither delivered nor chased");
        let outputs = assembler.push(last, start + Duration::from_millis(2));
        let [Output::Frame(frame)] = &outputs[..] else {
            panic!("expected exactly the keyframe, got {outputs:?}");
        };
        assert!(frame.keyframe);
        assert_eq!(frame.rtp_timestamp, KEY);
        assert_eq!(
            (frame.first_packet, frame.completed),
            (start, start + Duration::from_millis(2))
        );
        assert_eq!(
            frame.unit.data,
            [
                &[0, 0, 0, 1, 0x67, 1][..],
                &[0, 0, 0, 1, 0x68, 2],
                &[0, 0, 0, 1, 0x65, 0, 1, 2]
            ]
            .concat()
        );
        let outputs = feed(&mut assembler, delta(104, KEY + 1500, 2), start);
        assert_eq!(frames(&outputs), [(KEY + 1500, false)]);
        assert_eq!(assembler.deadline(), None);
        assert_eq!(
            assembler.counters(),
            AssemblyCounters {
                frames: 2,
                keyframes: 1,
                ..Default::default()
            }
        );
    }

    #[test]
    fn nothing_is_delivered_before_a_keyframe_opens_the_stream() {
        let mut assembler = Assembler::new();
        let now = Instant::now();
        assert!(assembler.waiting_for_keyframe());
        assert!(feed(&mut assembler, delta(10, 1500, 2), now).is_empty());
        let outputs = feed(&mut assembler, keyframe(12, 3000, 1), now);
        assert_eq!(frames(&outputs), [(3000, true)]);
        assert!(!assembler.waiting_for_keyframe());
        assert_eq!(assembler.counters().unused_packets, 2);
    }

    #[test]
    fn a_missing_packet_is_asked_for_at_once_and_later_frames_wait_behind_it() {
        let mut assembler = Assembler::new();
        let start = Instant::now();
        feed(&mut assembler, keyframe(0, KEY, 1), start);
        let mut first = delta(2, KEY + 1500, 3);
        let lost = first.remove(1);
        let outputs = feed(&mut assembler, first, start);
        assert_eq!(
            asked(&outputs),
            [3],
            "the hole is visible once the packet behind it arrives"
        );
        assert!(frames(&outputs).is_empty());
        // The next frame is complete but depends on the blocked one.
        let outputs = feed(&mut assembler, delta(5, KEY + 3000, 1), start);
        assert!(
            outputs.is_empty(),
            "one request per missing packet until the retry time"
        );
        let outputs = assembler.push(lost, start + Duration::from_millis(7));
        assert_eq!(frames(&outputs), [(KEY + 1500, false), (KEY + 3000, false)]);
        assert_eq!(assembler.deadline(), None);
        let counters = assembler.counters();
        assert_eq!(
            (
                counters.retransmit_requests,
                counters.recovered_packets,
                counters.restarts
            ),
            (1, 1, 0)
        );
    }

    #[test]
    fn an_unanswered_request_is_repeated_and_then_abandoned_for_a_keyframe() {
        let mut assembler = Assembler::new();
        let start = Instant::now();
        feed(&mut assembler, keyframe(0, KEY, 1), start);
        let mut blocked = delta(2, KEY + 1500, 2);
        blocked.remove(0);
        assert_eq!(asked(&feed(&mut assembler, blocked, start)), [2]);
        assert_eq!(assembler.deadline(), Some(start + RETRY_AFTER));
        assert!(
            assembler
                .poll(start + RETRY_AFTER - Duration::from_millis(1))
                .is_empty()
        );
        assert_eq!(asked(&assembler.poll(start + RETRY_AFTER)), [2]);
        assert_eq!(assembler.deadline(), Some(start + RETRY_AFTER * 2));
        assert_eq!(asked(&assembler.poll(start + RETRY_AFTER * 2)), [2]);
        assert_eq!(assembler.deadline(), Some(start + GIVE_UP_AFTER));
        let outputs = assembler.poll(start + GIVE_UP_AFTER);
        assert!(restarted(&outputs) && frames(&outputs).is_empty());
        assert!(assembler.waiting_for_keyframe());
        assert_eq!(assembler.deadline(), None);
        // The late packet and the frames that depended on it are no use now.
        let late = Instant::now() + GIVE_UP_AFTER;
        assert!(feed(&mut assembler, delta(2, KEY + 1500, 1), late).is_empty());
        assert!(feed(&mut assembler, delta(4, KEY + 3000, 2), late).is_empty());
        let outputs = feed(&mut assembler, keyframe(6, KEY + 4500, 2), late);
        assert_eq!(frames(&outputs), [(KEY + 4500, true)]);
        assert_eq!(assembler.counters().restarts, 1);
    }

    #[test]
    fn a_burst_too_large_to_fill_in_time_goes_straight_to_a_keyframe() {
        let mut assembler = Assembler::new();
        let now = Instant::now();
        feed(&mut assembler, keyframe(0, KEY, 1), now);
        let far = 2 + MAX_MISSING as u16 + 1;
        let outputs = feed(&mut assembler, delta(far, KEY + 1500, 1), now);
        assert!(restarted(&outputs));
        assert!(asked(&outputs).is_empty());
        // One packet fewer is still worth asking for.
        let mut assembler = Assembler::new();
        feed(&mut assembler, keyframe(0, KEY, 1), now);
        let outputs = feed(&mut assembler, delta(far - 1, KEY + 1500, 1), now);
        assert!(!restarted(&outputs));
        assert_eq!(asked(&outputs).len(), MAX_MISSING);
    }

    #[test]
    fn a_keyframe_already_held_behind_a_lost_frame_continues_without_a_request() {
        let mut assembler = Assembler::new();
        let start = Instant::now();
        feed(&mut assembler, keyframe(0, KEY, 1), start);
        // Packet 2 (a whole delta frame) never arrives; a keyframe follows unasked.
        let mut next = keyframe(3, KEY + 3000, 3);
        let tail = next.pop().unwrap();
        let outputs = feed(&mut assembler, next, start);
        assert_eq!(asked(&outputs), [2]);
        assert!(frames(&outputs).is_empty());
        // Giving up on packet 2 moves to the held keyframe, which still lacks its tail.
        let outputs = assembler.poll(start + GIVE_UP_AFTER);
        assert!(!restarted(&outputs) && frames(&outputs).is_empty());
        assert!(assembler.waiting_for_keyframe());
        let outputs = assembler.push(tail, start + GIVE_UP_AFTER);
        assert_eq!(frames(&outputs), [(KEY + 3000, true)]);
        assert!(!restarted(&outputs));
        assert_eq!(assembler.counters().restarts, 1);
        // The abandoned packet is of no use afterwards.
        assert!(feed(&mut assembler, delta(2, KEY + 1500, 1), start + GIVE_UP_AFTER).is_empty());
    }

    #[test]
    fn a_broken_keyframe_does_not_resume_at_itself() {
        let mut assembler = Assembler::new();
        let start = Instant::now();
        feed(&mut assembler, keyframe(0, KEY, 1), start);
        // The next keyframe opens at the head of the chain but loses its middle for good.
        let mut broken = keyframe(2, KEY + 1500, 3);
        broken.remove(2);
        assert_eq!(asked(&feed(&mut assembler, broken, start)), [4]);
        let outputs = assembler.poll(start + GIVE_UP_AFTER);
        assert!(restarted(&outputs), "nothing later is held: a keyframe is requested");
        assert!(assembler.waiting_for_keyframe());
    }

    #[test]
    fn a_lost_marker_packet_blocks_only_until_it_returns() {
        let mut assembler = Assembler::new();
        let now = Instant::now();
        feed(&mut assembler, keyframe(0, KEY, 1), now);
        let mut first = delta(2, KEY + 1500, 2);
        let marker = first.pop().unwrap();
        feed(&mut assembler, first, now);
        let outputs = feed(&mut assembler, delta(4, KEY + 3000, 2), now);
        assert_eq!(asked(&outputs), [3]);
        assert!(frames(&outputs).is_empty());
        let outputs = assembler.push(marker, now);
        assert_eq!(frames(&outputs), [(KEY + 1500, false), (KEY + 3000, false)]);
    }

    #[test]
    fn a_frame_without_a_marker_ends_where_the_next_timestamp_begins() {
        let mut assembler = Assembler::new();
        let now = Instant::now();
        feed(&mut assembler, keyframe(0, KEY, 1), now);
        let mut unmarked = delta(2, KEY + 1500, 2);
        unmarked[1].marker = false;
        assert!(feed(&mut assembler, unmarked, now).is_empty());
        let outputs = feed(&mut assembler, delta(4, KEY + 3000, 1), now);
        assert_eq!(frames(&outputs), [(KEY + 1500, false), (KEY + 3000, false)]);
    }

    #[test]
    fn sequence_numbers_wrap_without_losing_order() {
        let mut assembler = Assembler::new();
        let now = Instant::now();
        let outputs = feed(&mut assembler, keyframe(65_533, KEY, 1), now);
        assert_eq!(frames(&outputs), [(KEY, true)]);
        // 65535, 0, 1 with the middle packet arriving last.
        let mut wrapped = delta(65_535, KEY + 1500, 3);
        let middle = wrapped.remove(1);
        let outputs = feed(&mut assembler, wrapped, now);
        assert_eq!(asked(&outputs), [0]);
        assert_eq!(frames(&assembler.push(middle, now)), [(KEY + 1500, false)]);
        let outputs = feed(&mut assembler, delta(2, KEY + 3000, 1), now);
        assert_eq!(frames(&outputs), [(KEY + 3000, false)]);
    }

    #[test]
    fn duplicates_and_packets_of_delivered_frames_are_ignored() {
        let mut assembler = Assembler::new();
        let now = Instant::now();
        feed(&mut assembler, keyframe(0, KEY, 1), now);
        assert!(feed(&mut assembler, keyframe(0, KEY, 1), now).is_empty());
        let mut frame = delta(2, KEY + 1500, 2);
        let last = frame.pop().unwrap();
        feed(&mut assembler, frame, now);
        assert!(feed(&mut assembler, delta(2, KEY + 1500, 1), now).is_empty());
        assert_eq!(frames(&assembler.push(last, now)), [(KEY + 1500, false)]);
        assert_eq!(assembler.counters().unused_packets, 3);
    }

    #[test]
    fn a_chain_that_does_not_start_with_a_keyframe_is_refused() {
        let mut assembler = Assembler::new();
        let now = Instant::now();
        // Parameter sets followed by a delta slice: it opens like a keyframe but is none.
        let outputs = feed(
            &mut assembler,
            vec![
                Packet {
                    sequence: 0,
                    timestamp: KEY,
                    marker: false,
                    payload: vec![0x78, 0, 2, 0x67, 1, 0, 2, 0x68, 2],
                },
                Packet {
                    sequence: 1,
                    timestamp: KEY,
                    marker: true,
                    payload: vec![0x41, 1],
                },
            ],
            now,
        );
        assert!(restarted(&outputs) && frames(&outputs).is_empty());
        assert!(assembler.waiting_for_keyframe());
    }

    #[test]
    fn a_frame_that_cannot_be_rebuilt_restarts_at_a_keyframe() {
        let mut assembler = Assembler::new();
        let now = Instant::now();
        feed(&mut assembler, keyframe(0, KEY, 1), now);
        // A fragment that ends without ever starting.
        let outputs = assembler.push(
            Packet {
                sequence: 2,
                timestamp: KEY + 1500,
                marker: true,
                payload: vec![0x7c, 0x41, 7],
            },
            now,
        );
        assert!(restarted(&outputs));
        let outputs = feed(&mut assembler, keyframe(3, KEY + 3000, 1), now);
        assert_eq!(frames(&outputs), [(KEY + 3000, true)]);
    }

    #[test]
    fn the_decoder_can_send_the_stream_back_to_a_keyframe() {
        let mut assembler = Assembler::new();
        let now = Instant::now();
        feed(&mut assembler, keyframe(0, KEY, 1), now);
        assembler.require_keyframe();
        assert!(assembler.waiting_for_keyframe());
        assert!(feed(&mut assembler, delta(2, KEY + 1500, 1), now).is_empty());
        assert_eq!(
            frames(&feed(&mut assembler, keyframe(3, KEY + 3000, 1), now)),
            [(KEY + 3000, true)]
        );
    }
}
