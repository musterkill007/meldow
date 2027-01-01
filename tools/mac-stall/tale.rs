//! Throwaway: hands on what the product writes into its log.
use std::fmt::Write as _;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

pub(crate) struct Tale<F>(pub F);

/// Whether this line of the source says that the pointer went into the picture, or out of it.
pub(crate) fn inside(line: &str) -> Option<bool> {
    let (into, out) = ("window cursor returned to video", "window cursor is sent independently");
    (line.contains(into) || line.contains(out)).then(|| line.contains(into))
}

/// How many milliseconds a person saw two pointers between two moments, how many none, and where the
/// pointer is at the end. It can be in the picture and beside it. Both lists have the time first.
pub(crate) fn pointers(inside: &[(f64, bool)], beside: &[(f64, bool)], from: f64, to: f64) -> (i64, i64, &'static str) {
    let mut all: Vec<_> = inside.iter().map(|(at, there)| (*at, 0, *there)).collect();
    all.extend(beside.iter().map(|(at, there)| (*at, 1, *there)));
    all.retain(|(at, ..)| *at < to);
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    all.push((to, 2, false));
    let (mut now, mut since) = ([true, false, false], from);
    let (mut two, mut none) = (0., 0.);
    for (at, which, there) in all {
        if at > since {
            match (now[0], now[1]) {
                (true, true) => two += at - since,
                (false, false) => none += at - since,
                _ => {}
            }
            since = at;
        }
        now[which] = there;
    }
    let place = match (now[0], now[1]) {
        (true, true) => "both",
        (true, false) => "in the picture",
        (false, true) => "beside the picture",
        (false, false) => "nowhere",
    };
    (two.round() as i64, none.round() as i64, place)
}

struct Words(String);

impl Visit for Words {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let _ = match field.name() {
            "message" => write!(self.0, "{value:?} "),
            name => write!(self.0, "{name}={value:?} "),
        };
    }
}

impl<F: Fn(&str) + Send + Sync + 'static> Subscriber for Tale<F> {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.is_event() && *metadata.level() <= Level::INFO && metadata.target().starts_with("oink")
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut words = Words(String::new());
        event.record(&mut words);
        (self.0)(words.0.trim_end());
    }
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}
