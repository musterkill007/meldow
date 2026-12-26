//! Lets an AI program on a paired computer operate this desktop. Its picture comes from `oink-video`.

use std::ffi::c_void;
use std::time::Duration;

use objc2_app_kit::NSRunningApplication;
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

/// What typed text goes to: the bundle identifier of its program, and the program itself.
pub fn front() -> (String, usize) {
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
            return Default::default();
        }
        let system = dock_frame::Owned(system);
        if let Some(program) = dock_frame::attr(system.0, "AXFocusedApplication") {
            AXUIElementGetPid(program.0, &mut pid);
        }
    }
    let name = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|program| program.bundleIdentifier())
        .map(|name| name.to_string());
    (name.unwrap_or_default(), pid as usize)
}

/// Types `text` into the focused field, whatever the keyboard layout.
pub fn type_text(input: &dyn InputBackend, text: &str) -> Result<(), InputError> {
    // An input method for Chinese or Japanese may take the letters as its own input, so the
    // keyboard changes to a Latin layout first. macOS does not bring an input method back
    // reliably afterwards, so it stays there. Without any Latin layout the text is typed as it
    // is: Apple's Pinyin lets the letters pass, others are untried.
    // `None` when the layout could not be read or changed.
    let latin = || {
        if tis::current()?.is_roman() {
            return Some(false);
        }
        let layouts = tis::selectable_keyboard_sources();
        // The layout in use is always in this list, so an empty one was not read.
        if layouts.is_empty() {
            return None;
        }
        let Some((latin, _)) = layouts.into_iter().find(|(_, latin)| *latin) else {
            return Some(false);
        };
        tis::by_id(&latin)?.select().ok().map(|()| true)
    };
    match main_queue::run_blocking(Duration::from_secs(1), latin).flatten() {
        Some(true) => std::thread::sleep(PAUSE),
        Some(false) => {}
        None => {
            return Err(InputError::Platform(
                "the keyboard of that Mac did not change to a Latin layout, so the text was not typed".into(),
            ));
        }
    }
    own_keys_only(|| input.type_text(&text.replace("\r\n", "\n")))
}
