//! Throwaway: what the packet guard does, how often the receiver is heard, and how long a picture
//! waits before it leaves.
use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Then the guard only counts and holds nothing back.
static OFF: LazyLock<bool> = LazyLock::new(|| std::env::var_os("TRIAL_GUARD").is_some());
static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Mutex::default);

#[derive(Default)]
struct Seen {
    heard: Option<Instant>,
    reports: u32,
    /// The longest time between two reports.
    silence: Duration,
    held_since: Option<Instant>,
    holds: u32,
    held: Duration,
    /// Packets on their way into the pacer, and out of it. Repairs are not counted.
    entered: u64,
    left: u64,
    /// When the encoder gave the pictures that are not yet cut into packets, and those that are.
    written: VecDeque<Instant>,
    named: VecDeque<(u32, Instant)>,
    waited: Span,
    aged: Span,
}

#[derive(Default)]
struct Span {
    count: u32,
    all: Duration,
    most: Duration,
}

impl Span {
    fn add(&mut self, one: Duration) {
        self.count += 1;
        self.all += one;
        self.most = self.most.max(one);
    }

    fn mean(&self) -> u64 {
        (self.all / self.count.max(1)).as_millis() as u64
    }
}

fn seen() -> MutexGuard<'static, Seen> {
    SEEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A new session begins.
pub(crate) fn begin() {
    *seen() = Seen::default();
}

/// Whether the guard holds the picture back.
pub(crate) fn holds(unreported: u64, limit: u64) -> bool {
    let mut seen = seen();
    let over = unreported >= limit;
    match (over, seen.held_since) {
        (true, None) => {
            seen.held_since = Some(Instant::now());
            seen.holds += 1;
            tracing::info!(unreported, off = *OFF, "the packet guard holds the picture back");
        }
        (false, Some(since)) => {
            let held = since.elapsed();
            seen.held_since = None;
            seen.held += held;
            let held_ms = held.as_millis() as u64;
            tracing::info!(held_ms, off = *OFF, "the packet guard lets the picture go on");
        }
        _ => {}
    }
    over && !*OFF
}

/// Something of the receiver has arrived.
pub(crate) fn heard() {
    let mut seen = seen();
    let now = Instant::now();
    if let Some(before) = seen.heard.replace(now) {
        seen.silence = seen.silence.max(now - before);
    }
    seen.reports += 1;
}

/// A picture that the encoder gave at that time leaves the queue of the sender.
pub(crate) fn written(since: Instant) {
    let mut seen = seen();
    seen.waited.add(since.elapsed());
    seen.written.push_back(since);
}

/// The first packet of the next picture has this time.
pub(crate) fn named(timestamp: u32) {
    let mut seen = seen();
    if let Some(since) = seen.written.pop_front() {
        seen.named.push_back((timestamp, since));
    }
}

pub(crate) fn entered() {
    seen().entered += 1;
}

/// A packet leaves for the network, perhaps the last one of its picture.
pub(crate) fn left(timestamp: u32, last: bool, repair: bool) {
    if repair {
        return;
    }
    let mut seen = seen();
    seen.left += 1;
    if last && let Some(place) = seen.named.iter().position(|(name, _)| *name == timestamp) {
        let since = seen.named[place].1;
        seen.named.drain(..=place);
        seen.aged.add(since.elapsed());
    }
}

/// Once in a second. `queue` pictures wait for the sender.
pub(crate) fn second(queue: usize, unreported: u64) {
    let mut seen = seen();
    let ms = |at: Option<Instant>| at.map_or(0, |at| at.elapsed().as_millis() as u64);
    tracing::info!(
        queue,
        pacer = seen.entered.saturating_sub(seen.left),
        unreported,
        taken = seen.waited.count,
        waited_ms = seen.waited.mean(),
        waited_most_ms = seen.waited.most.as_millis() as u64,
        gone = seen.aged.count,
        aged_ms = seen.aged.mean(),
        aged_most_ms = seen.aged.most.as_millis() as u64,
        reports = seen.reports,
        silence_ms = seen.silence.as_millis() as u64,
        silent_ms = ms(seen.heard),
        holds = seen.holds,
        held_ms = seen.held.as_millis() as u64,
        holding_ms = ms(seen.held_since),
        "trial second"
    );
    (seen.waited, seen.aged) = (Span::default(), Span::default());
    (seen.reports, seen.silence) = (0, Duration::ZERO);
    (seen.holds, seen.held) = (0, Duration::ZERO);
}
