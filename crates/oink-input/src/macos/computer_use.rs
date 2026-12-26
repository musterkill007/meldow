//! Lets an AI program on a paired computer operate this desktop. Its picture comes from `oink-video`.

use std::ffi::c_void;
use std::time::Duration;

use oink_foundation::input::InjectEvent;

use super::capslock::tis;
use super::inject::own_keys_only;
use super::{dock_frame, main_queue};
use crate::{InputBackend, InputError};

/// Pause after every mouse event: programs miss parts of a click or drag without it.
const PAUSE: Duration = Duration::from_millis(50);

pub fn operate(input: &dyn InputBackend, events: &[InjectEvent]) -> Result<(), InputError> {
    own_keys_only(|| {
        for (n, event) in events.iter().enumerate() {
            if let Err(error) = input.inject(event) {
                // Nothing stays pressed: a release is let through even while input is paused.
                let release = |event: &&InjectEvent| {
                    matches!(
                        event,
                        InjectEvent::Key { pressed: false, .. } | InjectEvent::Button { pressed: false, .. }
                    )
                };
                for event in events[n..].iter().filter(release) {
                    let _ = input.inject(event);
                }
                return Err(error);
            }
            if !matches!(event, InjectEvent::Key { .. }) {
                std::thread::sleep(PAUSE);
            }
        }
        Ok(())
    })
}

/// The program that typed text goes to, only good for comparing.
pub fn front() -> usize {
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXUIElementCreateSystemWide() -> *const c_void;
        fn AXUIElementGetPid(element: *const c_void, pid: *mut i32) -> i32;
    }
    let mut pid = 0;
    // SAFETY: both elements are owned here and released when they go out of scope.
    unsafe {
        let system = AXUIElementCreateSystemWide();
        if system.is_null() {
            return 0;
        }
        let system = dock_frame::Owned(system);
        if let Some(program) = dock_frame::attr(system.0, "AXFocusedApplication") {
            AXUIElementGetPid(program.0, &mut pid);
        }
    }
    pid as usize
}

/// Types `text` into the focused field, whatever the keyboard layout.
pub fn type_text(input: &dyn InputBackend, text: &str) -> Result<(), InputError> {
    // An input method for Chinese or Japanese may take the letters as its own input. Apple's
    // Pinyin lets them pass, others are untried. macOS does not bring an input method back
    // reliably afterwards, so the keyboard stays on the Latin layout.
    let latin = || {
        if tis::current()?.is_roman() {
            return None;
        }
        let (latin, _) = tis::selectable_keyboard_sources()
            .into_iter()
            .find(|(_, latin)| *latin)?;
        tis::by_id(&latin)?.select().ok()
    };
    if main_queue::run_blocking(Duration::from_secs(1), latin)
        .flatten()
        .is_some()
    {
        std::thread::sleep(PAUSE);
    }
    own_keys_only(|| input.type_text(&text.replace("\r\n", "\n")))
}
