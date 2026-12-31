//! A phone can tap or scroll the shared window where it already stands. No
//! global input injection, pointer warp, focus request or keyboard events.

use oink_foundation::window_share::{WindowGeometry, WindowInfo};
use oink_video::capture;

pub(super) fn available() -> bool {
    #[cfg(target_os = "macos")]
    {
        oink_input::control_access() == oink_input::ControlAccess::AllApps
    }
    #[cfg(windows)]
    {
        true
    }
}

fn point(geometry: WindowGeometry, x: f64, y: f64, dy: Option<f64>) -> Option<(f64, f64)> {
    let rect = geometry.rect;
    if !geometry.valid()
        || rect.width < 1.
        || rect.height < 1.
        || !(0.0..=1.0).contains(&x)
        || !(0.0..=1.0).contains(&y)
        || dy.is_some_and(|d| !(-480.0..=480.0).contains(&d) || d.abs() < 0.5)
    {
        return None;
    }
    Some((rect.x + x * (rect.width - 1.), rect.y + y * (rect.height - 1.)))
}

fn matches(window: &WindowInfo, geometry: WindowGeometry, hit: &WindowInfo) -> bool {
    hit.id == window.id && hit.pid == window.pid && hit.rect == geometry.rect
}

/// Call off the runtime and UI threads. A slow accessibility query can
/// outlive the connection, so recheck the grant immediately before posting.
pub(super) fn apply(
    window: &WindowInfo,
    geometry: WindowGeometry,
    x: f64,
    y: f64,
    dy: Option<f64>,
    allowed: impl Fn() -> bool,
) -> bool {
    let Some((x, y)) = point(geometry, x, y, dy) else {
        return false;
    };
    if !window.valid() || !allowed() {
        return false;
    }
    // The desktop viewer can interact with popups belonging to the source.
    // Here only the main window is captured, so require an exact hit instead.
    let current = || {
        let Some(hit) = capture::window_at_point(x, y) else {
            return false;
        };
        matches(window, geometry, &hit) && allowed()
    };
    platform::post(window, x, y, dy, current)
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use objc2_core_graphics::{
        CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventType, CGMouseButton,
        CGScrollEventUnit,
    };
    use objc2_foundation::NSPoint;

    fn idle() -> bool {
        let hid = CGEventSourceStateID::HIDSystemState;
        let modifiers = CGEventFlags::MaskCommand
            | CGEventFlags::MaskAlternate
            | CGEventFlags::MaskControl
            | CGEventFlags::MaskShift;
        // kCGAnyInputEventType covers physical typing, motion and scrolling.
        CGEventSource::seconds_since_last_event_type(hid, CGEventType(u32::MAX)) >= 0.4
            && !CGEventSource::flags_state(hid).intersects(modifiers)
            && !(0..5).any(|button| CGEventSource::button_state(hid, CGMouseButton(button)))
    }

    pub(super) fn post(window: &WindowInfo, x: f64, y: f64, dy: Option<f64>, current: impl Fn() -> bool) -> bool {
        if !idle() || !available() || !capture::window_focused(window) {
            return false;
        }
        let at = NSPoint::new(x, y);
        let send = |event: &CGEvent| {
            CGEvent::set_flags(Some(event), CGEventFlags::empty());
            for field in [
                CGEventField::MouseEventWindowUnderMousePointer,
                CGEventField::MouseEventWindowUnderMousePointerThatCanHandleThisEvent,
            ] {
                CGEvent::set_integer_value_field(Some(event), field, window.id.into());
            }
            CGEvent::post_to_pid(window.pid, Some(event));
        };
        if let Some(dy) = dy {
            let pixels = -dy.round() as i32;
            let Some(wheel) = CGEvent::new_scroll_wheel_event2(None, CGScrollEventUnit::Pixel, 1, pixels, 0, 0) else {
                return false;
            };
            CGEvent::set_location(Some(&wheel), at);
            if !current() || !idle() {
                return false;
            }
            send(&wheel);
        } else {
            let mouse = |ty| CGEvent::new_mouse_event(None, ty, at, CGMouseButton::Left);
            let (Some(down), Some(up)) = (mouse(CGEventType::LeftMouseDown), mouse(CGEventType::LeftMouseUp)) else {
                return false;
            };
            if !current() || !idle() {
                return false;
            }
            for event in [&*down, &*up] {
                CGEvent::set_integer_value_field(Some(event), CGEventField::MouseEventClickState, 1);
                send(event);
            }
        }
        true
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use windows::Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
        Graphics::Gdi::ScreenToClient,
        System::SystemInformation::GetTickCount,
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, GetLastInputInfo, IsWindowEnabled, LASTINPUTINFO, VK_CONTROL, VK_LBUTTON, VK_LWIN,
                VK_MBUTTON, VK_MENU, VK_RBUTTON, VK_RWIN, VK_SHIFT,
            },
            WindowsAndMessaging::{
                GA_ROOT, GUI_INMENUMODE, GUI_INMOVESIZE, GUITHREADINFO, GetAncestor, GetClientRect,
                GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, PostMessageW, WM_LBUTTONDOWN,
                WM_LBUTTONUP, WM_MOUSEWHEEL, WindowFromPoint,
            },
        },
    };

    fn idle(root: HWND) -> bool {
        let mut last = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            ..Default::default()
        };
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let keys = [
            VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON,
        ];
        // SAFETY: read-only queries with initialized, correctly sized output buffers.
        unsafe {
            GetLastInputInfo(&mut last).as_bool()
                && GetTickCount().wrapping_sub(last.dwTime) >= 400
                && GetGUIThreadInfo(0, &mut gui).is_ok()
                && gui.hwndActive == root
                && gui.hwndCapture.0.is_null()
                && !gui.flags.contains(GUI_INMENUMODE)
                && !gui.flags.contains(GUI_INMOVESIZE)
                && keys.into_iter().all(|key| GetAsyncKeyState(key.0.into()) >= 0)
        }
    }

    // WM_MOUSEWHEEL uses signed screen coordinates. Clicks use client coordinates.
    fn pack(at: POINT) -> Option<LPARAM> {
        let x = i16::try_from(at.x).ok()? as u16;
        let y = i16::try_from(at.y).ok()? as u16;
        Some(LPARAM((usize::from(y) << 16 | usize::from(x)) as isize))
    }

    fn deliver(window: &WindowInfo, screen: POINT, dy: Option<f64>, current: impl Fn() -> bool) -> bool {
        let root = HWND(window.id as i32 as isize as *mut _);
        if !current() || !idle(root) {
            return false;
        }
        let mut pid = 0;
        let mut client = screen;
        let mut rect = RECT::default();
        // SAFETY: queries tolerate stale handles. Each output lives on this stack.
        let hit = unsafe {
            let child = WindowFromPoint(screen);
            if child.0.is_null()
                || GetForegroundWindow() != root
                || GetAncestor(child, GA_ROOT) != root
                || GetWindowThreadProcessId(child, Some(&mut pid)) == 0
                || pid != window.pid as u32
                || !IsWindowEnabled(root).as_bool()
                || !IsWindowEnabled(child).as_bool()
                || !ScreenToClient(child, &mut client).as_bool()
                || GetClientRect(child, &mut rect).is_err()
                || !(rect.left..rect.right).contains(&client.x)
                || !(rect.top..rect.bottom).contains(&client.y)
            {
                return false;
            }
            child
        };
        // SAFETY: only fixed mouse messages with scalar payloads go to the
        // validated child. No pointer or buffer crosses the process boundary.
        let send = |id, flags, at| unsafe { PostMessageW(Some(hit), id, WPARAM(flags), at).is_ok() };
        if let Some(dy) = dy {
            let Some(at) = pack(screen) else { return false };
            let delta = (-dy * 120. / 48.).round() as i16;
            send(WM_MOUSEWHEEL, usize::from(delta as u16) << 16, at)
        } else {
            let Some(at) = pack(client) else { return false };
            send(WM_LBUTTONDOWN, 1, at) && send(WM_LBUTTONUP, 0, at)
        }
    }

    pub(super) fn post(window: &WindowInfo, x: f64, y: f64, dy: Option<f64>, current: impl Fn() -> bool) -> bool {
        let at = POINT {
            x: x.floor() as i32,
            y: y.floor() as i32,
        };
        // SAFETY: this worker alone adopts physical coordinates and restores
        // its previous DPI context on the same thread before returning.
        let previous = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if previous.0.is_null() {
            return false;
        }
        let delivered = deliver(window, at, dy, current);
        // SAFETY: this is the previous context of the same worker.
        unsafe { SetThreadDpiAwarenessContext(previous) };
        delivered
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oink_foundation::window_share::WindowRect;

    fn geometry() -> WindowGeometry {
        WindowGeometry {
            revision: 1,
            rect: WindowRect {
                x: -600.,
                y: 300.,
                width: 600.,
                height: 400.,
            },
            width: 1200,
            height: 800,
            rtp_timestamp: None,
        }
    }

    #[test]
    fn taps_use_the_source_rectangle_and_never_cross_the_last_pixel() {
        let g = geometry();
        assert_eq!(point(g, 0., 0., None), Some((-600., 300.)));
        assert_eq!(point(g, 1., 1., None), Some((-1., 699.)));
        assert_eq!(point(g, 0.5, 0.5, Some(-480.)), Some((-300.5, 499.5)));
        assert_eq!(point(g, -0.1, 0., None), None);
        assert_eq!(point(g, 0., 1.1, None), None);
        assert_eq!(point(g, f64::NAN, 1., None), None);
        assert_eq!(point(g, 0., 1., Some(f64::INFINITY)), None);
        assert_eq!(point(g, 0., 1., Some(481.)), None);
    }

    #[test]
    fn a_different_window_process_or_frame_invalidates_a_tap() {
        let g = geometry();
        let window = WindowInfo {
            id: 91,
            pid: 331,
            app_name: String::new(),
            title: String::new(),
            rect: g.rect,
        };
        let mut hit = window.clone();
        assert!(matches(&window, g, &hit));
        hit.pid += 1;
        assert!(!matches(&window, g, &hit));
        hit.pid = window.pid;
        hit.id += 1;
        assert!(!matches(&window, g, &hit));
        hit.id = window.id;
        hit.rect.x -= 1.;
        assert!(!matches(&window, g, &hit));
        assert!(!apply(&window, g, 0.5, 0.5, None, || false));
    }
}
