//! One computer gives its screen, and shows a window of the other one meanwhile or has its picture
//! moved to another monitor there. The nodes and their connection are real, the screens, the window
//! and the pictures are not.
use super::*;
use crate::{
    api::AgentApi,
    snapshot_tests::{Displays, active, pair, start_with_clip, until},
};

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

fn sessions(node: &Node) -> Vec<WindowSession> {
    node.window_share_sessions().unwrap()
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
        owner.session = Some(Session::new(view, false));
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
        let view = self.view.clone();
        let handle = self.giver.inner.window_share.get().unwrap();
        let given = handle.request(|reply| {
            Command::Test(Box::new(move |owner: &mut Owner| {
                let _ = reply.send(give(owner, view));
            }))
        });
        given.unwrap();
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
            sessions(node)
                .iter()
                .any(|s| s.id == self.view.id && s.direction == direction && s.state == WindowState::Ready)
        })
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

    /// The giver of a screen gets to know where and how large the viewer shows it.
    async fn covers(&self, covers: bool) {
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
        let handle = self.giver.inner.window_share.get().unwrap();
        until("the giver knows where and how large its screen is shown", || {
            let known = handle.request(|reply| {
                Command::Test(Box::new(move |owner: &mut Owner| {
                    let screen = owner.session.as_ref().unwrap();
                    let covers = screen.view.place.as_ref().map(|place| place.covers);
                    let _ = reply.send(Ok((covers, screen.viewer)));
                }))
            });
            known == Ok((Some(covers), Some(size)))
        })
        .await;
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
