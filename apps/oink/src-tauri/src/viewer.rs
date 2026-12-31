//! A native viewer owns exactly one remote session and a narrow IPC surface.
pub(crate) mod held;
#[cfg(target_os = "macos")]
pub(crate) mod macos;

use crate::native_viewer::{self, NativeViewer, Subscription, WindowGroup};
use oink_agent::api::{AgentApi, ApiError, PermissionKind};
use oink_foundation::window_share::{
    MAX_INDEPENDENT_WINDOWS, ViewerSize, WindowDirection, WindowRect, WindowSession, WindowState, WindowSurface,
    independent_group, independent_slot,
};
use oink_video::receiver::LocalNetworkBlocked;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, EventTarget, Manager, WebviewWindow};

#[derive(Default)]
pub(crate) struct Viewers {
    /// The `WindowSession::viewer_key` that a process beside the interface shows,
    /// see `viewer_process`.
    only: Option<String>,
    next: AtomicU64,
    entries: Mutex<HashMap<String, Entry>>,
    retired: Mutex<VecDeque<(oink_foundation::DeviceId, String)>>,
    /// Stop requests on their way to the backend. Such a process ends after them.
    stopping: AtomicUsize,
    /// The icon of the first window's application. It stays when that window goes.
    #[cfg(target_os = "macos")]
    icon: std::sync::OnceLock<Arc<str>>,
}
impl Viewers {
    pub(crate) fn new(only: Option<String>) -> Self {
        Self {
            only,
            ..Self::default()
        }
    }
}

struct Entry {
    session: WindowSession,
    // A pending sibling already owns the connection, even if the first
    // viewer closes before that sibling's WebView finishes loading.
    group: Option<Arc<WindowGroup>>,
    // Placement is independent of the slot within a media connection.
    placement: Option<usize>,
    activity: WindowActivity,
    idle_timer: Option<(Instant, tokio::sync::oneshot::Sender<()>)>,
    waiting_visible: Option<bool>,
    #[cfg(windows)]
    cloaked: bool,
    /// Whether no other window lies over this one, as last sampled.
    #[cfg(windows)]
    in_front: bool,
    generation: u32,
    bounds: Option<ContentBounds>,
    last_rect: Option<WindowRect>,
    closing: bool,
    surface_sequence: u64,
    sending: Arc<Mutex<()>>,
    /// The picture-area size last reported to the source's extended display.
    sent_size: Option<ViewerSize>,
    /// Reported by the monitor hosting the viewer, independent of the picture size.
    refresh_hz: u32,
    #[cfg(windows)]
    display_watch: Option<tokio::sync::oneshot::Sender<()>>,
    /// Minimize/restore can leave a WebView suspended, without a DOM notification.
    #[cfg(windows)]
    reported_visible: Option<bool>,
    /// Receives and presents the stream natively instead of the page.
    native: Option<NativeViewer>,
    /// A native start is in flight; a second attach must not start another.
    native_starting: bool,
    /// Whether the page's layout was last seen behind its window, and whether
    /// the surface last accepted input. Each change is logged once.
    page_behind: bool,
    input_ready: bool,
    /// Whether the window was last seen in full screen, and whether the person
    /// saw the picture on the whole monitor then. Logged in the same way.
    covers: (bool, bool),
    /// Dropping the sender stops edge detection on exit or window destruction.
    toolbar_watch: Option<tokio::sync::oneshot::Sender<()>>,
    /// Whether the pointer is on something that lies over the window, as last
    /// sampled. The sampling goes on while the window has the focus.
    covered: bool,
    cover_watch: Option<tokio::sync::oneshot::Sender<()>>,
    #[cfg(target_os = "macos")]
    away: Option<Away>,
    /// When full screen, or the way out of it, was asked for last.
    #[cfg(target_os = "macos")]
    asked: Option<Instant>,
}

impl Entry {
    fn live(&self) -> bool {
        !self.closing && matches!(self.session.state, WindowState::Connecting | WindowState::Ready)
    }

    /// Whether the window hangs on the pointer. A session that ends meanwhile
    /// keeps its `held`, and no release follows.
    fn held(&self) -> bool {
        self.session.held.is_some() && self.live()
    }
}

/// Where a Mac's viewer is that has left full screen for a while, because it was
/// minimized or goes to another monitor.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Away {
    /// On its way out of full screen, to be put away then.
    Leaving,
    /// On its way out of full screen, to go to another monitor then.
    Moving,
    /// Put away. macOS reports this, and later the return. It reports neither
    /// for a window that Stage Manager moves to the side of the screen.
    Gone {
        reported: bool,
    },
    Returning,
}

/// What happens to a viewer.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Report {
    Entered,
    Exited,
    /// macOS has refused one of the two. This is what the window still is.
    Still {
        full_screen: bool,
    },
    PutAway,
    /// macOS says that the viewer is minimized or hidden, and that it is back.
    Stowed,
    Back,
    /// The window has the keyboard.
    Key,
    /// The person has called it to a monitor.
    Called,
}

/// What follows from that.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Next {
    PutAway,
    /// Out of full screen, which it has only just reached.
    Leave,
    /// To the other monitor, and into full screen there.
    Move,
    FullScreen,
    TellPage(bool),
}

#[cfg(any(target_os = "macos", test))]
fn after(away: &mut Option<Away>, report: Report) -> Option<Next> {
    let (state, next) = match (*away, report) {
        // Minimized on the way into full screen. The way out follows.
        (Some(Away::Leaving), Report::Entered) => (*away, Some(Next::TellPage(true))),
        (Some(Away::Moving), Report::Entered) => (*away, Some(Next::Leave)),
        (_, Report::Entered) => (None, Some(Next::TellPage(true))),
        // The page keeps its full-screen layout, and with it the size that it
        // asks for when the window is back.
        (Some(Away::Leaving), Report::Exited) => (*away, Some(Next::PutAway)),
        (Some(Away::Moving), Report::Exited | Report::Still { full_screen: false }) => {
            (Some(Away::Returning), Some(Next::Move))
        }
        (_, Report::Exited) => (None, Some(Next::TellPage(false))),
        // A window that was put away meanwhile gets full screen once it is back.
        (Some(Away::Gone { .. }), Report::Still { .. }) => (*away, None),
        (_, Report::Still { full_screen }) => (None, Some(Next::TellPage(full_screen))),
        (Some(Away::Leaving), Report::PutAway) => (Some(Away::Gone { reported: false }), None),
        // The keyboard may come to it once more before macOS says so.
        (Some(Away::Gone { .. } | Away::Returning), Report::Stowed) => (Some(Away::Gone { reported: true }), None),
        // A window may get the keyboard before it is out of the Dock, and macOS
        // may refuse full screen until it is. That return has its own report.
        (Some(Away::Gone { .. }), Report::Back)
        | (Some(Away::Gone { reported: false }), Report::Key | Report::Called) => {
            (Some(Away::Returning), Some(Next::FullScreen))
        }
        _ => (*away, None),
    };
    *away = state;
    next
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContentBounds {
    rect: WindowRect,
    viewport_width: f64,
    viewport_height: f64,
    geometry_revision: u64,
    media_ready: bool,
    /// A click on the paused-window control, never a sticky layout property.
    #[serde(default)]
    resume: bool,
    /// The video stage (the whole picture area) in CSS pixels.
    stage_width: f64,
    stage_height: f64,
    #[serde(default)]
    stage_x: f64,
    #[serde(default)]
    stage_y: f64,
    /// Full-screen controls overlaying the stage, in CSS pixels.
    #[serde(default)]
    overlay_height: f64,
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
    refresh_hz: 0,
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
    /// Present when this window shows the stream natively and has answered the
    /// offer itself: the page must not open its own receiver.
    native: Option<native_viewer::Status>,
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

/// Whether this process shows what comes from another computer, and is not the interface.
pub(crate) fn own_process(app: &AppHandle) -> bool {
    app.state::<Viewers>().only.is_some()
}

/// Whether that is an extended display, and not the windows of an application.
#[cfg(target_os = "macos")]
pub(crate) fn display_process(app: &AppHandle) -> bool {
    let only = &app.state::<Viewers>().only;
    only.as_deref()
        .is_some_and(oink_foundation::window_share::valid_session_id)
}

/// Whether a session goes on here, or the backend still has to hear of its end.
#[cfg(target_os = "macos")]
pub(crate) fn busy(app: &AppHandle) -> bool {
    let registry = app.state::<Viewers>();
    let entries = registry.entries.lock().unwrap();
    registry.stopping.load(Ordering::Relaxed) > 0 || entries.values().any(Entry::live)
}

/// Whether only ended sessions are left here when `next` arrives and gets an
/// icon in the Dock that would stand beside this one.
#[cfg(target_os = "macos")]
pub(crate) fn replaced_by(app: &AppHandle, next: &WindowSession) -> bool {
    let arrives =
        next.direction == WindowDirection::Viewer && next.state == WindowState::Connecting && next.offer_sdp.is_some();
    let registry = app.state::<Viewers>();
    arrives
        && !busy(app)
        && registry
            .entries
            .lock()
            .unwrap()
            .values()
            .any(|entry| succeeds(next, &entry.session))
}

/// The next display takes the place of an ended one, and so does a window of the
/// same application.
#[cfg(any(target_os = "macos", test))]
fn succeeds(next: &WindowSession, ended: &WindowSession) -> bool {
    let same_application = next.peer == ended.peer && next.source_window.app_name == ended.source_window.app_name;
    next.display == ended.display && (next.display || same_application)
}

/// The id of the taskbar button. The windows of one application share it.
#[cfg(any(windows, test))]
fn button_id(product: &str, session: &WindowSession) -> String {
    if session.display {
        format!("{product}.display")
    } else {
        format!("{product}.window.{}.{}", session.peer, session.source_window.pid)
    }
}

/// Before a new window is shown. Without its own button a viewer stays under Meldow's.
#[cfg(windows)]
pub(crate) fn own_button(app: &AppHandle, window: &WebviewWindow) {
    let registry = app.state::<Viewers>();
    let entries = registry.entries.lock().unwrap();
    let id = entries
        .get(window.label())
        .map(|entry| button_id(&app.config().identifier, &entry.session));
    drop(entries);
    if let (Some(id), Some(parent)) = (id, native_parent(window))
        && let Err(error) = crate::taskbar_windows::own_button(windows::Win32::Foundation::HWND(parent as _), &id)
    {
        tracing::warn!(%error, "the window has no button of its own in the taskbar");
    }
}

/// Meldow's icon stands for an application until its own has arrived.
#[cfg(windows)]
pub(crate) fn picture(app: &AppHandle, label: &str) -> crate::icon_render::Picture {
    use crate::icon_render::Picture;
    let registry = app.state::<Viewers>();
    let entries = registry.entries.lock().unwrap();
    match entries.get(label).map(|entry| &entry.session) {
        Some(session) if session.display => Picture::ExtendedDisplay,
        Some(session) => session.icon.clone().map_or(Picture::Meldow, Picture::Application),
        None => Picture::Meldow,
    }
}

/// What the Dock shows for this process, by the same rule.
#[cfg(target_os = "macos")]
pub(crate) fn dock_picture(app: &AppHandle) -> crate::icon_render::Picture {
    use crate::icon_render::Picture;
    if display_process(app) {
        return Picture::ExtendedDisplay;
    }
    let icon = app.state::<Viewers>().icon.get().cloned();
    icon.map_or(Picture::Meldow, Picture::Application)
}

pub(crate) fn allows_command(command: &str) -> bool {
    matches!(
        command,
        "viewer_attach"
            | "viewer_answer"
            | "viewer_bounds"
            | "viewer_stop"
            | "viewer_fullscreen"
            | "viewer_minimize"
            | "viewer_stats"
            | "viewer_network_settings"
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

/// The window is gone, or could not be made. The backend hears of it.
pub(crate) fn remove(app: &AppHandle, label: &str) {
    let registry = app.state::<Viewers>();
    let mut entries = registry.entries.lock().unwrap();
    let Some(mut entry) = entries.remove(label) else {
        return;
    };
    registry.stopping.fetch_add(1, Ordering::Relaxed);
    drop(entries);
    if let Some(native) = entry.native.take() {
        native.close();
    }
    // A queued Ready/Geometry event must not reopen a window the user
    // already closed while its backend stop is still in flight.
    let mut retired = registry.retired.lock().unwrap();
    retired.push_back((entry.session.peer, entry.session.id.clone()));
    if retired.len() > 128 {
        retired.pop_front();
    }
    drop(retired);
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _serial = entry.sending.lock().unwrap();
        if let Ok(api) = api(&app) {
            let _ = api.window_share_stop(entry.session.id);
        }
        app.state::<Viewers>().stopping.fetch_sub(1, Ordering::Relaxed);
        #[cfg(target_os = "macos")]
        crate::viewer_process::leave(&app);
    });
}

/// Where the first window goes. The processes of a Mac do not know each other's
/// windows, so the random id of the connection keeps them apart.
fn first_position(session: &WindowSession) -> usize {
    if cfg!(windows) {
        return 0;
    }
    let digit = session.viewer_key().chars().last();
    digit.and_then(|digit| digit.to_digit(16)).unwrap_or_default() as usize
}

/// Reserve a place even while a new viewer's WebView is still loading.
/// Existing windows never move when another one closes.
fn vacant_position(first: usize, used: impl Iterator<Item = usize>) -> usize {
    let used: Vec<_> = used.collect();
    (first..first + MAX_INDEPENDENT_WINDOWS)
        .map(|position| position % MAX_INDEPENDENT_WINDOWS)
        .find(|position| !used.contains(position))
        .unwrap_or_default()
}

pub(crate) fn placement_index(app: &AppHandle, label: &str) -> Option<usize> {
    app.state::<Viewers>().entries.lock().unwrap().get(label)?.placement
}

fn group_id(session: &WindowSession) -> Option<&str> {
    if session.display {
        None
    } else {
        independent_group(&session.id)
    }
}

fn shares_receiver(a: &WindowSession, b: &WindowSession) -> bool {
    a.peer == b.peer && group_id(a).is_some_and(|group| Some(group) == group_id(b))
}

fn awaiting_offer(session: &WindowSession) -> bool {
    session.state == WindowState::Connecting && session.offer_sdp.is_none() && group_id(session).is_none()
}

/// On a Mac the interface shows none of this. An extended display has a process
/// of its own, and so do the windows of an application, each with an icon in the
/// Dock.
fn shown_here(only: Option<&str>, session: &WindowSession) -> bool {
    match only {
        Some(key) => session.viewer_key() == key,
        None => cfg!(windows),
    }
}

/// Whether the source's window has just been minimized. One that hangs on the
/// pointer here stays in the person's hand and follows after the release.
fn goes_away(before: &WindowSession, now: &WindowSession) -> bool {
    let away = |session: &WindowSession| session.minimized && session.held.is_none();
    away(now) && !away(before)
}

pub(crate) fn update(app: &AppHandle, value: &WindowSession) {
    if value.direction != WindowDirection::Viewer
        || !oink_foundation::window_share::valid_session_id(&value.id)
        || !shown_here(app.state::<Viewers>().only.as_deref(), value)
    {
        return;
    }
    // The requesting display waits for the source's offer. A connecting
    // placeholder has no media and must not open a blank native viewer.
    if awaiting_offer(value) {
        return;
    }
    let (label, create, native_geometry, rename, leaves, moves) = {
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
            let rename = entry.group.is_some() && entry.session.source_window.title != value.source_window.title;
            let leaves = goes_away(&entry.session, value);
            let moves = value.show_in.filter(|_| value.show_in != entry.session.show_in);
            entry.session = value.clone();
            let ended = matches!(value.state, WindowState::Closed | WindowState::Failed);
            if ended {
                if let Some(native) = entry.native.take() {
                    native.close();
                }
                entry.group = None;
                entry.placement = None;
                entry.idle_timer = None;
                entry.activity = WindowActivity::default();
            }
            (
                label.clone(),
                false,
                entry.native.as_ref().map(NativeViewer::geometry),
                rename,
                leaves,
                moves,
            )
        } else {
            if matches!(value.state, WindowState::Closed | WindowState::Failed) {
                return;
            }
            let label = format!("viewer-{}", registry.next.fetch_add(1, Ordering::Relaxed) + 1);
            let group = group_id(value).map(|_| {
                entries
                    .values()
                    .filter(|other| shares_receiver(value, &other.session))
                    .find_map(|other| other.group.clone())
                    .unwrap_or_default()
            });
            let placement = group.as_ref().map(|_| {
                let used = entries.values().filter(|e| !e.closing).filter_map(|e| e.placement);
                vacant_position(first_position(value), used)
            });
            entries.insert(
                label.clone(),
                Entry {
                    session: value.clone(),
                    group,
                    placement,
                    activity: WindowActivity::default(),
                    idle_timer: None,
                    waiting_visible: None,
                    #[cfg(windows)]
                    cloaked: false,
                    #[cfg(windows)]
                    in_front: false,
                    generation: 0,
                    bounds: None,
                    last_rect: None,
                    closing: false,
                    surface_sequence: 0,
                    sending: Arc::new(Mutex::new(())),
                    sent_size: None,
                    refresh_hz: 0,
                    #[cfg(windows)]
                    display_watch: None,
                    #[cfg(windows)]
                    reported_visible: None,
                    native: None,
                    native_starting: false,
                    page_behind: false,
                    input_ready: false,
                    covers: (false, false),
                    toolbar_watch: None,
                    covered: false,
                    cover_watch: None,
                    #[cfg(target_os = "macos")]
                    away: None,
                    #[cfg(target_os = "macos")]
                    asked: None,
                },
            );
            (label, true, None, false, false, None)
        }
    };
    // The backend named the process after the application of its first window.
    #[cfg(target_os = "macos")]
    if label == "viewer-1"
        && let Some(icon) = &value.icon
    {
        let _ = app.state::<Viewers>().icon.set(icon.clone());
    }
    // Outside the registry's lock: a changed status refreshes the surface.
    if let Some(native) = native_geometry {
        native.changed(value.geometry);
    }
    if create {
        crate::shell::open_viewer(app, label.clone());
    }
    let _ = app.emit_to(EventTarget::webview_window(label.clone()), "viewer-session", value);
    let title = rename.then(|| crate::shell::viewer_title(&value.source_window.title, &value.source_window.app_name));
    crate::app::on_main(app, move |app| {
        if leaves && let Some(window) = app.get_webview_window(&label) {
            minimize(app, &window);
        }
        if let Some(wish) = moves
            && let Some(window) = app.get_webview_window(&label)
        {
            #[cfg(target_os = "macos")]
            macos::show_on(app, &window, wish.area);
            #[cfg(windows)]
            if let Err(error) = show_on(&window, wish) {
                tracing::warn!(%error, "could not move the extended display to its monitor");
            }
        }
        if let Some(title) = title
            && let Some(window) = app.get_webview_window(&label)
        {
            let _ = window.set_title(&title);
        }
        // The icon of an application arrives after its window.
        #[cfg(target_os = "macos")]
        crate::app_icon::dock(app, false);
        #[cfg(windows)]
        if let Some(window) = app.get_webview_window(&label) {
            crate::app_icon::prepare_window(app, &window);
        }
        refresh_surface(app, &label);
    });
}

#[tauri::command]
pub(crate) async fn viewer_attach(
    app: AppHandle,
    window: WebviewWindow,
    generation: u32,
) -> Result<Attached, ApiError> {
    let current = session(&app, &window, generation)?;
    #[cfg(windows)]
    if (current.display || group_id(&current).is_some())
        && let Some(hwnd) = native_parent(&window)
    {
        watch_display(&app, window.label(), generation, hwnd, !current.display);
    }
    let api = api(&app)?;
    let language = tauri::async_runtime::spawn_blocking(move || api.ui_preferences().map(|p| p.ui_language))
        .await
        .map_err(|e| ApiError::Internal { message: e.to_string() })??;
    // The page can have something to say before this command returns.
    let _ = app.emit_to(EventTarget::webview_window(window.label()), "viewer-language", language);
    // The source supplies its device name and a fixed English display label.
    // Use the viewer's chosen language without changing shared window titles.
    if current.display
        && let Err(error) = window.set_title(&crate::shell::extended_display_title(
            &current.source_window.app_name,
            language,
        ))
    {
        tracing::warn!(%error, "could not localize extended display title");
    }
    let mut native = attach_native(&app, &window).await;
    let current = if group_id(&current).is_some() {
        // The source may already have returned this window during startup.
        // Never give a four-track offer to the page's single-track receiver.
        let latest = session(&app, &window, generation)?;
        native.get_or_insert_with(|| {
            if matches!(latest.state, WindowState::Closed | WindowState::Failed) {
                native_viewer::Status::default()
            } else {
                native_viewer::Status::failed(WINDOW_PRESENTATION_UNAVAILABLE)
            }
        });
        latest
    } else {
        current
    };
    // The previous page may have been evicted while the window was asleep.
    // Listeners on a reloaded viewer are installed before it calls attach.
    let paused = app
        .state::<Viewers>()
        .entries
        .lock()
        .unwrap()
        .get(window.label())
        .is_some_and(|entry| entry.activity.paused);
    if paused {
        let _ = app.emit_to(
            EventTarget::webview_window(window.label()),
            "viewer-paused",
            &current.id,
        );
    }
    Ok(Attached {
        session: current,
        language,
        native,
    })
}

#[cfg(windows)]
fn native_parent(window: &WebviewWindow) -> Option<isize> {
    window.hwnd().ok().map(|hwnd| hwnd.0 as isize)
}
#[cfg(target_os = "macos")]
fn native_parent(window: &WebviewWindow) -> Option<isize> {
    window.ns_window().ok().map(|parent| parent as isize)
}

/// EnumDisplaySettings uses 0/1 for a driver default. Leave the rate
/// unspecified in that case and cap faster panels at the wire limit.
fn monitor_hz(frequency: u32) -> u32 {
    if frequency < 30 {
        0
    } else {
        frequency.min(oink_foundation::window_share::MAX_VIDEO_FPS)
    }
}

#[cfg(windows)]
fn display_hz(hwnd: isize) -> Option<u32> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{
        DEVMODEW, DM_DISPLAYFREQUENCY, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW,
        MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow,
    };
    use windows::core::PCWSTR;
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: read-only queries. Both output structs have their required
    // sizes and live throughout the calls. The device name is owned by info.
    unsafe {
        let monitor = MonitorFromWindow(HWND(hwnd as _), MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(monitor, std::ptr::from_mut(&mut info).cast()).as_bool()
            || !EnumDisplaySettingsW(PCWSTR(info.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode).as_bool()
        {
            return None;
        }
    }
    Some(if mode.dmFields.contains(DM_DISPLAYFREQUENCY) {
        monitor_hz(mode.dmDisplayFrequency)
    } else {
        0
    })
}

#[cfg(windows)]
fn desktop_cloaked(hwnd: windows::Win32::Foundation::HWND) -> bool {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    let mut cloaked = 0u32;
    // SAFETY: this only queries the given window and writes one DWORD.
    // If the compositor is unavailable retain normal Win32 visibility.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
    }
}

/// Whether the person sees this window and nothing over it, asked at its
/// centre and at four points around it.
#[cfg(windows)]
fn in_front(hwnd: windows::Win32::Foundation::HWND) -> bool {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let mut area = RECT::default();
    // SAFETY: a read-only query with a local buffer. It fails for a window that
    // is gone.
    if unsafe { GetWindowRect(hwnd, &mut area) }.is_err() {
        return false;
    }
    [(2, 2), (1, 1), (3, 1), (1, 3), (3, 3)].into_iter().all(|(x, y)| {
        let point = POINT {
            x: area.left + (area.right - area.left) * x / 4,
            y: area.top + (area.bottom - area.top) * y / 4,
        };
        on_top(hwnd, point)
    })
}

/// The disabled picture window and click-through overlays of other programs do
/// not count as something above. Nor does the invisible window that hides this
/// computer's pointer in the middle of a monitor for as long as the pointer is
/// on another computer.
#[cfg(windows)]
fn on_top(hwnd: windows::Win32::Foundation::HWND, point: windows::Win32::Foundation::POINT) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetClassNameW, WindowFromPoint};
    let mut class = [0; 32];
    // SAFETY: read-only queries with a local buffer. A window destroyed between
    // them only fails them.
    unsafe {
        let top = GetAncestor(WindowFromPoint(point), GA_ROOT);
        let length = GetClassNameW(top, &mut class).max(0) as usize;
        top == hwnd || class[..length].iter().copied().eq("MeldowCursorCover".encode_utf16())
    }
}

/// Whether a click would go to something that lies over the window.
#[cfg(windows)]
fn covered(window: &WebviewWindow) -> bool {
    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect};
    let Some(hwnd) = native_parent(window).map(|parent| HWND(parent as _)) else {
        return false;
    };
    let mut point = POINT::default();
    let mut area = RECT::default();
    // SAFETY: read-only queries with local buffers for a live window.
    let known = unsafe { GetCursorPos(&mut point).is_ok() && GetWindowRect(hwnd, &mut area).is_ok() };
    known
        && (area.left..area.right).contains(&point.x)
        && (area.top..area.bottom).contains(&point.y)
        && !on_top(hwnd, point)
}

/// No event tells a window that the pointer has gone onto the Dock, the taskbar
/// or a notification above it. The router has to know before the click.
fn watch_cover(app: &AppHandle, label: &str) -> tokio::sync::oneshot::Sender<()> {
    #[cfg(target_os = "macos")]
    use macos::covered;
    let (stop, mut stopped) = tokio::sync::oneshot::channel();
    let app = app.clone();
    let label = label.to_owned();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stopped => return,
                _ = tokio::time::sleep(Duration::from_millis(90)) => {}
            }
            let label = label.clone();
            crate::app::on_main(&app, move |app| {
                let covered = app.get_webview_window(&label).is_some_and(|window| covered(&window));
                let changed = app
                    .state::<Viewers>()
                    .entries
                    .lock()
                    .unwrap()
                    .get_mut(&label)
                    .is_some_and(|entry| std::mem::replace(&mut entry.covered, covered) != covered);
                if changed {
                    refresh_surface(app, &label);
                }
            });
        }
    });
    stop
}

/// Moving between equally sized displays and changing refresh in Windows
/// need not cause a resize or DPI event, and another window in front never
/// does. Sample outside the UI and media threads, including when the page has
/// taken over playback.
#[cfg(windows)]
fn watch_display(app: &AppHandle, label: &str, generation: u32, hwnd: isize, independent: bool) {
    let (stop, mut stopped) = tokio::sync::oneshot::channel();
    {
        let registry = app.state::<Viewers>();
        let mut entries = registry.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(label).filter(|entry| entry.generation == generation) else {
            return;
        };
        entry.display_watch = Some(stop);
    }
    let app = app.clone();
    let label = label.to_owned();
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = &mut stopped => return,
                _ = interval.tick() => {}
            }
            let sample = tauri::async_runtime::spawn_blocking(move || {
                use windows::Win32::{
                    Foundation::HWND,
                    UI::WindowsAndMessaging::{IsIconic, IsWindowVisible},
                };
                let handle = HWND(hwnd as _);
                // SAFETY: Both queries only inspect window state and tolerate
                // a window being destroyed between samples.
                let visible = unsafe { IsWindowVisible(handle).as_bool() && !IsIconic(handle).as_bool() };
                // Virtual desktop switches cloak a window without minimizing it.
                let cloaked = desktop_cloaked(handle);
                (
                    display_hz(hwnd),
                    visible,
                    independent && cloaked,
                    visible && !cloaked && in_front(handle),
                )
            })
            .await;
            {
                let registry = app.state::<Viewers>();
                let mut entries = registry.entries.lock().unwrap();
                let Some(entry) = entries.get_mut(&label).filter(|entry| {
                    entry.generation == generation
                        && !entry.closing
                        && matches!(entry.session.state, WindowState::Connecting | WindowState::Ready)
                }) else {
                    return;
                };
                let Ok((hz, visible, cloaked, in_front)) = sample else {
                    continue;
                };
                let desktop_changed = std::mem::replace(&mut entry.cloaked, cloaked) != cloaked;
                let front_changed = std::mem::replace(&mut entry.in_front, in_front) != in_front;
                let visible = visible && !cloaked && !entry.activity.paused;
                // Native events normally report the change immediately. If an
                // update raced the Ready event, retry until the agent accepts it.
                if let Some(hz) = hz
                    && hz != entry.refresh_hz
                {
                    entry.refresh_hz = hz;
                    tracing::info!(view = %label, refresh_hz = hz, "viewer monitor refresh changed");
                } else if !front_changed
                    && (entry.group.is_none() || (!desktop_changed && entry.reported_visible == Some(visible)))
                {
                    continue;
                }
            }
            let current = label.clone();
            crate::app::on_main(&app, move |app| refresh_surface(app, &current));
        }
    });
}

/// How long a second attach waits for a native start that is already in flight.
const NATIVE_START_PATIENCE: std::time::Duration = std::time::Duration::from_secs(20);

/// What the page is told when macOS keeps this program from the local network.
const LOCAL_NETWORK_REQUIRED: &str = "local_network_permission_required";
const WINDOW_PRESENTATION_UNAVAILABLE: &str = "window_presentation_unavailable";

/// Starts native presentation for a session that is still waiting for its
/// answer, or reports the one already running. `None` leaves the stream to
/// the page; nothing has been answered natively in that case.
async fn attach_native(app: &AppHandle, window: &WebviewWindow) -> Option<native_viewer::Status> {
    let label = window.label().to_owned();
    let waiting_since = std::time::Instant::now();
    let (session, subscription) = loop {
        {
            let registry = app.state::<Viewers>();
            let mut entries = registry.entries.lock().unwrap();
            let entry = entries.get_mut(&label)?;
            if let Some(native) = &entry.native {
                return Some(native.status());
            }
            if !entry.native_starting {
                if entry.closing
                    || !native_viewer::allowed(entry.group.is_some())
                    || matches!(entry.session.state, WindowState::Closed | WindowState::Failed)
                {
                    return None;
                }
                let subscription = if let Some(group) = &entry.group {
                    Some(Subscription {
                        group: Arc::clone(group),
                        slot: independent_slot(&entry.session.id)?,
                    })
                } else {
                    if !entry.session.display
                        || entry.session.state != WindowState::Connecting
                        || entry.session.offer_sdp.is_none()
                    {
                        return None;
                    }
                    None
                };
                entry.native_starting = true;
                break (entry.session.clone(), subscription);
            }
        }
        // A reloaded page attached while the first start is in flight: its
        // outcome is this attach's too. `viewer_answer` refuses meanwhile.
        if waiting_since.elapsed() >= NATIVE_START_PATIENCE {
            return None;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    };
    let started = start_native(app, window, &label, &session, subscription).await;
    let (status, installed) = {
        let registry = app.state::<Viewers>();
        let mut entries = registry.entries.lock().unwrap();
        let entry = entries.get_mut(&label);
        match (started, entry) {
            (Ok(native), Some(entry))
                if !entry.closing && !matches!(entry.session.state, WindowState::Closed | WindowState::Failed) =>
            {
                entry.native_starting = false;
                let follow = (native.geometry(), entry.session.geometry);
                let status = native.status();
                entry.native = Some(native);
                (Some(status), Some(follow))
            }
            (Ok(native), entry) => {
                // The window or its session ended while the pipeline started.
                if let Some(entry) = entry {
                    entry.native_starting = false;
                }
                native.close();
                (Some(native_viewer::Status::default()), None)
            }
            (Err(error), entry) => {
                let latest = entry.map_or(&session, |entry| {
                    entry.native_starting = false;
                    &entry.session
                });
                (not_started(&label, latest, &error), None)
            }
        }
    };
    if let Some((native, geometry)) = installed {
        // The session may have moved on while the pipeline started, and the
        // page may have published its picture area before there was a picture.
        native.changed(geometry);
        crate::app::on_main(app, move |app| refresh_surface(app, &label));
    }
    status
}

/// What the page is told when native presentation did not start. `None` leaves
/// the stream to the page.
fn not_started(label: &str, session: &WindowSession, error: &anyhow::Error) -> Option<native_viewer::Status> {
    if matches!(session.state, WindowState::Closed | WindowState::Failed) {
        // It ended while the pipeline started, and the page learns that from the session.
        Some(native_viewer::Status::default())
    } else if error.downcast_ref::<LocalNetworkBlocked>().is_some() {
        // The page's receiver belongs to the same program and would be refused too.
        tracing::warn!(view = %label, "viewer needs local network access for this program");
        Some(native_viewer::Status::failed(LOCAL_NETWORK_REQUIRED))
    } else if group_id(session).is_some() {
        tracing::warn!(view = %label, error = %format!("{error:#}"),
            "independent window presentation could not start");
        Some(native_viewer::Status::failed(WINDOW_PRESENTATION_UNAVAILABLE))
    } else {
        tracing::info!(view = %label, error = %format!("{error:#}"),
            "extended display is shown by the page; native presentation did not start");
        None
    }
}

/// Creates the picture window and the pipeline, answers the offer natively
/// and delivers the answer. Any failure leaves the offer unanswered.
async fn start_native(
    app: &AppHandle,
    window: &WebviewWindow,
    label: &str,
    current: &WindowSession,
    subscription: Option<Subscription>,
) -> anyhow::Result<NativeViewer> {
    use anyhow::Context;
    let window = window.clone();
    let offer = current.offer_sdp.as_deref();
    // The picture window belongs to the viewer window's thread; everything
    // after it must run elsewhere so that thread keeps answering messages.
    let (created, picture) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let picture = native_parent(&window)
            .context("the viewer has no native window")
            .and_then(oink_present::Window::create);
        let _ = created.send(picture);
    })?;
    let picture = picture.await.context("the viewer window closed")??;
    let (native, answer) = NativeViewer::start(app, label, picture, current.geometry, offer, subscription).await?;
    let Some(answer) = answer else {
        // Subsequent slots use the first window's connection.
        return Ok(native);
    };
    let api = api(app).map_err(|error| anyhow::anyhow!("{error:?}"));
    let id = current.id.clone();
    let delivered = match api {
        Ok(api) => tauri::async_runtime::spawn_blocking(move || api.window_share_answer(id, answer))
            .await
            .map_err(anyhow::Error::from)
            .and_then(|result| result.map_err(|error| anyhow::anyhow!("{error:?}"))),
        Err(error) => Err(error),
    };
    if let Err(error) = delivered {
        native.close();
        return Err(error.context("the native answer could not be delivered"));
    }
    Ok(native)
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
    // One offer, one answer: a window that presents natively answers itself.
    if group_id(&current).is_some()
        || app
            .state::<Viewers>()
            .entries
            .lock()
            .unwrap()
            .get(window.label())
            .is_some_and(|entry| entry.native.is_some() || entry.native_starting)
    {
        return Err(invalid("this viewer answers natively"));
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
        if bounds.resume && entry.group.is_some() && !entry.closing {
            entry.activity.resume();
        }
        entry.bounds = Some(ContentBounds {
            resume: false,
            ..bounds
        });
    }
    let label = window.label().to_owned();
    crate::app::on_main(&app, move |app| refresh_surface(app, &label));
    Ok(())
}

/// Opens the list in System Settings where the person lets this Mac's Meldow
/// reach the local network.
#[tauri::command]
pub(crate) async fn viewer_network_settings(
    app: AppHandle,
    window: WebviewWindow,
    generation: u32,
) -> Result<(), ApiError> {
    session(&app, &window, generation)?;
    let api = api(&app)?;
    tauri::async_runtime::spawn_blocking(move || api.open_permission_settings(PermissionKind::LocalNetwork))
        .await
        .map_err(|e| ApiError::Internal { message: e.to_string() })?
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
pub(crate) async fn viewer_fullscreen(
    app: AppHandle,
    window: WebviewWindow,
    generation: u32,
    fullscreen: bool,
) -> Result<(), ApiError> {
    session(&app, &window, generation)?;
    let (done, result) = tokio::sync::oneshot::channel();
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let change = || {
            session(&handle, &window, generation)?;
            #[cfg(windows)]
            if let Err(error) = record_native_visibility(&window) {
                tracing::warn!(%error, "viewer visibility could not be recorded before full screen");
            }
            #[cfg(target_os = "macos")]
            macos::set_full_screen(&handle, &window, fullscreen);
            #[cfg(windows)]
            {
                window.set_fullscreen(fullscreen).map_err(|error| ApiError::Internal {
                    message: error.to_string(),
                })?;
                let watch = fullscreen.then(|| watch_toolbar(&window)).flatten();
                if let Some(entry) = handle
                    .state::<Viewers>()
                    .entries
                    .lock()
                    .unwrap()
                    .get_mut(window.label())
                {
                    entry.toolbar_watch = watch;
                }
            }
            refresh_surface(&handle, window.label());
            Ok(())
        };
        let _ = done.send(change());
    })
    .map_err(|error| ApiError::Internal {
        message: error.to_string(),
    })?;
    result.await.map_err(|_| invalid("the viewer window closed"))?
}

#[tauri::command]
pub(crate) async fn viewer_minimize(app: AppHandle, window: WebviewWindow, generation: u32) -> Result<(), ApiError> {
    session(&app, &window, generation)?;
    crate::app::on_main(&app, move |app| minimize(app, &window));
    Ok(())
}

/// Puts the window away. The session and the source's display stay as they are.
fn minimize(app: &AppHandle, window: &WebviewWindow) {
    #[cfg(target_os = "macos")]
    macos::minimize(app, window);
    #[cfg(windows)]
    if let Some(parent) = native_parent(window) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{SW_MINIMIZE, ShowWindow};
        // Tao hides a window that it believes hidden, see
        // `record_native_visibility`. What Windows has minimized itself
        // comes back as it was, in full screen as well.
        // SAFETY: the live window belongs to this thread.
        let _ = unsafe { ShowWindow(HWND(parent as _), SW_MINIMIZE) };
        refresh_surface(app, window.label());
    }
}

/// The person has chosen a monitor for the picture. A window in full screen, or a
/// maximized one, is the same there again. In between it is an ordinary window,
/// because the place that it returns to later has to be on that monitor too.
#[cfg(windows)]
fn show_on(window: &WebviewWindow, wish: oink_foundation::window_share::ShowIn) -> tauri::Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};
    // SAFETY: a query without arguments.
    let front = unsafe { GetForegroundWindow() };
    record_native_visibility(window)?;
    window.unminimize()?;
    let full_screen = window.is_fullscreen()?;
    window.set_fullscreen(false)?;
    let maximized = window.is_maximized()?;
    window.unmaximize()?;
    crate::shell::place_display(window, wish.area)?;
    if maximized {
        window.maximize()?;
    }
    window.set_fullscreen(full_screen)?;
    if window.is_visible()? {
        // Windows may leave another program in the foreground.
        window.set_always_on_top(true)?;
        window.set_always_on_top(false)?;
        if wish.here {
            crate::shell::focus_window(window)?;
        }
    }
    // Most of these calls take the keyboard when another window of Meldow has it.
    // SAFETY: both only name windows. One that is gone by now gets nothing.
    unsafe {
        if !wish.here && GetForegroundWindow() != front {
            let _ = SetForegroundWindow(front);
        }
    }
    Ok(())
}

/// The video HWND sits above WebView2 and the remote desktop can own input.
/// Sample only in full screen and notify the page only on edge transitions.
#[cfg(windows)]
fn watch_toolbar(window: &WebviewWindow) -> Option<tokio::sync::oneshot::Sender<()>> {
    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
    use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetCursorPos};
    let parent = native_parent(window)?;
    let app = window.app_handle().clone();
    let target = EventTarget::webview_window(window.label().to_owned());
    let (stop, mut stopped) = tokio::sync::oneshot::channel();
    tauri::async_runtime::spawn(async move {
        let mut last = None;
        loop {
            tokio::select! {
                _ = &mut stopped => return,
                _ = tokio::time::sleep(std::time::Duration::from_millis(90)) => {}
            }
            let hwnd = HWND(parent as _);
            let mut cursor = POINT::default();
            let mut area = RECT::default();
            // SAFETY: read-only queries with local out-pointers. A stale HWND fails the query.
            let dpi = unsafe {
                if GetClientRect(hwnd, &mut area).is_err() {
                    return;
                }
                if GetCursorPos(&mut cursor).is_err()
                    || !ScreenToClient(hwnd, &mut cursor).as_bool()
                    || GetAsyncKeyState(VK_LBUTTON.0.into()) < 0
                    || GetAsyncKeyState(VK_RBUTTON.0.into()) < 0
                {
                    continue;
                }
                GetDpiForWindow(hwnd).max(96)
            };
            let bottom = f64::from(area.bottom - cursor.y) * 96.0 / f64::from(dpi);
            let inside = cursor.x >= 0 && cursor.x < area.right && bottom > 0.;
            if inside && bottom > 6. && bottom <= 48. {
                continue;
            }
            let show = inside && bottom <= 6.;
            if last != Some(show) {
                let _ = app.emit_to(target.clone(), "viewer-toolbar", show);
                last = Some(show);
            }
        }
    });
    Some(stop)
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
/// [`show_on`] has its own way with it.
#[cfg(windows)]
fn record_native_visibility(window: &WebviewWindow) -> tauri::Result<()> {
    if window.is_visible()? {
        window.show()?;
    }
    Ok(())
}

/// The size this viewer asks the source to send. A fixed size is independent
/// of the window size, its DPI and full screen; the picture is letterboxed.
fn requested_size(
    bounds: ContentBounds,
    scale: f64,
    client: Option<(u32, u32)>,
    refresh_hz: u32,
) -> Option<ViewerSize> {
    let size = match bounds.transport {
        ViewerTransport::Follow => stage_size(bounds, scale, client),
        ViewerTransport::Fixed1080p => Some(FIXED_1080P),
    }?;
    Some(ViewerSize { refresh_hz, ..size })
}

/// The stage in physical pixels: what the source's extended display should match.
fn stage_size(bounds: ContentBounds, scale: f64, client: Option<(u32, u32)>) -> Option<ViewerSize> {
    // Use the physical client rectangle directly, even when the viewport is
    // rounded to a fractional CSS pixel. Full screen has a ratio of exactly one.
    let (width, height) = client.map_or_else(
        || (bounds.stage_width * scale, bounds.stage_height * scale),
        |(w, h)| {
            (
                f64::from(w) * (bounds.stage_width / bounds.viewport_width),
                f64::from(h) * (bounds.stage_height / bounds.viewport_height),
            )
        },
    );
    let size = ViewerSize {
        width: width.round() as u32,
        height: height.round() as u32,
        scale,
        refresh_hz: 0,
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
        && bounds.overlay_height.is_finite()
        && (0.0..=bounds.viewport_height).contains(&bounds.overlay_height)
        && bounds.stage_x.is_finite()
        && bounds.stage_y.is_finite()
        && bounds.stage_x >= 0.0
        && bounds.stage_y >= 0.0
        && r.x >= 0.0
        && r.y >= 0.0
        && r.x + r.width <= bounds.viewport_width + 1.0
        && r.y + r.height <= bounds.viewport_height + 1.0
}

/// How far the two axes of the page's layout may disagree with the window
/// before the page counts as behind it. Rounding to whole pixels stays below.
const PAGE_BEHIND: f64 = 0.005;

/// The size of one page unit in client pixels, across and down. The two are
/// equal while the page's layout is that of its window.
fn page_unit(bounds: ContentBounds, client: (u32, u32)) -> (f64, f64) {
    (
        f64::from(client.0) / bounds.viewport_width,
        f64::from(client.1) / bounds.viewport_height,
    )
}

fn page_behind(bounds: ContentBounds, client: (u32, u32)) -> bool {
    let (across, down) = page_unit(bounds, client);
    across > 0.0 && down > 0.0 && (across / down - 1.0).abs() > PAGE_BEHIND
}

/// Where a native picture of `picture` pixels lies, in the page's units.
///
/// The page reports the same rectangle while its layout is that of the
/// window. On a Mac that narrowed the viewer as it opened, with Stage Manager
/// on, the page went on reporting the layout the window was created with, and
/// the pointer was mapped onto a taller rectangle than the picture filled.
/// The window places a native picture itself, so it also says where it is:
/// the picture, measured in page units, fitted into the stage. The stage's
/// share of the window is all that is taken from the page.
fn native_bounds(bounds: ContentBounds, picture: (u32, u32), client: (u32, u32)) -> ContentBounds {
    let (across, down) = page_unit(bounds, client);
    let (width, height) = (f64::from(picture.0) / across, f64::from(picture.1) / down);
    let fits = [width, height, bounds.stage_width, bounds.stage_height]
        .into_iter()
        .all(|value| value.is_finite() && value > 0.0);
    if !fits {
        return bounds;
    }
    let scale = (bounds.stage_width / width).min(bounds.stage_height / height);
    // The product can exceed the side it was divided from by one rounding step.
    let (width, height) = (
        (width * scale).min(bounds.stage_width),
        (height * scale).min(bounds.stage_height),
    );
    ContentBounds {
        rect: WindowRect {
            x: bounds.stage_x + (bounds.stage_width - width) / 2.0,
            y: bounds.stage_y + (bounds.stage_height - height) / 2.0,
            width,
            height,
        },
        ..bounds
    }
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

/// The renderer and the toolbar clip both use physical client pixels. Only
/// input routing uses desktop points on macOS.
fn presentation_bounds(bounds: ContentBounds, client: (u32, u32)) -> Option<(oink_present::Rect, Option<i32>)> {
    let size = (f64::from(client.0), f64::from(client.1));
    let rect = screen_rect(bounds, (0., 0.), size)?;
    let toolbar = (bounds.overlay_height > 0.)
        .then(|| (size.1 * (1. - bounds.overlay_height / bounds.viewport_height)).round() as i32);
    Some((
        oink_present::Rect {
            x: rect.x.round() as i32,
            y: rect.y.round() as i32,
            width: rect.width.round() as i32,
            height: rect.height.round() as i32,
        },
        toolbar,
    ))
}

const WINDOW_IDLE: Duration = Duration::from_secs(60);

/// Native focus and frame timestamps keep working when a hidden WebView's
/// timers are suspended. Newly opened background windows have not lost focus.
#[derive(Default)]
struct WindowActivity {
    visible: Option<bool>,
    focused: bool,
    away_since: Option<Instant>,
    paused: bool,
}

#[derive(Default, Debug, PartialEq)]
struct ActivityChange {
    notify: bool,
    refresh: bool,
    deadline: Option<Instant>,
}

impl WindowActivity {
    fn resume(&mut self) {
        if self.paused {
            // Re-enter as a restored window even if the button was clicked
            // without changing native focus. Stale bounds cannot unpause it.
            *self = Self {
                visible: Some(false),
                ..Self::default()
            };
        }
    }

    fn observe(&mut self, now: Instant, visible: bool, focused: bool, last_picture: Option<Instant>) -> ActivityChange {
        let previous = self.visible.replace(visible);
        let was_focused = std::mem::replace(&mut self.focused, focused);
        let restored = previous == Some(false) && visible;
        if self.paused {
            return ActivityChange {
                // An occluded WebView may have suspended event delivery when
                // the timeout fired. Reassert on the first activation only.
                notify: restored || (focused && !was_focused),
                ..Default::default()
            };
        }
        if !focused && (was_focused || (previous == Some(true) && !visible)) {
            self.away_since.get_or_insert(now);
        }
        // Keep an unfocused, visibly moving window live. Its latest frame
        // may be much newer than the last focus or layout notification.
        if let Some(away) = &mut self.away_since {
            if let Some(last) = last_picture {
                *away = (*away).max(last);
            }
            let deadline = *away + WINDOW_IDLE;
            if now >= deadline {
                self.paused = true;
                self.away_since = None;
                return ActivityChange {
                    notify: true,
                    ..Default::default()
                };
            }
            if !focused {
                return ActivityChange {
                    refresh: restored,
                    deadline: Some(deadline),
                    ..Default::default()
                };
            }
            self.away_since = None;
        }
        ActivityChange {
            refresh: restored || (focused && !was_focused && previous.is_some()),
            ..Default::default()
        }
    }
}

fn schedule_idle(entry: &mut Entry, app: &AppHandle, label: &str, deadline: Option<Instant>) {
    if entry.idle_timer.as_ref().map(|timer| timer.0) == deadline {
        return;
    }
    // Replacing the sender cancels any obsolete wait on focus or close.
    entry.idle_timer = None;
    let Some(deadline) = deadline else { return };
    let (stop, stopped) = tokio::sync::oneshot::channel();
    entry.idle_timer = Some((deadline, stop));
    let app = app.clone();
    let label = label.to_owned();
    tauri::async_runtime::spawn(async move {
        tokio::select! {
            _ = stopped => {}
            _ = tokio::time::sleep_until(deadline.into()) => {
                crate::app::on_main(&app, move |app| refresh_surface(app, &label));
            }
        }
    });
}

/// Called on the native event loop: browser geometry is never trusted as a screen coordinate.
pub(crate) fn refresh_surface(app: &AppHandle, label: &str) {
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    let visible = window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(true);
    // Hiding the application can leave an ordered Mac window marked visible.
    // Suspend its track even when WebKit does not publish new bounds.
    #[cfg(target_os = "macos")]
    let visible = visible
        && objc2::MainThreadMarker::new()
            .is_some_and(|m| !objc2_app_kit::NSApplication::sharedApplication(m).isHidden());
    let scale = window.scale_factor().unwrap_or(1.0);
    let focused = visible && window.is_focused().unwrap_or(false);
    #[cfg(target_os = "macos")]
    let measured_hz = macos::display_hz(&window);
    let client = window.inner_size().ok();
    let native_geometry = window.inner_position().ok().zip(client).map(|(position, size)| {
        let scale = if cfg!(target_os = "macos") { scale } else { 1.0 };
        (
            (position.x as f64 / scale, position.y as f64 / scale),
            (size.width as f64 / scale, size.height as f64 / scale),
        )
    });
    #[cfg(windows)]
    let fullscreen = window.is_fullscreen().unwrap_or(false);
    #[cfg(target_os = "macos")]
    let fullscreen = macos::in_full_screen(&window);
    #[cfg(target_os = "macos")]
    let on_active_space = macos::on_active_space(&window);
    #[cfg(target_os = "macos")]
    let in_front = macos::in_front(&window);
    let (surface, covers, sequence, sending, resize, notify, waiting_visibility, held) = {
        let registry = app.state::<Viewers>();
        let mut entries = registry.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(label) else {
            return;
        };
        #[cfg(target_os = "macos")]
        if let Some(hz) = measured_hz
            && hz != entry.refresh_hz
        {
            entry.refresh_hz = hz;
            tracing::info!(view = %label, refresh_hz = hz, "viewer monitor refresh changed");
        }
        let Some(bounds) = entry.bounds else {
            return;
        };
        let pixels = client.map(|size| (size.width, size.height));
        let behind = pixels.is_some_and(|client| page_behind(bounds, client));
        if behind != entry.page_behind {
            entry.page_behind = behind;
            tracing::info!(
                view = %label, behind, client_px = ?pixels,
                page_viewport = ?(bounds.viewport_width, bounds.viewport_height),
                "viewer page layout compared with its window"
            );
        }
        let bounds = match (&entry.native, pixels) {
            (Some(_), Some(client)) => {
                let picture = (entry.session.geometry.width, entry.session.geometry.height);
                native_bounds(bounds, picture, client)
            }
            _ => bounds,
        };
        let measured = native_geometry.and_then(|(origin, size)| screen_rect(bounds, origin, size));
        let Some(rect) = measured.or(entry.last_rect) else {
            return;
        };
        entry.last_rect = Some(rect);
        #[cfg(windows)]
        let visible = visible && !entry.cloaked;
        #[cfg(target_os = "macos")]
        let visible = visible && (entry.group.is_none() || on_active_space);
        let focused = focused && visible;
        let mut change = ActivityChange::default();
        let mut waiting_visibility = None;
        if entry.group.is_some()
            && !entry.closing
            && let Some(native) = &entry.native
        {
            if native.status().playing {
                if entry.session.state == WindowState::Ready {
                    change = entry
                        .activity
                        .observe(Instant::now(), visible, focused, native.last_picture_at());
                }
            } else if entry.waiting_visible.replace(visible) != Some(visible) {
                // The source stops next-frame delivery while minimized or on
                // another desktop. The page must also suspend its start timer.
                waiting_visibility = Some(visible);
            }
        }
        schedule_idle(entry, app, label, change.deadline);
        let visible = visible && !entry.activity.paused;
        let focused = focused && visible;
        if focused != entry.cover_watch.is_some() {
            entry.cover_watch = focused.then(|| watch_cover(app, label));
            entry.covered = false;
        }
        if let Some(native) = &entry.native {
            native.set_refresh_hz(entry.refresh_hz);
            // The picture window covers exactly the picture, in client pixels,
            // from before its first picture; it is visible only with one.
            let shown = visible
                && !entry.closing
                && matches!(entry.session.state, WindowState::Connecting | WindowState::Ready);
            let placement = native_geometry
                .and(client)
                .and_then(|size| presentation_bounds(bounds, (size.width, size.height)));
            let (area, toolbar_top) = placement.unzip();
            native.place(area, shown, toolbar_top.flatten());
            if change.refresh && shown {
                native.request_refresh();
            }
        }
        let ready = measured.is_some()
            && (entry.group.is_none() || visible)
            && !entry.closing
            && entry.session.state == WindowState::Ready
            && entry.session.geometry.rtp_timestamp.is_some()
            && bounds.geometry_revision == entry.session.geometry.revision
            && bounds.media_ready
            // The page relays the native picture's revision; trust only the picture itself.
            && entry
                .native
                .as_ref()
                .is_none_or(|native| native.status().presented_revision == entry.session.geometry.revision);
        if ready != entry.input_ready {
            entry.input_ready = ready;
            // Which of the conditions holds the pointer back is otherwise invisible.
            tracing::info!(
                view = %label, ready, page_ready = bounds.media_ready,
                page_revision = bounds.geometry_revision,
                session_revision = entry.session.geometry.revision,
                picture_revision = ?entry.native.as_ref().map(|native| native.status().presented_revision),
                anchored = entry.session.geometry.rtp_timestamp.is_some(),
                state = ?entry.session.state,
                "viewer input surface"
            );
        }
        #[cfg(windows)]
        let in_front = entry.in_front;
        #[cfg(target_os = "macos")]
        let away = entry.away.is_some();
        // A minimized window has no size here, and a restored one its old size.
        #[cfg(windows)]
        let away = false;
        // The window may still be on its way there. The toolbar is watched
        // once it has arrived.
        let fullscreen = fullscreen && entry.toolbar_watch.is_some() && !away;
        // The source lets its pointer onto the picture while this holds. The
        // toolbar and a change of size leave it alone.
        let covers = fullscreen
            && in_front
            && visible
            && !entry.closing
            && entry.session.state == WindowState::Ready
            && entry.native.as_ref().map_or(bounds.media_ready, |native| {
                let status = native.status();
                status.playing && status.error.is_none()
            });
        if entry.covers != (fullscreen, covers) {
            entry.covers = (fullscreen, covers);
            tracing::info!(view = %label, fullscreen, covers, in_front, visible, "viewer over its monitor");
        }
        entry.surface_sequence = entry.surface_sequence.wrapping_add(1);
        let held = entry.held();
        let resize = requested_size(bounds, scale, pixels, entry.refresh_hz)
            .filter(|size| {
                // The source would move the windows on its display to fit a
                // size that the viewer only passes through.
                !away
                    && !held
                    && !entry.closing
                    && (entry.group.is_none() || visible)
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
                covered: entry.covered || bounds.overlay_height > 0.,
            },
            covers,
            entry.surface_sequence,
            entry.sending.clone(),
            resize,
            change.notify,
            waiting_visibility,
            held,
        )
    };
    if let Some(visible) = waiting_visibility {
        let _ = app.emit_to(EventTarget::webview_window(label), "viewer-start-visible", visible);
    }
    if notify {
        let _ = app.emit_to(EventTarget::webview_window(label), "viewer-paused", &surface.session_id);
    }
    // The source hears where the person puts the window, not of the way there.
    // Their letting go comes with a new state of the session, which calls this.
    if held {
        return;
    }
    let Ok(api) = api(app) else {
        return;
    };
    let app = app.clone();
    let label = label.to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        let _serial = sending.lock().unwrap();
        if let Some((session_id, size)) = resize {
            // Workers can acquire the serial lock out of order during full-screen
            // transitions. Never let an obsolete measurement win the race.
            let wanted = app
                .state::<Viewers>()
                .entries
                .lock()
                .unwrap()
                .get(&label)
                .is_some_and(|entry| !entry.closing && entry.sent_size == Some(size));
            if wanted && let Err(error) = api.window_share_viewer_size(session_id, size) {
                tracing::debug!(%error, "viewer size was not accepted");
            }
        }
        let current = app
            .state::<Viewers>()
            .entries
            .lock()
            .unwrap()
            .get(&label)
            .is_some_and(|entry| entry.surface_sequence == sequence);
        if !current {
            return;
        }
        // Only the agent knows the monitors. It passes on what changes.
        let (id, area) = (surface.session_id.clone(), surface.content_rect);
        if let Err(error) = api.window_share_viewer_place(id, area, covers) {
            tracing::debug!(%error, "viewer place was not accepted");
        }
        if let Err(error) = api.window_share_surface(surface) {
            tracing::debug!(%error, "viewer surface was not accepted");
        } else {
            #[cfg(windows)]
            if let Some(entry) = app.state::<Viewers>().entries.lock().unwrap().get_mut(&label) {
                entry.reported_visible = Some(visible);
            }
        }
    });
}

pub(crate) fn window_event(app: &AppHandle, label: &str, event: &tauri::WindowEvent) {
    if !registered(app, label) {
        return;
    }
    if matches!(event, tauri::WindowEvent::Destroyed) {
        remove(app, label);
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
    let mut entries = std::mem::take(&mut *app.state::<Viewers>().entries.lock().unwrap());
    for native in entries.values_mut().filter_map(|entry| entry.native.take()) {
        native.close();
    }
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
        dpi::PhysicalPosition,
        event_loop::EventLoopBuilder,
        platform::windows::{EventLoopBuilderExtWindows, WindowBuilderExtWindows, WindowExtWindows},
        window::{Fullscreen, Window, WindowBuilder},
    };
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            GWL_STYLE, GetWindowLongW, IsWindowVisible, SW_MINIMIZE, SW_RESTORE, SW_SHOWNOACTIVATE, ShowWindow,
            WS_VISIBLE,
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
        let full = viewer.inner_size();
        // What `viewer_minimize` does, and what a click in the taskbar undoes.
        // SAFETY: both calls are for the live window of this thread.
        unsafe {
            let _ = ShowWindow(hwnd(&viewer), SW_MINIMIZE);
            assert!(viewer.is_minimized());
            let _ = ShowWindow(hwnd(&viewer), SW_RESTORE);
        }
        assert!(shown(&viewer) && !viewer.is_minimized());
        assert_eq!(viewer.inner_size(), full, "a minimized viewer returns to full screen");
        viewer.set_fullscreen(None);
        assert!(shown(&viewer), "the viewer must stay visible after leaving full screen");
    }

    #[test]
    fn a_maximized_viewer_has_its_own_size_on_the_way_to_another_monitor() {
        let event_loop = EventLoopBuilder::new().with_any_thread(true).build();
        let viewer = revealed_viewer(&event_loop);
        viewer.set_visible(true);
        let own = viewer.outer_size();
        viewer.set_maximized(true);
        let maximized = viewer.outer_size();
        viewer.set_fullscreen(Some(Fullscreen::Borderless(None)));
        // What `show_on` does.
        viewer.set_fullscreen(None);
        assert!(viewer.is_maximized());
        viewer.set_maximized(false);
        assert_eq!(viewer.outer_size(), own);
        viewer.set_maximized(true);
        assert_eq!(viewer.outer_size(), maximized);
        assert!(shown(&viewer) && own != maximized);
    }

    #[test]
    fn only_the_cover_of_the_parked_pointer_may_lie_over_a_viewer() {
        let event_loop = EventLoopBuilder::new().with_any_thread(true).build();
        // All in one place, each over the one before.
        let window = |class: &str| {
            WindowBuilder::new()
                .with_window_classname(class)
                .with_always_on_top(true)
                .with_position(PhysicalPosition::new(0, 0))
                .build(&event_loop)
                .expect("test window")
        };
        let viewer = window("Viewer");
        assert!(super::in_front(hwnd(&viewer)));
        let _cover = window("MeldowCursorCover");
        assert!(super::in_front(hwnd(&viewer)));
        let _other = window("Other");
        assert!(!super::in_front(hwnd(&viewer)));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn application(id: String) -> WindowSession {
        use oink_foundation::window_share::{WindowGeometry, WindowInfo};
        let rect = bounds().rect;
        WindowSession {
            id,
            peer: oink_foundation::DeviceId([1; 32]),
            source_window: WindowInfo {
                id: 1,
                pid: 2,
                app_name: "Editor".into(),
                title: "Notes".into(),
                rect,
            },
            geometry: WindowGeometry {
                revision: 1,
                rtp_timestamp: None,
                rect,
                width: 600,
                height: 400,
            },
            direction: WindowDirection::Viewer,
            state: WindowState::Connecting,
            offer_sdp: None,
            error: None,
            display: false,
            source_display_key: None,
            place: None,
            held: None,
            released: None,
            icon: None,
            minimized: false,
            show_in: None,
        }
    }

    #[test]
    fn a_viewer_on_a_mac_is_shown_by_the_process_started_for_it() {
        let window = |connection: &str, slot| application(format!("af{}000001a{slot}", connection.repeat(22)));
        let (first, sibling, other) = (window("1", 0), window("1", 3), window("2", 0));
        // The random id of a display can look like that of a window.
        let display = WindowSession {
            display: true,
            ..first.clone()
        };
        for session in [&first, &display] {
            assert_eq!(shown_here(None, session), cfg!(windows));
        }
        let shown = |only: &WindowSession, session| shown_here(Some(only.viewer_key()), session);
        assert!(shown(&first, &first) && shown(&first, &sibling));
        assert!(!shown(&first, &other) && !shown(&first, &display));
        assert!(shown(&display, &display));
        assert!(!shown(&display, &first) && !shown(&display, &sibling));
    }

    #[test]
    fn a_start_that_failed_is_no_failure_once_the_session_has_ended() {
        let window = application(format!("af{}000001a0", "1".repeat(22)));
        let display = WindowSession {
            display: true,
            ..application("a".repeat(32))
        };
        let errors = [anyhow::Error::from(LocalNetworkBlocked), anyhow::anyhow!("no decoder")];
        let told = |session: &WindowSession| errors.each_ref().map(|error| not_started("viewer-1", session, error));
        let failed = |reason| Some(native_viewer::Status::failed(reason));
        assert_eq!(
            told(&window),
            [failed(LOCAL_NETWORK_REQUIRED), failed(WINDOW_PRESENTATION_UNAVAILABLE)]
        );
        assert_eq!(told(&display), [failed(LOCAL_NETWORK_REQUIRED), None]);
        // The source can take its window back while macOS asks the person here.
        let ended = || Some(native_viewer::Status::default());
        for mut session in [window, display] {
            for state in [WindowState::Closed, WindowState::Failed] {
                session.state = state;
                assert_eq!(told(&session), [ended(), ended()]);
            }
        }
    }

    #[test]
    fn the_next_display_or_window_of_an_application_takes_the_place_of_an_ended_one() {
        let window = application("a".repeat(32));
        let display = WindowSession {
            display: true,
            ..window.clone()
        };
        let elsewhere = |session: &WindowSession| WindowSession {
            peer: oink_foundation::DeviceId([2; 32]),
            ..session.clone()
        };
        assert!(succeeds(&window, &window) && !succeeds(&elsewhere(&window), &window));
        assert!(succeeds(&display, &display) && succeeds(&elsewhere(&display), &display));
        assert!(!succeeds(&display, &window) && !succeeds(&window, &display));
        let mut other = window.clone();
        other.source_window.app_name = "Browser".into();
        assert!(!succeeds(&other, &window));
    }

    #[test]
    fn the_windows_of_one_application_share_a_taskbar_button() {
        let id = |session: &WindowSession| button_id("app.meldow.workspace.ui", session);
        let window = application("a".repeat(32));
        let mut other = application("b".repeat(32));
        assert_eq!(id(&window), id(&other));
        other.source_window.pid = i32::MAX;
        assert_ne!(id(&window), id(&other));
        // What Windows accepts.
        assert!(id(&other).len() <= 128 && !id(&other).contains(' '), "{}", id(&other));
        let display = WindowSession {
            display: true,
            ..window.clone()
        };
        assert_ne!(id(&window), id(&display));
    }

    #[test]
    fn a_window_follows_its_original_into_the_dock_once_and_never_out_of_the_hand() {
        let open = application("a".repeat(32));
        let minimized = WindowSession {
            minimized: true,
            ..open.clone()
        };
        let held = WindowSession {
            held: Some(0.5),
            ..minimized.clone()
        };
        assert!(goes_away(&open, &minimized));
        // The person may have brought it back before the source has heard of it.
        assert!(!goes_away(&minimized, &minimized));
        assert!(!goes_away(&minimized, &open));
        assert!(!goes_away(&open, &held));
        assert!(goes_away(&held, &minimized));
    }

    /// What follows from each report about a viewer that leaves full screen for a while.
    fn follows(left: Away, reports: &[Report]) -> (Vec<Option<Next>>, Option<Away>) {
        let mut away = Some(left);
        let follows = reports.iter().map(|report| after(&mut away, *report)).collect();
        (follows, away)
    }

    fn minimized(reports: &[Report]) -> (Vec<Option<Next>>, Option<Away>) {
        follows(Away::Leaving, reports)
    }

    #[test]
    fn a_viewer_returns_to_full_screen_once_it_is_out_of_the_dock() {
        use Report::*;
        let (follows, away) = minimized(&[Exited, PutAway, Stowed, Key]);
        assert_eq!(follows, [Some(Next::PutAway), None, None, None]);
        assert_eq!(away, Some(Away::Gone { reported: true }));
        let (follows, away) = minimized(&[Exited, PutAway, Stowed, Key, Back, Key, Entered]);
        assert_eq!(follows[4..], [Some(Next::FullScreen), None, Some(Next::TellPage(true))]);
        assert_eq!(away, None);
    }

    #[test]
    fn a_viewer_returns_to_full_screen_from_the_side_where_stage_manager_puts_it() {
        use Report::*;
        // The keyboard may go to the window once more before it is put away.
        let (follows, away) = minimized(&[Exited, Key, PutAway]);
        assert_eq!(follows, [Some(Next::PutAway), None, None]);
        assert_eq!(away, Some(Away::Gone { reported: false }));
        let (follows, away) = minimized(&[Exited, PutAway, Key, Entered, Exited]);
        assert_eq!(follows[2..4], [Some(Next::FullScreen), Some(Next::TellPage(true))]);
        // The next way out is the person's own. The window stays in sight.
        assert_eq!((follows[4], away), (Some(Next::TellPage(false)), None));
    }

    #[test]
    fn a_viewer_that_macos_reports_late_as_put_away_returns_to_full_screen_as_well() {
        use Report::*;
        let (follows, away) = minimized(&[Exited, PutAway, Key, Stowed]);
        assert_eq!(follows[2..], [Some(Next::FullScreen), None]);
        assert_eq!(away, Some(Away::Gone { reported: true }));
        let (follows, away) = minimized(&[Exited, PutAway, Key, Stowed, Back, Entered]);
        assert_eq!(follows[4..], [Some(Next::FullScreen), Some(Next::TellPage(true))]);
        assert_eq!(away, None);
    }

    #[test]
    fn a_refused_change_of_full_screen_ends_the_absence_of_a_viewer_in_sight() {
        use Report::*;
        // On the way back. The viewer stays in its window.
        let (follows, away) = minimized(&[Exited, PutAway, Key, Still { full_screen: false }]);
        assert_eq!((follows[3], away), (Some(Next::TellPage(false)), None));
        // On the way out. It stays in full screen, and the next way out is the
        // person's own.
        let (follows, away) = minimized(&[Still { full_screen: true }, Exited]);
        assert_eq!(follows, [Some(Next::TellPage(true)), Some(Next::TellPage(false))]);
        assert_eq!(away, None);
        // Put away once more meanwhile. Its return has another try.
        let (follows, away) = minimized(&[Exited, PutAway, Key, Stowed, Still { full_screen: false }, Back]);
        assert_eq!(follows[4..], [None, Some(Next::FullScreen)]);
        assert_eq!(away, Some(Away::Returning));
    }

    #[test]
    fn full_screen_ends_every_absence_but_one_that_has_only_been_asked_for() {
        use Report::*;
        for gone in [&[Exited, PutAway, Entered][..], &[Exited, PutAway, Stowed, Entered][..]] {
            let (follows, away) = minimized(gone);
            assert_eq!((follows.last(), away), (Some(&Some(Next::TellPage(true))), None));
        }
        let (follows, away) = minimized(&[Entered, Exited, PutAway]);
        assert_eq!(follows, [Some(Next::TellPage(true)), Some(Next::PutAway), None]);
        assert_eq!(away, Some(Away::Gone { reported: false }));
    }

    #[test]
    fn a_viewer_in_full_screen_goes_to_another_monitor_and_is_in_full_screen_there() {
        use Report::*;
        let moved = |reports: &[Report]| follows(Away::Moving, reports);
        let full_screen = Some(Next::TellPage(true));
        // The page hears nothing of the way.
        assert_eq!(moved(&[Exited]), (vec![Some(Next::Move)], Some(Away::Returning)));
        assert_eq!(moved(&[Exited, Entered]), (vec![Some(Next::Move), full_screen], None));
        // Chosen while it was on its way into full screen, on the monitor before.
        let (follows, away) = moved(&[Entered, Exited, Entered]);
        assert_eq!(follows, [Some(Next::Leave), Some(Next::Move), full_screen]);
        assert_eq!(away, None);
        // macOS refuses the way in, or the way out. The second leaves it where it is.
        let refused = |full_screen| moved(&[Still { full_screen }]);
        assert_eq!(refused(false), (vec![Some(Next::Move)], Some(Away::Returning)));
        assert_eq!(refused(true), (vec![full_screen], None));
        // It comes into sight for this, and that is no return to full screen.
        assert_eq!(moved(&[Back, Key]), (vec![None, None], Some(Away::Moving)));
    }

    #[test]
    fn a_viewer_that_was_put_away_is_in_full_screen_on_the_monitor_to_which_it_is_called() {
        use Report::*;
        // From the side, where Stage Manager says nothing of its return.
        let (follows, away) = minimized(&[Exited, PutAway, Called, Entered]);
        assert_eq!(follows[2..], [Some(Next::FullScreen), Some(Next::TellPage(true))]);
        assert_eq!(away, None);
        // Out of hiding. That has a report of its own.
        let (follows, away) = minimized(&[Exited, PutAway, Stowed, Called, Back]);
        assert_eq!(follows[3..], [None, Some(Next::FullScreen)]);
        assert_eq!(away, Some(Away::Returning));
        // One that was a window stays a window.
        let mut away = None;
        assert_eq!((after(&mut away, Called), away), (None, None));
    }

    #[test]
    fn viewer_placement_is_not_repeated_per_connection_and_reuses_holes() {
        assert_eq!(vacant_position(0, [].into_iter()), 0);
        assert_eq!(vacant_position(0, [2, 0, 3, 1].into_iter()), 4);
        assert_eq!(vacant_position(0, [4, 2, 3, 0].into_iter()), 1);
        assert_eq!(vacant_position(14, [15, 14].into_iter()), 0);
        let window = application(format!("af{}f000001a0", "0".repeat(21)));
        assert_eq!(first_position(&window), if cfg!(windows) { 0 } else { 15 });
    }

    #[test]
    fn returning_to_a_background_window_repaints_but_does_not_stop_the_stream() {
        let mut activity = WindowActivity::default();
        let now = Instant::now();
        let later = now + Duration::from_secs(5);
        assert_eq!(activity.observe(now, true, true, None), ActivityChange::default());
        let away = activity.observe(later, true, false, Some(now));
        assert_eq!(away.deadline, Some(later + WINDOW_IDLE));
        assert!(!activity.paused);
        let back = activity.observe(later + Duration::from_secs(59), true, true, Some(now));
        assert_eq!(
            back,
            ActivityChange {
                refresh: true,
                ..Default::default()
            }
        );
        assert!(!activity.paused);
        assert_eq!(
            activity.observe(later + WINDOW_IDLE, true, true, Some(now)),
            ActivityChange::default()
        );
    }

    #[test]
    fn moving_or_still_focused_pictures_never_sleep() {
        let mut activity = WindowActivity::default();
        let now = Instant::now();
        // A fresh window shown behind the current one has not yet lost focus.
        activity.observe(now, true, false, Some(now));
        assert_eq!(
            activity.observe(now + WINDOW_IDLE, true, false, Some(now)),
            ActivityChange::default()
        );
        activity.observe(now + WINDOW_IDLE, true, true, Some(now));
        assert_eq!(
            activity.observe(now + WINDOW_IDLE * 2, true, true, Some(now)),
            ActivityChange::default()
        );
        let left = now + WINDOW_IDLE * 3;
        activity.observe(left, true, false, Some(now));
        let last = left + Duration::from_secs(58);
        let check = activity.observe(left + WINDOW_IDLE, true, false, Some(last));
        assert_eq!(check.deadline, Some(last + WINDOW_IDLE));
        assert!(!activity.paused);
        let check = activity.observe(last + WINDOW_IDLE, true, false, Some(last));
        assert!(check.notify && activity.paused);
        assert_eq!(check.deadline, None);
        let activated = activity.observe(last + WINDOW_IDLE, true, true, Some(last));
        assert!(activated.notify && !activated.refresh && activity.paused);
    }

    #[test]
    fn restoring_a_long_hidden_viewer_needs_a_local_resume_click() {
        let now = Instant::now();
        let mut activity = WindowActivity::default();
        activity.observe(now, true, false, Some(now));
        let hidden = activity.observe(now, false, false, Some(now));
        assert_eq!(hidden.deadline, Some(now + WINDOW_IDLE));
        let later = now + WINDOW_IDLE;
        // The WebView may have been suspended for the entire interval.
        assert!(activity.observe(later, true, true, None).notify);
        assert!(activity.paused);
        assert_eq!(activity.observe(later, true, true, None), ActivityChange::default());
        assert!(activity.paused);
        activity.resume();
        let back = activity.observe(later, true, true, None);
        assert!(back.refresh && !activity.paused);
        assert_eq!(back.deadline, None);
        activity.resume();
        assert_eq!(activity.observe(later, true, true, None), ActivityChange::default());
    }

    #[test]
    fn independent_tracks_share_only_their_own_peers_connection() {
        let id = |generation, slot| format!("af{}{generation:06x}a{slot}", "1".repeat(22));
        let mut first = application(id(0, 0));
        first.offer_sdp = Some("offer".into());
        for slot in 0..4 {
            let sibling = application(id(1, slot));
            assert!(shares_receiver(&first, &sibling));
            assert!(!awaiting_offer(&sibling));
            assert_eq!(independent_slot(&sibling.id), Some(slot));
        }
        let mut other = application(id(1, 0));
        other.peer = oink_foundation::DeviceId([2; 32]);
        assert!(!shares_receiver(&first, &other));
        other.peer = first.peer;
        other.id.replace_range(2..3, "2");
        assert!(!shares_receiver(&first, &other));
        other.id = first.id.clone();
        other.display = true;
        assert!(!shares_receiver(&first, &other));
        assert!(awaiting_offer(&other));
        let mut legacy = application("f".repeat(32));
        assert!(!shares_receiver(&legacy, &legacy));
        assert!(awaiting_offer(&legacy));
        legacy.offer_sdp = Some("legacy window".into());
        assert!(!awaiting_offer(&legacy));
    }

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
            resume: false,
            stage_width: 640.,
            stage_height: 436.,
            stage_x: 0.,
            stage_y: 0.,
            overlay_height: 0.,
            transport: ViewerTransport::Follow,
        }
    }
    /// What `refresh_surface` would send next: the requested size, once per change.
    fn next(sent: &mut Option<ViewerSize>, bounds: ContentBounds, scale: f64) -> Option<ViewerSize> {
        let size = requested_size(bounds, scale, None, 0).filter(|size| *sent != Some(*size))?;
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
                scale: 1.0,
                refresh_hz: 0,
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
                scale: 1.25,
                refresh_hz: 0,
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
        assert_eq!(requested_size(picture, 1.5, Some((2560, 1600)), 0), Some(FIXED_1080P));
    }
    #[test]
    fn fixed_1080p_is_a_1080p_extended_display_and_stream_on_the_source() {
        use oink_foundation::window_share::{encode_size, screen_points};
        let points = screen_points(FIXED_1080P);
        assert_eq!(points, (1920, 1080));
        assert_eq!(encode_size(points, Some(FIXED_1080P)), (1920, 1080));
    }
    #[test]
    fn switching_monitor_rate_alone_updates_follow_and_fixed_requests() {
        for transport in [ViewerTransport::Follow, ViewerTransport::Fixed1080p] {
            let area = stage(1600., 900., transport);
            let request = |hz| requested_size(area, 1.0, None, monitor_hz(hz)).unwrap();
            let unknown = request(0);
            assert_eq!(request(1), unknown);
            assert_eq!(request(29), unknown);
            for hz in [30, 59, 60, 75, 90, 120, 144, 165, 240] {
                let changed = request(hz);
                assert!(changed.valid());
                assert_ne!(changed, unknown);
                assert_eq!(
                    changed,
                    ViewerSize {
                        refresh_hz: hz,
                        ..unknown
                    }
                );
                assert_eq!(changed, request(hz));
            }
            assert_eq!(request(360), request(240));
            assert_ne!(request(120), request(144));
        }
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
            stage_size(bounds(), 1.5, Some((960, 720))),
            Some(ViewerSize {
                width: 960,
                height: 654,
                scale: 1.5,
                refresh_hz: 0,
            })
        );
        let mut value = bounds();
        value.stage_width = 700.;
        assert_eq!(stage_size(value, 1.0, None), None);
        value.stage_width = f64::NAN;
        assert_eq!(stage_size(value, 1.0, None), None);
    }
    #[test]
    fn fullscreen_follows_physical_pixels_even_when_the_toolbar_temporarily_overlays_it() {
        for (scale, css_width, css_height) in [(1.25, 2048., 1152.), (1.5, 1707., 960.)] {
            for overlay_height in [0., 44.] {
                let area = ContentBounds {
                    viewport_height: css_height,
                    overlay_height,
                    ..stage(css_width, css_height, ViewerTransport::Follow)
                };
                assert_eq!(
                    requested_size(area, scale, Some((2560, 1440)), 0),
                    Some(ViewerSize {
                        width: 2560,
                        height: 1440,
                        scale,
                        refresh_hz: 0,
                    })
                );
            }
        }
    }
    #[test]
    fn retina_scales_picture_and_toolbar_together_while_input_stays_in_points() {
        let area = ContentBounds {
            overlay_height: 44.,
            ..bounds()
        };
        let (video, toolbar) = presentation_bounds(area, (1280, 960)).unwrap();
        assert_eq!(
            video,
            oink_present::Rect {
                x: 40,
                y: 100,
                width: 1200,
                height: 800
            }
        );
        assert_eq!(toolbar, Some(872));
        let input = screen_rect(area, (-640., 0.), (640., 480.)).unwrap();
        assert_eq!((input.x, input.y, input.width, input.height), (-620., 50., 600., 400.));
        assert_eq!(presentation_bounds(bounds(), (1280, 960)), Some((video, None)));
        assert_eq!(presentation_bounds(area, (0, 0)), None);
    }
    /// What the page of a 1280×764 viewer reports: the stage above a 44 px
    /// toolbar, and the picture it computed for that stage.
    fn created(picture: WindowRect) -> ContentBounds {
        ContentBounds {
            rect: picture,
            viewport_width: 1280.,
            viewport_height: 764.,
            stage_width: 1280.,
            stage_height: 720.,
            ..bounds()
        }
    }
    fn close(a: WindowRect, b: (f64, f64, f64, f64)) -> bool {
        [(a.x, b.0), (a.y, b.1), (a.width, b.2), (a.height, b.3)]
            .into_iter()
            .all(|(have, want)| (have - want).abs() < 0.01)
    }
    #[test]
    fn a_native_picture_is_placed_by_the_window_when_the_page_layout_is_behind() {
        // The Mac narrowed the window to 1233 pt (2466×1528 pixels) as it
        // opened. The page still reported the 1280×764 layout, in which the
        // 2498×1404 picture fills the whole stage.
        let page = created(WindowRect {
            x: 0.,
            y: 0.288,
            width: 1280.,
            height: 719.424,
        });
        let client = (2466, 1528);
        assert!(page_behind(page, client));
        let (stale, _) = presentation_bounds(page, client).unwrap();
        assert_eq!((stale.y, stale.height), (1, 1439), "taller than the picture is shown");
        let placed = native_bounds(page, (2498, 1404), client);
        let (video, _) = presentation_bounds(placed, client).unwrap();
        assert_eq!(
            video,
            oink_present::Rect {
                x: 0,
                y: 27,
                width: 2466,
                height: 1386
            }
        );
        // The pointer is mapped in desktop points onto the same rectangle.
        let input = screen_rect(placed, (100., 50.), (1233., 764.)).unwrap();
        assert!(close(input, (100., 63.5, 1233., 693.)), "{input:?}");
    }
    #[test]
    fn a_native_picture_lies_where_a_current_page_says() {
        // Fresh layouts at 100 %, 150 % and 200 %, with bars above and below
        // or left and right, and a stage that does not start at the corner.
        for (viewport, scale, picture) in [
            ((1233., 764.), 2.0, (2498, 1404)),
            ((1280., 764.), 1.0, (1920, 1080)),
            ((1706.67, 1066.67), 1.5, (1920, 1080)),
            ((900., 944.), 2.0, (2560, 1440)),
            ((1600., 644.), 1.25, (1280, 1024)),
        ] {
            for origin in [(0., 0.), (12., 30.)] {
                let stage = (viewport.0 - origin.0, viewport.1 - 44. - origin.1);
                let fit = (stage.0 / f64::from(picture.0)).min(stage.1 / f64::from(picture.1));
                let (width, height) = (f64::from(picture.0) * fit, f64::from(picture.1) * fit);
                let page = ContentBounds {
                    rect: WindowRect {
                        x: origin.0 + (stage.0 - width) / 2.,
                        y: origin.1 + (stage.1 - height) / 2.,
                        width,
                        height,
                    },
                    viewport_width: viewport.0,
                    viewport_height: viewport.1,
                    stage_width: stage.0,
                    stage_height: stage.1,
                    stage_x: origin.0,
                    stage_y: origin.1,
                    ..bounds()
                };
                let client = ((viewport.0 * scale).round() as u32, (viewport.1 * scale).round() as u32);
                assert!(!page_behind(page, client), "{viewport:?} at {scale}");
                let placed = native_bounds(page, picture, client).rect;
                let r = page.rect;
                assert!(close(placed, (r.x, r.y, r.width, r.height)), "{placed:?} against {r:?}");
                assert!(valid_bounds(ContentBounds { rect: placed, ..page }));
            }
        }
    }
    #[test]
    fn a_native_picture_never_leaves_the_stage_and_needs_a_picture() {
        // The division that put the page's own rectangle a hair outside its box.
        let page = ContentBounds {
            viewport_width: 1249.5,
            viewport_height: 764.,
            stage_width: 1249.5,
            stage_height: 720.,
            ..bounds()
        };
        let placed = native_bounds(page, (2498, 1404), (2499, 1528));
        assert!(placed.rect.x >= 0. && placed.rect.width <= 1249.5);
        assert!(valid_bounds(placed));
        // No picture size yet, or a window without an area: the page's rectangle stands.
        assert_eq!(native_bounds(page, (0, 1404), (2499, 1528)).rect, page.rect);
        assert_eq!(native_bounds(page, (2498, 1404), (0, 0)).rect, page.rect);
    }
    #[test]
    fn the_stage_must_start_inside_the_page() {
        for (x, y) in [(-1., 0.), (0., -1.), (f64::NAN, 0.), (0., f64::INFINITY)] {
            let value = ContentBounds {
                stage_x: x,
                stage_y: y,
                ..bounds()
            };
            assert!(!valid_bounds(value), "{x} {y}");
        }
        let json = serde_json::json!({
            "rect": { "x": 0.0, "y": 0.0, "width": 640.0, "height": 360.0 },
            "viewport_width": 640.0, "viewport_height": 404.0, "geometry_revision": 1,
            "media_ready": true, "stage_width": 640.0, "stage_height": 360.0,
            "stage_x": 3.0, "stage_y": 5.0
        });
        let parsed: ContentBounds = serde_json::from_value(json).unwrap();
        assert_eq!((parsed.stage_x, parsed.stage_y), (3., 5.));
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
        assert!(allows_command("viewer_minimize"));
        assert!(allows_command("viewer_stats"));
        assert!(allows_command("viewer_network_settings"));
        assert!(!allows_command("api_call"));
        assert!(!allows_command("shell_quit"));
        assert!(!allows_command("shell_uninstall"));
        assert!(!allows_command("shell_open_url"));
    }
}
