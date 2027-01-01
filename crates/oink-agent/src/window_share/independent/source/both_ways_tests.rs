//! One computer gives its screen, and shows a window of the other one meanwhile, has its picture
//! moved to another monitor there or loses the connection for a while. The nodes and their
//! connection are real, the screens, the window and the pictures are not.
use super::*;
use crate::{
    api::AgentApi,
    snapshot_tests::{Displays, active, pair, pause, start_with_clip, until},
};
use oink_network::link::testing::set_direct_blocked;

struct Share<'a> {
    giver: &'a Node,
    viewer: &'a Node,
    view: WindowSession,
}

#[derive(Clone, Copy)]
enum End {
    Giver,
    Viewer,
    Pause,
}

/// Everything goes from one Mac to another in a test build, whatever system runs the tests.
async fn mac(dir: &std::path::Path, name: &str, displays: &Arc<Displays>) -> Node {
    let mut net = oink_test_support::network_config(dir.join(name), name, 0);
    net.os = "macos".into();
    start_with_clip(&net, displays, None).await
}

async fn macs(dir: &std::path::Path) -> (Node, Node) {
    let left = mac(dir, "left", &Displays::new("left")).await;
    let right = mac(dir, "right", &Displays::new("right")).await;
    pair(&left, &right).await;
    active(&left, &right).await;
    (left, right)
}

fn sessions(node: &Node) -> Vec<WindowSession> {
    node.window_share_sessions().unwrap()
}

/// Runs where the shares of `node` are kept.
fn inside<T: Send + 'static>(node: &Node, run: impl FnOnce(&mut Owner) -> T + Send + 'static) -> T {
    let handle = node.inner.window_share.get().unwrap();
    let done = handle.request(|reply| {
        Command::Test(Box::new(move |owner: &mut Owner| {
            let _ = reply.send(Ok(run(owner)));
        }))
    });
    done.unwrap()
}

/// Offers `view` as if its native work had been done.
fn give(owner: &mut Owner, view: WindowSession) -> ApiResult<()> {
    let peer = view.peer;
    if let Some(reason) = owner.conflict(peer, WindowDirection::Source, view.display) {
        return Err(state_error(reason));
    }
    let (id, window, geometry) = (view.id.clone(), view.source_window.clone(), view.geometry);
    let sdp = "v=0".to_owned();
    let offer = if view.display {
        let mut session = Session::new(view, false);
        session.bound = owner.streams.display_resume(peer, true);
        owner.session = Some(session);
        owner.publish();
        Action::Offer {
            id,
            window,
            geometry,
            sdp,
        }
    } else {
        let marker = owner.host(peer)?;
        owner.bind(peer);
        owner.publish_app(&marker);
        owner.publish_app(&view);
        owner.apps.source = Some(Source::new(marker, true));
        owner.apps.windows.push(App::new(view));
        Action::AppOffer {
            id,
            window,
            geometry,
            sdp: Some(sdp),
            held: None,
        }
    };
    let sent = owner.streams.send(peer, &offer);
    sent.map_err(|_| unavailable(request::INTERRUPTED))
}

impl<'a> Share<'a> {
    fn new(giver: &'a Node, viewer: &'a Node, id: String, display: bool) -> Self {
        let view = WindowSession {
            state: WindowState::Ready,
            display,
            ..placeholder(viewer.id(), id, "Sample", WindowDirection::Source)
        };
        Self { giver, viewer, view }
    }

    async fn open(&self) {
        until("each can give its screen to the other one", || {
            [(self.giver, self.viewer), (self.viewer, self.giver)]
                .into_iter()
                .all(|(node, peer)| node.window_share_peers().unwrap().contains(&peer.id().into()))
        })
        .await;
        let view = self.view.clone();
        inside(self.giver, |owner| give(owner, view)).unwrap();
        let id = &self.view.id;
        until("the offer has arrived", || {
            sessions(self.viewer)
                .iter()
                .any(|s| s.id == *id && s.offer_sdp.is_some())
        })
        .await;
        self.viewer.window_share_answer(id.clone(), "v=0".into()).unwrap();
    }

    fn goes_on(&self) -> bool {
        let sides = [
            (self.giver, WindowDirection::Source),
            (self.viewer, WindowDirection::Viewer),
        ];
        sides.into_iter().all(|(node, direction)| {
            sessions(node).iter().any(|s| {
                s.id == self.view.id && s.direction == direction && s.state == WindowState::Ready && !s.interrupted
            })
        })
    }

    /// Whether the giver and the viewer wait for the connection, but have not ended anything.
    fn waits(&self) -> [bool; 2] {
        [self.giver, self.viewer].map(|node| {
            let mut sessions = sessions(node).into_iter();
            sessions.any(|s| s.id == self.view.id && s.state == WindowState::Ready && s.interrupted)
        })
    }

    /// The two lose each other, or can find each other again.
    fn network(&self, there: bool) {
        for (node, peer) in [(self.giver, self.viewer), (self.viewer, self.giver)] {
            set_direct_blocked(&node.links().unwrap(), peer.id(), !there);
        }
    }

    /// Nothing of its kind is left on either computer, with a window not even its desk.
    fn over(&self) -> bool {
        [self.giver, self.viewer].into_iter().all(|node| {
            sessions(node)
                .iter()
                .all(|s| s.display != self.view.display || matches!(s.state, WindowState::Closed | WindowState::Failed))
        })
    }

    async fn end(&self, end: End) {
        let id = self.view.id.clone();
        match end {
            End::Giver => self.giver.window_share_stop(id).unwrap(),
            End::Viewer => self.viewer.window_share_stop(id).unwrap(),
            End::Pause => self.giver.update_settings(|s| s.screen_shared = false).unwrap(),
        }
        until("it has ended on both computers", || self.over()).await;
    }

    /// The viewer shows the screen on its whole monitor, or in a smaller window.
    fn show(&self, covers: bool) -> ViewerSize {
        let area = WindowRect {
            x: 0.,
            y: 0.,
            width: 800.,
            height: 600.,
        };
        let size = ViewerSize {
            width: if covers { 1600 } else { 800 },
            height: 600,
            scale: 1.,
            refresh_hz: 0,
        };
        let id = &self.view.id;
        self.viewer.window_share_viewer_place(id.clone(), area, covers).unwrap();
        self.viewer.window_share_viewer_size(id.clone(), size).unwrap();
        size
    }

    async fn knows(&self, covers: bool, size: ViewerSize) {
        until("the giver knows where and how large its screen is shown", || {
            inside(self.giver, |owner| {
                let screen = owner.session.as_ref().unwrap();
                (screen.view.place.as_ref().map(|place| place.covers), screen.viewer)
            }) == (Some(covers), Some(size))
        })
        .await;
    }

    async fn covers(&self, covers: bool) {
        self.knows(covers, self.show(covers)).await;
    }
}

#[test]
fn a_screen_and_a_window_in_opposite_directions_begin_and_end_in_every_order() {
    // Only a test build offers single windows.
    if !env!("OINK_RELEASE_VERSION").ends_with("-test") {
        return;
    }
    crate::test_watchdog::run(module_path!(), "both ways", Some(6), async {
        let dir = tempfile::tempdir().unwrap();
        let left = mac(dir.path(), "left", &Displays::new("left")).await;
        let right = mac(dir.path(), "right", &Displays::new("right")).await;
        pair(&left, &right).await;
        active(&left, &right).await;
        until("both can give single windows", || {
            left.independent_peers().unwrap().contains(&right.id().into())
                && right.independent_peers().unwrap().contains(&left.id().into())
        })
        .await;

        // Whether the screen begins first, and whether it ends first.
        let rounds = [
            (true, true, End::Giver),
            (true, false, End::Viewer),
            (false, true, End::Viewer),
            (false, false, End::Giver),
            (true, true, End::Pause),
        ];
        for ((begins, ends, end), number) in rounds.into_iter().zip(1..) {
            let screen = Share::new(&left, &right, format!("{number:032x}"), true);
            let window = Share::new(&right, &left, format!("af{number:022x}000001a0"), false);
            let order = |first| if first { [&screen, &window] } else { [&window, &screen] };
            for share in order(begins) {
                share.open().await;
            }
            until("both go on beside each other", || screen.goes_on() && window.goes_on()).await;
            screen.covers(true).await;

            let [first, second] = order(ends);
            first.end(end).await;
            if ends {
                // The right one gives windows, so it cannot give its screen.
                let screen = left.window_share_request(right.id().into());
                assert_eq!(screen, Err(state_error(GIVES_WINDOWS)));
            } else {
                screen.covers(false).await;
            }
            assert!(second.goes_on());
            second.end(end).await;
        }
        left.shutdown().await;
        right.shutdown().await;
    });
}

#[test]
fn both_computers_choose_the_monitor_of_an_extended_display_and_the_next_one_opens_there() {
    // Only a test build extends the screen of a Mac to another one.
    if !env!("OINK_RELEASE_VERSION").ends_with("-test") {
        return;
    }
    crate::test_watchdog::run(module_path!(), "monitor", Some(6), async {
        let dir = tempfile::tempdir().unwrap();
        let desk = Displays::new("laptop");
        desk.attach(DisplayInfo {
            key: "outer".into(),
            bounds: oink_foundation::Rect::new(-450., -1080., 1920., 1080.),
            is_primary: false,
            is_builtin: false,
            ..desk.info()
        });
        let left = mac(dir.path(), "left", &Displays::new("left")).await;
        let right = mac(dir.path(), "right", &desk).await;
        pair(&left, &right).await;
        active(&left, &right).await;
        until("the left one can give its screen to two monitors", || {
            left.window_share_peers().unwrap().contains(&right.id().into())
                && right.link_config().unwrap().local_displays().displays.len() == 2
        })
        .await;
        let area = |monitor: &str| {
            let displays = right.link_config().unwrap().local_displays();
            monitor::bounds(&displays.displays, monitor)
        };
        let wish = |monitor: &str, here| {
            Some(ShowIn {
                area: area(monitor).unwrap(),
                here,
            })
        };
        let wishes: Arc<Mutex<Vec<Option<ShowIn>>>> = Arc::default();
        let seen = wishes.clone();
        right.subscribe(Arc::new(move |event: &ApiEvent| {
            if let ApiEvent::WindowShare { session } = event {
                lock(&seen).push(session.show_in);
            }
        }));

        let share = Share::new(&left, &right, format!("{:032x}", 1), true);
        let id = &share.view.id;
        let show_in = || sessions(&right)[0].show_in;
        let stands = async |monitor: &str, covers: bool| {
            let place = ViewerPlace {
                monitor: monitor.into(),
                covers,
            };
            let area = area(monitor).unwrap();
            right.window_share_viewer_place(id.clone(), area, covers).unwrap();
            until("both know where the picture is", || {
                [&left, &right]
                    .iter()
                    .all(|node| sessions(node)[0].place.as_ref() == Some(&place))
            })
            .await;
        };
        let remembers = async |monitor: &str| {
            let left = left.id().to_string();
            until("the choice is remembered", || {
                right.settings().display_monitors.get(&left).map(String::as_str) == Some(monitor)
            })
            .await;
        };
        share.open().await;
        assert_eq!(show_in(), None, "nobody has chosen a monitor yet");
        stands("laptop", true).await;

        // The one that gives the screen has the arrangement in front of it.
        left.window_share_show_on(id.clone(), "outer".into()).unwrap();
        until("the wish has arrived", || show_in() == wish("outer", false)).await;
        remembers("outer").await;
        stands("laptop", false).await;
        assert_eq!(show_in(), wish("outer", false), "it is still on its way");
        stands("outer", true).await;
        assert_eq!(show_in(), None);
        // The person drags it back at once.
        stands("laptop", true).await;
        remembers("laptop").await;
        // They drag it away and call it back before that counts. It takes its time.
        stands("outer", true).await;
        left.window_share_show_on(id.clone(), "laptop".into()).unwrap();
        until("the wish has arrived", || show_in() == wish("laptop", false)).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        remembers("laptop").await;
        stands("laptop", true).await;

        // The one that shows it. The second time the picture has not moved.
        let gone = right.window_share_show_on(id.clone(), "gone".into());
        assert_eq!(gone, Err(unavailable(monitor::MISSING)));
        lock(&wishes).clear();
        let choose = |monitor: &str| right.window_share_show_on(id.clone(), monitor.into()).unwrap();
        for _ in 0..2 {
            choose("outer");
        }
        assert_eq!(*lock(&wishes), [wish("outer", true), None, wish("outer", true)]);
        remembers("outer").await;
        choose("laptop");
        assert_eq!(show_in(), None, "it is there");
        remembers("laptop").await;
        choose("outer");
        remembers("outer").await;
        share.end(End::Giver).await;

        let share = Share::new(&left, &right, format!("{:032x}", 2), true);
        share.open().await;
        let opens = sessions(&right).into_iter().find(|s| s.id == share.view.id).unwrap();
        assert_eq!(opens.show_in, wish("outer", false));
        share.end(End::Viewer).await;
        left.shutdown().await;
        right.shutdown().await;
    });
}

#[test]
fn an_extended_display_goes_on_after_the_connection_was_lost() {
    // Only a test build extends the screen of a Mac to another one.
    if !env!("OINK_RELEASE_VERSION").ends_with("-test") {
        return;
    }
    const KEY: &str = "12345678-90AB-CDEF-0123-456789ABCDEF";
    crate::test_watchdog::run(module_path!(), "lost connection", Some(6), async {
        let dir = tempfile::tempdir().unwrap();
        let (left, right) = macs(dir.path()).await;
        let share = Share::new(&left, &right, format!("{:032x}", 1), true);
        share.open().await;
        share.covers(true).await;

        share.network(false);
        until("both wait", || share.waits() == [true; 2]).await;
        // Both learn later what has changed on the other side meanwhile.
        let size = share.show(false);
        let moved = inside(&left, |owner| {
            let view = &mut owner.session.as_mut().unwrap().view;
            view.source_display_key = Some(KEY.into());
            let mut geometry = view.geometry;
            geometry.revision += 1;
            geometry.rtp_timestamp = Some(9);
            geometry.rect.x = -1600.;
            lock(&owner.updates).geometry = Some((view.id.clone(), geometry));
            owner.update_wake.notify_one();
            geometry
        });
        until("the display stands elsewhere", || sessions(&left)[0].geometry == moved).await;
        assert_eq!(share.waits(), [true; 2]);

        share.network(true);
        // The viewer still has the picture from before, which no longer counts.
        let renewed = resume::renewed(moved);
        assert_eq!((renewed.revision, renewed.rtp_timestamp), (moved.revision + 1, None));
        until("the viewer knows the new place and the key", || {
            let shown = &sessions(&right)[0];
            shown.geometry == renewed && shown.source_display_key.as_deref() == Some(KEY) && share.goes_on()
        })
        .await;
        assert_eq!(sessions(&left)[0].geometry, renewed);
        share.knows(false, size).await;
        share.covers(true).await;
        share.end(End::Giver).await;
        left.shutdown().await;
        right.shutdown().await;
    });
}

#[test]
fn the_viewer_of_a_window_says_that_the_connection_is_lost_until_it_is_back() {
    // Only a test build offers single windows.
    if !env!("OINK_RELEASE_VERSION").ends_with("-test") {
        return;
    }
    crate::test_watchdog::run(module_path!(), "lost window", Some(6), async {
        let dir = tempfile::tempdir().unwrap();
        let (left, right) = macs(dir.path()).await;
        let share = Share::new(&left, &right, format!("af{:022x}000001a0", 1), false);
        share.open().await;
        until("it goes on", || share.goes_on()).await;

        share.network(false);
        until("both wait", || {
            [&left, &right].into_iter().all(|node| {
                inside(node, |owner| {
                    let recovery = owner.apps.recovery.as_mut();
                    // A window does not wait as long as a busy computer may need to connect again.
                    let later = Instant::now() + resume::LIMIT;
                    recovery.map(|recovery| recovery.started = later).is_some()
                })
            })
        })
        .await;
        assert_eq!(share.waits(), [false, true]);
        share.network(true);
        until("it goes on again", || share.goes_on()).await;
        left.shutdown().await;
        right.shutdown().await;
    });
}

#[test]
fn a_display_ends_as_before_where_nobody_waits_for_the_connection() {
    if !env!("OINK_RELEASE_VERSION").ends_with("-test") {
        return;
    }
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Case {
        GiverStops,
        ViewerStops,
        TooLate,
        OtherRun,
        EarlierVersion,
        Removed,
    }
    use Case::{EarlierVersion, GiverStops, OtherRun, Removed, TooLate, ViewerStops};
    crate::test_watchdog::run(module_path!(), "no connection", Some(6), async {
        let dir = tempfile::tempdir().unwrap();
        let (left, right) = macs(dir.path()).await;
        let cases = [GiverStops, ViewerStops, TooLate, OtherRun, EarlierVersion, Removed];
        for (case, number) in cases.into_iter().zip(1..) {
            let share = Share::new(&left, &right, format!("{number:032x}"), true);
            let id = share.view.id.clone();
            share.open().await;
            until("it goes on", || share.goes_on()).await;
            if case == EarlierVersion {
                for node in [&left, &right] {
                    inside(node, |owner| owner.session.as_mut().unwrap().bound = None);
                }
            }
            let began = Instant::now();
            share.network(false);
            if case != EarlierVersion {
                until("both wait", || share.waits() == [true; 2]).await;
            }
            match case {
                GiverStops => left.window_share_stop(id).unwrap(),
                ViewerStops => right.window_share_stop(id).unwrap(),
                TooLate => inside(&left, |owner| {
                    let recovery = &mut owner.session.as_mut().unwrap().recovery;
                    recovery.as_mut().unwrap().started -= resume::LIMIT;
                }),
                // The program of the other computer has started again.
                OtherRun => inside(&left, |owner| {
                    let run = &mut owner.session.as_mut().unwrap().bound;
                    run.as_mut().unwrap().nonce = [9; 16];
                }),
                Removed => left.remove_member(right.id().into()).unwrap(),
                EarlierVersion => until("both have ended it", || share.over()).await,
            }
            let node = if case == ViewerStops { &right } else { &left };
            if case != OtherRun {
                until("it has ended here without the other one", || {
                    let ended = &sessions(node)[0];
                    let stopped = matches!(case, GiverStops | ViewerStops);
                    let error = (!stopped).then_some(request::INTERRUPTED);
                    ended.state != WindowState::Ready && ended.error.as_deref() == error && !ended.interrupted
                })
                .await;
            }
            share.network(true);
            if case != Removed {
                until("the other one has ended it too", || share.over()).await;
            }
            assert!(began.elapsed() < resume::LIMIT / 2, "{case:?}");
        }
        left.shutdown().await;
        right.shutdown().await;
    });
}

#[test]
fn a_computer_that_pauses_or_quits_does_not_let_the_other_one_wait() {
    if !env!("OINK_RELEASE_VERSION").ends_with("-test") {
        return;
    }
    crate::test_watchdog::run(module_path!(), "pause and quit", Some(6), async {
        let dir = tempfile::tempdir().unwrap();
        let (left, right) = macs(dir.path()).await;
        for (number, quits) in [(1, false), (2, true)] {
            let share = Share::new(&left, &right, format!("{number:032x}"), true);
            share.open().await;
            until("it goes on", || share.goes_on()).await;
            let began = Instant::now();
            if quits {
                right.shutdown().await;
            } else {
                pause(&right, true).await;
            }
            until("the giver has its screen for itself", || {
                sessions(&left)[0].state != WindowState::Ready
            })
            .await;
            assert!(began.elapsed() < resume::LIMIT / 2);
            if !quits {
                pause(&right, false).await;
            }
        }
        left.shutdown().await;
    });
}
