//! What the system of a computer makes of the keys and buttons that reach it.
use super::*;

pub(super) const TAB: KeyCode = KeyCode::keyboard(0x2b);
/// Held together with Tab it goes to another window.
pub(super) const SWITCH: [KeyCode; 2] = [KeyCode::LEFT_GUI, KeyCode::LEFT_ALT];

/// A key or a button that went down there.
#[derive(Clone, Debug)]
pub(super) struct Seen {
    pub(super) item: HeldItem,
    /// Where its pointer was.
    pub(super) at: Point,
    /// The modifiers it came with.
    pub(super) with: Vec<KeyCode>,
    /// The window that shows the picture had the focus. It does nothing with a key of its own.
    pub(super) unused: bool,
}

#[derive(Default)]
pub(super) struct System {
    /// What the router has put down here, and what the computer's own devices have.
    down: [Vec<HeldItem>; 2],
    /// What is held on the computer's own keyboard, whether the system gets it or not.
    keyboard: Vec<KeyCode>,
    pub(super) seen: Vec<Seen>,
    /// A modifier that went down while nothing else was, and nothing else has since.
    alone: Option<KeyCode>,
    /// Those that came up again like that.
    pub(super) taps: Vec<KeyCode>,
    /// The person chooses another window until this key comes up.
    choosing: Option<KeyCode>,
}

impl System {
    pub(super) fn hand(&mut self, code: KeyCode, pressed: bool) {
        self.keyboard.retain(|held| *held != code);
        if pressed {
            self.keyboard.push(code);
        }
    }

    pub(super) fn down(&self) -> impl Iterator<Item = HeldItem> {
        self.down.iter().flatten().copied()
    }

    /// On a Mac every event has the modifiers that its own keyboard holds, also those that it
    /// never got as keys. Windows only knows what has reached it.
    fn modifiers(&self, os: Os) -> Vec<KeyCode> {
        let hardware = self.keyboard.iter().copied().filter(|_| os == Os::MacOS);
        let down = self.down().filter_map(|item| match item {
            HeldItem::Key(code) => Some(code),
            HeldItem::Button(_) => None,
        });
        hardware.chain(down).filter(|code| code.is_modifier()).collect()
    }

    /// Returns whether the system goes to another window with it.
    pub(super) fn event(&mut self, os: Os, item: HeldItem, pressed: bool, own: bool, at: Point, unused: bool) -> bool {
        if pressed {
            self.alone = match item {
                HeldItem::Key(code) if code.is_modifier() && self.down().all(|held| held == item) => Some(code),
                _ => None,
            };
            let with = self.modifiers(os);
            let switch = SWITCH[usize::from(os == Os::Windows)];
            if item == HeldItem::Key(TAB) && with.contains(&switch) {
                self.choosing = Some(switch);
            }
            self.seen.push(Seen { item, at, with, unused });
            let down = &mut self.down[usize::from(own)];
            if !down.contains(&item) {
                down.push(item);
            }
            return false;
        }
        for (from_own, down) in [false, true].into_iter().zip(&mut self.down) {
            // Windows has one state for each key, and whoever comes last sets it.
            if os == Os::Windows || from_own == own {
                down.retain(|held| *held != item);
            }
        }
        let HeldItem::Key(code) = item else { return false };
        if self.alone == Some(code) && !self.down().any(|held| held == item) {
            self.alone = None;
            self.taps.push(code);
        }
        self.choosing.take_if(|key| *key == code).is_some()
    }
}
