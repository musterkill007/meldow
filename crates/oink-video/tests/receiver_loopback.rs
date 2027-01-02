//! The real sender to the native receiver over loopback ICE, DTLS and SRTP,
//! fed with frames the Mac's hardware encoder produced for a moving picture.
#![cfg(all(any(target_os = "macos", windows), feature = "test-support"))]

use anyhow::{Context, Result, ensure};
use oink_foundation::window_share::{WindowGeometry, WindowRect};
use oink_video::Sender;
use oink_video::capture::EncodedFrame;
use oink_video::cursor::{CursorBitmap, CursorSample};
use oink_video::receiver::{CursorCallback, ErrorCallback, FrameCallback, ReceivedFrame, Receiver};
use oink_video::sender::EncodedInput;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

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

/// `picture`, which stands for itself, after many small NAL units. Each of them fills a packet.
fn in_many_packets(picture: &[u8], units: u16) -> Vec<u8> {
    let mut data = Vec::new();
    for index in 0..units {
        data.extend([0, 0, 0, 1, 0x06, 5, 18]);
        data.extend([0x55; 16]);
        data.extend(index.to_be_bytes().map(|byte| byte | 0x80));
        data.push(0x80);
    }
    data.extend_from_slice(picture);
    data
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
    connect_with_cursor(None, None, None).await
}

type SampleCursor = Box<dyn FnMut(WindowGeometry) -> Option<CursorSample> + Send>;

/// A network between the two ends delivers nothing while `still` is set.
async fn connect_with_cursor(
    sample_cursor: Option<SampleCursor>,
    receive_cursor: Option<CursorCallback>,
    still: Option<Arc<AtomicBool>>,
) -> Result<Link> {
    let errors = Arc::new(Mutex::new(Vec::new()));
    let received = Arc::new(Mutex::new(Vec::new()));
    let sender_errors = Arc::clone(&errors);
    let on_error: ErrorCallback = Arc::new(move |error| sender_errors.lock().unwrap().push(format!("sender: {error}")));
    let (sender, input) = match sample_cursor {
        Some(sample) => Sender::from_encoded_with_cursor(geometry(), sample, Arc::new(|_| {}), on_error).await?,
        None => Sender::from_encoded(Arc::new(|_| {}), on_error).await?,
    };
    let mut offer = sender.offer().await?;
    let source = match &still {
        Some(_) => Some(stand_in(&mut offer).await?),
        None => None,
    };
    let frames = Arc::clone(&received);
    let receiver_errors = Arc::clone(&errors);
    let on_frame: FrameCallback = Arc::new(move |frame| frames.lock().unwrap().push(frame));
    let on_error: ErrorCallback =
        Arc::new(move |error| receiver_errors.lock().unwrap().push(format!("receiver: {error}")));
    let (receiver, mut answer) = match receive_cursor {
        Some(on_cursor) => Receiver::answer_with_cursor(&offer, on_frame, on_error, on_cursor).await?,
        None => Receiver::answer(&offer, on_frame, on_error).await?,
    };
    ensure!(
        answer.contains("profile-level-id=42e0"),
        "the answer keeps constrained baseline: {answer}"
    );
    if let (Some(still), Some(source)) = (still, source) {
        tokio::spawn(carry(source, stand_in(&mut answer).await?, still));
    }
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

/// Offers a socket of its own in place of the end that `sdp` describes. Returns both addresses.
async fn stand_in(sdp: &mut String) -> Result<(UdpSocket, SocketAddr)> {
    let socket = UdpSocket::bind("127.0.0.1:0").await?;
    let candidate = sdp.lines().find(|line| line.starts_with("a=candidate:"));
    let fields: Vec<&str> = candidate.context("no address")?.split_whitespace().collect();
    let (address, port) = (fields[4], fields[5]);
    let end = SocketAddr::new(address.parse()?, port.parse()?);
    let here = format!(" {address} {} typ", socket.local_addr()?.port());
    *sdp = sdp.replace(&format!(" {address} {port} typ"), &here);
    Ok((socket, end))
}

async fn carry(source: (UdpSocket, SocketAddr), receiver: (UdpSocket, SocketAddr), still: Arc<AtomicBool>) {
    let (mut sent, mut answered) = ([0; 2048], [0; 2048]);
    loop {
        // Each end sends to the socket that stands in for the other one.
        let (socket, end, data) = tokio::select! {
            Ok((size, _)) = receiver.0.recv_from(&mut sent) => (&source.0, receiver.1, &sent[..size]),
            Ok((size, _)) = source.0.recv_from(&mut answered) => (&receiver.0, source.1, &answered[..size]),
            else => continue,
        };
        if !still.load(Ordering::Relaxed) {
            let _ = socket.send_to(data, end).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cursor_moves_without_sending_any_video_frames() -> Result<()> {
    let bitmap = Arc::new(CursorBitmap {
        width: 1,
        height: 1,
        hot_x: 0,
        hot_y: 0,
        bgra: Arc::from([0, 0, 255, 255]),
    });
    let x = Arc::new(AtomicU16::new(20));
    let position = Arc::clone(&x);
    let original = Arc::clone(&bitmap);
    let (updates, mut latest) = tokio::sync::watch::channel(None);
    let link = connect_with_cursor(
        Some(Box::new(move |_| {
            let x = position.load(Ordering::Relaxed);
            (x != 0).then(|| CursorSample::Visible {
                x,
                y: 30,
                bitmap: Arc::clone(&original),
            })
        })),
        Some(Arc::new(move |sample| {
            updates.send_replace(sample);
        })),
        None,
    )
    .await?;
    tokio::time::timeout(Duration::from_secs(3), async {
        for expected in [20, 45] {
            x.store(expected, Ordering::Relaxed);
            latest
                .wait_for(|state| {
                    state.as_ref().is_some_and(|(revision, sample)| {
                        *revision == geometry().revision
                            && *sample
                                == CursorSample::Visible {
                                    x: expected,
                                    y: 30,
                                    bitmap: Arc::clone(&bitmap),
                                }
                    })
                })
                .await?;
        }
        x.store(0, Ordering::Relaxed);
        latest.wait_for(Option::is_none).await?;
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("cursor did not move without video")??;
    ensure!(link.count() == 0, "the cursor must not wait for a video frame");
    link.close().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_without_cursor_support_still_gets_video() -> Result<()> {
    let sampled = Arc::new(AtomicUsize::new(0));
    let samples = Arc::clone(&sampled);
    let link = connect_with_cursor(
        Some(Box::new(move |_| {
            samples.fetch_add(1, Ordering::Relaxed);
            Some(CursorSample::Hidden)
        })),
        None,
        None,
    )
    .await?;
    link.play(&fixture_frames(), Duration::from_secs(4), |link| link.count() >= 5)
        .await;
    ensure!(link.count() >= 5, "older receiver still gets video");
    ensure!(
        sampled.load(Ordering::Relaxed) == 0,
        "capture stays embedded without a renderer ACK"
    );
    link.close().await
}

/// Far more packets leave than may leave unreported. Nothing is lost, so the receiver asks for nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_picture_goes_on_while_the_receiver_only_reports() -> Result<()> {
    let link = connect().await?;
    let picture = in_many_packets(&fixture_frames()[0], 100);
    let enough = |link: &Link| link.count() >= 330 && link.sender.counters().packets > 0x8000;
    link.play(&[picture], Duration::from_secs(20), enough).await;
    let (count, sent) = (link.count(), link.sender.counters());
    ensure!(enough(&link), "only {count} pictures arrived: {sent:?}");
    link.close().await
}

/// A film runs on while the network stands still, so more packets are lost in a row than a receiver
/// can count.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn picture_and_cursor_go_on_after_the_network_has_stood_still() -> Result<()> {
    let bitmap = Arc::new(CursorBitmap {
        width: 1,
        height: 1,
        hot_x: 0,
        hot_y: 0,
        bgra: Arc::from([0, 0, 255, 255]),
    });
    let x = Arc::new(AtomicU16::new(20));
    let position = Arc::clone(&x);
    let sample = move |_: WindowGeometry| {
        Some(CursorSample::Visible {
            x: position.load(Ordering::Relaxed),
            y: 30,
            bitmap: Arc::clone(&bitmap),
        })
    };
    let (updates, mut drawn) = tokio::sync::watch::channel(None);
    let update: CursorCallback = Arc::new(move |sample| {
        updates.send_replace(sample);
    });
    fn at(wanted: u16) -> impl Fn(&Option<(u64, CursorSample)>) -> bool {
        move |drawn| matches!(drawn, Some((_, CursorSample::Visible { x, .. })) if *x == wanted)
    }
    let still = Arc::new(AtomicBool::new(false));
    let link = connect_with_cursor(Some(Box::new(sample)), Some(update), Some(Arc::clone(&still))).await?;
    let frames = fixture_frames();
    link.play(&frames, Duration::from_secs(5), |link| link.count() >= 30)
        .await;
    tokio::time::timeout(Duration::from_secs(3), drawn.wait_for(at(20)))
        .await
        .context("no cursor before the stall")??;

    let picture = in_many_packets(&frames[0], 400);
    still.store(true, Ordering::Relaxed);
    x.store(45, Ordering::Relaxed);
    let (began, before) = (Instant::now(), link.sender.counters().packets);
    let (mut packets, mut rested) = (before, began);
    // Longer than the library takes to notice the interruption.
    while began.elapsed() < Duration::from_secs(8) || rested.elapsed() < Duration::from_secs(1) {
        ensure!(began.elapsed() < Duration::from_secs(20), "the source never stops");
        link.play(std::slice::from_ref(&picture), FRAME * 6, |_| false).await;
        let now = link.sender.counters().packets;
        if now != packets {
            (packets, rested) = (now, Instant::now());
        }
    }
    let lost = packets - before;
    ensure!((0x5000..0x8000).contains(&lost), "{lost} packets lost in a row");
    ensure!(drawn.borrow().is_none(), "the cursor stands still on the picture");

    let count = link.count();
    still.store(false, Ordering::Relaxed);
    let back = Instant::now();
    link.pushed.store(0, Ordering::Relaxed);
    link.play(&frames, Duration::from_secs(5), |link| link.count() >= count + 30)
        .await;
    ensure!(link.count() >= count + 30, "the picture does not go on");
    let shown = back.elapsed();
    tokio::time::timeout(Duration::from_secs(5), drawn.wait_for(at(45)))
        .await
        .context("the cursor does not come back")??;
    eprintln!(
        "lost {lost} packets; 30 pictures after {shown:?}, the cursor after {:?}",
        back.elapsed()
    );
    link.close().await
}

/// A window shows one more picture while the network stands still, and then nothing moves. No later
/// packet tells the receiver of its loss.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_last_picture_comes_once_the_network_is_back() -> Result<()> {
    let still = Arc::new(AtomicBool::new(false));
    let link = connect_with_cursor(None, None, Some(Arc::clone(&still))).await?;
    let frames = fixture_frames();
    link.play(&frames, Duration::from_secs(5), |link| link.count() >= 30)
        .await;
    link.settled(30).await?;
    let (count, before) = (link.count(), link.sender.counters());

    still.store(true, Ordering::Relaxed);
    let pushed = link.pushed.load(Ordering::Relaxed);
    let last = |link: &Link| link.pushed.load(Ordering::Relaxed) > pushed;
    link.play(&frames, Duration::from_secs(1), last).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let sent = link.sender.counters();
    ensure!(
        sent.sent == before.sent + 1 && link.count() == count,
        "the picture did not get lost: {sent:?}"
    );

    still.store(false, Ordering::Relaxed);
    let back = Instant::now();
    while link.count() == count {
        let sent = link.sender.counters();
        ensure!(back.elapsed() < Duration::from_secs(3), "the picture is lost: {sent:?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    eprintln!("the last picture came after {:?}", back.elapsed());
    let shown = link.received.lock().unwrap().last().cloned();
    ensure!(
        picture_units(&shown.context("no picture")?.data) == picture_units(&frames[pushed % frames.len()]),
        "another picture came"
    );
    let sent = link.sender.counters();
    ensure!(
        sent.sent == before.sent + 1 && sent.keyframe_requests == before.keyframe_requests,
        "it took a new picture: {sent:?}"
    );
    link.close().await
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

    /// Waits until all that was pushed has arrived, `least` pictures or more.
    async fn settled(&self, least: u64) -> Result<()> {
        let arrived = || {
            let (sent, received) = (self.sender.counters(), self.receiver.counters().assembly.frames);
            received >= least
                && received == sent.sent
                && sent.sent + sent.skipped == self.pushed.load(Ordering::Relaxed) as u64
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            while !arrived() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .context("warm-up frames did not arrive")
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
async fn a_burst_beyond_the_default_srtp_window_is_repaired_in_place() -> Result<()> {
    let frames = fixture_frames();
    let link = connect().await?;
    link.play(&frames, Duration::from_secs(4), |link| link.count() >= 5)
        .await;
    // Let the final warm-up picture leave the wire before arming the loss.
    link.settled(5).await?;
    let before = link.receiver.counters();

    // One small user_data_unregistered SEI NAL per RTP packet. The first
    // surviving packet is already 80 ahead of the first loss, independent of
    // link speed. Keep the byte count small enough for the loopback socket.
    const LOST: u8 = 80;
    let mut data = Vec::new();
    for index in 0..LOST {
        data.extend([0, 0, 0, 1, 0x06, 5, 17]);
        data.extend([0x55; 16]);
        data.extend([index, 0x80]);
    }
    let index = link.pushed.load(Ordering::Relaxed) % frames.len();
    data.extend_from_slice(&frames[index]);
    link.input.lose_packets(u64::from(LOST));
    link.input.push(EncodedFrame {
        data: data.clone(),
        duration: FRAME,
        timestamp: Instant::now(),
        geometry: geometry(),
    })?;
    let after = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let counters = link.receiver.counters();
            if counters.assembly.frames > before.assembly.frames
                || counters.keyframe_requests > before.keyframe_requests
            {
                break counters;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .context("missing burst was neither repaired nor abandoned")?;
    ensure!(
        after.assembly.recovered_packets - before.assembly.recovered_packets >= u64::from(LOST)
            && after.assembly.restarts == before.assembly.restarts
            && after.keyframe_requests == before.keyframe_requests,
        "late repairs should reach the assembler without a restart: {before:?} -> {after:?}"
    );
    {
        let received = link.received.lock().unwrap();
        let recovered = &received[before.assembly.frames as usize];
        ensure!(
            picture_units(&recovered.data) == picture_units(&data),
            "the repaired access unit changed"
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

/// Put the same pressure on the RTP path as a moving 2K desktop. The
/// extra bytes are unregistered SEI data, which survives RTP packetization.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sustained_large_pictures_keep_their_frame_order_and_clock() -> Result<()> {
    let mut frames = fixture_frames();
    for (index, frame) in frames.iter_mut().enumerate() {
        let bytes = if index == 0 { 192 * 1024 } else { 64 * 1024 };
        let start = frame
            .windows(5)
            .position(|nal| nal[..4] == [0, 0, 0, 1] && matches!(nal[4] & 31, 1 | 5))
            .unwrap();
        let mut sei = vec![0, 0, 0, 1, 6, 5];
        sei.extend(std::iter::repeat_n(0xff, bytes / 255));
        sei.push((bytes % 255) as u8);
        sei.extend(std::iter::repeat_n(0x55, bytes));
        sei.push(0x80);
        frame.splice(start..start, sei);
    }
    let link = connect().await?;
    let sent = link.play(&frames, Duration::from_secs(10), |l| l.count() >= 180).await;
    let received = link.received.lock().unwrap().clone();
    ensure!(received.len() >= 180, "only {} large frames received", received.len());
    let counters = link.receiver.counters();
    ensure!(
        counters.assembly.restarts == 0 && counters.keyframe_requests == 0,
        "unexpected recovery: {counters:?}"
    );
    let mut durations = Vec::new();
    for (offset, picture) in received.iter().enumerate() {
        ensure!(
            picture_units(&picture.data) == picture_units(&frames[offset % frames.len()]),
            "changed large frame {offset}"
        );
        durations.push(picture.completed.duration_since(picture.first_packet).as_secs_f64() * 1000.);
    }
    let elapsed = received[179]
        .completed
        .duration_since(received[0].completed)
        .as_secs_f64();
    eprintln!(
        "large pictures: {:.1} fps, assembly p50 {:.1} ms p95 {:.1} ms max {:.1} ms; {} submitted; {counters:?}",
        179. / elapsed,
        percentile(&mut durations, 0.50),
        percentile(&mut durations, 0.95),
        percentile(&mut durations, 1.),
        sent.len()
    );
    link.close().await
}

#[path = "support/window_tracks.rs"]
mod window_tracks;
