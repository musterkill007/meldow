//! A native viewer owns exactly one remote session and a narrow IPC surface.
use oink_agent::api::{AgentApi, ApiError};
use oink_foundation::window_share::{
    ViewerSize, WindowDirection, WindowRect, WindowSession, WindowState, WindowSurface,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tauri::{AppHandle, Emitter, EventTarget, Manager, WebviewWindow};

#[derive(Default)]
pub(crate) struct Viewers {
    next: AtomicU64,
    entries: Mutex<HashMap<String, Entry>>,
    retired: Mutex<VecDeque<(oink_foundation::DeviceId, String)>>,
}

struct Entry {
    session: WindowSession,
    generation: u32,
    bounds: Option<ContentBounds>,
    last_rect: Option<WindowRect>,
    closing: bool,
    surface_sequence: u64,
    sending: Arc<Mutex<()>>,
    /// The picture-area size last reported to the source's extended display.
    sent_size: Option<ViewerSize>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContentBounds {
    rect: WindowRect,
    viewport_width: f64,
    viewport_height: f64,
    geometry_revision: u64,
    media_ready: bool,
    /// The video stage (the whole picture area) in CSS pixels.
    stage_width: f64,
    stage_height: f64,
    /// What size the source should send; absent means following the window.
    #[serde(default)]
    transport: ViewerTransport,
}

/// The viewer's choice of transmitted picture size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ViewerTransport {
    /// The extended display follows this window's picture area and DPI.
    #[default]
    Follow,
    /// The extended display and stream stay 1920×1080 whatever the window does.
    #[serde(rename = "fixed_1080p")]
    Fixed1080p,
}

/// A 1080p extended display at 100 %: 1920×1080 points, encoded at 1920×1080.
const FIXED_1080P: ViewerSize = ViewerSize {
    width: 1920,
    height: 1080,
    scale: 1.0,
};

/// Frames the viewer page actually presented in one sampling window.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PresentedRate {
    window_ms: f64,
    presented_frames: u64,
    dropped_frames: u64,
    width: u32,
    height: u32,
}
impl PresentedRate {
    fn valid(self) -> bool {
        self.window_ms.is_finite()
            && (100.0..=600_000.0).contains(&self.window_ms)
            // No display presents faster than 1000 Hz; anything above is not a measurement.
            && self.presented_frames as f64 <= self.window_ms
            && self.dropped_frames <= 1_000_000
            && self.width <= 16_384
            && self.height <= 16_384
    }
    fn fps(self) -> f64 {
        self.presented_frames as f64 * 1000.0 / self.window_ms
    }
}

#[derive(Serialize)]
pub(crate) struct Attached {
    session: WindowSession,
    language: oink_agent::config::UiLanguage,
}

fn invalid(message: &str) -> ApiError {
    ApiError::InvalidState {
        message: message.into(),
    }
}
fn api(app: &AppHandle) -> Result<Arc<dyn AgentApi>, ApiError> {
    app.state::<crate::app::Backend>()
        .api
        .clone()
        .ok_or_else(|| ApiError::Unavailable {
            message: "backend unavailable".into(),
        })
}

pub(crate) fn registered(app: &AppHandle, label: &str) -> bool {
    app.state::<Viewers>().entries.lock().unwrap().contains_key(label)
}

pub(crate) fn allows_command(command: &str) -> bool {
    matches!(
        command,
        "viewer_attach"
            | "viewer_answer"
            | "viewer_bounds"
            | "viewer_stop"
            | "viewer_fullscreen"
            | "viewer_stats"
            | "shell_ready"
            | "shell_close"
            | "frontend_error"
    )
}

fn session(app: &AppHandle, window: &WebviewWindow, generation: u32) -> Result<WindowSession, ApiError> {
    let registry = app.state::<Viewers>();
    let entries = registry.entries.lock().unwrap();
    let entry = entries
        .get(window.label())
        .ok_or_else(|| invalid("unknown viewer window"))?;
    if generation == 0 || entry.generation != generation {
        return Err(invalid("stale viewer generation"));
    }
    Ok(entry.session.clone())
}

pub(crate) fn preparing(app: &AppHandle, label: &str, generation: u32) -> Option<WindowSession> {
    let registry = app.state::<Viewers>();
    let mut entries = registry.entries.lock().unwrap();
    let entry = entries.get_mut(label)?;
    if matches!(entry.session.state, WindowState::Closed | WindowState::Failed) {
        return None;
    }
    entry.generation = generation;
    Some(entry.session.clone())
}

pub(crate) fn creation_failed(app: &AppHandle, label: &str) {
    let entry = app.state::<Viewers>().entries.lock().unwrap().remove(label);
    if let Some(entry) = entry
        && let Ok(api) = api(app)
    {
        tauri::async_runtime::spawn_blocking(move || {
            let _ = api.window_share_stop(entry.session.id);
        });
    }
}

pub(crate) fn update(app: &AppHandle, value: &WindowSession) {
    if value.direction != WindowDirection::Viewer || !oink_foundation::window_share::valid_session_id(&value.id) {
        return;
    }
    let (label, create) = {
        let registry = app.state::<Viewers>();
        if registry
            .retired
            .lock()
            .unwrap()
            .iter()
            .any(|(peer, id)| *peer == value.peer && id == &value.id)
        {
            return;
        }
        let mut entries = registry.entries.lock().unwrap();
        if let Some((label, entry)) = entries
            .iter_mut()
            .find(|(_, e)| e.session.id == value.id && e.session.peer == value.peer)
        {
            entry.session = value.clone();
            (label.clone(), false)
        } else {
            if matches!(value.state, WindowState::Closed | WindowState::Failed) {
                return;
            }
            let label = format!("viewer-{}", registry.next.fetch_add(1, Ordering::Relaxed) + 1);
            entries.insert(
                label.clone(),
                Entry {
                    session: value.clone(),
                    generation: 0,
                    bounds: None,
                    last_rect: None,
                    closing: false,
                    surface_sequence: 0,
                    sending: Arc::new(Mutex::new(())),
                    sent_size: None,
                },
            );
            (label, true)
        }
    };
    if create {
        crate::shell::open_viewer(app, label.clone());
    }
    let _ = app.emit_to(EventTarget::webview_window(label.clone()), "viewer-session", value);
    crate::app::on_main(app, move |app| refresh_surface(app, &label));
}

#[tauri::command]
pub(crate) async fn viewer_attach(
    app: AppHandle,
    window: WebviewWindow,
    generation: u32,
) -> Result<Attached, ApiError> {
    let current = session(&app, &window, generation)?;
    let api = api(&app)?;
    let language = tauri::async_runtime::spawn_blocking(move || api.ui_preferences().map(|p| p.ui_language))
        .await
        .map_err(|e| ApiError::Internal { message: e.to_string() })??;
    Ok(Attached {
        session: current,
        language,
    })
}

#[tauri::command]
pub(crate) async fn viewer_answer(
    app: AppHandle,
    window: WebviewWindow,
    generation: u32,
    sdp: String,
) -> Result<(), ApiError> {
    let current = session(&app, &window, generation)?;
    if matches!(current.state, WindowState::Closed | WindowState::Failed) {
        return Err(invalid("window sharing has ended"));
    }
    if sdp.len() > oink_foundation::window_share::MAX_SDP_BYTES {
        return Err(invalid("answer exceeds the session limit"));
    }
    let api = api(&app)?;
    tauri::async_runtime::spawn_blocking(move || api.window_share_answer(current.id, sdp))
        .await
        .map_err(|e| ApiError::Internal { message: e.to_string() })?
}

#[tauri::command]
pub(crate) fn viewer_bounds(
    app: AppHandle,
    window: WebviewWindow,
    generation: u32,
    bounds: ContentBounds,
) -> Result<(), ApiError> {
    session(&app, &window, generation)?;
    if !valid_bounds(bounds) {
        return Err(invalid("invalid viewer content rectangle"));
    }
    {
        let registry = app.state::<Viewers>();
        let mut entries = registry.entries.lock().unwrap();
        let entry = entries
            .get_mut(window.label())
            .ok_or_else(|| invalid("viewer was closed"))?;
        if entry.generation != generation {
            return Err(invalid("stale viewer generation"));
        }
        entry.bounds = Some(bounds);
    }
    let label = window.label().to_owned();
    crate::app::on_main(&app, move |app| refresh_surface(app, &label));
    Ok(())
}

#[tauri::command]
pub(crate) async fn viewer_stop(
    app: AppHandle,
    window: WebviewWindow,
    generation: u32,
    close_window: bool,
) -> Result<(), ApiError> {
    let current = session(&app, &window, generation)?;
    if let Some(entry) = app.state::<Viewers>().entries.lock().unwrap().get_mut(window.label()) {
        entry.closing = true;
        entry.surface_sequence = entry.surface_sequence.wrapping_add(1);
    }
    let label = window.label().to_owned();
    crate::app::on_main(&app, move |app| refresh_surface(app, &label));
    let api = api(&app)?;
    let result = tauri::async_runtime::spawn_blocking(move || api.window_share_stop(current.id))
        .await
        .map_err(|e| ApiError::Internal { message: e.to_string() })?;
    if close_window {
        crate::app::on_main(&app, move |_| {
            let _ = window.destroy();
        });
    }
    result
}

/// Toggles native full screen; the extended display then follows the new size.
#[tauri::command]
pub(crate) fn viewer_fullscreen(
    app: AppHandle,
    window: WebviewWindow,
    generation: u32,
    fullscreen: bool,
) -> Result<(), ApiError> {
    session(&app, &window, generation)?;
    let label = window.label().to_owned();
    crate::app::on_main(&app, move |app| {
        if let Some(window) = app.get_webview_window(&label) {
            #[cfg(windows)]
            if let Err(error) = record_native_visibility(&window) {
                tracing::warn!(%error, "viewer visibility could not be recorded before full screen");
            }
            if let Err(error) = window.set_fullscreen(fullscreen) {
                tracing::warn!(%error, "viewer full screen change failed");
            }
            refresh_surface(app, &label);
        }
    });
    Ok(())
}

/// Logs the page's measured presentation rate (counts and sizes only).
#[tauri::command]
pub(crate) fn viewer_stats(
    app: AppHandle,
    window: WebviewWindow,
    generation: u32,
    rate: PresentedRate,
) -> Result<(), ApiError> {
    let current = session(&app, &window, generation)?;
    if !rate.valid() {
        return Err(invalid("invalid viewer presentation rate"));
    }
    tracing::info!(
        view = window.label(),
        session = &current.id[..8],
        window_ms = rate.window_ms.round() as u64,
        presented_frames = rate.presented_frames,
        presented_fps = %format!("{:.1}", rate.fps()),
        dropped_frames = rate.dropped_frames,
        width = rate.width,
        height = rate.height,
        "viewer presented rate"
    );
    Ok(())
}

/// The viewer is revealed with a native `ShowWindow(SW_SHOWNOACTIVATE)` so a
/// remote share never steals focus, which leaves Tao's own visibility flag
/// unset. Tao rebuilds the window style from that flag when full screen
/// changes and would hide the window (`SW_HIDE`), taking the exit button with
/// it. Record the native visibility through Tao first. Full screen is only
/// requested by a click in this foreground viewer, so the activation that
/// Tao's show performs changes nothing for the user; once recorded it is a no-op.
#[cfg(windows)]
fn record_native_visibility(window: &WebviewWindow) -> tauri::Result<()> {
    if window.is_visible()? {
        window.show()?;
    }
    Ok(())
}

/// The size this viewer asks the source to send. A fixed size is independent
/// of the window size, its DPI and full screen; the picture is letterboxed.
fn requested_size(bounds: ContentBounds, scale: f64) -> Option<ViewerSize> {
    match bounds.transport {
        ViewerTransport::Follow => stage_size(bounds, scale),
        ViewerTransport::Fixed1080p => Some(FIXED_1080P),
    }
}

/// The stage in physical pixels: what the source's extended display should match.
fn stage_size(bounds: ContentBounds, scale: f64) -> Option<ViewerSize> {
    let size = ViewerSize {
        width: (bounds.stage_width * scale).round() as u32,
        height: (bounds.stage_height * scale).round() as u32,
        scale,
    };
    (bounds.stage_width.is_finite()
        && bounds.stage_height.is_finite()
        && bounds.stage_width <= bounds.viewport_width + 1.0
        && bounds.stage_height <= bounds.viewport_height + 1.0
        && size.valid())
    .then_some(size)
}

fn valid_bounds(bounds: ContentBounds) -> bool {
    let r = bounds.rect;
    r.valid()
        && bounds.geometry_revision > 0
        && bounds.viewport_width.is_finite()
        && bounds.viewport_height.is_finite()
        && bounds.viewport_width > 0.0
        && bounds.viewport_height > 0.0
        && bounds.viewport_width <= 32768.0
        && bounds.viewport_height <= 32768.0
        && r.x >= 0.0
        && r.y >= 0.0
        && r.x + r.width <= bounds.viewport_width + 1.0
        && r.y + r.height <= bounds.viewport_height + 1.0
}

fn screen_rect(bounds: ContentBounds, origin: (f64, f64), size: (f64, f64)) -> Option<WindowRect> {
    if !valid_bounds(bounds) || size.0 <= 0.0 || size.1 <= 0.0 {
        return None;
    }
    let sx = size.0 / bounds.viewport_width;
    let sy = size.1 / bounds.viewport_height;
    let rect = WindowRect {
        x: origin.0 + bounds.rect.x * sx,
        y: origin.1 + bounds.rect.y * sy,
        width: bounds.rect.width * sx,
        height: bounds.rect.height * sy,
    };
    rect.valid().then_some(rect)
}

/// Called on the native event loop: browser geometry is never trusted as a screen coordinate.
pub(crate) fn refresh_surface(app: &AppHandle, label: &str) {
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    let visible = window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(true);
    let scale = window.scale_factor().unwrap_or(1.0);
    let focused = visible && window.is_focused().unwrap_or(false);
    let native_geometry = window
        .inner_position()
        .ok()
        .zip(window.inner_size().ok())
        .map(|(position, size)| {
            let scale = if cfg!(target_os = "macos") {
                window.scale_factor().unwrap_or(1.0)
            } else {
                1.0
            };
            (
                (position.x as f64 / scale, position.y as f64 / scale),
                (size.width as f64 / scale, size.height as f64 / scale),
            )
        });
    let (surface, sequence, sending, resize) = {
        let registry = app.state::<Viewers>();
        let mut entries = registry.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(label) else {
            return;
        };
        let Some(bounds) = entry.bounds else {
            return;
        };
        let measured = native_geometry.and_then(|(origin, size)| screen_rect(bounds, origin, size));
        let Some(rect) = measured.or(entry.last_rect) else {
            return;
        };
        entry.last_rect = Some(rect);
        let ready = measured.is_some()
            && !entry.closing
            && entry.session.state == WindowState::Ready
            && entry.session.geometry.rtp_timestamp.is_some()
            && bounds.geometry_revision == entry.session.geometry.revision
            && bounds.media_ready;
        entry.surface_sequence = entry.surface_sequence.wrapping_add(1);
        let resize = requested_size(bounds, scale)
            .filter(|size| {
                !entry.closing
                    && matches!(entry.session.state, WindowState::Connecting | WindowState::Ready)
                    && entry.sent_size != Some(*size)
            })
            .map(|size| (entry.session.id.clone(), size));
        if let Some((_, size)) = resize {
            entry.sent_size = Some(size);
        }
        (
            WindowSurface {
                session_id: entry.session.id.clone(),
                content_rect: rect,
                geometry_revision: entry.session.geometry.revision,
                focused,
                visible,
                media_ready: ready,
            },
            entry.surface_sequence,
            entry.sending.clone(),
            resize,
        )
    };
    let Ok(api) = api(app) else {
        return;
    };
    let app = app.clone();
    let label = label.to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        let _serial = sending.lock().unwrap();
        if let Some((session_id, size)) = resize
            && let Err(error) = api.window_share_viewer_size(session_id, size)
        {
            tracing::debug!(%error, "viewer size was not accepted");
        }
        let current = app
            .state::<Viewers>()
            .entries
            .lock()
            .unwrap()
            .get(&label)
            .is_some_and(|entry| entry.surface_sequence == sequence);
        if current && let Err(error) = api.window_share_surface(surface) {
            tracing::debug!(%error, "viewer surface was not accepted");
        }
    });
}

pub(crate) fn window_event(app: &AppHandle, label: &str, event: &tauri::WindowEvent) {
    if !registered(app, label) {
        return;
    }
    if matches!(event, tauri::WindowEvent::Destroyed) {
        let entry = app.state::<Viewers>().entries.lock().unwrap().remove(label);
        if let Some(entry) = entry
            && let Ok(api) = api(app)
        {
            // A queued Ready/Geometry event must not reopen a window the user
            // already closed while its backend stop is still in flight.
            let registry = app.state::<Viewers>();
            let mut retired = registry.retired.lock().unwrap();
            retired.push_back((entry.session.peer, entry.session.id.clone()));
            if retired.len() > 128 {
                retired.pop_front();
            }
            drop(retired);
            tauri::async_runtime::spawn_blocking(move || {
                let _serial = entry.sending.lock().unwrap();
                let _ = api.window_share_stop(entry.session.id);
            });
        }
        return;
    }
    if matches!(event, tauri::WindowEvent::CloseRequested { .. })
        && let Some(entry) = app.state::<Viewers>().entries.lock().unwrap().get_mut(label)
    {
        entry.closing = true;
    }
    let label = label.to_owned();
    crate::app::on_main(app, move |app| refresh_surface(app, &label));
}

pub(crate) fn shutdown(app: &AppHandle) {
    let entries = std::mem::take(&mut *app.state::<Viewers>().entries.lock().unwrap());
    if let Ok(api) = api(app) {
        for entry in entries.into_values() {
            let _ = api.window_share_stop(entry.session.id);
        }
    }
}

/// Real Win32 windows through the same Tao 0.37.1 calls that Tauri makes for
/// `show()` (`set_visible(true)`) and `set_fullscreen`. Needs an interactive
/// desktop session, which Oink's Windows checks always have.
#[cfg(all(test, windows))]
mod full_screen_windows_tests {
    use tao::{
        event_loop::EventLoopBuilder,
        platform::windows::{EventLoopBuilderExtWindows, WindowExtWindows},
        window::{Fullscreen, Window, WindowBuilder},
    };
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            GWL_STYLE, GetWindowLongW, IsWindowVisible, SW_SHOWNOACTIVATE, ShowWindow, WS_VISIBLE,
        },
    };

    fn hwnd(window: &Window) -> HWND {
        HWND(window.hwnd() as _)
    }
    fn shown(window: &Window) -> bool {
        // SAFETY: the window is alive for the duration of the call.
        unsafe {
            IsWindowVisible(hwnd(window)).as_bool()
                && GetWindowLongW(hwnd(window), GWL_STYLE) as u32 & WS_VISIBLE.0 != 0
        }
    }
    /// The viewer's own reveal: created hidden, then shown natively without activation.
    fn revealed_viewer(event_loop: &tao::event_loop::EventLoop<()>) -> Window {
        let window = WindowBuilder::new()
            .with_visible(false)
            .with_focused(false)
            .build(event_loop)
            .expect("test window");
        // SAFETY: the HWND was just created on this thread.
        unsafe {
            let _ = ShowWindow(hwnd(&window), SW_SHOWNOACTIVATE);
        }
        assert!(shown(&window), "the native reveal must show the window");
        window
    }

    #[test]
    fn natively_revealed_viewer_stays_visible_through_full_screen_once_recorded() {
        let event_loop = EventLoopBuilder::new().with_any_thread(true).build();

        // The reported fault: Tao still believes the window is hidden and hides it.
        let unrecorded = revealed_viewer(&event_loop);
        unrecorded.set_fullscreen(Some(Fullscreen::Borderless(None)));
        assert!(
            !shown(&unrecorded),
            "Tao 0.37.1 hides a natively revealed window entering full screen"
        );

        // The fix: record the native visibility (what `record_native_visibility` does).
        let viewer = revealed_viewer(&event_loop);
        if viewer.is_visible() {
            viewer.set_visible(true);
        }
        assert!(shown(&viewer));
        viewer.set_fullscreen(Some(Fullscreen::Borderless(None)));
        assert!(shown(&viewer), "the viewer must stay visible in full screen");
        viewer.set_fullscreen(None);
        assert!(shown(&viewer), "the viewer must stay visible after leaving full screen");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn bounds() -> ContentBounds {
        ContentBounds {
            rect: WindowRect {
                x: 20.,
                y: 50.,
                width: 600.,
                height: 400.,
            },
            viewport_width: 640.,
            viewport_height: 480.,
            geometry_revision: 1,
            media_ready: true,
            stage_width: 640.,
            stage_height: 436.,
            transport: ViewerTransport::Follow,
        }
    }
    /// What `refresh_surface` would send next: the requested size, once per change.
    fn next(sent: &mut Option<ViewerSize>, bounds: ContentBounds, scale: f64) -> Option<ViewerSize> {
        let size = requested_size(bounds, scale).filter(|size| *sent != Some(*size))?;
        *sent = Some(size);
        Some(size)
    }
    fn stage(css_width: f64, css_height: f64, transport: ViewerTransport) -> ContentBounds {
        ContentBounds {
            viewport_width: css_width,
            viewport_height: css_height + 44.,
            stage_width: css_width,
            stage_height: css_height,
            transport,
            ..bounds()
        }
    }
    #[test]
    fn fixed_1080p_holds_through_full_screen_and_resizing_until_follow_resumes() {
        use ViewerTransport::{Fixed1080p, Follow};
        let mut sent = None;
        // Follow: a 1600×900 window at 100 %.
        assert_eq!(
            next(&mut sent, stage(1600., 900., Follow), 1.0),
            Some(ViewerSize {
                width: 1600,
                height: 900,
                scale: 1.0
            })
        );
        // Lock 1080p: one request, independent of the window.
        assert_eq!(next(&mut sent, stage(1600., 900., Fixed1080p), 1.0), Some(FIXED_1080P));
        // Full screen on a 2560×1440 monitor at 150 % (1706.67×960 CSS), then
        // dragging the window smaller: nothing new is requested.
        assert_eq!(next(&mut sent, stage(1706.67, 916., Fixed1080p), 1.5), None);
        assert_eq!(next(&mut sent, stage(800., 450., Fixed1080p), 1.25), None);
        // Back to follow in the same session: the current window size again.
        assert_eq!(
            next(&mut sent, stage(800., 450., Follow), 1.25),
            Some(ViewerSize {
                width: 1000,
                height: 563,
                scale: 1.25
            })
        );
        // Locking again in the same session requests 1080p once more.
        assert_eq!(next(&mut sent, stage(800., 450., Fixed1080p), 1.25), Some(FIXED_1080P));
    }
    #[test]
    fn letterboxed_fixed_1080p_picture_maps_to_physical_pixels_in_full_screen() {
        // Full screen on 2560×1600 at 150 %: the page measured a 1706.67×960 CSS
        // picture with 31.33 CSS px bars above and below, under a 44 px toolbar.
        let css = (2560. / 1.5, 1600. / 1.5);
        let stage_height = css.1 - 44.;
        let picture = ContentBounds {
            rect: WindowRect {
                x: 0.,
                y: (stage_height - 960.) / 2.,
                width: css.0,
                height: 960.,
            },
            viewport_width: css.0,
            viewport_height: css.1,
            stage_width: css.0,
            stage_height,
            transport: ViewerTransport::Fixed1080p,
            ..bounds()
        };
        let rect = screen_rect(picture, (0., 0.), (2560., 1600.)).unwrap();
        assert!((rect.x - 0.).abs() < 1e-6 && (rect.width - 2560.).abs() < 1e-6);
        assert!((rect.y - 47.).abs() < 1e-6 && (rect.height - 1440.).abs() < 1e-6);
        // The stream is still requested at 1080p in full screen.
        assert_eq!(requested_size(picture, 1.5), Some(FIXED_1080P));
    }
    #[test]
    fn fixed_1080p_is_a_1080p_extended_display_and_stream_on_the_source() {
        use oink_foundation::window_share::{encode_size, screen_points};
        let points = screen_points(FIXED_1080P);
        assert_eq!(points, (1920, 1080));
        assert_eq!(encode_size(points, Some(FIXED_1080P)), (1920, 1080));
    }
    #[test]
    fn transport_defaults_to_follow_for_older_pages_and_rejects_unknown_modes() {
        let json = serde_json::json!({
            "rect": { "x": 0.0, "y": 0.0, "width": 640.0, "height": 360.0 },
            "viewport_width": 640.0, "viewport_height": 404.0, "geometry_revision": 1,
            "media_ready": true, "stage_width": 640.0, "stage_height": 360.0
        });
        let parsed: ContentBounds = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(parsed.transport, ViewerTransport::Follow);
        let mut fixed = json.clone();
        fixed["transport"] = "fixed_1080p".into();
        assert_eq!(
            serde_json::from_value::<ContentBounds>(fixed).unwrap().transport,
            ViewerTransport::Fixed1080p
        );
        let mut unknown = json;
        unknown["transport"] = "fixed_4k".into();
        assert!(serde_json::from_value::<ContentBounds>(unknown).is_err());
    }
    #[test]
    fn presented_rate_is_measured_frames_over_the_window_and_rejects_impossible_values() {
        let rate = |window_ms, presented_frames| PresentedRate {
            window_ms,
            presented_frames,
            dropped_frames: 0,
            width: 1920,
            height: 1080,
        };
        assert!(rate(10_000., 600).valid());
        assert_eq!(rate(10_000., 600).fps(), 60.0);
        assert_eq!(rate(10_000., 0).fps(), 0.0);
        assert!(!rate(10_000., 10_001).valid());
        assert!(!rate(f64::NAN, 1).valid());
        assert!(!rate(50., 1).valid());
        assert!(
            serde_json::from_value::<PresentedRate>(serde_json::json!({
                "window_ms": 10000.0, "presented_frames": 600, "dropped_frames": 0,
                "width": 1920, "height": 1080, "content": "x"
            }))
            .is_err()
        );
    }
    #[test]
    fn stage_size_reports_physical_pixels_and_scale_within_the_viewport() {
        assert_eq!(
            stage_size(bounds(), 1.5),
            Some(ViewerSize {
                width: 960,
                height: 654,
                scale: 1.5
            })
        );
        let mut value = bounds();
        value.stage_width = 700.;
        assert_eq!(stage_size(value, 1.0), None);
        value.stage_width = f64::NAN;
        assert_eq!(stage_size(value, 1.0), None);
    }
    #[test]
    fn dpi_and_negative_monitor_origin_apply_to_content_only() {
        assert_eq!(
            screen_rect(bounds(), (-1920., 100.), (1280., 960.)),
            Some(WindowRect {
                x: -1880.,
                y: 200.,
                width: 1200.,
                height: 800.
            })
        );
    }
    #[test]
    fn client_cannot_publish_content_outside_its_native_viewport() {
        let mut value = bounds();
        value.rect.x = -1.;
        assert!(!valid_bounds(value));
        value = bounds();
        value.rect.width = 700.;
        assert!(!valid_bounds(value));
        value = bounds();
        value.viewport_width = f64::NAN;
        assert!(!valid_bounds(value));
    }
    #[test]
    fn viewer_cannot_invoke_general_device_or_shell_commands() {
        assert!(allows_command("viewer_answer"));
        assert!(allows_command("viewer_bounds"));
        assert!(allows_command("viewer_fullscreen"));
        assert!(allows_command("viewer_stats"));
        assert!(!allows_command("api_call"));
        assert!(!allows_command("shell_quit"));
        assert!(!allows_command("shell_uninstall"));
        assert!(!allows_command("shell_open_url"));
    }
}
