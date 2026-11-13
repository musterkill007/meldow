//! The real sender to the native receiver over loopback ICE, DTLS and SRTP,
//! fed with frames the Mac's hardware encoder produced for a moving picture.
#![cfg(all(target_os = "macos", feature = "test-support"))]

use anyhow::{Context, Result, ensure};
use oink_foundation::window_share::{WindowGeometry, WindowRect};
use oink_video::Sender;
use oink_video::capture::EncodedFrame;
use oink_video::receiver::{ReceivedFrame, Receiver};
use oink_video::sender::EncodedInput;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const FIXTURE: &[u8] = include_bytes!("fixtures/extended-display-640x360.h264");
const FRAME: Duration = Duration::from_micros(16_667);

/// NAL units of an Annex-B stream (four-byte start codes), header byte first.
fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts: Vec<usize> = data
        .windows(4)
        .enumerate()
        .filter(|(_, window)| *window == [0, 0, 0, 1])
        .map(|(index, _)| index)
        .collect();
    starts.push(data.len());
    starts.windows(2).map(|pair| &data[pair[0] + 4..pair[1]]).collect()
}

/// The fixture's access units; each starts at an access unit delimiter.
fn fixture_frames() -> Vec<Vec<u8>> {
    let mut frames: Vec<Vec<u8>> = Vec::new();
    for nal in nal_units(FIXTURE) {
        if nal[0] & 0x1f == 9 {
            frames.push(Vec::new());
            continue;
        }
        let frame = frames.last_mut().expect("the fixture starts with a delimiter");
        frame.extend([0, 0, 0, 1]);
        frame.extend(nal);
    }
    frames
}

/// Everything but the sequence parameter set, which the receiver may rewrite.
fn picture_units(data: &[u8]) -> Vec<&[u8]> {
    nal_units(data).into_iter().filter(|nal| nal[0] & 0x1f != 7).collect()
}

fn geometry() -> WindowGeometry {
    WindowGeometry {
        revision: 1,
        rtp_timestamp: None,
        rect: WindowRect {
            x: 0.,
            y: 0.,
            width: 640.,
            height: 360.,
        },
        width: 640,
        height: 360,
    }
}

struct Link {
    sender: Sender,
    input: EncodedInput,
    receiver: Receiver,
    received: Arc<Mutex<Vec<ReceivedFrame>>>,
    errors: Arc<Mutex<Vec<String>>>,
    /// Frames pushed so far; the fixture loops without a break across calls.
    pushed: std::sync::atomic::AtomicUsize,
}

async fn connect() -> Result<Link> {
    let errors = Arc::new(Mutex::new(Vec::new()));
    let received = Arc::new(Mutex::new(Vec::new()));
    let sender_errors = Arc::clone(&errors);
    let (sender, input) = Sender::from_encoded(
        Arc::new(|_| {}),
        Arc::new(move |error| sender_errors.lock().unwrap().push(format!("sender: {error}"))),
    )
    .await?;
    let offer = sender.offer().await?;
    let frames = Arc::clone(&received);
    let receiver_errors = Arc::clone(&errors);
    let (receiver, answer) = Receiver::answer(
        &offer,
        Arc::new(move |frame| frames.lock().unwrap().push(frame)),
        Arc::new(move |error| receiver_errors.lock().unwrap().push(format!("receiver: {error}"))),
    )
    .await?;
    ensure!(
        answer.contains("profile-level-id=42e0"),
        "the answer keeps constrained baseline: {answer}"
    );
    sender.answer(answer).await?;
    Ok(Link {
        sender,
        input,
        receiver,
        received,
        errors,
        pushed: Default::default(),
    })
}

impl Link {
    /// Sends the looping fixture at 60 fps until `done` or the deadline, and
    /// returns when each frame of this call was handed to the sender.
    async fn play(&self, frames: &[Vec<u8>], limit: Duration, mut done: impl FnMut(&Link) -> bool) -> Vec<Instant> {
        let started = Instant::now();
        let mut sent = Vec::new();
        let mut tick = tokio::time::interval(FRAME);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while started.elapsed() < limit && !done(self) {
            tick.tick().await;
            let now = Instant::now();
            let index = self.pushed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.input
                .push(EncodedFrame {
                    data: frames[index % frames.len()].clone(),
                    duration: FRAME,
                    timestamp: now,
                    geometry: geometry(),
                })
                .expect("the sender accepts frames");
            sent.push(now);
        }
        sent
    }

    fn count(&self) -> usize {
        self.received.lock().unwrap().len()
    }

    async fn close(self) -> Result<()> {
        self.receiver.close().await;
        self.sender.close().await;
        let errors = self.errors.lock().unwrap().clone();
        ensure!(errors.is_empty(), "unexpected failures: {errors:?}");
        Ok(())
    }
}

fn percentile(values: &mut [f64], fraction: f64) -> f64 {
    values.sort_by(f64::total_cmp);
    values[((values.len() - 1) as f64 * fraction).round() as usize]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_frame_arrives_whole_in_order_and_at_once() -> Result<()> {
    let frames = fixture_frames();
    ensure!(frames.len() == 60, "fixture has {} frames", frames.len());
    let link = connect().await?;
    let wanted = 300;
    let sent = link
        .play(&frames, Duration::from_secs(20), |link| link.count() >= wanted)
        .await;
    let received = link.received.lock().unwrap().clone();
    ensure!(
        received.len() >= wanted,
        "received {} of {} frames",
        received.len(),
        sent.len()
    );

    // The sender starts at a keyframe of the looping fixture: the latest one
    // pushed before the first frame arrived. From there nothing is missing.
    let first = (0..sent.len())
        .step_by(frames.len())
        .rfind(|&index| sent[index] <= received[0].completed)
        .context("no keyframe was sent before the first frame arrived")?;
    let mut latency = Vec::new();
    let mut assembly = Vec::new();
    let mut previous = None;
    for (offset, frame) in received.iter().enumerate() {
        let index = first + offset;
        if index >= sent.len() {
            break;
        }
        let original = &frames[index % frames.len()];
        ensure!(
            picture_units(&frame.data) == picture_units(original),
            "frame {offset} differs from what was sent"
        );
        ensure!(
            frame.keyframe == (index % frames.len() == 0),
            "frame {offset} keyframe flag"
        );
        ensure!((frame.width, frame.height) == (640, 360), "frame {offset} size");
        if let Some(previous) = previous {
            ensure!(
                frame.rtp_timestamp.wrapping_sub(previous) < 0x8000_0000 && frame.rtp_timestamp != previous,
                "RTP timestamps advance"
            );
        }
        previous = Some(frame.rtp_timestamp);
        latency.push(frame.completed.duration_since(sent[index]).as_secs_f64() * 1000.);
        assembly.push(frame.completed.duration_since(frame.first_packet).as_secs_f64() * 1000.);
    }
    ensure!(
        latency.len() >= wanted - frames.len(),
        "compared {} frames",
        latency.len()
    );

    // A keyframe's parameter set now declares immediate output; ffmpeg's
    // parser reads the same picture from it (checked separately by hand).
    let key = received.iter().find(|frame| frame.keyframe).context("no keyframe")?;
    let sps = nal_units(&key.data)
        .into_iter()
        .find(|nal| nal[0] & 0x1f == 7)
        .context("keyframe without parameter set")?;
    let original = nal_units(&frames[0])
        .into_iter()
        .find(|nal| nal[0] & 0x1f == 7)
        .unwrap();
    ensure!(
        sps != original && sps.len() > original.len(),
        "the parameter set was rewritten"
    );

    let counters = link.receiver.counters();
    ensure!(counters.assembly.restarts == 0, "no restart on loopback: {counters:?}");
    ensure!(
        counters.assembly.retransmit_requests == 0,
        "nothing was lost: {counters:?}"
    );
    let mean = latency.iter().sum::<f64>() / latency.len() as f64;
    eprintln!(
        "push-to-complete ms: mean {mean:.2}, p50 {:.2}, p95 {:.2}, max {:.2} over {} frames; first-to-last packet ms: p50 {:.3}, max {:.3}; sender {:?}",
        percentile(&mut latency, 0.5),
        percentile(&mut latency, 0.95),
        percentile(&mut latency, 1.0),
        latency.len(),
        percentile(&mut assembly, 0.5),
        percentile(&mut assembly, 1.0),
        link.sender.counters(),
    );
    link.close().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lost_packets_come_back_by_retransmission_without_a_keyframe() -> Result<()> {
    let frames = fixture_frames();
    let link = connect().await?;
    link.play(&frames, Duration::from_secs(20), |link| link.count() >= 30)
        .await;
    let before = link.receiver.counters();
    let mut lost = 0;
    // One packet now and then, as a wireless link drops them.
    let target = link.count() + 240;
    link.play(&frames, Duration::from_secs(20), |link| {
        let count = link.count();
        if count >= 60 + lost * 20 && lost < 8 {
            link.input.lose_packets(1);
            lost += 1;
        }
        count >= target
    })
    .await;
    let counters = link.receiver.counters();
    eprintln!("after losing {lost} packets: {counters:?}");
    ensure!(lost == 8, "the test lost {lost} packets");
    ensure!(
        counters.assembly.recovered_packets >= lost as u64,
        "each lost packet was retransmitted: {counters:?}"
    );
    ensure!(
        counters.assembly.restarts == before.assembly.restarts && counters.keyframe_requests == 0,
        "no keyframe was needed: {counters:?}"
    );
    // Still one unbroken chain: every delivered frame is the fixture's next one.
    let received = link.received.lock().unwrap().clone();
    let keys: Vec<usize> = received
        .iter()
        .enumerate()
        .filter(|(_, frame)| frame.keyframe)
        .map(|(index, _)| index)
        .collect();
    ensure!(keys.first() == Some(&0), "delivery starts at a keyframe");
    for (index, frame) in received.iter().enumerate() {
        ensure!(
            picture_units(&frame.data) == picture_units(&frames[index % frames.len()]),
            "frame {index} is not the next fixture frame"
        );
    }
    link.close().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_burst_loss_and_a_decoder_request_both_restart_at_a_keyframe() -> Result<()> {
    let frames = fixture_frames();
    let link = connect().await?;
    link.play(&frames, Duration::from_secs(20), |link| link.count() >= 30)
        .await;

    // More packets than retransmission is worth: the receiver asks for a keyframe.
    let at = link.count();
    link.input.lose_packets(400);
    link.play(&frames, Duration::from_secs(20), |link| {
        link.received.lock().unwrap()[at..].iter().any(|frame| frame.keyframe)
    })
    .await;
    let counters = link.receiver.counters();
    eprintln!("after a burst loss: {counters:?}, sender {:?}", link.sender.counters());
    ensure!(
        counters.keyframe_requests >= 1,
        "a keyframe was asked for: {counters:?}"
    );
    {
        let received = link.received.lock().unwrap();
        let resumed = received[at..]
            .iter()
            .position(|frame| frame.keyframe)
            .context("no keyframe after the burst")?;
        // Whatever was delivered before the keyframe continued the old chain;
        // from the keyframe on, the chain is the fixture's from its first frame.
        for (offset, frame) in received[at + resumed..].iter().enumerate() {
            ensure!(
                picture_units(&frame.data) == picture_units(&frames[offset % frames.len()]),
                "frame {offset} after the restart is not the fixture's"
            );
        }
    }

    // The decoder losing its place has the same effect.
    let requests = link.receiver.counters().keyframe_requests;
    let at = link.count();
    link.receiver.request_keyframe();
    link.play(&frames, Duration::from_secs(20), |link| {
        link.received.lock().unwrap()[at..].iter().any(|frame| frame.keyframe)
    })
    .await;
    ensure!(
        link.receiver.counters().keyframe_requests > requests,
        "the decoder's request reached the source"
    );
    ensure!(
        link.sender.counters().skipped > 0,
        "the sender dropped its dependent frames and resumed at a keyframe"
    );
    link.close().await
}
