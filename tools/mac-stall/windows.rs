//! Throwaway: clicks on a single window, or on the extended display, around an interruption. The person at the PC
//! clicks all the time. No click may count that was made before a picture from after the interruption was there,
//! and clicks must count again soon after it, also when the end of the first picture is lost.
use super::*;
use oink_foundation::window_share::{independent_group, independent_slot};
use oink_video::receiver::{WindowReceiver, WindowTrack};

/// Where the PC shows the window: so far from the upper left corner of its screen.
const CORNER: f64 = 20.;

#[derive(Clone, Copy, Debug, PartialEq)]
enum After {
    /// Everything comes back at once.
    All,
    /// The control connection comes back a second before the picture.
    ControlFirst,
    /// The last packets of so many pictures are lost after the interruption.
    NoEnd(u32),
}

fn windows_of(node: &Node) -> Vec<WindowSession> {
    let mut sessions = node.window_share_sessions().unwrap_or_default();
    sessions.retain(|s| s.direction == WindowDirection::Viewer && !s.display && lives(s));
    sessions
}

/// The part of the interface program for single windows. As the real one it takes input only once a picture of
/// the present revision is there.
async fn play(node: Node, air: Air, log: Arc<Log>) {
    let mut groups: HashMap<String, WindowReceiver> = HashMap::new();
    let mut tracks: HashMap<String, (WindowTrack, Arc<Mutex<Option<u32>>>)> = HashMap::new();
    let mut told: HashMap<String, (u64, bool, bool)> = HashMap::new();
    loop {
        rest(0.004).await;
        let sessions = windows_of(&node);
        tracks.retain(|id, _| sessions.iter().any(|s| s.id == *id));
        told.retain(|id, _| sessions.iter().any(|s| s.id == *id));
        groups.retain(|group, _| {
            sessions
                .iter()
                .any(|s| independent_group(&s.id) == Some(group.as_str()))
        });
        for s in &sessions {
            let (Some(group), Some(slot)) = (independent_group(&s.id), independent_slot(&s.id)) else {
                continue;
            };
            if let Some(offer) = &s.offer_sdp
                && !groups.contains_key(group)
            {
                let failed = Arc::clone(&log);
                let on_error =
                    Arc::new(move |error: String| failed.note(format!("the receiver of the viewer gave up: {error}")));
                match WindowReceiver::answer(&air.front(offer), on_error).await {
                    Ok((receiver, answer)) => {
                        groups.insert(group.to_owned(), receiver);
                        let (id, answer) = (s.id.clone(), air.front(&answer));
                        let sent = api(&node, move |node| node.window_share_answer(id, answer)).await;
                        log.note(format!("the viewer has answered the offer: {sent:?}"));
                    }
                    Err(error) => log.note(format!("the viewer cannot answer the offer: {error:#}")),
                }
            }
            let Some(receiver) = groups.get(group) else {
                continue;
            };
            if !tracks.contains_key(&s.id) {
                let last = Arc::new(Mutex::new(None));
                let (pictured, seen) = (Arc::clone(&log), Arc::clone(&last));
                let on_frame = Arc::new(move |picture: ReceivedFrame| {
                    *seen.lock().unwrap() = Some(picture.rtp_timestamp);
                    pictured.pictures.lock().unwrap().push(Picture {
                        at: clock(),
                        whole: picture.keyframe,
                        size: picture.data.len(),
                        session: 1,
                        wire: f64::NAN,
                        gather: f64::NAN,
                        ready: f64::NAN,
                    });
                });
                match receiver.attach(slot, s.geometry.rtp_timestamp, on_frame) {
                    Ok(track) => {
                        tracks.insert(s.id.clone(), (track, last));
                    }
                    Err(error) => {
                        log.note(format!("no track for slot {slot}: {error:#}"));
                        continue;
                    }
                }
            }
            let (track, last) = &tracks[&s.id];
            if let Some(anchor) = s.geometry.rtp_timestamp {
                track.update_anchor(anchor);
            }
            let ready = reaches(&s.geometry, *last.lock().unwrap());
            let now = (s.geometry.revision, ready, s.interrupted);
            if told.get(&s.id) == Some(&now) || s.offer_sdp.is_some() {
                continue;
            }
            let first = told.insert(s.id.clone(), now).is_none();
            log.takes(s.geometry.revision, ready);
            let (id, r) = (s.id.clone(), s.geometry.rect);
            let surface = WindowSurface {
                session_id: id.clone(),
                content_rect: WindowRect {
                    x: CORNER,
                    y: CORNER,
                    width: r.width,
                    height: r.height,
                },
                geometry_revision: s.geometry.revision,
                focused: true,
                visible: true,
                media_ready: ready,
                covered: false,
            };
            let size = ViewerSize {
                width: r.width as u32,
                height: r.height as u32,
                scale: 1.,
                refresh_hz: 60,
            };
            let _ = api(&node, move |node| {
                if first {
                    let _ = node.window_share_viewer_size(id.clone(), size);
                    let _ = node.window_share_viewer_place(id, surface.content_rect, false);
                }
                node.window_share_surface(surface)
            })
            .await;
        }
    }
}

/// How far what arrives in the window lies from where the PC clicked.
fn shift(t: &Trial, single: bool) -> (f64, f64) {
    if !single {
        return (0., 0.);
    }
    let window = t.window();
    let mut numbers = window.split(' ').skip(2).map(|word| word.parse().unwrap_or(f64::NAN));
    let (x, y): (f64, f64) = (numbers.next().unwrap_or(f64::NAN), numbers.next().unwrap_or(f64::NAN));
    (x - CORNER, y - CORNER)
}

/// The clicks made between two moments: how many there were, and of those that arrived when each was made and when
/// it was there.
fn reached(t: &Trial, from: f64, to: f64, (right, below): (f64, f64)) -> (usize, Vec<(f64, f64)>) {
    let mut downs: Vec<(f64, f64, f64)> = {
        let stage = t.log.stage.lock().unwrap();
        let these = stage
            .iter()
            .filter(|(at, what)| *at >= from && what.starts_with("down"));
        these
            .filter_map(|(at, what)| {
                let mut words = what.split(' ').skip(1).map(|word| word.parse().unwrap_or(-1.));
                Some((*at, words.next()?, words.next()?))
            })
            .collect()
    };
    let clicks = t.log.clicks.lock().unwrap();
    let (mut made, mut there) = (0, Vec::new());
    for (at, x, y) in clicks.iter().filter(|(at, ..)| *at >= from && *at < to) {
        made += 1;
        let same =
            |(when, cx, cy): &(f64, f64, f64)| when > at && (cx - x - right).abs() < 3. && (cy - y - below).abs() < 3.;
        if let Some(number) = downs.iter().position(same) {
            there.push((*at, downs.remove(number).0));
        }
    }
    (made, there)
}

fn session(t: &Trial, single: bool) -> Option<(String, u64)> {
    let session = if single {
        windows_of(&t.a.node).pop()
    } else {
        shown(&t.a.node)
    };
    session.map(|s| (s.id, s.geometry.revision))
}

async fn case(t: &mut Trial, single: bool, film: bool, after: After) {
    let name = format!(
        "{}, {}, {after:?}",
        if single { "a window" } else { "the display" },
        if film { "a film" } else { "nothing moves" }
    );
    println!("== {name}");
    let began = clock();
    let taken = until(15., || reached(t, began, clock(), shift(t, single)).1.len() > 2).await;
    let before = session(t, single);
    let (true, Some((id, revision))) = (taken, before) else {
        t.tell(&name, began - 3000., began);
        println!("   no click arrives to begin with, {}", t.window());
        t.summary.push(format!("NO {name:<44} no click to begin with"));
        return;
    };
    rest(1.).await;
    let start = clock();
    t.air.set(Weather::Still);
    rest(3.).await;
    let control = clock();
    if after == After::ControlFirst {
        t.air.set(Weather::Only(VIEWER_PORT, SOURCE_PORT));
        let back = until(6.5, || linked(&t.a.node, t.source)).await;
        println!("   the control connection is back: {back}");
        // A single window ends five seconds after its picture connection has noticed the interruption, and that is
        // little more than a second from now.
        rest(if single { 0.5 } else { 1.2 }).await;
    }
    if let After::NoEnd(count) = after {
        t.air.lose_ends(count);
    }
    t.air.set(Weather::Clear);
    let end = clock();
    t.log.lines.lock().unwrap().push((start, "THE TROUBLE BEGINS".into()));
    t.log
        .lines
        .lock()
        .unwrap()
        .push((control, "THE CONTROL CONNECTION MAY COME BACK".into()));
    t.log.lines.lock().unwrap().push((end, "THE TROUBLE IS OVER".into()));
    rest(7.).await;
    t.air.lose_ends(0);

    let now = clock();
    let first = {
        let pictures = t.log.pictures.lock().unwrap();
        pictures.iter().find(|p| p.at > end).map(|p| p.at)
    };
    let takes = {
        let all = t.log.takes.lock().unwrap();
        let first = all.iter().find(|(at, _, ready)| *at > end && *ready);
        first.map(|(at, number, _)| (*at, *number))
    };
    let waits = {
        let all = t.log.takes.lock().unwrap();
        all.iter()
            .filter(|(at, _, ready)| *at > start && *at < now && !*ready)
            .count()
    };
    let shift = shift(t, single);
    let (made, blind) = reached(t, start, first.unwrap_or(now), shift);
    let (later, counted) = reached(t, first.unwrap_or(now), now - 500., shift);
    let after_all = session(t, single);
    let lives = after_all.as_ref().is_some_and(|(now, _)| *now == id);
    let right = lives && blind.is_empty() && !counted.is_empty();
    let ms = |at: f64| (at - end).round() as i64;
    let links: Vec<_> = {
        let links = t.log.links.lock().unwrap();
        let these = links.iter().filter(|(at, _)| *at > start && *at < now);
        these
            .map(|(at, there)| (ms(*at), if *there { "back" } else { "lost" }))
            .collect()
    };
    found(
        &format!("clicks around an interruption: {name}"),
        json!({
            "right": right, "lives": lives, "revision": [revision, after_all.map(|(_, now)| now)],
            "stall_ms": [ms(start), ms(control)], "control": links, "first_picture_ms": first.map(ms),
            "takes_input_ms": takes.map(|(at, number)| (ms(at), number)), "told_to_wait": waits,
            "blind_clicks": {"made": made, "counted": blind.iter().map(|(at, there)| (ms(*at), ms(*there))).collect::<Vec<_>>()},
            "later_clicks": {"made": later, "counted": counted.len(), "first": counted.first().map(|(at, there)| (ms(*at), ms(*there)))},
        }),
    );
    t.summary.push(format!(
        "{} {name:<44} blind clicks {:>2} of {:>2}, first picture {:>6}, first click {:>6}, of {later} later ones {}",
        if right { "OK" } else { "NO" },
        blind.len(),
        made,
        first.map_or("-".into(), |at| ms(at).to_string()),
        counted.first().map_or("-".into(), |(at, _)| ms(*at).to_string()),
        counted.len(),
    ));
    t.tell(&name, start - 500., end);
}

/// The window of the trial goes to the PC, if it is not there. An interruption that was too long has ended it.
async fn goes(t: &Trial) -> bool {
    if !windows_of(&t.a.node).is_empty() {
        return true;
    }
    for round in 0..3 {
        let (mac, other, pid, to) = (t.mac.clone(), t.mac.clone(), t.stage, t.viewer);
        if round > 0 {
            let host = api(&t.a.node, move |_| other.independent_start(DeviceKey(to))).await;
            println!("   the unseen screen once more: {:?}", host.map(|host| host.id));
            rest(2.).await;
        }
        let list = mac.independent_windows().unwrap_or_default();
        let Some(window) = list.iter().find(|w| w.pid == pid).cloned() else {
            println!("   the window of the trial is not offered: {list:?}");
            rest(2.).await;
            continue;
        };
        let before = clock();
        let sent = api(&t.a.node, move |_| mac.independent_send(DeviceKey(to), window.id, window.pid)).await;
        let there = || t.log.takes.lock().unwrap().iter().any(|(at, _, ready)| *at > before && *ready);
        let there = sent.is_ok() && until(20., there).await;
        println!("   the window goes to the PC: {sent:?}, its picture is there: {there}, {}", t.window());
        if there {
            rest(1.).await;
            return true;
        }
    }
    false
}

const KINDS: [After; 4] = [After::All, After::ControlFirst, After::NoEnd(1), After::NoEnd(2)];

async fn begin(t: &mut Trial, single: bool) {
    let there = if single { goes(t).await } else { t.open(Kind::Given).await };
    if !there {
        println!("   there is no picture to begin with");
    }
}

async fn all(t: &mut Trial, single: bool) {
    t.log.quick.store(single, Ordering::Relaxed);
    let _ = t.hand.send(Wish::Moves(true));
    let _ = t.hand.send(Wish::Clicks(true));
    // The screen stands still from now on.
    t.toggle();
    for _ in 0..3 {
        for after in KINDS {
            begin(t, single).await;
            case(t, single, false, after).await;
        }
    }
    t.toggle();
    for after in KINDS {
        begin(t, single).await;
        case(t, single, true, after).await;
    }
    let _ = t.hand.send(Wish::Clicks(false));
    let _ = t.hand.send(Wish::Moves(false));
}

/// The extended display.
pub(super) async fn display(t: &mut Trial) {
    t.log.own.store(false, Ordering::Relaxed);
    all(t, false).await;
}

/// One window of the Mac at the PC.
pub(super) async fn single(t: &mut Trial) {
    let (mac, viewer) = (t.mac.clone(), t.viewer);
    let peer = || DeviceKey(viewer);
    let can = until(30., || mac.independent_peers().is_ok_and(|all| all.contains(&peer()))).await;
    println!("== single windows; the PC can take them: {can}");
    let player = tokio::spawn(play(t.a.node.clone(), t.air.clone(), Arc::clone(&t.log)));
    let (other, to) = (mac.clone(), peer());
    let host = api(&t.a.node, move |_| other.independent_start(to)).await;
    let host = match host {
        Ok(host) => host,
        Err(error) => {
            println!("   there is no unseen screen: {error:?}");
            return;
        }
    };
    println!(
        "   the unseen screen is there: {}",
        until(10., || !unseen().is_empty()).await
    );
    if !goes(t).await {
        player.abort();
        return;
    }
    all(t, true).await;
    let ended = api(&t.a.node, move |_| mac.window_share_stop(host.id)).await;
    println!("   the unseen screen goes: {ended:?}");
    rest(2.).await;
    player.abort();
}
