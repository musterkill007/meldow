//! Throwaway: the real sender and the real receiver of an extended display, with a network between
//! them that stands still for a while. No computer around them ends the session.
#![cfg(all(any(target_os = "macos", windows), feature = "test-support"))]

#[path = "support/air.rs"]
mod air;
#[path = "support/tale.rs"]
mod tale;

use air::{Air, Weather};
use oink_foundation::window_share::{WindowGeometry, WindowRect};
use oink_video::Sender;
use oink_video::capture::EncodedFrame;
use oink_video::cursor::{CursorBitmap, CursorSample};
use oink_video::receiver::{ReceivedFrame, Receiver};
use serde_json::{Value, json};
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const FIXTURE: &[u8] = include_bytes!("fixtures/extended-display-640x360.h264");
const FRAME: Duration = Duration::from_micros(33_333);

/// The pictures of the fixture. Only the first one is whole.
fn pictures() -> Vec<Vec<u8>> {
    let mut starts: Vec<usize> = FIXTURE
        .windows(4)
        .enumerate()
        .filter(|(_, window)| *window == [0, 0, 0, 1])
        .map(|(index, _)| index)
        .collect();
    starts.push(FIXTURE.len());
    let mut pictures: Vec<Vec<u8>> = Vec::new();
    for pair in starts.windows(2) {
        let unit = &FIXTURE[pair[0]..pair[1]];
        if unit[4] & 0x1f == 9 {
            pictures.push(Vec::new());
        } else {
            pictures.last_mut().unwrap().extend_from_slice(unit);
        }
    }
    pictures
}

fn geometry() -> WindowGeometry {
    let rect = WindowRect {
        x: 0.,
        y: 0.,
        width: 640.,
        height: 360.,
    };
    WindowGeometry {
        revision: 1,
        rtp_timestamp: None,
        rect,
        width: 640,
        height: 360,
    }
}

#[derive(Clone, Copy, Debug)]
enum Trouble {
    Still(f64),
    Heap(f64),
    Poor(f64, u64, f64),
    /// The address of this machine goes and comes again, or does not.
    Address(f64),
    Moved,
}

#[derive(Default)]
struct Seen {
    pictures: Mutex<Vec<(Instant, u32, bool)>>,
    pointer: Mutex<Vec<(Instant, bool)>>,
    said: Mutex<Vec<(Instant, String)>>,
}

impl Seen {
    fn say(&self, what: String) {
        self.said.lock().unwrap().push((Instant::now(), what));
    }
}

fn ms(from: Instant, at: Instant) -> i64 {
    if at >= from {
        at.duration_since(from).as_millis() as i64
    } else {
        -(from.duration_since(at).as_millis() as i64)
    }
}

fn address() -> Ipv4Addr {
    std::env::var("TRIAL_ADDRESS").map_or(Ipv4Addr::LOCALHOST, |address| address.parse().unwrap())
}

fn alias(word: &str) {
    let done = std::process::Command::new("sudo")
        .args(["ifconfig", "lo0", word, &address().to_string()])
        .args((word == "alias").then_some("netmask"))
        .args((word == "alias").then_some("255.255.255.255"))
        .status();
    println!("   {word} {}: {done:?}", address());
}

async fn one(trouble: Trouble, seen: Arc<Seen>) -> Value {
    let air = Air::new(address());
    let bitmap = Arc::new(CursorBitmap {
        width: 1,
        height: 1,
        hot_x: 0,
        hot_y: 0,
        bgra: Arc::from([0, 0, 255, 255]),
    });
    // The pointer never rests, as under the hand of a person.
    let x = AtomicU16::new(0);
    let sample = move |_: WindowGeometry| {
        Some(CursorSample::Visible {
            x: x.fetch_add(1, Ordering::Relaxed) % 600,
            y: 30,
            bitmap: Arc::clone(&bitmap),
        })
    };
    let told = Arc::clone(&seen);
    let failed = Arc::new(move |error: String| told.say(format!("the sender gave up: {error}")));
    let (sender, input) = Sender::from_encoded_with_cursor(geometry(), sample, Arc::new(|_| {}), failed)
        .await
        .unwrap();
    let offer = air.front(&sender.offer().await.unwrap());
    let (told, pictured, pointed) = (Arc::clone(&seen), Arc::clone(&seen), Arc::clone(&seen));
    let (receiver, answer) = Receiver::answer_with_cursor(
        &offer,
        Arc::new(move |picture: ReceivedFrame| {
            let mut pictures = pictured.pictures.lock().unwrap();
            pictures.push((Instant::now(), picture.rtp_timestamp, picture.keyframe));
        }),
        Arc::new(move |error: String| told.say(format!("the receiver gave up: {error}"))),
        Arc::new(move |sample| {
            let mut pointer = pointed.pointer.lock().unwrap();
            pointer.push((
                Instant::now(),
                matches!(sample, Some((_, CursorSample::Visible { .. }))),
            ));
        }),
    )
    .await
    .unwrap();
    sender.answer(air.front(&answer)).await.unwrap();

    let sender = Arc::new(sender);
    let over = Arc::new(AtomicBool::new(false));
    let (ended, asked) = (Arc::clone(&over), Arc::clone(&sender));
    let feed = tokio::spawn(async move {
        let pictures = pictures();
        let mut tick = tokio::time::interval(FRAME);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let (mut next, mut requests) = (0, (0, 0));
        while !ended.load(Ordering::Relaxed) {
            tick.tick().await;
            // The capture makes a whole picture when one of the two sides needs it.
            let counters = asked.counters();
            let now = (counters.keyframe_requests, counters.skipped_waiting);
            if now != requests {
                (next, requests) = (0, now);
            }
            let pushed = input.push(EncodedFrame {
                data: pictures[next % pictures.len()].clone(),
                duration: FRAME,
                timestamp: Instant::now(),
                geometry: geometry(),
            });
            if pushed.is_err() {
                break;
            }
            next += 1;
        }
    });

    let rest = |seconds: f64| tokio::time::sleep(Duration::from_secs_f64(seconds));
    rest(5.).await;
    let start = Instant::now();
    match trouble {
        Trouble::Still(seconds) => {
            air.set(Weather::Still);
            rest(seconds).await;
        }
        Trouble::Heap(seconds) => {
            air.set(Weather::Heap);
            rest(seconds).await;
        }
        Trouble::Poor(chance, delay, seconds) => {
            air.set(Weather::Poor(chance, Duration::from_millis(delay)));
            rest(seconds).await;
        }
        Trouble::Address(seconds) => {
            air.set(Weather::Still);
            alias("-alias");
            air.leave();
            rest(seconds).await;
            alias("alias");
            air.come(address());
        }
        Trouble::Moved => {
            air.set(Weather::Still);
            alias("-alias");
            air.leave();
            rest(1.).await;
        }
    }
    let end = Instant::now();
    if !matches!(trouble, Trouble::Moved) {
        air.set(Weather::Clear);
    }
    // Long enough for the library to give up as well.
    let limit = if matches!(trouble, Trouble::Moved) { 40. } else { 14. };
    rest(limit).await;
    over.store(true, Ordering::Relaxed);
    let _ = feed.await;
    if matches!(trouble, Trouble::Moved) {
        alias("alias");
    }

    let pictures = seen.pictures.lock().unwrap().clone();
    // The delay of a picture against the quickest one before the trouble.
    let late = |(at, rtp, _): &(Instant, u32, bool)| {
        let first = pictures[0];
        let sent = f64::from(rtp.wrapping_sub(first.1)) / 90.;
        at.duration_since(first.0).as_secs_f64() * 1000. - sent
    };
    let before: Vec<_> = pictures.iter().filter(|p| p.0 < start).collect();
    let usual = before.iter().map(|p| late(p)).fold(f64::MAX, f64::min);
    let back = pictures.iter().find(|p| p.0 > end);
    let live = pictures.iter().find(|p| p.0 > end && late(p) - usual < 150.);
    let mut gaps: Vec<_> = pictures
        .windows(2)
        .filter(|two| two[1].0 > start)
        .map(|two| (ms(two[0].0, two[1].0), ms(start, two[0].0)))
        .collect();
    gaps.sort_by_key(|gap| -gap.0);
    gaps.truncate(3);
    let pointer = seen.pointer.lock().unwrap().clone();
    let said: Vec<_> = seen
        .said
        .lock()
        .unwrap()
        .iter()
        .filter(|(at, what)| {
            *at > start && (what.contains("connection state") || what.contains("gave up") || what.contains("cursor"))
        })
        .map(|(at, what)| format!("{} ms: {what}", ms(start, *at)))
        .collect();
    let after = |at: Option<Instant>| at.map(|at| ms(end, at));
    let spot = |at: Instant| ms(start, at) as f64;
    let beside: Vec<_> = pointer.iter().map(|(at, there)| (spot(*at), *there)).collect();
    let inside: Vec<_> = {
        let said = seen.said.lock().unwrap();
        said.iter()
            .filter_map(|(at, what)| Some((spot(*at), tale::inside(what)?)))
            .collect()
    };
    let (two, none, place) = tale::pointers(&inside, &beside, spot(end), spot(end) + limit * 1000.);
    let found = json!({
        "right": live.is_some() && !said.iter().any(|what| what.contains("gave up")),
        "pictures_before": before.len(),
        "picture_back_ms": after(back.map(|p| p.0)), "it_is_whole": back.map(|p| p.2), "live_ms": after(live.map(|p| p.0)),
        "pictures_after": pictures.iter().filter(|p| p.0 > end).count(),
        "longest_gaps_ms_and_when": gaps,
        "pointer_back_ms": after(pointer.iter().find(|p| p.0 > end && p.1).map(|p| p.0)),
        "pointer_gone_ms": pointer.iter().find(|p| p.0 > start && !p.1).map(|p| ms(start, p.0)),
        "two_pointers_ms": two, "no_pointer_ms": none, "pointer_at_the_end": place,
        "pointer_moves_at_the_end": pointer.last().is_some_and(|p| p.1 && ms(p.0, Instant::now()) < 1000),
        "asked_for_whole_pictures": receiver.counters().keyframe_requests, "packets": air.counts(), "said": said,
    });
    receiver.close().await;
    sender.close().await;
    found
}

#[test]
#[ignore = "takes minutes"]
fn picture_comes_back() {
    let patient = std::env::var_os("TRIAL_PATIENT").is_some();
    let all: Vec<Vec<Trouble>> = if std::env::var_os("TRIAL_ADDRESS").is_some() {
        // One address for all, so one after the other.
        vec![
            vec![Trouble::Address(4.)],
            vec![Trouble::Address(12.)],
            vec![Trouble::Moved],
        ]
    } else {
        vec![
            vec![
                Trouble::Still(1.25),
                Trouble::Still(1.5),
                Trouble::Still(2.),
                Trouble::Still(2.5),
            ],
            vec![
                Trouble::Still(1.),
                Trouble::Still(3.),
                Trouble::Still(6.),
                Trouble::Still(10.),
            ],
            vec![
                Trouble::Still(20.),
                Trouble::Still(27.),
                Trouble::Still(33.),
                Trouble::Heap(6.),
            ],
            vec![
                Trouble::Heap(1.5),
                Trouble::Heap(3.),
                Trouble::Poor(0.2, 100, 20.),
                Trouble::Poor(0.2, 200, 20.),
            ],
        ]
    };
    for group in all {
        let running: Vec<_> = group
            .into_iter()
            .map(|trouble| {
                std::thread::spawn(move || {
                    let seen = Arc::new(Seen::default());
                    let told = Arc::clone(&seen);
                    let log = tracing::Dispatch::new(tale::Tale(move |what: &str| told.say(what.to_owned())));
                    let mine = log.clone();
                    let runtime = tokio::runtime::Builder::new_multi_thread()
                        .worker_threads(2)
                        .enable_all()
                        .on_thread_start(move || std::mem::forget(tracing::dispatcher::set_default(&mine)))
                        .build()
                        .unwrap();
                    let _log = tracing::dispatcher::set_default(&log);
                    let found = runtime.block_on(one(trouble, seen));
                    let who = if patient { "patient" } else { "as it is" };
                    println!(
                        "{}",
                        json!({"what": format!("media {who} {trouble:?}"), "found": found})
                    );
                    runtime.shutdown_timeout(Duration::from_secs(2));
                })
            })
            .collect();
        for one in running {
            let _ = one.join();
        }
    }
}
