//! A window that is dragged against an edge goes to the computer behind it. The button, the
//! edge and the gesture are decided here. Whether a window hangs on the pointer, only the
//! owner of the native windows can tell: it is asked, and answers with `carry_window` or
//! `keep_window`. When it refuses a gesture and says why, it answers nothing.
use super::*;
use crate::config::{ButtonHandoff, WindowDrag};
use crate::router::StatusEvent;
use oink_foundation::input::{InjectEvent, KeyCode};

const RIGHT_KEYS: [KeyCode; 2] = [KeyCode::RIGHT_GUI, KeyCode::RIGHT_CTRL];
const KEYS: [KeyCode; 4] = [
    KeyCode::LEFT_GUI,
    KeyCode::LEFT_CTRL,
    KeyCode::RIGHT_GUI,
    KeyCode::RIGHT_CTRL,
];
/// How long the pointer pushes when no key belongs to the gesture.
const PUSH_US: u64 = 500_000;

/// For the owner of the native windows, in this order.
#[derive(Clone, Debug, PartialEq)]
pub enum WindowDragEvent {
    /// The pointer moves for the first time since the left button went down at `at`.
    Began { at: Point },
    /// The gesture is complete at the edge that leads to `to`. Once for each approach.
    Asked { to: ScreenPos },
    /// The button that carried a window is up, or its computer has gone.
    Released,
}

#[derive(Debug, Default)]
pub(super) struct WindowPress {
    /// This computer can give single windows away.
    pub offered: bool,
    /// The left button went down here, and the pointer has not moved since.
    still: bool,
    /// The right Command or Control key is down since before the drag.
    right_key: bool,
    /// The key that completed the gesture. No system has seen it go down.
    key: Option<(DeviceId, KeyCode)>,
    /// Whose button carries a window. The systems have seen it come up, the router keeps it
    /// in its ledger until it really does.
    carried: Option<DeviceId>,
}

impl Router {
    pub fn enable_window_drag(&mut self, enabled: bool) {
        self.dnd.window.offered = enabled;
    }

    /// What hangs on the pointer is a window, and it goes along: this system sees the button
    /// come up, the other computer gets the pointer. False when the moment has passed.
    pub fn carry_window(&mut self) -> bool {
        let Some((input, gesture)) = self.dnd_window_waiting().filter(|(_, gesture)| gesture.asked) else {
            return false;
        };
        let landing = gesture.landing.clone();
        // This system lets go where the drag began, and the window is back there. At the edge it
        // would tile the window. And it puts a window back to where it was dropped when the
        // unseen screen goes, whatever has moved it since.
        let Some(start) = self.dnd.press_origin.clone() else {
            return false;
        };
        tracing::info!(?input, to = ?landing.screen.device, epoch = self.epoch + 1, "a dragged window goes along");
        let trail = self.trail_pointer();
        let at = start.local;
        let left = MouseButton::Left;
        // This system has seen the press itself, and the hand still holds the button.
        let own = input == self.me() && self.buttons.get(&left) == Some(&Target::Local);
        self.out.push(Output::Inject(if own {
            InjectEvent::EarlyRelease { at }
        } else {
            InjectEvent::MoveTo { pos: at }
        }));
        self.pointer = Some(start);
        self.dnd.window.carried = Some(input);
        if input != self.me() {
            self.release_button_ref(left);
        } else if let Some(target) = self.buttons.insert(left, Target::Dropped) {
            self.release_local_button(left, target);
        }
        // A key that went down before the edge comes up here without having done anything.
        self.inject_menu_mask();
        self.hand_off(landing, trail);
        true
    }

    /// No window hangs on the pointer. The key means again what it always means.
    pub fn keep_window(&mut self) {
        let Some((input, code)) = self.dnd.window.key.take() else {
            return;
        };
        if input == self.me() {
            self.retarget_modifiers();
        } else if let Some(held) = self.held.get_mut(&input)
            && held.keys.get(&code) == Some(&KeyCode::NONE)
        {
            held.keys.remove(&code);
            self.target_key(input, code, true);
        }
    }

    /// The left button went down on this computer.
    pub(in crate::router) fn dnd_window_pressed(&mut self) {
        self.dnd.window.still = self.dnd.window.offered;
    }

    /// The first motion tells a drag from a click.
    pub(in crate::router) fn dnd_window_moved(&mut self) {
        if std::mem::take(&mut self.dnd.window.still)
            && self.handoff_blocked()
            && let Some(at) = self.dnd.press_origin.as_ref().map(|p| p.local)
        {
            self.dnd.window.right_key = self.dnd_window_key_held(&RIGHT_KEYS);
            self.dnd_window_report(WindowDragEvent::Began { at });
        }
    }

    /// Whether this key press completes the gesture. Then it belongs to the gesture, and no
    /// system may see it: alone it would open the Start menu or run a hotkey.
    pub(in crate::router) fn dnd_window_key(&mut self, input: DeviceId, code: KeyCode) -> bool {
        let taken = KEYS.contains(&code)
            && self.cfg.settings.window_drag == WindowDrag::KeyAtEdge
            && (input != self.me() || !self.keyboard_local())
            && self.dnd_window_waiting().is_some_and(|(_, gesture)| !gesture.asked);
        if taken {
            self.dnd.window.key = Some((input, code));
        }
        taken
    }

    /// The key of the gesture stays behind when the pointer leaves with a window. The other
    /// computer would see it go down and come up alone.
    pub(in crate::router) fn dnd_window_keeps(&self, code: KeyCode) -> bool {
        // A held button is a wall for everything but a drag, and a drag of files announces
        // itself. So a pointer that arrives while the own button still holds on to the
        // computer it comes from brings a window.
        let arriving = self.holder == self.me()
            && self.cfg.settings.button_handoff == ButtonHandoff::Block
            && self.dnd.pending.is_none()
            && matches!(self.buttons.get(&MouseButton::Left), Some(Target::Remote(_)));
        KEYS.contains(&code) && (arriving || self.dnd.window.carried.is_some())
    }

    /// Runs after every event: a push, a key and a release can each be the last piece.
    pub(in crate::router) fn dnd_window_sync(&mut self) {
        if self
            .dnd
            .window
            .carried
            .is_some_and(|input| !self.dnd_window_button_held(input))
        {
            self.dnd.window.carried = None;
            self.dnd_window_report(WindowDragEvent::Released);
        }
        if self.dnd.window.right_key {
            self.dnd.window.right_key = self.dnd_window_key_held(&RIGHT_KEYS);
        }
        let Some((input, gesture)) = self.dnd_window_waiting().filter(|(_, gesture)| !gesture.asked) else {
            return;
        };
        let complete = match self.cfg.settings.window_drag {
            WindowDrag::KeyAtEdge => self.dnd_window_key_held(&KEYS),
            WindowDrag::KeyHeld => self.dnd.window.right_key,
            WindowDrag::Push => gesture.pushed_for(PUSH_US),
        };
        if !complete {
            return;
        }
        let to = gesture.landing.clone();
        tracing::info!(?input, to = ?to.screen.device, "the gesture for a window is complete");
        if let State::Probing { gesture, .. } = &mut self.dnd.state {
            gesture.asked = true;
        }
        self.dnd_window_report(WindowDragEvent::Asked { to });
    }

    fn dnd_window_report(&mut self, event: WindowDragEvent) {
        self.out.push(Output::Status(StatusEvent::WindowDrag(event)));
    }

    /// One held left button pushes against an edge to another computer, far enough, and the
    /// system has reported no dragged content. Only the gesture is missing.
    fn dnd_window_waiting(&self) -> Option<(DeviceId, &EdgeGesture)> {
        let State::Probing {
            input,
            gesture,
            content: None,
        } = &self.dnd.state
        else {
            return None;
        };
        (self.dnd.window.offered
            && self.dnd.native_source.is_none()
            && gesture.crossed(self.cfg.settings.dnd_push_fraction)
            && !self.dnd_walled()
            && self.dnd_can_cross(*input, &gesture.landing))
        .then_some((*input, gesture))
    }

    /// Any keyboard counts that types on this computer, or into the picture of another one here.
    fn dnd_window_key_held(&self, keys: &[KeyCode]) -> bool {
        self.keys
            .keys()
            .chain(self.held.values().flat_map(|held| held.keys.keys()))
            .any(|code| keys.contains(code))
            || self.window_key_held(keys)
    }

    fn dnd_window_button_held(&self, input: DeviceId) -> bool {
        let left = MouseButton::Left;
        if input == self.me() {
            self.buttons.get(&left) == Some(&Target::Dropped)
        } else {
            self.held.get(&input).is_some_and(|held| held.buttons.contains(&left))
        }
    }
}
