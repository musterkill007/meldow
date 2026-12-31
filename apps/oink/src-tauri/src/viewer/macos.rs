//! AppKit delivers screen and full-screen changes even when the WebView
//! keeps the same dimensions. Native objects never leave the main thread.
use super::{Away, Next, Report, Viewers, after, held::corner, monitor_hz, refresh_surface};
use block2::RcBlock;
use objc2::{
    MainThreadMarker,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
};
use objc2_app_kit::{
    NSApplication, NSColor, NSEvent, NSFloatingWindowLevel, NSNormalWindowLevel, NSScreen, NSWindow, NSWindowButton,
    NSWindowOcclusionState, NSWindowOrderingMode, NSWindowStyleMask, NSWindowTabbingMode,
};
use objc2_foundation::{
    NSNotification, NSNotificationCenter, NSObjectProtocol, NSOperationQueue, NSPoint, NSRect, NSSize, NSString,
};
use oink_foundation::window_share::{WINDOW_SLOTS, WindowRect, WindowRelease};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, EventTarget, Manager, WebviewWindow};

fn native_window(window: &WebviewWindow) -> Option<Retained<NSWindow>> {
    MainThreadMarker::new()?;
    // SAFETY: Tauri's live window is retained on its event-loop thread.
    unsafe { Retained::retain(window.ns_window().ok()?.cast::<NSWindow>()) }
}

// Use AppKit points throughout, including on external displays above or to the
// left of the primary screen. A Retina window's encoded width can be twice its
// logical width. Using the former here would resize the original application.
fn application_frame(slot: usize, source: WindowRect, work: NSRect, chrome: NSSize) -> NSRect {
    let client_w = (work.size.width - chrome.width).max(1.);
    let client_h = (work.size.height - chrome.height).max(1.);
    let steps = (WINDOW_SLOTS - 1) as f64;
    let dx = ((client_w - 320.) / steps).clamp(0., 28.).floor();
    let dy = ((client_h - 240.) / steps).clamp(0., 28.).floor();
    let available_w = client_w - steps * dx;
    let available_h = client_h - steps * dy;
    let toolbar = 44.;
    let scale = (available_w / source.width)
        .min((available_h - toolbar).max(1.) / source.height)
        .min(1.);
    let width = (source.width * scale).round().max(320.).min(available_w);
    let height = ((source.height * scale).round() + toolbar).max(240.).min(available_h);
    // Keep the first four on the familiar diagonal. Further windows
    // occupy the unused intersections without shrinking the source more.
    let col = slot % WINDOW_SLOTS;
    let row = (col + slot / WINDOW_SLOTS) % WINDOW_SLOTS;
    let left = ((available_w - width) * 0.5).floor() + col as f64 * dx;
    let top = ((available_h - height) * 0.5).floor() + row as f64 * dy;
    let size = NSSize::new(width + chrome.width, height + chrome.height);
    NSRect::new(
        NSPoint::new(
            work.origin.x + left,
            work.origin.y + work.size.height - top - size.height,
        ),
        size,
    )
}

pub(crate) fn prepare_application(window: &WebviewWindow, slot: usize, source: WindowRect) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(native) = native_window(window) else { return };
    // A user's "always prefer tabs" setting must not merge different tracks.
    native.setTabbingMode(NSWindowTabbingMode::Disallowed);
    native.setTitlebarAppearsTransparent(false);
    let screen = screen_at(mtm, NSEvent::mouseLocation()).or_else(|| native.screen());
    let Some(screen) = screen else { return };
    native.setFrame_display(
        application_frame(slot, source, screen.visibleFrame(), chrome(&native)),
        false,
    );
}

pub(crate) fn prepare_display(window: &WebviewWindow, area: Option<WindowRect>) {
    let Some(native) = native_window(window) else { return };
    native.setTitlebarAppearsTransparent(false);
    place_display(&native, area);
}

/// On the monitor with these bounds, otherwise on the primary one. The frame has
/// the title bar as well, which Tauri leaves out when it centers.
fn place_display(native: &NSWindow, area: Option<WindowRect>) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(primary) = NSScreen::screens(mtm).firstObject() else {
        return;
    };
    // `area` counts from the upper left corner of the primary screen.
    let screen = area.and_then(|area| {
        let y = primary.frame().size.height - area.y - area.height * 0.5;
        screen_at(mtm, NSPoint::new(area.x + area.width * 0.5, y))
    });
    let (size, work) = (native.frame().size, screen.unwrap_or(primary).visibleFrame());
    let frame = crate::shell::centered(
        (size.width, size.height),
        WindowRect {
            x: work.origin.x,
            y: work.origin.y,
            width: work.size.width,
            height: work.size.height,
        },
    );
    native.setFrame_display(
        NSRect::new(NSPoint::new(frame.x, frame.y), NSSize::new(frame.width, frame.height)),
        false,
    );
}

/// AppKit's y points up, and the pointer at the upper edge of a screen has
/// the y of that edge.
fn screen_at(mtm: MainThreadMarker, pointer: NSPoint) -> Option<Retained<NSScreen>> {
    NSScreen::screens(mtm)
        .iter()
        .find(|screen| {
            let r = screen.frame();
            (r.origin.x..r.origin.x + r.size.width).contains(&pointer.x)
                && r.origin.y < pointer.y
                && pointer.y <= r.origin.y + r.size.height
        })
        .or_else(|| NSScreen::mainScreen(mtm))
}

/// What the title bar and the borders add to the content.
fn chrome(native: &NSWindow) -> NSSize {
    let frame = native.frame();
    let content = native.contentRectForFrameRect(frame);
    NSSize::new(
        frame.size.width - content.size.width,
        frame.size.height - content.size.height,
    )
}

/// The three buttons on the left.
const ENDS: (f64, f64) = (80., 12.);

fn held_frame(pointer: (f64, f64), share: f64, source: WindowRect, work: NSRect, chrome: NSSize) -> NSRect {
    let size = application_frame(0, source, work, chrome).size;
    let top = -(work.origin.y + work.size.height);
    let (x, y) = corner(pointer, share, size.width, chrome.height, ENDS, top);
    NSRect::new(NSPoint::new(x, -y - size.height), size)
}

pub(super) fn pointer() -> Option<(f64, f64)> {
    let point = NSEvent::mouseLocation();
    Some((point.x, -point.y))
}

/// AppKit counts from the lower left corner of the primary screen, its first one.
pub(super) fn released(release: WindowRelease) -> Option<(f64, f64)> {
    let primary = NSScreen::screens(MainThreadMarker::new()?).firstObject()?;
    Some((release.x, release.y - primary.frame().size.height))
}

/// `true` once the window is in its place.
pub(super) fn hang(app: &AppHandle, label: &str, pointer: (f64, f64), share: f64, source: WindowRect) -> bool {
    let Some(window) = app.get_webview_window(label) else {
        return false;
    };
    let (done, placed) = std::sync::mpsc::sync_channel(1);
    crate::app::on_main(app, move |_| {
        let _ = done.send(place_held(&window, pointer, share, source).is_some());
    });
    placed.recv().unwrap_or(false)
}

fn place_held(window: &WebviewWindow, pointer: (f64, f64), share: f64, source: WindowRect) -> Option<()> {
    let mtm = MainThreadMarker::new()?;
    let native = native_window(window)?;
    let screen = screen_at(mtm, NSPoint::new(pointer.0, -pointer.1)).or_else(|| native.screen())?;
    let frame = held_frame(pointer, share, source, screen.visibleFrame(), chrome(&native));
    native.setFrame_display(frame, false);
    if !native.isVisible() {
        // Nobody would see a window of a hidden application.
        NSApplication::sharedApplication(mtm).unhideWithoutActivation();
        native.setLevel(NSFloatingWindowLevel);
        native.orderFrontRegardless();
    }
    Some(())
}

pub(super) fn lower(window: &WebviewWindow) {
    if let Some(native) = native_window(window) {
        native.setLevel(NSNormalWindowLevel);
        native.orderFrontRegardless();
    }
}

/// Tao's show() makes the new window key, even when it was built unfocused.
/// A remote window should take keyboard input only after local activation.
pub(crate) fn reveal_application(app: &AppHandle, window: &WebviewWindow) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let siblings = {
        let registry = app.state::<Viewers>();
        let entries = registry.entries.lock().unwrap();
        let Some(entry) = entries.get(window.label()).filter(|e| e.group.is_some()) else {
            return false;
        };
        entries
            .iter()
            .filter(|(label, other)| {
                **label != window.label() && other.group.is_some() && other.session.peer == entry.session.peer
            })
            .map(|(label, _)| label.clone())
            .collect::<Vec<_>>()
    };
    let Some(native) = native_window(window) else {
        return false;
    };
    // It came here in the person's hand and is where they want it.
    if native.isVisible() {
        return true;
    }
    // Do not cover an already focused viewer: its input surface is still live.
    let application = NSApplication::sharedApplication(mtm);
    if let Some(key) = application.keyWindow()
        && siblings
            .iter()
            .filter_map(|label| app.get_webview_window(label))
            .any(|s| s.ns_window().ok() == Some(Retained::as_ptr(&key).cast_mut().cast()))
    {
        native.orderWindow_relativeTo(NSWindowOrderingMode::Below, key.windowNumber());
    } else if application.isActive() || application.isHidden() || oink_agent::backend::viewer_app::one_is_active() {
        // That may be the viewer of another process. This stays below its window.
        native.orderFront(None);
    } else {
        // A receiver often runs in the background. Put the incoming picture
        // in view without activating the application or taking the keyboard.
        native.orderFrontRegardless();
    }
    refresh_surface(app, window.label());
    true
}

/// While macOS slides to another Space, the windows there can be seen already. The Space
/// counts as active only at the end, and no notification comes then.
pub(super) fn on_active_space(window: &WebviewWindow) -> bool {
    in_front(window) || native_window(window).is_some_and(|w| w.isOnActiveSpace())
}

/// AppKit answers no for a window on a Space that no monitor shows, behind
/// other windows, and while the screen is locked or asleep.
pub(super) fn in_front(window: &WebviewWindow) -> bool {
    native_window(window).is_some_and(|w| w.occlusionState().contains(NSWindowOcclusionState::Visible))
}

/// Whether a click would go to something that lies over the window.
pub(super) fn covered(window: &WebviewWindow) -> bool {
    let (Some(mtm), Some(native)) = (MainThreadMarker::new(), native_window(window)) else {
        return false;
    };
    let (pointer, frame) = (NSEvent::mouseLocation(), native.frame());
    (frame.origin.x..frame.origin.x + frame.size.width).contains(&pointer.x)
        && (frame.origin.y..frame.origin.y + frame.size.height).contains(&pointer.y)
        && NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(pointer, 0, mtm) != native.windowNumber()
}

/// In full screen macOS keeps the title bar in a window of its own. It slides
/// that over the picture together with the menu bar, and the clicks there go to
/// it. The window is empty here and lets them through. Making it transparent
/// does not last, because macOS sets its alpha with every slide.
fn empty_title_bar(window: &WebviewWindow, empty: bool) {
    let Some(native) = native_window(window) else { return };
    let bar = native
        .standardWindowButton(NSWindowButton::CloseButton)
        .and_then(|button| button.window())
        .filter(|bar| bar.windowNumber() != native.windowNumber());
    let Some(bar) = bar else { return };
    if let Some(content) = bar.contentView() {
        content.setHidden(empty);
    }
    bar.setOpaque(false);
    bar.setBackgroundColor(Some(&NSColor::clearColor()));
    bar.setHasShadow(false);
    bar.setIgnoresMouseEvents(true);
}

pub(super) fn display_hz(window: &WebviewWindow) -> Option<u32> {
    let screen = native_window(window)?.screen()?;
    Some(monitor_hz(screen.maximumFramesPerSecond().try_into().ok()?))
}

/// Tao would answer with what it was asked for last.
pub(super) fn in_full_screen(window: &WebviewWindow) -> bool {
    native_window(window).is_some_and(|w| w.styleMask().contains(NSWindowStyleMask::FullScreen))
}

/// Longer than the way into full screen and out of it takes.
const REFUSED: Duration = Duration::from_secs(3);

/// macOS may refuse this in the middle of another animation. Tao then believes
/// that it is done, ignores the next request and tells nobody. So the window
/// itself is looked at, now and once more when it should be there.
pub(crate) fn set_full_screen(app: &AppHandle, window: &WebviewWindow, wanted: bool) {
    let before = in_full_screen(window);
    if window.is_fullscreen().is_ok_and(|tao| tao == before) {
        let _ = window.set_fullscreen(wanted);
    } else if before != wanted
        && let Some(native) = native_window(window)
    {
        native.toggleFullScreen(None);
    }
    let asked = Instant::now();
    if let Some(entry) = app.state::<Viewers>().entries.lock().unwrap().get_mut(window.label()) {
        entry.asked = Some(asked);
    }
    let (app, window) = (app.clone(), window.clone());
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(REFUSED).await;
        crate::app::on_main(&app, move |app| {
            let full_screen = in_full_screen(&window);
            let refused = app
                .state::<Viewers>()
                .entries
                .lock()
                .unwrap()
                .get(window.label())
                .is_some_and(|entry| {
                    // The person may have turned back from a way that was refused.
                    let returning = !wanted && entry.away == Some(Away::Returning);
                    entry.asked == Some(asked) && (full_screen != wanted || returning)
                });
            if refused {
                tracing::info!(view = %window.label(), full_screen, "macOS refused to change full screen");
                follow(app, &window, Report::Still { full_screen });
                refresh_surface(app, window.label());
            }
        });
    });
}

/// A window in full screen cannot be put away. A viewer leaves full screen
/// first, and `follow` takes it from there to the Dock and back.
pub(crate) fn minimize(app: &AppHandle, window: &WebviewWindow) {
    let leaves = in_full_screen(window)
        && app
            .state::<Viewers>()
            .entries
            .lock()
            .unwrap()
            .get_mut(window.label())
            .is_some_and(|entry| {
                entry.away = Some(Away::Leaving);
                true
            });
    if leaves {
        set_full_screen(app, window, false);
    } else {
        let _ = put_away(app, window);
    }
    refresh_surface(app, window.label());
}

/// The person has chosen the monitor with these bounds for the picture. A window
/// in full screen cannot change its monitor. A viewer leaves full screen first,
/// and `follow` moves it and brings it back to full screen there.
pub(super) fn show_on(app: &AppHandle, window: &WebviewWindow, area: WindowRect) {
    let (Some(mtm), Some(native)) = (MainThreadMarker::new(), native_window(window)) else {
        return;
    };
    let full_screen = in_full_screen(window);
    let asked = window.is_fullscreen().unwrap_or(full_screen);
    let changing = {
        let registry = app.state::<Viewers>();
        let mut entries = registry.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(window.label()) else {
            return;
        };
        // On the way into full screen or out of it. A report follows from there.
        let changing = asked != entry.toolbar_watch.is_some() && entry.asked.is_some_and(|at| at.elapsed() < REFUSED);
        if changing || full_screen {
            entry.away = Some(Away::Moving);
        }
        changing
    };
    if changing {
        return;
    }
    let application = NSApplication::sharedApplication(mtm);
    if full_screen {
        application.unhideWithoutActivation();
        set_full_screen(app, window, false);
        return;
    }
    place_display(&native, Some(area));
    // Whoever has put it away wants to see it again.
    application.unhideWithoutActivation();
    if native.isMiniaturized() {
        native.deminiaturize(None);
    } else if native.isVisible() {
        native.orderFrontRegardless();
    }
    // macOS says nothing of a window that comes back from the side of the screen.
    follow(app, window, Report::Called);
}

/// The process of an extended display is hidden. Command+Tab brings it back,
/// but not a minimized window, and macOS may open such a window by itself when
/// it activates the application after another one has quit. An application can
/// have several windows here, and the others stay.
fn put_away(app: &AppHandle, window: &WebviewWindow) -> tauri::Result<()> {
    if super::display_process(app) {
        app.hide()
    } else {
        window.minimize()
    }
}

/// Takes a viewer out of the Dock again when none is in sight. macOS leaves it
/// there for someone who comes with Command+Tab or clicks on the icon.
pub(crate) fn bring_back(app: &AppHandle) {
    let windows = app.webview_windows();
    if !super::own_process(app) || windows.values().any(|window| window.is_visible().unwrap_or(false)) {
        return;
    }
    // Always the same one: a click on the icon also activates the application.
    let minimized = windows
        .iter()
        .filter(|(_, window)| window.is_minimized().unwrap_or(false));
    if let Some((_, window)) = minimized.max_by_key(|(label, _)| *label) {
        let _ = window.unminimize();
    }
}

fn tell_page(app: &AppHandle, label: &str, fullscreen: bool) {
    let _ = app.emit_to(EventTarget::webview_window(label), "viewer-fullscreen", fullscreen);
}

/// Tao restores the window's style only after the report that it is out of full
/// screen.
fn afterwards(app: &AppHandle, window: &WebviewWindow, run: impl FnOnce(&AppHandle, &WebviewWindow) + Send + 'static) {
    let (app, window) = (app.clone(), window.clone());
    tauri::async_runtime::spawn(async move {
        crate::app::on_main(&app, move |app| run(app, &window));
    });
}

fn follow(app: &AppHandle, window: &WebviewWindow, report: Report) {
    crate::native_menu::full_screen_changed(app);
    let label = window.label();
    let watch = (report == Report::Entered).then(|| watch_toolbar(window));
    let next = {
        let registry = app.state::<Viewers>();
        let mut entries = registry.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(label) else { return };
        if matches!(report, Report::Entered | Report::Exited) {
            entry.toolbar_watch = watch;
        }
        after(&mut entry.away, report)
    };
    match next {
        Some(Next::PutAway) => afterwards(app, window, |app, window| {
            follow(app, window, Report::PutAway);
            let _ = put_away(app, window);
        }),
        Some(Next::Leave) => set_full_screen(app, window, false),
        Some(Next::Move) => afterwards(app, window, |app, window| {
            // The person may have chosen another one meanwhile, or the one it is on.
            let registry = app.state::<Viewers>();
            let area = registry
                .entries
                .lock()
                .unwrap()
                .get(window.label())
                .and_then(|entry| entry.session.show_in)
                .map(|wish| wish.area);
            if let (Some(area), Some(native)) = (area, native_window(window)) {
                place_display(&native, Some(area));
            }
            set_full_screen(app, window, true);
        }),
        Some(Next::FullScreen) => set_full_screen(app, window, true),
        Some(Next::TellPage(fullscreen)) => tell_page(app, label, fullscreen),
        None => {}
    }
}

/// `object` is what the notification is about: the application, or a window that
/// may be closed by now.
fn noticed(app: &AppHandle, name: &str, report: Option<Report>, object: Option<&AnyObject>) {
    if name == "NSApplicationDidBecomeActiveNotification" {
        return bring_back(app);
    }
    let labels: Vec<_> = app.state::<Viewers>().entries.lock().unwrap().keys().cloned().collect();
    for label in labels {
        let Some(window) = app.get_webview_window(&label) else {
            continue;
        };
        if !name.starts_with("NSApplication")
            && window.ns_window().ok() != object.map(|o| std::ptr::from_ref(o).cast_mut().cast())
        {
            continue;
        }
        empty_title_bar(&window, name != "NSWindowWillExitFullScreenNotification");
        if let Some(report) = report {
            follow(app, &window, report);
        }
        refresh_surface(app, &label);
    }
}

pub(crate) fn watch_displays(app: &AppHandle) -> Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>> {
    let center = NSNotificationCenter::defaultCenter();
    // What `put_away` does, and the end of it.
    let (stowed, back) = if super::display_process(app) {
        ("NSApplicationDidHideNotification", "NSApplicationDidUnhideNotification")
    } else {
        (
            "NSWindowDidMiniaturizeNotification",
            "NSWindowDidDeminiaturizeNotification",
        )
    };
    [
        ("NSWindowDidChangeScreenNotification", None),
        // A minimized window may no longer get WebKit visibility events.
        ("NSWindowDidMiniaturizeNotification", None),
        ("NSWindowDidDeminiaturizeNotification", None),
        // Switching Spaces can leave the NSWindow ordered and not minimized.
        ("NSWindowDidChangeOcclusionStateNotification", None),
        ("NSWindowDidChangeBackingPropertiesNotification", None),
        ("NSApplicationDidHideNotification", None),
        ("NSApplicationDidUnhideNotification", None),
        ("NSApplicationDidBecomeActiveNotification", None),
        ("NSApplicationDidChangeScreenParametersNotification", None),
        ("NSWindowDidBecomeKeyNotification", Some(Report::Called)),
        ("NSWindowDidEnterFullScreenNotification", Some(Report::Entered)),
        // The title bar goes back to the viewer after this.
        ("NSWindowWillExitFullScreenNotification", None),
        ("NSWindowDidExitFullScreenNotification", Some(Report::Exited)),
    ]
    .into_iter()
    .map(|(name, report)| {
        let report = report
            .or((name == stowed).then_some(Report::Stowed))
            .or((name == back).then_some(Report::Back));
        let app = app.clone();
        let callback = RcBlock::new(move |notification: std::ptr::NonNull<NSNotification>| {
            // SAFETY: the notification is live throughout this main-queue callback.
            let object = unsafe { notification.as_ref() }.object();
            let app = app.clone();
            let work = RcBlock::new(move || noticed(&app, name, report, object.as_deref()));
            // AppKit posts some of these while Tauri closes a window. Asking Tauri
            // for any window then is a panic. The queue keeps their order.
            // SAFETY: the block stays on the main thread.
            unsafe { NSOperationQueue::mainQueue().addOperationWithBlock(&work) };
        });
        // SAFETY: the block captures a thread-safe handle, runs only on the
        // main queue and has the lifetime of the application event loop.
        unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(&NSString::from_str(name)),
                None,
                Some(&NSOperationQueue::mainQueue()),
                &callback,
            )
        }
    })
    .collect()
}

// Leave an already visible toolbar alone as the pointer moves onto a
// control. A drag all the way to the bottom edge belongs to the desktop.
fn toolbar_state(x: f64, bottom: f64, width: f64, pressed: bool) -> Option<bool> {
    if pressed {
        return None;
    }
    let inside = (0.0..width).contains(&x) && bottom >= 0.;
    if inside && bottom > 6. && bottom <= 48. {
        return None;
    }
    Some(inside && bottom <= 6.)
}

fn watch_toolbar(window: &WebviewWindow) -> tokio::sync::oneshot::Sender<()> {
    let (stop, mut stopped) = tokio::sync::oneshot::channel();
    let window = window.clone();
    tauri::async_runtime::spawn(async move {
        let mut last = None;
        loop {
            tokio::select! {
                _ = &mut stopped => return,
                _ = tokio::time::sleep(std::time::Duration::from_millis(90)) => {}
            }
            let (send, sampled) = tokio::sync::oneshot::channel();
            let view = window.clone();
            if window
                .run_on_main_thread(move || {
                    let Some(native) = native_window(&view) else { return };
                    let Some(content) = native.contentView() else { return };
                    let point = content.convertPoint_fromView(native.mouseLocationOutsideOfEventStream(), None);
                    let bounds = content.bounds();
                    let y = point.y - bounds.origin.y;
                    let bottom = if content.isFlipped() { bounds.size.height - y } else { y };
                    let state = toolbar_state(
                        point.x - bounds.origin.x,
                        bottom,
                        bounds.size.width,
                        NSEvent::pressedMouseButtons() != 0,
                    );
                    let _ = send.send(state);
                })
                .is_err()
            {
                return;
            }
            let sample = tokio::select! {
                _ = &mut stopped => return,
                result = sampled => result,
            };
            let Ok(sample) = sample else { return };
            if let Some(show) = sample
                && last != Some(show)
            {
                let _ = window.emit_to(
                    EventTarget::webview_window(window.label().to_owned()),
                    "viewer-toolbar",
                    show,
                );
                last = Some(show);
            }
        }
    });
    stop
}

#[cfg(test)]
mod tests {
    use super::*;
    fn source(width: f64, height: f64) -> WindowRect {
        WindowRect {
            x: 5600.,
            y: 200.,
            width,
            height,
        }
    }

    #[test]
    fn application_windows_preserve_logical_size_and_cascade_on_the_viewing_screen() {
        let work = NSRect::new(NSPoint::new(-1920., 320.), NSSize::new(1920., 1000.));
        let chrome = NSSize::new(0., 28.);
        let frame = |slot| application_frame(slot, source(750., 470.), work, chrome);
        // 1500x940 backing pixels on Retina remain 750x470 content points.
        assert_eq!(frame(0).size, NSSize::new(750., 542.));
        for slot in 1..WINDOW_SLOTS {
            let f = frame(slot);
            assert_eq!(f.origin.x, frame(slot - 1).origin.x + 28.);
            assert_eq!(f.origin.y, frame(slot - 1).origin.y - 28.);
            assert!(f.origin.x >= work.origin.x && f.origin.x + f.size.width <= 0.);
            assert!(f.origin.y >= work.origin.y && f.origin.y + f.size.height <= 1320.);
        }
    }

    #[test]
    fn new_connection_does_not_put_the_fifth_window_over_the_first() {
        let work = NSRect::new(NSPoint::new(-1600., 410.), NSSize::new(1440., 860.));
        let mut origins = Vec::new();
        for index in 0..oink_foundation::window_share::MAX_INDEPENDENT_WINDOWS {
            let frame = application_frame(index, source(750., 470.), work, NSSize::new(0., 32.));
            assert!(!origins.contains(&frame.origin));
            origins.push(frame.origin);
            assert!(frame.origin.x >= -1600. && frame.origin.x + frame.size.width <= -160.);
            assert!(frame.origin.y >= 410. && frame.origin.y + frame.size.height <= 1270.);
        }
    }

    #[test]
    fn maximized_or_small_application_windows_fit_around_the_dock_and_title_bars() {
        let work = NSRect::new(NSPoint::new(28., -940.), NSSize::new(1360., 820.));
        let chrome = NSSize::new(0., 28.);
        for slot in 0..oink_foundation::window_share::MAX_INDEPENDENT_WINDOWS {
            let large = application_frame(slot, source(2560., 1440.), work, chrome);
            assert!(large.origin.x >= 28. && large.origin.x + large.size.width <= 1388.);
            assert!(large.origin.y >= -940. && large.origin.y + large.size.height <= -120.);
            assert!((large.size.width / (large.size.height - 72.) - 16. / 9.).abs() < 0.002);
            let small = application_frame(slot, source(160., 100.), work, chrome);
            assert_eq!(small.size, NSSize::new(320., 268.));
        }
    }

    #[test]
    fn a_held_window_hangs_by_its_title_bar_on_the_screen_under_the_pointer() {
        let work = NSRect::new(NSPoint::new(-1920., 320.), NSSize::new(1920., 1000.));
        let held = |y: f64| held_frame((-1000., -y), 0.5, source(750., 470.), work, NSSize::new(0., 28.));
        let frame = held(900.);
        assert_eq!(frame.size, NSSize::new(750., 542.));
        assert_eq!(frame.origin.x, -1375.);
        assert_eq!(frame.origin.y + frame.size.height, 914.);
        // In the menu bar the pointer is above the window.
        let frame = held(1340.);
        assert_eq!(frame.origin.y + frame.size.height, 1320.);
    }

    #[test]
    fn fullscreen_toolbar_can_be_reached_without_stealing_a_drag() {
        let state = |x, y, pressed| toolbar_state(x, y, 800., pressed);
        assert_eq!(state(10., 6., false), Some(true));
        assert_eq!(state(10., 44., false), None);
        assert_eq!(state(10., 49., false), Some(false));
        assert_eq!(state(10., 1., true), None);
        assert_eq!(state(10., -1., false), Some(false));
        assert_eq!(state(800., 2., false), Some(false));
        assert_eq!(state(-1., 0., false), Some(false));
    }
}
