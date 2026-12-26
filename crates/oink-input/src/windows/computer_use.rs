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
    DeleteDC, DeleteObject, GetDC, GetDIBits, HALFTONE, ReleaseDC, SRCCOPY, SelectObject, SetStretchBltMode,
    StretchBlt,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, VIRTUAL_KEY,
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
    // Keys go out together: a security prompt in between would leave some of them pressed.
    let result = inputs.chunk_by(|a, b| keyboard(a) && keyboard(b)).try_for_each(send);
    OPERATING.store(false, Ordering::Relaxed);
    result
}

/// The window that typed text goes to, only good for comparing.
pub fn front() -> usize {
    // SAFETY: takes no arguments, and the handle is not used.
    unsafe { GetForegroundWindow() }.0 as usize
}

/// Types `text` into the focused field, whatever the keyboard layout and input method.
pub fn type_text(_: &dyn InputBackend, text: &str) -> Result<(), InputError> {
    let text = text.replace("\r\n", "\n");
    if insert_into_notepad(&text) {
        return Ok(());
    }
    let keys = |unit| [typed(unit, true), typed(unit, false)];
    send(&text.encode_utf16().flat_map(keys).collect::<Vec<_>>())
}

/// Notepad on Windows 11 repeats and drops typed letters at any speed, but takes a whole text
/// in one message. `false` when something else has the focus.
fn insert_into_notepad(text: &str) -> bool {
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
        GetCursorPos(&mut POINT::default()).is_ok()
            && GetGUIThreadInfo(0, &mut front).is_ok()
            && GetClassNameW(front.hwndFocus, &mut class) > 0
            && class.starts_with(w!("RichEditD2DPT").as_wide())
            && SendMessageTimeoutW(
                front.hwndFocus,
                EM_REPLACESEL,
                WPARAM(1), // can be undone
                LPARAM(text.as_ptr() as isize),
                SMTO_ABORTIFHUNG,
                5000,
                None,
            )
            .0 != 0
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
        GetDIBits(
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
        result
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
