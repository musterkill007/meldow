//! Lets an AI program on a paired computer see and operate this desktop.
//! Input goes straight to SendInput on the user's desktop and never through the input service,
//! so the lock screen and UAC prompts on the secure desktop stay out of reach.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use oink_foundation::Rect;
use oink_foundation::input::{InjectEvent, KeyCode};
use windows::Win32::Foundation::{LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CAPTUREBLT, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, GetDIBits, HALFTONE, MONITOR_DEFAULTTONULL, MonitorFromPoint, ReleaseDC, SRCCOPY,
    SelectObject, SetStretchBltMode, StretchBlt,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GUITHREADINFO, GetClassNameW, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SMTO_ABORTIFHUNG, SW_HIDE,
    SendMessageTimeoutW, ShowWindow,
};
use windows::core::w;

use super::dpi::ThreadDpiGuard;
use super::{inject, warp};
use crate::{InputBackend, InputError};

/// Pause after every mouse event: programs miss parts of a click or drag without it.
const PAUSE: Duration = Duration::from_millis(50);
/// Tells the hook to leave the pointer where it is, although the local mouse moves.
pub(super) static OPERATING: AtomicBool = AtomicBool::new(false);

/// Not through `InputBackend`, see above.
pub fn operate(_: &dyn InputBackend, events: &[InjectEvent]) -> Result<(), InputError> {
    let _dpi = ThreadDpiGuard::per_monitor_v2();
    let inputs: Option<Vec<INPUT>> = events.iter().map(native).collect();
    let inputs = inputs.ok_or(InputError::Unsupported)?;
    nobody_holds_a_key()?;
    let keyboard = |input: &INPUT| input.r#type == INPUT_KEYBOARD;
    if !inputs.iter().all(keyboard) {
        // While the pointer is on another computer, an invisible window covers the parked cursor
        // and would take clicks there. The hook covers it again once the local mouse moves.
        OPERATING.store(true, Ordering::Relaxed);
        // SAFETY: the class name is static and a stale window handle is harmless.
        unsafe {
            if let Ok(cover) = FindWindowW(w!("MeldowCursorCover"), None) {
                let _ = ShowWindow(cover, SW_HIDE);
            }
        }
    }
    let (taken, result) = submit(events, &inputs, warp::send);
    OPERATING.store(false, Ordering::Relaxed);
    if result.is_err() {
        release(&pressed(&events[..taken]));
    }
    result
}

/// Hands `inputs`, which stand for `events`, to `send`, which says how many of them Windows
/// took. Returns how many it took in all, so that only what was really pressed is let go.
fn submit(events: &[InjectEvent], inputs: &[INPUT], send: impl Fn(&[INPUT]) -> u32) -> (usize, Result<(), InputError>) {
    let keyboard = |input: &INPUT| input.r#type == INPUT_KEYBOARD;
    let mut taken = 0;
    // Keys go out together: a security prompt in between would leave some of them pressed.
    for chunk in inputs.chunk_by(|a, b| keyboard(a) && keyboard(b)) {
        let (first, now) = (taken, send(chunk) as usize);
        taken += now;
        if now < chunk.len() {
            return (taken, Err(refused()));
        }
        std::thread::sleep(PAUSE);
        if let Err(elsewhere) = arrived(&events[first]) {
            return (taken, Err(elsewhere));
        }
    }
    (taken, Ok(()))
}

/// A key that is held down here, by a hand or for someone at another computer, would become
/// part of every key and click of an action.
fn nobody_holds_a_key() -> Result<(), InputError> {
    // SAFETY: only reads the state of a key.
    let held = |key: VIRTUAL_KEY| unsafe { GetAsyncKeyState(i32::from(key.0)) } < 0;
    if [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN].into_iter().any(held) {
        return Err(InputError::Platform(
            "someone holds a key of that computer down, try again in a moment".into(),
        ));
    }
    Ok(())
}

/// Whether the pointer is where a move has sent it. A button is pressed wherever the pointer
/// is, and a program that keeps it in place or a hand on the mouse would move the click.
fn arrived(event: &InjectEvent) -> Result<(), InputError> {
    let InjectEvent::MoveTo { pos } = *event else {
        return Ok(());
    };
    let mut at = POINT::default();
    // SAFETY: the pointer is to a local value.
    let known = unsafe { GetCursorPos(&mut at) }.is_ok();
    let wanted = POINT {
        x: pos.x.floor() as i32,
        y: pos.y.floor() as i32,
    };
    let near = |at: i32, wanted: i32| (at - wanted).abs() <= 2;
    // Two pixels can be the last ones of the screen next to this one.
    // SAFETY: only reads which screen a point is on.
    let screen = |point| unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONULL) };
    if known && near(at.x, wanted.x) && near(at.y, wanted.y) && screen(at) == screen(wanted) {
        return Ok(());
    }
    Err(InputError::Platform(
        "the pointer did not get there: a program keeps it in place, or someone moves the mouse of that computer"
            .into(),
    ))
}

/// The releases of the keys and buttons that `events` leave pressed, the last one first.
fn pressed(events: &[InjectEvent]) -> Vec<InjectEvent> {
    let mut held = Vec::new();
    for event in events {
        match *event {
            InjectEvent::Key { code, pressed: true } => held.push(InjectEvent::Key { code, pressed: false }),
            InjectEvent::Button { button, pressed: true } => held.push(InjectEvent::Button { button, pressed: false }),
            _ => held.retain(|release| release != event),
        }
    }
    held.reverse();
    held
}

/// Lets go of what an action that failed half-way has left pressed. While a lock screen or
/// security prompt is in front, Windows takes nothing from this program, and the keys would
/// still be down when the desktop returns. So this goes on trying until Windows takes them.
fn release(releases: &[InjectEvent]) {
    let mut left: Vec<INPUT> = releases.iter().filter_map(native).collect();
    let mut done = move || {
        // What Windows took is not sent again: a second release would end what a hand holds by then.
        let taken = if left.is_empty() { 0 } else { warp::send(&left) as usize };
        left.drain(..taken.min(left.len()));
        left.is_empty()
    };
    if !done() {
        std::thread::spawn(move || {
            while !done() {
                std::thread::sleep(Duration::from_millis(500));
            }
        });
    }
}

/// What typed text goes to: the class of its window, and the window itself.
pub fn front() -> (String, usize) {
    let mut class = [0; 64];
    // SAFETY: the buffer outlives the call, and a stale window handle is harmless.
    let (window, length) = unsafe {
        let window = GetForegroundWindow();
        (window, GetClassNameW(window, &mut class))
    };
    (
        String::from_utf16_lossy(&class[..length.max(0) as usize]),
        window.0 as usize,
    )
}

/// Types `text` into the focused field, whatever the keyboard layout and input method.
pub fn type_text(_: &dyn InputBackend, text: &str) -> Result<(), InputError> {
    nobody_holds_a_key()?;
    let text = text.replace("\r\n", "\n");
    match insert_into_notepad(&text) {
        Some(true) => return Ok(()),
        // It may still take the text later, and typing it now would put it there twice.
        Some(false) => {
            return Err(InputError::Platform(
                "Notepad did not take the text in time, look at the screen before you type it again".into(),
            ));
        }
        None => {}
    }
    let keys = |unit| [typed(unit, true), typed(unit, false)];
    send(&text.encode_utf16().flat_map(keys).collect::<Vec<_>>())
}

/// Notepad on Windows 11 repeats and drops typed letters at any speed, but takes a whole text
/// in one message. `None` when something else has the focus, `Some(false)` when Notepad did
/// not answer.
fn insert_into_notepad(text: &str) -> Option<bool> {
    const EM_REPLACESEL: u32 = 0xC2;
    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let mut front = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    let mut class = [0; 16];
    // SAFETY: the buffers outlive the calls, Windows copies the text over to Notepad, and a stale
    // window handle is harmless.
    unsafe {
        // Refused while a lock screen or security prompt is in front.
        let notepad = GetCursorPos(&mut POINT::default()).is_ok()
            && GetGUIThreadInfo(0, &mut front).is_ok()
            && GetClassNameW(front.hwndFocus, &mut class) > 0
            && class.starts_with(w!("RichEditD2DPT").as_wide());
        notepad.then(|| {
            SendMessageTimeoutW(
                front.hwndFocus,
                EM_REPLACESEL,
                WPARAM(1), // can be undone
                LPARAM(text.as_ptr() as isize),
                SMTO_ABORTIFHUNG,
                5000,
                None,
            )
            .0 != 0
        })
    }
}

/// The part `area` of the desktop, in physical pixels, scaled to `width` × `height`: RGB, top row first.
pub fn capture(area: Rect, width: u32, height: u32) -> Result<Vec<u8>, InputError> {
    let _dpi = ThreadDpiGuard::per_monitor_v2();
    let (w, h) = (width as i32, height as i32);
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // negative: top row first
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bgrx = vec![0u8; width as usize * height as usize * 4];
    // SAFETY: all handles are created and released here; `bgrx` holds `height` rows of 32-bit pixels.
    let result = unsafe {
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let previous = SelectObject(memory, bitmap.into());
        SetStretchBltMode(memory, HALFTONE);
        let (x, y) = (area.x as i32, area.y as i32);
        let copied = StretchBlt(
            memory,
            0,
            0,
            w,
            h,
            Some(screen),
            x,
            y,
            area.w as i32,
            area.h as i32,
            SRCCOPY | CAPTUREBLT, // with menus and other layered windows
        );
        let result = if copied.as_bool() { Ok(()) } else { Err(refused()) };
        SelectObject(memory, previous);
        let rows = GetDIBits(
            memory,
            bitmap,
            0,
            height,
            Some(bgrx.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        // Without all its rows the picture would be black where the screen is not.
        result.and_then(|()| if rows == h { Ok(()) } else { Err(refused()) })
    };
    let (pixels, _) = bgrx.as_chunks::<4>();
    result.map(|()| pixels.iter().flat_map(|&[b, g, r, _]| [r, g, b]).collect())
}

fn native(event: &InjectEvent) -> Option<INPUT> {
    // SAFETY: only reads system metrics.
    let metric = |index| unsafe { GetSystemMetrics(index) };
    match *event {
        InjectEvent::MoveTo { pos } => Some(inject::move_abs(
            inject::normalize(
                pos.x.floor() as i32,
                metric(SM_XVIRTUALSCREEN),
                metric(SM_CXVIRTUALSCREEN),
            ),
            inject::normalize(
                pos.y.floor() as i32,
                metric(SM_YVIRTUALSCREEN),
                metric(SM_CYVIRTUALSCREEN),
            ),
        )),
        InjectEvent::Button { button, pressed } => inject::button(button, pressed),
        InjectEvent::Scroll { dx: 0., dy, .. } => Some(inject::wheel((dy * inject::WHEEL_DELTA) as i32, false)),
        InjectEvent::Scroll { dx, .. } => Some(inject::wheel((-dx * inject::WHEEL_DELTA) as i32, true)),
        InjectEvent::Key { code, pressed } => inject::key(code, pressed),
        _ => None,
    }
}

fn typed(unit: u16, pressed: bool) -> INPUT {
    let key = match unit {
        0x0A => inject::key(KeyCode::keyboard(0x28), pressed), // Enter
        0x09 => inject::key(KeyCode::keyboard(0x2B), pressed), // Tab
        _ => None,
    };
    let release = if pressed { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
    key.unwrap_or(INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: unit,
                dwFlags: KEYEVENTF_UNICODE | release,
                time: 0,
                dwExtraInfo: inject::INJECT_TAG,
            },
        },
    })
}

fn send(inputs: &[INPUT]) -> Result<(), InputError> {
    if warp::send(inputs) as usize != inputs.len() {
        return Err(refused());
    }
    std::thread::sleep(PAUSE);
    Ok(())
}

fn refused() -> InputError {
    InputError::Platform(format!(
        "{}; a lock screen or security prompt may be in front, which only a person can answer",
        windows::core::Error::from_thread()
    ))
}

#[cfg(test)]
mod tests {
    use oink_foundation::Point;
    use oink_foundation::input::MouseButton;

    use super::*;

    #[test]
    fn only_what_is_still_pressed_is_released() {
        let key = |code, pressed| InjectEvent::Key { code, pressed };
        let left = |pressed| InjectEvent::Button {
            button: MouseButton::Left,
            pressed,
        };
        let (ctrl, shift) = (KeyCode::LEFT_CTRL, KeyCode::LEFT_SHIFT);
        let click = [
            key(ctrl, true),
            key(shift, true),
            InjectEvent::MoveTo {
                pos: Point::new(10., 20.),
            },
            left(true),
            left(false),
            key(shift, false),
            key(ctrl, false),
        ];
        assert_eq!(pressed(&click), []);
        assert_eq!(pressed(&click[..4]), [left(false), key(shift, false), key(ctrl, false)]);
        assert_eq!(pressed(&click[..6]), [key(ctrl, false)]);
    }

    #[test]
    fn what_windows_refused_does_not_count_as_sent() {
        let key = |code, pressed| InjectEvent::Key { code, pressed };
        let left = |pressed| InjectEvent::Button {
            button: MouseButton::Left,
            pressed,
        };
        let ctrl = KeyCode::LEFT_CTRL;
        let click = [key(ctrl, true), left(true), left(false), key(ctrl, false)];
        let inputs: Vec<INPUT> = click.iter().filter_map(native).collect();
        let sent = std::cell::Cell::new(0);
        // Windows takes everything but the last release, as when a security prompt comes up.
        let (taken, result) = submit(&click, &inputs, |chunk| {
            sent.set(sent.get() + chunk.len());
            if sent.get() < inputs.len() {
                chunk.len() as u32
            } else {
                0
            }
        });
        assert!(result.is_err());
        assert_eq!(pressed(&click[..taken]), [key(ctrl, false)]);
        // Nor is a key let go that Windows never took.
        let (taken, result) = submit(&click, &inputs, |_| 0);
        assert!(result.is_err());
        assert_eq!(pressed(&click[..taken]), []);
    }
}
