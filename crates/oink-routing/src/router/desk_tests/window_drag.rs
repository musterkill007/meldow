//! A window at the upper monitor is dragged against the Windows computer, with the mouse and
//! the keyboard of either one. The owner of the native windows is played by the test.
use super::*;
use crate::WindowDrag;
use oink_foundation::{
    clipboard::ClipData,
    content::ClipId,
    window_share::{WindowRect, WindowSurface},
};

const COMMAND: KeyCode = KeyCode::LEFT_GUI;

/// The virtual display that nobody sees touches the desktop with a single pixel.
fn parked() -> Rect {
    Rect::new(1470., 955., 1920., 1080.)
}

impl Desk {
    fn giving(window_drag: WindowDrag) -> Self {
        let mut desk = Self::new(M, parked());
        desk.show(None);
        desk.routers[M].enable_window_drag(true);
        desk.routers[M].cfg.settings.window_drag = window_drag;
        desk
    }

    fn drag_files(&mut self) {
        for router in &mut self.routers {
            router.set_dnd_available(true);
        }
        self.settle();
    }

    fn key(&mut self, keyboard: usize, code: KeyCode, pressed: bool) {
        self.event(keyboard, InputEvent::Key { code, pressed });
        self.settle();
    }

    /// Keys go down before the button, on the way and at the edge.
    fn drag(&mut self, mouse: usize, [before, on_the_way, at_the_edge]: [Option<KeyCode>; 3]) {
        self.start(M, 1300., -500.);
        if let Some(code) = before {
            self.key(mouse, code, true);
        }
        self.button(mouse, true);
        self.report(mouse, 4., 0.);
        if let Some(code) = on_the_way {
            self.key(mouse, code, true);
        }
        assert_eq!(self.push(mouse, 40., 0.), "external");
        if let Some(code) = at_the_edge {
            self.key(mouse, code, true);
        }
    }

    fn asked(&self) -> usize {
        let windows = ScreenId::new(IDS[W], "windows");
        self.dragged
            .iter()
            .filter(|event| matches!(event, WindowDragEvent::Asked { to } if to.screen == windows))
            .count()
    }

    fn released(&self) -> usize {
        self.dragged
            .iter()
            .filter(|event| **event == WindowDragEvent::Released)
            .count()
    }

    fn keys_seen(&self, at: usize) -> usize {
        self.seen[at]
            .iter()
            .filter(|event| matches!(event, InjectEvent::Key { .. }))
            .count()
    }

    /// Nothing is held anywhere any more, and every system has seen a release for each press.
    fn assert_balanced(&self) {
        for (router, seen) in self.routers.iter().zip(&self.seen) {
            let mut down = Vec::new();
            for event in seen {
                let (item, pressed) = match event {
                    InjectEvent::Button { button, pressed } => (HeldItem::Button(*button), pressed),
                    InjectEvent::Key { code, pressed } => (HeldItem::Key(*code), pressed),
                    _ => unreachable!(),
                };
                let at = down.iter().position(|held| *held == item);
                assert_eq!(at.is_none(), *pressed, "{seen:?}");
                match at {
                    Some(at) => {
                        down.remove(at);
                    }
                    None => down.push(item),
                }
            }
            assert!(down.is_empty(), "{seen:?}");
            assert!(router.keys.is_empty() && router.buttons.is_empty());
            assert!(router.key_refs.is_empty() && router.button_refs.is_empty());
            assert!(router.held.values().all(|h| h.keys.is_empty() && h.buttons.is_empty()));
        }
    }
}

#[test]
fn each_gesture_asks_once_for_each_approach_and_only_with_its_key_or_time() {
    use WindowDrag::*;
    let (shift, right_command, right_control) = (KeyCode::LEFT_SHIFT, KeyCode::RIGHT_GUI, KeyCode::RIGHT_CTRL);
    for mouse in [M, W] {
        for (gesture, keys, asks) in [
            (KeyAtEdge, [None, None, None], false),
            (KeyAtEdge, [None, None, Some(COMMAND)], true),
            (KeyAtEdge, [None, None, Some(right_control)], true),
            (KeyAtEdge, [None, Some(KeyCode::LEFT_CTRL), None], true),
            (KeyAtEdge, [None, None, Some(shift)], false),
            (KeyHeld, [Some(right_command), None, None], true),
            (KeyHeld, [Some(right_control), None, None], true),
            (KeyHeld, [Some(COMMAND), None, None], false),
            (KeyHeld, [None, Some(right_command), None], false),
            (KeyHeld, [None, None, Some(right_command)], false),
            (Push, [None, None, None], true),
        ] {
            let mut desk = Desk::giving(gesture);
            desk.drag(mouse, keys);
            let context = format!("mouse {mouse}, {gesture:?}, {keys:?}");
            let began = WindowDragEvent::Began {
                at: Point::new(1300., -500.),
            };
            assert_eq!(desk.dragged[0], began, "{context}");
            assert_eq!(desk.asked(), usize::from(asks), "{context}");
            desk.push(mouse, 40., 0.);
            assert_eq!(desk.asked(), usize::from(asks), "{context}");
            desk.push(mouse, -4., 0.);
            desk.push(mouse, 40., 0.);
            assert_eq!(desk.asked(), 2 * usize::from(asks), "{context}");
            assert_eq!(desk.dragged.iter().filter(|e| **e == began).count(), 1, "{context}");
        }
    }
}

/// It went down while a viewer here had the focus, and the press on the other window took that away.
#[test]
fn a_key_that_a_picture_has_taken_belongs_to_the_gesture_as_well() {
    let focus = |desk: &mut Desk, focused| {
        let surface = WindowSurface {
            session_id: "0123456789abcdef0123456789abcdef".into(),
            content_rect: WindowRect {
                x: 100.,
                y: 100.,
                width: 400.,
                height: 300.,
            },
            geometry_revision: 1,
            focused,
            visible: true,
            media_ready: true,
            covered: false,
        };
        desk.routers[M].set_window_share_surface(IDS[W], surface);
        desk.settle();
    };
    for mouse in [M, W] {
        for (gesture, key) in [
            (WindowDrag::KeyHeld, KeyCode::RIGHT_GUI),
            (WindowDrag::KeyAtEdge, COMMAND),
        ] {
            let mut desk = Desk::giving(gesture);
            desk.start(M, 1300., -500.);
            focus(&mut desk, true);
            desk.key(mouse, key, true);
            desk.button(mouse, true);
            focus(&mut desk, false);
            desk.report(mouse, 4., 0.);
            assert_eq!(desk.push(mouse, 40., 0.), "external");
            assert_eq!(desk.asked(), 1, "mouse {mouse}, {gesture:?}");
            desk.key(mouse, key, false);
            desk.button(mouse, false);
            assert_eq!(desk.keys_seen(M), 0);
            desk.assert_balanced();
        }
    }
}

#[test]
fn a_push_has_to_last() {
    for mouse in [M, W] {
        let mut desk = Desk::giving(WindowDrag::Push);
        desk.start(M, 1300., -500.);
        desk.button(mouse, true);
        for _ in 0..3 {
            for _ in 0..40 {
                desk.report(mouse, 40., 0.);
            }
            desk.now += 1_000_000;
        }
        assert_eq!(desk.asked(), 0);
        desk.push(mouse, 40., 0.);
        assert_eq!(desk.asked(), 1);
    }
}

#[test]
fn only_the_left_button_alone_takes_a_window_and_not_past_a_lock() {
    let (left, right) = (MouseButton::Left, MouseButton::Right);
    for mouse in [M, W] {
        for (buttons, locked) in [(vec![right], false), (vec![left, right], false), (vec![left], true)] {
            let mut desk = Desk::giving(WindowDrag::KeyAtEdge);
            desk.start(M, 1300., -500.);
            desk.routers[M].set_locked(locked);
            desk.settle();
            for button in buttons {
                desk.event(mouse, InputEvent::Button { button, pressed: true });
                desk.settle();
            }
            assert_eq!(desk.push(mouse, 40., 0.), "external");
            desk.key(mouse, COMMAND, true);
            assert_eq!(desk.asked(), 0);
            // The key means what it always means.
            assert_eq!(desk.keys_seen(M), 1);
        }
    }
}

#[test]
fn dragged_files_keep_their_own_way() {
    for mouse in [M, W] {
        let mut desk = Desk::giving(WindowDrag::KeyAtEdge);
        desk.drag_files();
        desk.start(M, 1300., -500.);
        desk.button(mouse, true);
        for _ in 0..80 {
            desk.report(mouse, 40., 0.);
            if desk.routers[M].dnd_state_name() == "probing" {
                let id = ClipId {
                    origin: IDS[M],
                    seq: crate::dnd::DND_SEQ_BIT | 1,
                };
                desk.routers[M].on_dnd_event(DndEvent::Detected {
                    id,
                    items: vec![ClipData::Text("drag".into())],
                });
                desk.settle();
            }
        }
        assert_eq!(desk.routers[M].dnd_state_name(), "leaving");
        desk.key(mouse, COMMAND, true);
        assert_eq!(desk.asked(), 0);
        assert_eq!(desk.keys_seen(M), 1);
    }
}

#[test]
fn a_window_goes_along_and_every_press_finds_its_release() {
    for mouse in [M, W] {
        for files in [false, true] {
            for (keys, seen) in [([None, None, Some(COMMAND)], 0), ([None, Some(COMMAND), None], 2)] {
                let mut desk = Desk::giving(WindowDrag::KeyAtEdge);
                if files {
                    desk.drag_files();
                }
                desk.drag(mouse, keys);
                assert!(desk.routers[M].carry_window());
                desk.settle();
                // The system lets go where the drag began.
                assert!(near(desk.cursor[M], 1300., -500.));
                assert_eq!(desk.place(), "windows");
                assert!((desk.cursor[W].y - 810.).abs() < 1.);
                assert_eq!(desk.push(mouse, 5., 0.), "windows");
                assert_eq!(desk.released(), 0);
                desk.key(mouse, COMMAND, false);
                desk.button(mouse, false);
                assert_eq!(desk.released(), 1);
                // The other system sees no lone key, and neither does this one when the key
                // belonged to the gesture.
                assert!(desk.seen[W].is_empty(), "{:?}", desk.seen[W]);
                assert_eq!(desk.keys_seen(M), seen);
                desk.assert_balanced();
            }
        }
    }
}

/// Windows gives the window, to the left. Its unseen screen stands in the corner away from there.
#[test]
fn a_window_leaves_the_windows_computer_in_the_same_way() {
    let external = ScreenId::new(IDS[M], "external");
    for mouse in [W, M] {
        let mut desk = Desk::new(W, Rect::new(2560., 1439., 1920., 1080.));
        desk.show(None);
        desk.routers[W].enable_window_drag(true);
        desk.start(W, 300., 600.);
        desk.button(mouse, true);
        desk.report(mouse, -4., 0.);
        desk.key(mouse, COMMAND, true);
        assert_eq!(desk.push(mouse, -40., 0.), "windows");
        let [WindowDragEvent::Began { at }, WindowDragEvent::Asked { to }] = &desk.dragged[..] else {
            panic!("{:?}", desk.dragged);
        };
        assert!(near(*at, 300., 600.) && to.screen == external);
        assert!(desk.routers[W].carry_window());
        desk.settle();
        // At the edge the system would tile the window.
        assert!(near(desk.cursor[W], 300., 600.));
        assert_eq!(desk.place(), "external");
        assert_eq!(desk.push(mouse, -5., 0.), "external");
        assert_eq!(desk.released(), 0);
        desk.key(mouse, COMMAND, false);
        desk.button(mouse, false);
        assert_eq!(desk.released(), 1);
        // Its system has seen the key go down. Alone it would open the Start menu.
        assert!(desk.seen[W].contains(&InjectEvent::Key {
            code: KeyCode::MENU_MASK,
            pressed: true
        }));
        assert!(desk.seen[M].is_empty(), "{:?}", desk.seen[M]);
        desk.assert_balanced();
    }
}

#[test]
fn the_mouse_of_the_other_computer_brings_a_window_and_its_system_sees_no_button() {
    let mut desk = Desk::giving(WindowDrag::KeyAtEdge);
    desk.drag(W, [None, None, Some(COMMAND)]);
    assert!(desk.routers[M].carry_window());
    desk.settle();
    assert_eq!(desk.place(), "windows");
    // Its button is still down, and now its pointer is on its own screen.
    let up = InputEvent::Button {
        button: MouseButton::Left,
        pressed: false,
    };
    assert_eq!(desk.event(W, up), Disposition::Swallow);
    desk.settle();
    assert_eq!(desk.released(), 1);
    desk.key(W, COMMAND, false);
    assert!(desk.seen[W].is_empty(), "{:?}", desk.seen[W]);
    // The next click is an ordinary one again.
    desk.button(W, true);
    desk.button(W, false);
    assert_eq!(desk.seen[W].len(), 2);
    assert_eq!(desk.released(), 1);
    desk.assert_balanced();
}

#[test]
fn a_key_without_a_window_is_given_back() {
    for mouse in [M, W] {
        let mut desk = Desk::giving(WindowDrag::KeyAtEdge);
        desk.drag(mouse, [None, None, Some(COMMAND)]);
        assert_eq!(desk.keys_seen(M), 0);
        desk.routers[M].keep_window();
        desk.settle();
        assert_eq!(desk.keys_seen(M), 1);
        assert_eq!(desk.place(), "external");
        desk.key(mouse, COMMAND, false);
        desk.button(mouse, false);
        assert!(desk.seen[W].is_empty(), "{:?}", desk.seen[W]);
        assert_eq!(desk.released(), 0);
        desk.assert_balanced();
    }
}

#[test]
fn a_button_that_is_up_before_the_answer_leaves_the_window_here() {
    for mouse in [M, W] {
        let mut desk = Desk::giving(WindowDrag::KeyAtEdge);
        desk.drag(mouse, [None, None, Some(COMMAND)]);
        desk.button(mouse, false);
        assert!(!desk.routers[M].carry_window());
        desk.settle();
        assert_eq!(desk.place(), "external");
        assert_eq!(desk.released(), 0);
        desk.key(mouse, COMMAND, false);
        desk.assert_balanced();
    }
}

#[test]
fn the_release_is_reported_when_the_other_computer_has_gone() {
    for mouse in [M, W] {
        let mut desk = Desk::giving(WindowDrag::KeyAtEdge);
        desk.drag(mouse, [None, None, Some(COMMAND)]);
        assert!(desk.routers[M].carry_window());
        desk.settle();
        desk.routers[M].detach_input(IDS[W]);
        desk.settle();
        if mouse == M {
            assert_eq!(desk.released(), 0);
            desk.button(M, false);
        }
        assert_eq!(desk.released(), 1);
    }
}
