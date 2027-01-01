//! One negotiated connection, four independent H.264 tracks. The control
//! callback supplies the same per-window timestamps as the agent would.
use super::{FRAME, fixture_frames, geometry, picture_units};
use anyhow::{Context, Result, ensure};
use oink_video::{
    WindowSender,
    capture::EncodedFrame,
    receiver::{FrameCallback, ReceivedFrame, WindowReceiver},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

const LIMIT: Duration = Duration::from_secs(5);

fn frame(data: &[u8], revision: u64) -> EncodedFrame {
    let mut geometry = geometry();
    geometry.revision = revision;
    EncodedFrame {
        data: data.to_vec(),
        duration: FRAME,
        timestamp: Instant::now(),
        geometry,
    }
}

fn output() -> (FrameCallback, mpsc::UnboundedReceiver<ReceivedFrame>) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        Arc::new(move |picture| {
            let _ = tx.send(picture);
        }),
        rx,
    )
}

async fn next<T>(rx: &mut mpsc::UnboundedReceiver<T>, what: &str) -> Result<T> {
    tokio::time::timeout(LIMIT, rx.recv())
        .await
        .with_context(|| format!("waiting for {what}"))?
        .with_context(|| format!("{what} channel closed"))
}

async fn until(mut done: impl FnMut() -> bool, what: &str) -> Result<()> {
    tokio::time::timeout(LIMIT, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .with_context(|| format!("waiting for {what}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn four_windows_join_out_of_order_and_recover_without_renegotiating() -> Result<()> {
    let fixture = fixture_frames();
    let (markers, mut anchors) = mpsc::unbounded_channel();
    let (fail, mut errors) = mpsc::unbounded_channel();
    let fatal = fail.clone();
    let sender = WindowSender::from_encoded(
        Arc::new(move |slot, geometry| {
            let _ = markers.send((slot, geometry));
        }),
        Arc::new(move |slot, error| {
            let _ = fatal.send(format!("sender {slot:?}: {error}"));
        }),
    )
    .await?;
    let offer = sender.offer().await?;
    let (receiver, answer) = WindowReceiver::answer(
        &offer,
        Arc::new(move |error| {
            let _ = fail.send(format!("receiver: {error}"));
        }),
    )
    .await?;
    ensure!(
        answer.matches("m=video ").count() == 4,
        "one answer must cover all four slots"
    );
    sender.answer(answer).await?;
    ensure!(receiver.attach(4, None, output().0).is_err());

    // Opening the transport with no active windows must not cause PLI loops.
    tokio::time::sleep(Duration::from_millis(600)).await;
    for slot in 0..4 {
        ensure!(sender.counters(slot).is_none_or(|c| c.keyframe_requests == 0));
    }
    let mut windows = Vec::new();
    for (step, slot) in [2, 0, 3, 1].into_iter().enumerate() {
        let (callback, mut packets) = output();
        let track = receiver.attach(slot, None, callback)?;
        ensure!(receiver.attach(slot, None, output().0).is_err());
        let revision = 100 + step as u64;
        sender.push_encoded(slot, frame(&fixture[0], revision))?;
        let (source, geometry) = next(&mut anchors, "window geometry").await?;
        ensure!(source == slot && geometry.revision == revision);
        let anchor = geometry.rtp_timestamp.context("window geometry needs a timestamp")?;
        until(|| track.counters().assembly.keyframes == 1, "first IDR before anchor").await?;
        ensure!(packets.try_recv().is_err(), "an unanchored frame escaped");
        track.update_anchor(anchor);
        let first = next(&mut packets, "first static picture").await?;
        ensure!(first.rtp_timestamp == anchor && first.keyframe);
        ensure!(picture_units(&first.data) == picture_units(&fixture[0]));
        windows.push((slot, track, packets));
    }
    // Each track advances independently. Verify the payload as well as the SSRC mapping.
    for (slot, _, _) in &windows {
        sender.push_encoded(*slot, frame(&fixture[1], 100 + [1, 3, 0, 2][*slot]))?;
    }
    for (_, _, packets) in &mut windows {
        let p = next(packets, "a P-frame on every slot").await?;
        ensure!(!p.keyframe && picture_units(&p.data) == picture_units(&fixture[1]));
    }
    let (slot, track, mut packets) = windows.pop().unwrap();
    track.request_keyframe();
    until(
        || sender.counters(slot).is_some_and(|c| c.keyframe_requests > 0),
        "slot-specific PLI",
    )
    .await?;
    for (other, _, _) in &windows {
        ensure!(
            sender.counters(*other).is_none_or(|c| c.keyframe_requests == 0),
            "PLI leaked onto a sibling"
        );
    }
    sender.push_encoded(slot, frame(&fixture[0], 103))?;
    ensure!(next(&mut packets, "recovery IDR").await?.keyframe);

    // A replacement starts after the previous media timestamp. Dropping the
    // previous viewer after its replacement opened must not detach that viewer.
    track.detach();
    sender.stop_slot(slot);
    let (callback, mut replacement) = output();
    let new = receiver.attach(slot, None, callback)?;
    drop(track);
    sender.push_encoded(slot, frame(&fixture[0], 200))?;
    let (source, geometry) = next(&mut anchors, "replacement geometry").await?;
    ensure!(source == slot && geometry.revision == 200);
    let anchor = geometry.rtp_timestamp.context("new anchor")?;
    new.update_anchor(anchor);
    ensure!(next(&mut replacement, "replacement IDR").await?.rtp_timestamp == anchor);
    ensure!(packets.try_recv().is_err());
    let (source, track, remaining) = &mut windows[0];
    sender.push_encoded(*source, frame(&fixture[2], 100))?;
    ensure!(!next(remaining, "uninterrupted sibling").await?.keyframe);
    // The picture of the next size gets lost, and the window stands still: only the anchor tells of it.
    sender.lose_packets(u64::MAX);
    sender.push_encoded(*source, frame(&fixture[0], 101))?;
    let (_, resized) = next(&mut anchors, "the next geometry").await?;
    let requests = || sender.counters(*source).map_or(0, |c| c.keyframe_requests);
    let before = requests();
    track.update_anchor(resized.rtp_timestamp.context("the next anchor")?);
    until(|| requests() > before + 1, "repeated PLI for a lost picture").await?;
    sender.lose_packets(0);
    sender.push_encoded(*source, frame(&fixture[0], 101))?;
    ensure!(next(remaining, "the picture of the next size").await?.keyframe);
    // One more request can still be on its way.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let asked = requests();
    tokio::time::sleep(Duration::from_millis(600)).await;
    ensure!(requests() == asked, "asked for a picture that is here");
    drop(windows);
    drop(new);
    receiver.close().await;
    sender.close().await;
    ensure!(receiver.attach(0, None, output().0).is_err());
    if let Ok(error) = errors.try_recv() {
        anyhow::bail!(error);
    }
    Ok(())
}
