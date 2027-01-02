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
    // The normalized center of the phone picture is the center of the
    // desktop window, even on a Retina display. Keep its far edge inside.
    Some((
        rect.x + (x * rect.width).min(rect.width - 1.),
        rect.y + (y * rect.height).min(rect.height - 1.),
    ))
}

type Delivery = Result<(), &'static str>;

fn validate_hit(window: &WindowInfo, geometry: WindowGeometry, hit: &WindowInfo) -> Delivery {
    if hit.id != window.id || hit.pid != window.pid {
        return Err("covered");
    }
    if hit.rect != geometry.rect {
        return Err("geometry");
    }
    Ok(())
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
) -> Delivery {
    let (x, y) = point(geometry, x, y, dy).ok_or("geometry")?;
    if !window.valid() || !allowed() {
        return Err("stale");
    }
    // Never look through an overlay or redirect an event to an app's other
    // window. Hit testing and the source must agree on the exact rectangle.
    let current = || {
        let hit = capture::window_at_point(x, y).ok_or("covered")?;
        validate_hit(window, geometry, &hit)?;
        if !allowed() {
            return Err("stale");
        }
        Ok(())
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
    use std::{
        ffi::c_void,
        sync::atomic::{AtomicU32, Ordering},
    };

    // Meldow can post HID Null activity to keep a paired desktop awake.
    // Query concrete input kinds so a pulse cannot block the phone.
    fn recent_input(recent: impl FnMut(CGEventType) -> bool) -> bool {
        [
            CGEventType::MouseMoved,
            CGEventType::KeyDown,
            CGEventType::KeyUp,
            CGEventType::FlagsChanged,
            CGEventType::ScrollWheel,
            CGEventType::LeftMouseDown,
            CGEventType::LeftMouseUp,
            CGEventType::LeftMouseDragged,
            CGEventType::RightMouseDown,
            CGEventType::RightMouseUp,
            CGEventType::RightMouseDragged,
            CGEventType::OtherMouseDown,
            CGEventType::OtherMouseUp,
            CGEventType::OtherMouseDragged,
            CGEventType::TabletPointer,
            CGEventType::TabletProximity,
        ]
        .into_iter()
        .any(recent)
    }

    fn idle() -> Delivery {
        let hid = CGEventSourceStateID::HIDSystemState;
        let modifiers = CGEventFlags::MaskCommand
            | CGEventFlags::MaskAlternate
            | CGEventFlags::MaskControl
            | CGEventFlags::MaskShift;
        let active = |kind| {
            let elapsed = CGEventSource::seconds_since_last_event_type(hid, kind);
            !elapsed.is_finite() || elapsed < 0.4
        };
        if CGEventSource::flags_state(hid).intersects(modifiers)
            || (0..5).any(|button| CGEventSource::button_state(hid, CGMouseButton(button)))
            || recent_input(active)
        {
            return Err("busy");
        }
        Ok(())
    }

    /// macOS drops an event for one process unless it names its window and its place inside that
    /// window. Apple documents neither: the window is field 51, the place has its own function.
    const EVENT_WINDOW: CGEventField = CGEventField(51);

    fn target(event: &CGEvent, window: &WindowInfo) -> Delivery {
        // SAFETY: only looks a name up in the libraries that are already loaded.
        let set_place = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"CGEventSetWindowLocation".as_ptr()) };
        if set_place.is_null() {
            return Err("delivery");
        }
        // SAFETY: CoreGraphics takes the event and a point there, like CGEventSetLocation.
        let set_place =
            unsafe { std::mem::transmute::<*mut c_void, extern "C-unwind" fn(&CGEvent, NSPoint)>(set_place) };
        let at = CGEvent::location(Some(event));
        set_place(event, NSPoint::new(at.x - window.rect.x, at.y - window.rect.y));
        CGEvent::set_flags(Some(event), CGEventFlags::empty());
        for field in [
            EVENT_WINDOW,
            CGEventField::MouseEventWindowUnderMousePointer,
            CGEventField::MouseEventWindowUnderMousePointerThatCanHandleThisEvent,
        ] {
            CGEvent::set_integer_value_field(Some(event), field, window.id.into());
        }
        Ok(())
    }

    fn click(event: &CGEvent, number: i64, pressed: bool) {
        CGEvent::set_integer_value_field(Some(event), CGEventField::MouseEventNumber, number);
        CGEvent::set_integer_value_field(Some(event), CGEventField::MouseEventButtonNumber, 0);
        CGEvent::set_integer_value_field(Some(event), CGEventField::MouseEventClickState, 1);
        CGEvent::set_double_value_field(
            Some(event),
            CGEventField::MouseEventPressure,
            if pressed { 1. } else { 0. },
        );
    }

    pub(super) fn post(
        window: &WindowInfo,
        x: f64,
        y: f64,
        dy: Option<f64>,
        current: impl Fn() -> Delivery,
    ) -> Delivery {
        if !available() {
            return Err("permission");
        }
        idle()?;
        // Keep the pair together and separate from the physical HID state
        // that protects local typing, dragging and scrolling.
        let source = CGEventSource::new(CGEventSourceStateID::Private).ok_or("delivery")?;
        CGEventSource::set_local_events_suppression_interval(Some(&source), 0.);
        let at = NSPoint::new(x, y);
        let ready = || {
            if !capture::phone_window_focused(window) {
                return Err("focus");
            }
            idle()?;
            current()
        };
        if let Some(dy) = dy {
            let pixels = -dy.round() as i32;
            let wheel = CGEvent::new_scroll_wheel_event2(Some(&source), CGScrollEventUnit::Pixel, 1, pixels, 0, 0)
                .ok_or("delivery")?;
            CGEvent::set_location(Some(&wheel), at);
            target(&wheel, window)?;
            ready()?;
            CGEvent::post_to_pid(window.pid, Some(&wheel));
        } else {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let number = i64::from(NEXT.fetch_add(1, Ordering::Relaxed) % i16::MAX as u32 + 1);
            let mouse = |ty| CGEvent::new_mouse_event(Some(&source), ty, at, CGMouseButton::Left).ok_or("delivery");
            let down = mouse(CGEventType::LeftMouseDown)?;
            let up = mouse(CGEventType::LeftMouseUp)?;
            target(&down, window)?;
            target(&up, window)?;
            click(&down, number, true);
            click(&up, number, false);
            ready()?;
            CGEvent::post_to_pid(window.pid, Some(&down));
            CGEvent::post_to_pid(window.pid, Some(&up));
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use oink_foundation::window_share::WindowRect;

        #[test]
        fn idle_pulses_are_not_physical_input() {
            assert!(!recent_input(|kind| kind == CGEventType::Null));
            for event in [
                CGEventType::KeyDown,
                CGEventType::MouseMoved,
                CGEventType::ScrollWheel,
                CGEventType::LeftMouseDragged,
                CGEventType::FlagsChanged,
            ] {
                assert!(recent_input(|kind| kind == event));
            }
        }

        #[test]
        fn the_private_click_pair_identifies_one_button_and_one_window_without_posting() {
            let source = CGEventSource::new(CGEventSourceStateID::Private).unwrap();
            let window = WindowInfo {
                id: 72,
                pid: 331,
                app_name: String::new(),
                title: String::new(),
                rect: WindowRect {
                    x: 100.,
                    y: -50.,
                    width: 300.,
                    height: 400.,
                },
            };
            // SAFETY: only looks up a symbol in the libraries that are already loaded.
            let place = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"CGEventGetWindowLocation".as_ptr()) };
            assert!(!place.is_null());
            // SAFETY: the counterpart of the function in `target`, it takes the event and returns a point.
            let place = unsafe { std::mem::transmute::<*mut c_void, extern "C-unwind" fn(&CGEvent) -> NSPoint>(place) };
            for (kind, pressed) in [(CGEventType::LeftMouseDown, true), (CGEventType::LeftMouseUp, false)] {
                let at = NSPoint::new(120., 180.);
                let event = CGEvent::new_mouse_event(Some(&source), kind, at, CGMouseButton::Left).unwrap();
                assert_eq!(target(&event, &window), Ok(()));
                click(&event, 3, pressed);
                assert_eq!(place(&event), NSPoint::new(20., 230.));
                assert_eq!(CGEvent::location(Some(&event)), at);
                for (field, value) in [
                    (EVENT_WINDOW, 72),
                    (CGEventField::MouseEventWindowUnderMousePointer, 72),
                    (
                        CGEventField::MouseEventWindowUnderMousePointerThatCanHandleThisEvent,
                        72,
                    ),
                    (CGEventField::MouseEventNumber, 3),
                    (CGEventField::MouseEventButtonNumber, 0),
                    (CGEventField::MouseEventClickState, 1),
                ] {
                    assert_eq!(CGEvent::integer_value_field(Some(&event), field), value);
                }
            }
        }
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

    fn idle(root: HWND) -> Delivery {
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
            if !GetLastInputInfo(&mut last).as_bool() || GetGUIThreadInfo(0, &mut gui).is_err() {
                return Err("delivery");
            }
            if gui.hwndActive != root || GetForegroundWindow() != root {
                return Err("focus");
            }
            if GetTickCount().wrapping_sub(last.dwTime) < 400
                || !gui.hwndCapture.0.is_null()
                || gui.flags.contains(GUI_INMENUMODE)
                || gui.flags.contains(GUI_INMOVESIZE)
                || keys.into_iter().any(|key| GetAsyncKeyState(key.0.into()) < 0)
            {
                return Err("busy");
            }
            Ok(())
        }
    }

    // WM_MOUSEWHEEL uses signed screen coordinates. Clicks use client coordinates.
    fn pack(at: POINT) -> Option<LPARAM> {
        let x = i16::try_from(at.x).ok()? as u16;
        let y = i16::try_from(at.y).ok()? as u16;
        Some(LPARAM((usize::from(y) << 16 | usize::from(x)) as isize))
    }

    fn deliver(window: &WindowInfo, screen: POINT, dy: Option<f64>, current: impl Fn() -> Delivery) -> Delivery {
        let root = HWND(window.id as i32 as isize as *mut _);
        idle(root)?;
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
                return Err("covered");
            }
            child
        };
        current()?;
        // SAFETY: only fixed mouse messages with scalar payloads go to the
        // validated child. No pointer or buffer crosses the process boundary.
        let send = |id, flags, at| unsafe { PostMessageW(Some(hit), id, WPARAM(flags), at).map_err(|_| "delivery") };
        if let Some(dy) = dy {
            let at = pack(screen).ok_or("geometry")?;
            let delta = (-dy * 120. / 48.).round() as i16;
            send(WM_MOUSEWHEEL, usize::from(delta as u16) << 16, at)
        } else {
            let at = pack(client).ok_or("geometry")?;
            send(WM_LBUTTONDOWN, 1, at)?;
            send(WM_LBUTTONUP, 0, at)
        }
    }

    pub(super) fn post(
        window: &WindowInfo,
        x: f64,
        y: f64,
        dy: Option<f64>,
        current: impl Fn() -> Delivery,
    ) -> Delivery {
        let at = POINT {
            x: x.floor() as i32,
            y: y.floor() as i32,
        };
        // SAFETY: this worker alone adopts physical coordinates and restores
        // its previous DPI context on the same thread before returning.
        let previous = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if previous.0.is_null() {
            return Err("delivery");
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
        assert_eq!(point(g, 0.5, 0.5, Some(-480.)), Some((-300., 500.)));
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
        assert_eq!(validate_hit(&window, g, &hit), Ok(()));
        hit.pid += 1;
        assert_eq!(validate_hit(&window, g, &hit), Err("covered"));
        hit.pid = window.pid;
        hit.id += 1;
        assert_eq!(validate_hit(&window, g, &hit), Err("covered"));
        hit.id = window.id;
        hit.rect.x -= 1.;
        assert_eq!(validate_hit(&window, g, &hit), Err("geometry"));
        assert_eq!(apply(&window, g, 0.5, 0.5, None, || false), Err("stale"));
        assert_eq!(apply(&window, g, 2., 0.5, None, || true), Err("geometry"));
    }
}
