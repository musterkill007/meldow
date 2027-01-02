//! Only this computer can select a window. A peer can control or return a
//! selected window, never enumerate local applications or replace a slot.
//!
//! A frame here is in the units of this desktop: points on a Mac, pixels on
//! Windows. The viewer gets to know it in points, see [`Standing`].
use super::*;
use oink_video::{
    WindowSender,
    capture::{self, Absence},
};
#[cfg(all(test, debug_assertions))]
mod both_ways_tests;
mod drag;
pub(super) use drag::Grab;

const UNAVAILABLE: &str = "independent_unavailable: the window is no longer available";
const LIMIT: &str = "independent_limit: return a window before sending another";
const CONNECTING: &str = "independent_connecting: waiting for the first window";
const WATCH: Duration = Duration::from_millis(250);
/// After so many looks in a row without the unseen screen it is gone.
const MISSING: u8 = 3;
/// How often the unseen screen is searched for windows that nobody has sent there.
const LOOK: Duration = Duration::from_secs(1);
/// How long after a key or a button a menu or a sheet may still open over its window.
const OPENS: Duration = Duration::from_millis(500);
// On a Mac a Space or Stage Manager transition briefly changes or removes AX frames.
// Withdraw input immediately. A single empty snapshot cannot retire a session.
const WINDOW_GRACE: Duration = Duration::from_secs(3);

#[derive(Default)]
struct Updates {
    anchor: [Option<WindowGeometry>; WINDOW_SLOTS],
    failed: [bool; WINDOW_SLOTS],
    interrupted: bool,
}

/// How a window stood after it had last been put in its place on the unseen screen: its frame,
/// that of the screen, and how many places the window is away from the corner.
pub(super) type Parked = (WindowRect, WindowRect, u32);

/// What to remember of a look at a window in its place. Nothing after another size: a program can
/// settle on its own size a moment later, in the corner of the one that was asked for. So the next
/// look puts it into its place once more.
fn in_place(stands: Parked, resized: bool) -> Option<Parked> {
    (!resized).then_some(stands)
}

/// What the viewer makes of a window that is minimized here.
#[derive(Default)]
pub(super) struct Minimized {
    /// It has heard of it, and its own window goes away.
    told: bool,
    /// That one is back, so this one must not stay away.
    pub(super) back: bool,
}

impl Minimized {
    /// The viewer hears of it once, until the window has been seen again.
    fn tell(&mut self, send: impl FnOnce() -> bool) {
        self.told = self.told || send();
    }
}

/// A window as it stands on this desktop, `scale` units of which make one point.
struct Standing {
    window: WindowInfo,
    geometry: WindowGeometry,
    scale: f64,
}

impl Standing {
    /// None for a window that has just gone.
    fn look(window: WindowInfo, revision: u64) -> Option<Self> {
        Some(Self {
            geometry: capture::window_geometry(&window, revision)?,
            scale: capture::window_scale(&window),
            window,
        })
    }

    /// The same for the viewer, which counts in points. The picture keeps its pixels.
    fn in_points(self) -> (WindowInfo, WindowGeometry) {
        let WindowRect { x, y, width, height } = self.geometry.rect;
        let rect = WindowRect {
            x: x / self.scale,
            y: y / self.scale,
            width: width / self.scale,
            height: height / self.scale,
        };
        (
            WindowInfo { rect, ..self.window },
            WindowGeometry { rect, ..self.geometry },
        )
    }
}

pub(super) struct Source {
    pub(super) marker: WindowSession,
    /// None while a drag brings the first window here.
    screen: Option<Arc<Mutex<ExtendedScreen>>>,
    groups: Vec<MediaGroup>,
    /// The displays of this computer around whose far corner the unseen screen was placed.
    monitors: Vec<DisplayInfo>,
    watch: Instant,
    /// How many looks in a row did not find the unseen screen.
    missing: u8,
    /// When to look for new windows of the shared applications.
    look_at: Instant,
    /// Windows that the viewer does not show and that could not leave the unseen screen.
    stuck: Vec<WindowInfo>,
    look: Option<Look>,
    /// A dragged window on its way to the screen.
    placing: Option<drag::Placing>,
    /// The window that the person still holds over the viewer.
    held: Option<String>,
    /// No picker keeps it open without a window.
    pub(super) opened_by_drag: bool,
}

struct MediaGroup {
    id: String,
    sender: Arc<WindowSender>,
    serial: u32,
    revision: [u64; WINDOW_SLOTS],
    updates: Arc<Mutex<Updates>>,
}

/// A look at one window. The answer of its program can take seconds, and nothing waits for it.
struct Look {
    id: String,
    began: Instant,
    /// The unseen screen at that time.
    display: WindowRect,
    /// The size that it takes, and its place in the row, unless the person holds it.
    requested: Option<(f64, f64)>,
    place: Option<u32>,
    /// It comes out of the Dock or the taskbar again.
    back: bool,
    task: tokio::task::JoinHandle<(Option<WindowInfo>, Option<Absence>)>,
}

/// A slot that a window has taken. The group is new when there is an offer for its connection.
struct Slot {
    group: usize,
    index: usize,
    id: String,
    revision: u64,
    sender: Arc<WindowSender>,
    sdp: Option<String>,
}

/// The screen for independent windows, just opened.
struct Unseen {
    screen: ExtendedScreen,
    monitors: Vec<DisplayInfo>,
    rect: WindowRect,
    pixels: (u32, u32),
}

impl MediaGroup {
    async fn connect(addr: std::net::SocketAddr) -> ApiResult<(Self, String)> {
        let id = format!("af{}", &session_id()?[..22]);
        let events = Arc::new(Mutex::new(Updates::default()));
        let updates = Arc::clone(&events);
        let errors = Arc::clone(&events);
        let sender = WindowSender::new(
            addr,
            Arc::new(move |slot, g| {
                lock(&updates).anchor[slot] = Some(g);
            }),
            Arc::new(move |which, error| {
                tracing::warn!(slot = ?which, %error, "independent video ended");
                let mut updates = lock(&errors);
                if let Some(slot) = which {
                    updates.failed[slot] = true;
                } else {
                    updates.interrupted = true;
                }
            }),
        )
        .await
        .map_err(|e| unavailable(e.to_string()))?;
        let sdp = sender.offer().await.map_err(|e| unavailable(e.to_string()))?;
        if !wire::valid_sdp(&sdp) {
            sender.close().await;
            return Err(unavailable("Invalid window video offer"));
        }
        Ok((
            Self {
                id,
                sender: Arc::new(sender),
                serial: 0,
                revision: Default::default(),
                updates: events,
            },
            sdp,
        ))
    }

    fn next_revision(&mut self, slot: usize) -> u64 {
        self.revision[slot] += 1;
        self.revision[slot]
    }
}

/// The first free slot of the open media connections, each given with the slots that still work.
/// With an `application` only those connections count that carry nothing but its windows.
fn free_slot<'a>(
    connections: impl Iterator<Item = (&'a str, [bool; WINDOW_SLOTS])>,
    windows: &[App],
    application: Option<&str>,
) -> Option<(usize, usize)> {
    connections.enumerate().find_map(|(index, (id, mut free))| {
        for app in windows {
            let view = &app.session.view;
            if independent_group(&view.id) != Some(id) {
                continue;
            }
            if application.is_some_and(|name| name != view.source_window.app_name) {
                return None;
            }
            free[independent_slot(&view.id)?] = false;
        }
        Some((index, free.iter().position(|&free| free)?))
    })
}

impl App {
    /// The window stands like this now.
    fn stand(&mut self, standing: Standing) {
        self.frame = standing.window.rect;
        let view = &mut self.session.view;
        (view.source_window, view.geometry) = standing.in_points();
    }

    /// Its geometry on this desktop, where its input goes.
    fn on_desktop(&self) -> WindowGeometry {
        WindowGeometry {
            rect: self.frame,
            ..self.session.view.geometry
        }
    }

    /// The spot on this desktop at a share of the picture's width and height.
    fn under(&self, u: f64, v: f64) -> (f64, f64) {
        let r = self.frame;
        (r.x + u * (r.width - 1.), r.y + v * (r.height - 1.))
    }

    /// The viewer reports continuously while it is dragged. Act once it has settled.
    fn settle(&mut self) {
        let at = Instant::now() + Duration::from_millis(250);
        self.resize_after = Some(at);
        self.probe_at = self.probe_at.min(at);
    }
}

impl Desk {
    /// One window at a time finds its way to the viewer.
    fn negotiating(&self) -> bool {
        self.source.as_ref().is_some_and(|source| source.placing.is_some())
            || self
                .windows_in(WindowDirection::Source)
                .any(|app| app.session.view.state == WindowState::Connecting)
    }

    /// How many steps a window stands away from the corner of the unseen screen, where it shares
    /// the space with the others: one for each that is smaller. So none covers another one
    /// completely, whichever is in front, and every program goes on drawing.
    fn place_in_row(&self, index: usize) -> u32 {
        let size = |app: &App| app.frame.width * app.frame.height;
        let own = (size(&self.windows[index]), index);
        let row = self.windows.iter().enumerate();
        row.filter(|&(i, app)| app.original.is_some() && (size(app), i) < own)
            .count() as u32
    }
}

impl Source {
    fn new(marker: WindowSession, opened_by_drag: bool) -> Self {
        Self {
            marker,
            screen: None,
            groups: Vec::new(),
            monitors: Vec::new(),
            watch: Instant::now(),
            missing: 0,
            look_at: Instant::now(),
            stuck: Vec::new(),
            look: None,
            placing: None,
            held: None,
            opened_by_drag,
        }
    }

    /// The unseen screen is ready for windows.
    fn stand(&mut self, unseen: Unseen) {
        self.reposition(unseen.rect);
        (self.marker.geometry.width, self.marker.geometry.height) = unseen.pixels;
        self.marker.state = WindowState::Ready;
        self.monitors = unseen.monitors;
        self.screen = Some(Arc::new(Mutex::new(unseen.screen)));
    }

    fn reposition(&mut self, rect: WindowRect) {
        self.marker.geometry.rect = rect;
        self.marker.source_window.rect = rect;
    }

    fn group_index(&self, id: &str) -> Option<usize> {
        let group = independent_group(id)?;
        self.groups.iter().position(|g| g.id == group)
    }

    pub(super) fn sender(&self, id: &str) -> Option<Arc<WindowSender>> {
        self.groups.get(self.group_index(id)?).map(|g| Arc::clone(&g.sender))
    }

    fn focus(&self, id: &str) {
        let Some(index) = self.group_index(id) else {
            return;
        };
        for (i, g) in self.groups.iter().enumerate() {
            if i == index {
                g.sender.focus(independent_slot(id).unwrap());
            } else {
                for slot in 0..WINDOW_SLOTS {
                    g.sender.blur(slot);
                }
            }
        }
    }

    pub(super) async fn remove(&mut self, view: &WindowSession, original: Option<WindowRect>, last_in_group: bool) {
        let original = self.call_back(&view.id).await.or(original);
        // It could still move the window after that has gone home.
        if let Some(look) = self.look.take_if(|look| look.id == view.id) {
            let _ = look.task.await;
        }
        let slot = independent_slot(&view.id).expect("independent sender slot");
        let sender = self.sender(&view.id);
        let win = view.source_window.clone();
        let display = self.marker.geometry.rect;
        let left = tokio::task::spawn_blocking(move || {
            if let Some(sender) = sender {
                sender.stop_slot(slot);
            }
            // Also one that is minimized or hidden there. It would open where nobody sees it.
            original.is_none_or(|home| {
                !capture::window_info(&win).is_some_and(|w| on_screen(w.rect, display))
                    || capture::restore_window(&win, home)
            })
        })
        .await;
        if !left.unwrap_or_default() {
            tracing::warn!(slot, "original window unavailable during return");
            self.stuck.push(view.source_window.clone());
        }
        if last_in_group && let Some(index) = self.group_index(&view.id) {
            self.groups.remove(index).sender.close().await;
        }
    }
    pub(super) async fn finish(mut self, error: Option<String>) -> WindowSession {
        for group in self.groups.drain(..) {
            group.sender.close().await;
        }
        let _ = tokio::task::spawn_blocking(move || drop(self.screen)).await;
        // Nobody asked for the desktop that a drag has opened. Its windows say what went wrong.
        let error = error.filter(|_| !self.opened_by_drag);
        self.marker.state = if error.is_some() {
            WindowState::Failed
        } else {
            WindowState::Closed
        };
        self.marker.error = error;
        self.marker
    }
}

/// Whether a window that is `missing` on the unseen screen will not come back to it. Without an
/// absence it has been seen elsewhere. Windows knows for certain that one no longer exists.
fn gone(missing: Duration, absence: Option<Absence>) -> bool {
    match absence {
        Some(Absence::Minimized | Absence::Unclear) => false,
        Some(Absence::Closed) if cfg!(windows) => true,
        _ => missing >= WINDOW_GRACE,
    }
}

/// Where a window belongs that has opened on the unseen screen: a step beside the place of the
/// first window of its application, or of any, on the same one of the `monitors`. The main one comes
/// first and stands in for a monitor that is gone, and for a place when no window has one. Says also
/// whether its application has such a window. None for one of the `known` windows, each given with
/// its place, and for one the person has pushed over the edge.
fn home_beside(
    window: &WindowInfo,
    known: &[(WindowInfo, Option<WindowRect>)],
    monitors: &[WindowRect],
) -> Option<(WindowRect, bool)> {
    const STEP: f64 = 24.;
    if known.iter().any(|(other, _)| same_window(other, window)) {
        return None;
    }
    // Its title is still in sight. A maximized window reaches a few pixels over its own screen.
    let (x, y) = (window.rect.x + STEP, window.rect.y);
    if monitors.iter().any(|monitor| contains(*monitor, x, y)) {
        return None;
    }
    let mut homes = known.iter().filter_map(|(other, home)| Some((other, (*home)?)));
    // Some programs start a process for every window.
    let own = homes
        .clone()
        .find(|(other, _)| other.pid == window.pid || other.app_name == window.app_name);
    let main = monitors.first()?;
    let first = own.or_else(|| homes.next()).map_or(*main, |(_, home)| home);
    let on = monitors
        .iter()
        .find(|monitor| on_screen(first, **monitor))
        .unwrap_or(main);
    let beside = |first: f64, size: f64, start: f64, length: f64| {
        let size = size.min(length - 2. * STEP);
        ((first + STEP).clamp(start + STEP, start + length - STEP - size), size)
    };
    let (x, width) = beside(first.x, window.rect.width, on.x, on.width);
    let (y, height) = beside(first.y, window.rect.height, on.y, on.height);
    Some((WindowRect { x, y, width, height }, own.is_some()))
}

fn contains(r: WindowRect, x: f64, y: f64) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}
fn on_screen(r: WindowRect, display: WindowRect) -> bool {
    contains(display, r.x + r.width / 2., r.y + r.height / 2.)
}
fn same_window(w: &WindowInfo, other: &WindowInfo) -> bool {
    w.id == other.id && w.pid == other.pid
}

/// The largest icon of the window's application that fits one message.
fn application_icon(w: &WindowInfo) -> Option<String> {
    [128, 96, 64]
        .into_iter()
        .filter_map(|edge| capture::application_icon_png(w.id, w.pid, edge))
        .find(|png| valid_icon(png))
}

/// The displays of this computer around the unseen screen.
fn monitors_around(node: &Node, unseen: &ExtendedScreen) -> Vec<DisplayInfo> {
    let displays = node.link_config().map(|group| group.local_displays());
    let mut displays = displays.map(|own| own.displays.clone()).unwrap_or_default();
    let unseen = unseen.source_display_key();
    displays.retain(|d| Some(&d.key) != unseen.as_ref());
    displays
}

/// The mode that gives the unseen screen the resolution of the viewer's monitor: its main one
/// until a window has reported its place. A Windows monitor only tells its scale with the size
/// of a window.
fn monitor_mode(displays: &[DisplayInfo], monitor: Option<&str>, scale: Option<f64>) -> Option<DisplayMode> {
    let shown = displays
        .iter()
        .find(|d| Some(d.key.as_str()) == monitor)
        .or_else(|| displays.iter().find(|d| d.is_primary))?;
    let size = ViewerSize {
        width: shown.pixel_width,
        height: shown.pixel_height,
        scale: scale.unwrap_or_else(|| shown.pixels_per_unit()),
        refresh_hz: 0,
    };
    Some(size.display_mode(true))
}

/// Blocking: what the person has to allow before this computer can give a window away. On Windows
/// that is the virtual display. Whether it still works takes seconds to find out, and shows when
/// the unseen screen opens.
fn permitted(node: &Node) -> Result<(), String> {
    #[cfg(windows)]
    if node.settings().display_confirmation.is_none() {
        return Err(crate::display_driver::UNCONFIRMED.into());
    }
    #[cfg(target_os = "macos")]
    {
        request::verify_local_source(node)?;
        if crate::agent_api::permission_state(node, crate::api::PermissionKind::Accessibility)
            != oink_foundation::input::PermissionState::Granted
        {
            return Err("accessibility_required".into());
        }
    }
    Ok(())
}

/// Blocking: opens the unseen screen with the resolution of the monitor that will show the
/// first window, as far as it is known.
fn open_unseen(
    node: &Node,
    peer: DeviceId,
    monitor: Option<&str>,
    dragged: Option<&WindowInfo>,
    active: &impl Fn() -> Result<(), String>,
) -> Result<Unseen, String> {
    let mode = node
        .canvas_displays(peer)
        .and_then(|displays| monitor_mode(&displays, monitor, None))
        .ok_or(request::INTERRUPTED)?;
    let _change = places::Change::begin();
    if let Some(window) = dragged {
        places::take(window);
    }
    // Windows counts its modes in pixels. With them it need not change the mode again below.
    let size = if cfg!(windows) { mode.pixels } else { mode.points };
    let (mut screen, _) = ExtendedScreen::open(node, peer, size, true, active)?;
    active()?;
    let monitors = monitors_around(node, &screen);
    let _observation = lock(&node.inner.profiles.native.observation_gate);
    let (rect, _) = screen.resize(node, mode, DEFAULT_VIDEO_FPS, None, || active().is_ok())?;
    if !capture::is_extended_display(screen.display_id()) {
        return Err(screen::IDENTITY_LOST.into());
    }
    Ok(Unseen {
        screen,
        monitors,
        rect,
        pixels: mode.pixels,
    })
}

/// Blocking: moves a window onto the unseen screen and starts its picture. Says last where the
/// window stood. A window that cannot stay there goes back.
fn place_window(
    window: &WindowInfo,
    display: WindowRect,
    (slot, revision): (usize, u64),
    sender: &WindowSender,
    allowed: &impl Fn() -> bool,
) -> Result<(Standing, WindowRect), String> {
    if !allowed() {
        return Err(request::INTERRUPTED.into());
    }
    places::take(window);
    // The window may have been closed during the first negotiation.
    // Recheck just the original process and window.
    let selected = capture::window_info(window).ok_or(UNAVAILABLE)?;
    let home = capture::move_window_to_display(&selected, display).map_err(|e| format!("{UNAVAILABLE} ({e})"))?;
    let placed = (|| {
        let w = capture::window_info(&selected)
            .filter(|w| on_screen(w.rect, display))
            .ok_or(UNAVAILABLE)?;
        let standing = Standing::look(w, revision).ok_or(UNAVAILABLE)?;
        if !allowed() {
            return Err(request::INTERRUPTED);
        }
        sender
            .start_slot(slot, &standing.window, standing.geometry)
            .map_err(|error| {
                tracing::warn!(slot,%error,"independent capture refused");
                UNAVAILABLE
            })?;
        Ok((standing, home))
    })();
    if placed.is_err() {
        capture::restore_window(&selected, home);
    }
    placed.map_err(str::to_owned)
}

/// A window that goes to `peer`. The first one of a connection waits for it.
fn outgoing(peer: DeviceId, id: String, standing: Standing, first: bool) -> App {
    let frame = standing.window.rect;
    let (source_window, geometry) = standing.in_points();
    let mut app = App::new(WindowSession {
        id,
        peer,
        source_window,
        geometry,
        direction: WindowDirection::Source,
        state: if first {
            WindowState::Connecting
        } else {
            WindowState::Ready
        },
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
        interrupted: false,
    });
    app.frame = frame;
    app
}

impl Owner {
    pub(in crate::window_share) async fn open_apps(&mut self, peer: DeviceId) -> ApiResult<WindowSession> {
        if !self.streams.independent(peer, true) {
            return Err(unavailable(UNSUPPORTED));
        }
        if let Some(reason) = self.conflict(peer, WindowDirection::Source, false) {
            return Err(state_error(reason));
        }
        if self.apps.source_active() {
            return Err(state_error(BUSY));
        }
        let mut source = Source::new(self.host(peer)?, false);
        let node = self.node.clone();
        let unseen = tokio::task::spawn_blocking(move || -> Result<_, String> {
            permitted(&node)?;
            let active = || {
                if request::source_paused(&node) {
                    Err(request::PAUSED.into())
                } else {
                    Ok(())
                }
            };
            open_unseen(&node, peer, None, None, &active)
        })
        .await
        .map_err(|e| unavailable(e.to_string()))?
        .map_err(unavailable)?;
        source.stand(unseen);
        let marker = source.marker.clone();
        self.bind(peer);
        self.apps.source = Some(source);
        if request::source_paused(&self.node) || !self.streams.independent(peer, true) {
            self.close_side(WindowDirection::Source, Some(request::INTERRUPTED.into()), false)
                .await;
            return Err(unavailable(request::INTERRUPTED));
        }
        self.publish_app(&marker);
        Ok(marker)
    }

    /// The desktop of the independent windows, before its screen is open.
    fn host(&self, peer: DeviceId) -> ApiResult<WindowSession> {
        let name = self.node.device_name(self.node.id());
        let mut marker = placeholder(peer, session_id()?, &name, WindowDirection::Source);
        marker.display = false;
        marker.source_window.id = u32::MAX;
        marker.source_window.title = "Independent windows".into();
        Ok(marker)
    }

    /// A free slot of an open media connection for a window of `application`, or None when it
    /// takes another connection.
    fn vacant_slot(&self, peer: DeviceId, application: &str) -> Result<Option<(usize, usize)>, &'static str> {
        let groups = self
            .apps
            .source
            .as_ref()
            .map(|s| s.groups.as_slice())
            .unwrap_or_default();
        let connections = groups.iter().map(|group| {
            let usable: [bool; WINDOW_SLOTS] = std::array::from_fn(|slot| group.sender.available(slot));
            (group.id.as_str(), usable)
        });
        let apart = self.streams.connection_per_application(peer, true);
        let vacant = free_slot(connections, &self.apps.windows, apart.then_some(application));
        if self.apps.windows.len() >= MAX_INDEPENDENT_WINDOWS
            || (vacant.is_none() && groups.len() >= self.streams.window_groups(peer, true))
        {
            return Err(LIMIT);
        }
        Ok(vacant)
    }

    /// Takes the vacant slot, or the first one of another media connection.
    async fn take_slot(&mut self, peer: DeviceId, vacant: Option<(usize, usize)>) -> ApiResult<Slot> {
        let addr = self
            .node
            .links()?
            .links()
            .by_peer(peer)
            .and_then(|l| l.remote_address)
            .ok_or_else(|| unavailable(request::INTERRUPTED))?;
        let source = self.apps.source.as_mut().unwrap();
        let (group, index, sdp) = if let Some((group, index)) = vacant {
            (group, index, None)
        } else {
            let (next, sdp) = MediaGroup::connect(addr).await?;
            source.groups.push(next);
            (source.groups.len() - 1, 0, Some(sdp))
        };
        let media = &mut source.groups[group];
        let revision = media.next_revision(index);
        media.serial += 1;
        {
            let mut updates = lock(&media.updates);
            updates.anchor[index] = None;
            updates.failed[index] = false;
        }
        Ok(Slot {
            group,
            index,
            id: format!("{}{:06x}a{index}", media.id, media.serial),
            revision,
            sender: Arc::clone(&media.sender),
            sdp,
        })
    }

    pub(in crate::window_share) async fn send_app(&mut self, peer: DeviceId, id: u32, pid: i32) -> ApiResult<()> {
        let source = self
            .apps
            .source
            .as_ref()
            .filter(|s| s.marker.peer == peer)
            .ok_or_else(|| state_error(UNAVAILABLE))?;
        if self.apps.recovery.is_some()
            || !self.streams.independent(peer, true)
            || request::source_paused(&self.node)
            || !lock(&self.handle.catalog).accepts(&source.marker.id)
        {
            return Err(unavailable(request::INTERRUPTED));
        }
        if self
            .apps
            .windows_in(WindowDirection::Source)
            .any(|s| s.session.view.source_window.id == id)
        {
            return Err(state_error(UNAVAILABLE));
        }
        if self.apps.negotiating() {
            return Err(state_error(CONNECTING));
        }
        let screen = source.screen.as_ref().ok_or_else(|| state_error(UNAVAILABLE))?;
        let (display, display_id) = (source.marker.geometry.rect, lock(screen).display_id());
        let marker = source.marker.id.clone();
        let selected = WindowInfo {
            id,
            pid,
            app_name: String::new(),
            title: String::new(),
            rect: display,
        };
        let selected = tokio::task::spawn_blocking(move || capture::window_info(&selected))
            .await
            .ok()
            .flatten()
            .ok_or_else(|| unavailable(UNAVAILABLE))?;
        let vacant = self.vacant_slot(peer, &selected.app_name).map_err(state_error)?;
        let slot = self.take_slot(peer, vacant).await?;
        let (node, catalog) = (self.node.clone(), self.handle.catalog.clone());
        let (sender, place) = (Arc::clone(&slot.sender), (slot.index, slot.revision));
        let opened = tokio::task::spawn_blocking(move || {
            let allowed = || {
                !request::source_paused(&node)
                    && lock(&catalog).accepts(&marker)
                    && capture::is_extended_display(display_id)
            };
            place_window(&selected, display, place, &sender, &allowed)
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
        let first = self.apps.windows_in(WindowDirection::Source).next().is_none();
        let source = self.apps.source.as_mut().unwrap();
        let (standing, home) = match opened {
            Ok(ok) => ok,
            Err(error) => {
                if slot.sdp.is_some() {
                    source.groups.remove(slot.group).sender.close().await;
                }
                tracing::warn!(slot=slot.index,reason=%error,"unable to send window");
                return Err(unavailable(UNAVAILABLE));
            }
        };
        let scale = standing.scale;
        let mut app = outgoing(peer, slot.id, standing, slot.sdp.is_some());
        app.original = Some(home);
        app.picker_offer = first;
        let view = app.session.view.clone();
        self.apps.windows.push(app);
        let action = Action::AppOffer {
            id: view.id.clone(),
            window: view.source_window.clone(),
            geometry: view.geometry,
            sdp: slot.sdp,
            held: None,
        };
        if request::source_paused(&self.node)
            || !lock(&self.handle.catalog).accepts(&source.marker.id)
            || self.streams.send(peer, &action).is_err()
        {
            self.close_app(&view.id, Some(request::INTERRUPTED.into()), false).await;
            return Err(unavailable(request::INTERRUPTED));
        }
        slot.sender.publish_slot(slot.index);
        tracing::info!(
            slot = slot.index,
            width = view.geometry.width,
            height = view.geometry.height,
            scale,
            "independent window sent"
        );
        self.publish_app(&view);
        self.send_icon(&view).await;
        Ok(())
    }

    /// What a shared application opens on the unseen screen, another document for example, goes to
    /// the viewer like the first window. When it cannot, it goes to a screen that is seen. So does
    /// the window of another application, a browser that opens a link: nobody has sent it.
    async fn share_new_window(&mut self) {
        let Some(source) = self.apps.source.as_mut() else {
            return;
        };
        source.look_at = Instant::now() + LOOK;
        let (peer, display) = (source.marker.peer, source.marker.geometry.rect);
        let shared = self.apps.windows.iter();
        let shared = shared.map(|app| (app.session.view.source_window.clone(), app.original));
        let stuck = source.stuck.iter().map(|window| (window.clone(), None));
        let known: Vec<_> = shared.chain(stuck).collect();
        let mut monitors = source.monitors.clone();
        monitors.sort_by_key(|monitor| !monitor.is_primary);
        let monitors = monitors.into_iter().map(|monitor| WindowRect {
            x: monitor.bounds.x,
            y: monitor.bounds.y,
            width: monitor.bounds.w,
            height: monitor.bounds.h,
        });
        let monitors: Vec<_> = monitors.collect();
        let shown: Vec<_> = self
            .apps
            .windows
            .iter()
            .map(|app| app.session.view.source_window.id)
            .collect();
        let found = tokio::task::spawn_blocking(move || {
            // The viewer shows them all at once.
            capture::onto_stage(&shown);
            let window = capture::window_on(display, |window| home_beside(window, &known, &monitors).is_some())?;
            let (home, shared) = home_beside(&window, &known, &monitors)?;
            Some((window, home, shared))
        })
        .await;
        let Some((window, home, shared)) = found.ok().flatten() else {
            return;
        };
        let sent = if shared {
            Some(self.send_app(peer, window.id, window.pid).await)
        } else {
            None
        };
        if let Some(Ok(())) = sent {
            if let Some(app) = self.apps.windows.last_mut() {
                app.original = Some(home);
            }
            return;
        }
        tracing::info!(
            shared,
            ?sent,
            "a new window on the unseen screen stays on this computer"
        );
        let left = window.clone();
        let moved = tokio::task::spawn_blocking(move || capture::restore_window(&left, home)).await;
        if !moved.unwrap_or_default()
            && let Some(source) = self.apps.source.as_mut()
        {
            source.stuck.push(window);
        }
    }

    /// The viewer shows a window under the icon of its application. It follows
    /// the offer, as both together can exceed one message. A window works
    /// without it.
    async fn send_icon(&mut self, view: &WindowSession) {
        if !self.streams.window_carry(view.peer, true) {
            return;
        }
        let window = view.source_window.clone();
        if let Ok(Some(png)) = tokio::task::spawn_blocking(move || application_icon(&window)).await {
            let id = view.id.clone();
            let _ = self.streams.send(view.peer, &Action::AppIcon { id, png });
        }
    }

    pub(super) async fn app_control(&mut self, index: usize, action: Action) {
        let Some(source) = &mut self.apps.source else { return };
        let app = &mut self.apps.windows[index];
        let v = &app.session.view;
        let Some(sender) = source.sender(&v.id) else {
            return;
        };
        let slot = independent_slot(&v.id).unwrap();
        match action {
            Action::Answer { id, sdp } if v.state == WindowState::Connecting => {
                let answer = tokio::time::timeout(Duration::from_secs(10), sender.answer(sdp)).await;
                if !matches!(answer, Ok(Ok(()))) {
                    self.close_app(&id, Some("Window negotiation failed".into()), true)
                        .await;
                    return;
                }
                app.session.view.state = WindowState::Ready;
                self.publish_app(&self.apps.windows[index].session.view);
            }
            Action::ViewerSize { size, .. } if app.session.viewer != Some(size) => {
                app.session.viewer = Some(size);
                app.settle();
            }
            Action::ViewerPlace { place, .. } => {
                let moved = v.place.as_ref().is_none_or(|old| old.monitor != place.monitor);
                app.session.view.place = Some(place);
                if moved {
                    app.settle();
                }
            }
            Action::AppVisibility { visible, focused, .. } => {
                let session_id = v.id.clone();
                app.minimized.back |= app.viewed(visible, focused);
                let display_frame = visible && app.missing_since.is_none();
                if visible {
                    app.probe_at = Instant::now();
                }
                if focused && visible {
                    source.focus(&session_id);
                } else {
                    sender.blur(slot);
                }
                if !focused || !visible {
                    app.session.input_active = false;
                    app.point = None;
                    self.input(InputCommand::WindowShareRelease {
                        session_id: session_id.clone(),
                    });
                }
                let _ = tokio::task::spawn_blocking(move || sender.set_visible(slot, display_frame)).await;
            }
            Action::Input { input } => self.app_input(index, input).await,
            _ => {}
        }
    }

    async fn app_input(&mut self, index: usize, input: WindowInput) {
        let app = &self.apps.windows[index];
        let v = &app.session.view;
        let peer = v.peer;
        if !input_admitted(v, app.session.last_input, self.node.id(), peer, &input)
            || !self.origin_current(peer, input.origin)
        {
            return;
        }
        let id = v.id.clone();
        let geometry = app.on_desktop();
        let window = v.source_window.clone();
        let active = app.session.input_active;
        let release = release_only(&input.event);
        let dragging = self.node.input_thread().is_ok_and(|t| t.status().dnd_active);
        let stop = app.missing_since.is_some()
            || matches!(input.event, WindowInputEvent::Release)
            || drag_blocks_input(dragging, &input.event)
            || app.visibility.is_some_and(|(vis, _)| !vis)
            || (!active && release);
        let app = &mut self.apps.windows[index];
        app.session.last_input = input.sequence;
        if stop {
            app.session.input_active = false;
            app.point = None;
            self.input(InputCommand::WindowShareRelease { session_id: id });
            return;
        }
        let point = if let WindowInputEvent::Pointer { u, v } = input.event {
            app.point = Some(app.under(u, v));
            None
        } else if matches!(
            input.event,
            WindowInputEvent::Button { pressed: true, .. }
                | WindowInputEvent::Scroll { .. }
                | WindowInputEvent::Gesture { .. }
        ) && !release
        {
            let Some(p) = app.point else {
                return;
            };
            Some(p)
        } else {
            None
        };
        let check = !active || (!release && !matches!(input.event, WindowInputEvent::Pointer { .. }));
        if check {
            let ok = tokio::task::spawn_blocking(move || {
                if !capture::ensure_window_focus(&window, geometry.rect) {
                    return false;
                }
                point.is_none_or(|(x, y)| capture::window_takes(&window, x, y))
            })
            .await
            .unwrap_or(false);
            if !ok {
                self.apps.windows[index].session.input_active = false;
                self.input(InputCommand::WindowShareRelease { session_id: id });
                return;
            }
        }
        if request::source_paused(&self.node) {
            return;
        }
        let catalog = lock(&self.handle.catalog);
        if !catalog.accepts(&id) {
            return;
        }
        if !active {
            for a in &mut self.apps.windows {
                a.session.input_active = false;
            }
            self.apps.windows[index].session.input_active = true;
            if let Some(source) = &self.apps.source {
                source.focus(&id);
            }
            self.input(InputCommand::WindowShareSource {
                session_id: id.clone(),
                peer,
                geometry,
            });
        }
        let opens = matches!(
            input.event,
            WindowInputEvent::Key { .. } | WindowInputEvent::ResolvedKey { .. } | WindowInputEvent::Button { .. }
        );
        self.input(InputCommand::WindowShareInput(input));
        if opens && let Some(sender) = self.apps.source.as_ref().and_then(|source| source.sender(&id)) {
            sender.look(independent_slot(&id).unwrap(), OPENS);
        }
    }
    pub(in crate::window_share) async fn poll_apps(&mut self) {
        if self.apps.recovery.is_some() {
            return;
        }
        let Some(source) = self.apps.source.as_mut() else {
            return;
        };
        let peer = source.marker.peer;
        let display = source.marker.geometry.rect;
        if request::source_paused(&self.node) || lock(&self.handle.catalog).blocked(&source.marker.id) {
            return;
        }
        if source.placing.as_ref().is_some_and(|placing| placing.finished()) {
            self.window_arrived().await;
            return;
        }
        let mut close = vec![];
        // A track reports a geometry anchor only once. Drain and retain the
        // entire batch even if the control lane fails during the first send.
        let mut interrupted = false;
        for group in &source.groups {
            let updates = std::mem::take(&mut *lock(&group.updates));
            for app in &mut self.apps.windows {
                let v = &mut app.session.view;
                if independent_group(&v.id) != Some(group.id.as_str()) {
                    continue;
                }
                let slot = independent_slot(&v.id).unwrap();
                if updates.interrupted || updates.failed[slot] {
                    tracing::warn!(slot, transport = updates.interrupted, "independent media path ended");
                    close.push((
                        v.id.clone(),
                        if updates.interrupted {
                            request::INTERRUPTED
                        } else {
                            UNAVAILABLE
                        },
                    ));
                    continue;
                }
                if let Some(g) = updates.anchor[slot]
                    && g.rtp_timestamp.is_some()
                    && g.revision == v.geometry.revision
                    && geometry_newer(v.geometry, g)
                {
                    // The rest of it is known, and here in the units of this desktop.
                    v.geometry.rtp_timestamp = g.rtp_timestamp;
                    app.dragged = false;
                    if !interrupted
                        && self
                            .streams
                            .send(
                                peer,
                                &Action::Geometry {
                                    id: v.id.clone(),
                                    geometry: v.geometry,
                                    source_display_key: None,
                                },
                            )
                            .is_err()
                    {
                        tracing::warn!(slot, "independent geometry could not be posted");
                        interrupted = true;
                    }
                    lock(&self.handle.catalog).publish(v);
                    self.node.emit(ApiEvent::WindowShare { session: v.clone() });
                }
            }
        }
        for (id, reason) in close {
            let reason = (reason != UNAVAILABLE || !self.vanished(&id).await).then(|| reason.into());
            self.close_app(&id, reason, !interrupted).await;
        }
        if interrupted {
            self.interrupted_control().await;
            return;
        }
        let source = self.apps.source.as_mut().unwrap();
        // Its first window is still on its way.
        let Some(screen) = &source.screen else {
            return;
        };
        let now = Instant::now();
        if now.duration_since(source.watch) >= WATCH {
            source.watch = now;
            let active: usize = source.groups.iter().map(|g| g.sender.active_count()).sum();
            for g in &source.groups {
                g.sender.set_competing(active > 1);
            }
            // Other monitors have another far corner. Where the system puts the screen instead
            // does not count here, or a refused place would be asked for again and again.
            let monitors = monitors_around(&self.node, &lock(screen));
            if monitors != source.monitors && !button_held(&self.node) {
                source.monitors = monitors;
                let (node, screen) = (self.node.clone(), Arc::clone(screen));
                let _ = tokio::task::spawn_blocking(move || {
                    let _observation = lock(&node.inner.profiles.native.observation_gate);
                    lock(&screen).place(&node, None)
                })
                .await;
            }
            let (bound, dedicated, bounds) = {
                let screen = lock(screen);
                (
                    screen.verify_binding().is_ok(),
                    capture::is_extended_display(screen.display_id()),
                    screen.bounds(),
                )
            };
            // A system that is busy for some seconds answers too late, and that is no answer.
            source.missing = if bound && dedicated { 0 } else { source.missing + 1 };
            if source.missing == MISSING || !request::recording::allowed() {
                self.close_side(WindowDirection::Source, Some(screen::IDENTITY_LOST.into()), true)
                    .await;
                return;
            }
            if source.missing > 0 {
                tracing::warn!(
                    bound,
                    dedicated,
                    looks = source.missing,
                    "the unseen screen was not found"
                );
                return;
            }
            if let Ok(rect) = bounds
                && rect != display
            {
                source.reposition(rect);
                self.publish_app(&self.apps.source.as_ref().unwrap().marker);
            }
        }
        // A new window may still hang on the pointer, for example a tab that becomes one. Without a
        // shared window an application can still open where its last one stood. What the system has
        // put there goes back first.
        let looks = !places::settling() && self.apps.source.as_ref().is_some_and(|source| source.look_at <= now);
        if looks && !self.apps.negotiating() && !button_held(&self.node) {
            self.share_new_window().await;
            return;
        }
        let source = self.apps.source.as_mut().unwrap();
        if let Some(look) = source.look.take_if(|look| look.task.is_finished()) {
            let id = look.id.clone();
            if let Err(error) = self.looked(look).await {
                self.close_app(&id, error, true).await;
            }
            if self.apps.recovery.is_some() {
                return;
            }
        } else if source.look.is_some() {
            return;
        }
        // Never run every application's AX query at once. Check one due window
        // after the other; the earliest deadline also gives each background window
        // a turn. A dragged window has no place here before it arrives.
        let due_index = self
            .apps
            .windows
            .iter()
            .enumerate()
            .filter(|(_, app)| {
                app.session.view.state == WindowState::Ready && app.original.is_some() && app.probe_at <= now
            })
            .min_by_key(|(_, app)| app.probe_at)
            .map(|(i, _)| i);
        if let Some(index) = due_index {
            let app = &mut self.apps.windows[index];
            let idle =
                matches!(app.visibility, Some((false, _))) || (app.missing_since.is_some() && !app.minimized.back);
            app.probe_at = now + if idle { Duration::from_secs(1) } else { WATCH };
            self.look_at(index).await;
        }
    }

    /// Whether the window is closed, which ends its picture too and is no failure.
    async fn vanished(&mut self, id: &str) -> bool {
        let Some(index) = self.apps.index(id) else {
            return false;
        };
        let window = self.apps.windows[index].session.view.source_window.clone();
        let absence = tokio::task::spawn_blocking(move || capture::absence(&window)).await;
        let closed = matches!(absence, Ok(Absence::Closed));
        if closed {
            self.apps.windows[index].original = None;
        }
        closed
    }

    /// The size in points at which a window fills its viewer, once the viewer has settled. The
    /// unseen screen first takes the mode of the monitor that shows its only window. With
    /// several windows it stays as it is, because a new mode moves everything on it.
    async fn requested_points(&mut self, index: usize) -> Option<(f64, f64)> {
        let alone = self.apps.windows_in(WindowDirection::Source).count() == 1;
        let source = self.apps.source.as_mut()?;
        let screen = source.screen.as_ref()?;
        let app = &mut self.apps.windows[index];
        let v = &app.session.view;
        let size = app.session.viewer?;
        // One that is away would not move along with the screen.
        if matches!(app.visibility, Some((false, _)))
            || app.missing_since.is_some()
            || app.resize_after.is_none_or(|at| at > Instant::now())
        {
            return None;
        }
        let monitor = v.place.as_ref().map(|place| place.monitor.as_str());
        let displays = self.node.canvas_displays(v.peer)?;
        let mode = monitor_mode(&displays, monitor, Some(size.scale))?;
        let refit = alone && !lock(screen).matches(mode, DEFAULT_VIDEO_FPS);
        // A window may hang on the pointer. Do not move the screen from under it.
        if refit && button_held(&self.node) {
            return None;
        }
        app.resize_after = None;
        if refit {
            let display = source.marker.geometry.rect;
            let (node, screen, window) = (self.node.clone(), Arc::clone(screen), v.source_window.clone());
            let resized = tokio::task::spawn_blocking(move || -> Result<_, String> {
                let _change = places::Change::begin();
                let stands =
                    |display: WindowRect| capture::observed_window(&window).is_some_and(|w| on_screen(w.rect, display));
                let stood = stands(display);
                let (rect, _) = {
                    let _observation = lock(&node.inner.profiles.native.observation_gate);
                    let active = || !request::source_paused(&node);
                    lock(&screen).resize(&node, mode, DEFAULT_VIDEO_FPS, None, active)?
                };
                // A smaller screen can leave the window outside.
                if stood && !stands(rect) {
                    let _ = capture::move_window_to_display(&window, rect);
                }
                Ok(rect)
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            match resized {
                Ok(rect) => {
                    source.reposition(rect);
                    (source.marker.geometry.width, source.marker.geometry.height) = mode.pixels;
                    self.publish_app(&self.apps.source.as_ref().unwrap().marker);
                }
                // The screen keeps its previous mode and the windows continue.
                Err(error) => tracing::warn!(%error, "independent window screen resize failed"),
            }
        }
        let points = |pixels: u32| (f64::from(pixels) / f64::from(mode.density)).round();
        Some((points(size.width), points(size.height)))
    }

    /// Begins to look where the window stands, or why it cannot be seen. [`Self::looked`] follows.
    async fn look_at(&mut self, index: usize) {
        let requested = self.requested_points(index).await;
        // The title bar in the picture moves the window here. Leave it alone while it is held.
        let place = (!button_held(&self.node)).then(|| self.apps.place_in_row(index));
        let source = self.apps.source.as_mut().unwrap();
        let app = &self.apps.windows[index];
        let v = &app.session.view;
        let display = source.marker.geometry.rect;
        let old = v.source_window.clone();
        let back = app.minimized.back;
        let parked = app.parked;
        let began = Instant::now();
        let task = tokio::task::spawn_blocking(move || {
            let mut observed = capture::observed_window(&old);
            // Before another size, which keeps the corner. A window that does not go is not asked
            // again.
            if let Some(place) = place
                && let Some(current) = observed.as_ref().filter(|w| on_screen(w.rect, display))
                && parked != Some((current.rect, display, place))
                && capture::park_window(current, place)
            {
                observed = capture::observed_window(&old);
            }
            if let Some((w, h)) = requested
                && let Some(current) = observed.as_ref().filter(|w| on_screen(w.rect, display))
                && w >= 100.
                && h >= 60.
            {
                let scale = capture::window_scale(current);
                let (w, h) = ((w * scale).round(), (h * scale).round());
                if (current.rect.width - w).abs() > 1. || (current.rect.height - h).abs() > 1. {
                    capture::resize_window(current, w, h);
                    observed = capture::observed_window(&old);
                }
            }
            if place.is_some()
                && let Some(current) = observed.as_ref().filter(|w| on_screen(w.rect, display))
            {
                capture::gather_dialog(current);
            }
            let mut absence = observed.is_none().then(|| capture::absence(&old));
            match absence {
                Some(Absence::Minimized) if back => capture::unminimize_window(&old),
                Some(Absence::Closed | Absence::Unclear) if capture::leave_full_screen(display) => {
                    absence = Some(Absence::Unclear);
                }
                _ => {}
            }
            (observed, absence)
        });
        source.look = Some(Look {
            id: v.id.clone(),
            began,
            display,
            requested,
            place,
            back,
            task,
        });
    }

    /// After an interruption, for a window that this computer shares.
    pub(super) fn renew_picture(&mut self, index: usize) {
        let app = &mut self.apps.windows[index];
        let Some(source) = self.apps.source.as_mut() else {
            return;
        };
        let session_id = app.session.view.id.clone();
        // One that is still on its way to the unseen screen has no picture yet.
        let Some(group) = source.group_index(&session_id).filter(|_| app.original.is_some()) else {
            return;
        };
        let (group, slot) = (&mut source.groups[group], independent_slot(&session_id).unwrap());
        let next = WindowGeometry {
            revision: group.next_revision(slot),
            ..resume::renewed(app.on_desktop())
        };
        if group.sender.resize_slot(slot, next).is_err() {
            return;
        }
        let rect = app.session.view.geometry.rect;
        app.session.view.geometry = WindowGeometry { rect, ..next };
        // The viewer has let go of all input. This side may not have noticed the interruption.
        app.point = None;
        app.session.input_active = false;
        self.input(InputCommand::WindowShareRelease { session_id });
    }

    async fn looked(&mut self, look: Look) -> Result<(), Option<String>> {
        let Look {
            display,
            requested,
            place,
            back,
            ..
        } = look;
        let (observed, absence) = look.task.await.unwrap_or((None, Some(Absence::Unclear)));
        let Some(index) = self.apps.index(&look.id) else {
            return Ok(());
        };
        let source = self.apps.source.as_mut().unwrap();
        let app = &mut self.apps.windows[index];
        let now = Instant::now();
        // The unseen screen has moved since, or the connection was interrupted.
        if display != source.marker.geometry.rect || app.missing_since.is_some_and(|since| look.began < since) {
            app.probe_at = now;
            return Ok(());
        }
        let s = &mut app.session;
        let v = &s.view;
        let slot = independent_slot(&v.id).unwrap();
        let group_index = source
            .group_index(&v.id)
            .ok_or_else(|| Some(request::INTERRUPTED.into()))?;
        let group = &mut source.groups[group_index];
        let on_display = observed.as_ref().is_some_and(|w| on_screen(w.rect, display));
        if !on_display {
            // AX may be unavailable during a Space transition. Stop updating
            // the remote picture and withdraw input until identity is certain.
            if requested.is_some() {
                app.resize_after = Some(now + WATCH);
            }
            let missing = app.missing_since.map(|since| now.saturating_duration_since(since));
            if gone(missing.unwrap_or_default(), absence) {
                // Respect a deliberate move home. A vanished window must
                // never be restored on a subsequently reused window number.
                // A hidden one still has to leave the unseen screen.
                if absence != Some(Absence::Hidden) {
                    app.original = None;
                }
                tracing::info!(slot, ?absence, "independent window closed or returned by source");
                return Err(None);
            }
            if absence == Some(Absence::Minimized) && !back {
                // An earlier viewer cannot be told and keeps the still picture.
                let action = Action::AppMinimized { id: v.id.clone() };
                app.minimized.tell(|| self.streams.send(v.peer, &action).is_ok());
            }
            // The wait begins anew while nobody can tell. The end of a full screen takes seconds too.
            if missing.is_none() || absence == Some(Absence::Unclear) {
                app.missing_since = Some(now);
            }
            if missing.is_none() {
                tracing::info!(slot, ?absence, "independent window observation suspended");
                s.input_active = false;
                app.point = None;
                let id = v.id.clone();
                let sender = Arc::clone(&group.sender);
                let _ = tokio::task::spawn_blocking(move || sender.set_visible(slot, false)).await;
                self.input(InputCommand::WindowShareRelease { session_id: id });
            }
            return Ok(());
        }
        let window = observed.expect("on-screen observation has bounds");
        // A sheet can come late, and a menu without an input from the viewer.
        group.sender.look(slot, Duration::ZERO);
        app.minimized = Minimized::default();
        if let Some(place) = place {
            app.parked = in_place((window.rect, display, place), requested.is_some());
        }
        if app.missing_since.take().is_some() {
            tracing::info!(slot, "independent window observation restored");
            if !matches!(app.visibility, Some((false, _)))
                && !request::source_paused(&self.node)
                && source
                    .screen
                    .as_ref()
                    .is_some_and(|screen| capture::is_extended_display(lock(screen).display_id()))
                && request::recording::allowed()
            {
                let sender = Arc::clone(&group.sender);
                let _ = tokio::task::spawn_blocking(move || sender.set_visible(slot, true)).await;
                // A pointer sample sent while AX was unconfirmed was deliberately
                // discarded. Ask for a fresh sample only for unchanged bounds.
                if app.frame == window.rect
                    && v.geometry.rtp_timestamp.is_some()
                    && self
                        .streams
                        .send(
                            v.peer,
                            &Action::Geometry {
                                id: v.id.clone(),
                                geometry: v.geometry,
                                source_display_key: None,
                            },
                        )
                        .is_err()
                {
                    self.interrupted_control().await;
                    return Ok(());
                }
            }
        }
        if app.frame == window.rect && requested.is_none() {
            return Ok(());
        }
        let mut standing = Standing::look(window, group.revision[slot] + 1).ok_or_else(|| Some(UNAVAILABLE.into()))?;
        let g = &mut standing.geometry;
        if let Some(size) = s.viewer {
            let (w, h) = (g.width, g.height);
            (g.width, g.height) = encode_size(
                (w, h),
                Some(ViewerSize {
                    width: w.min(size.width),
                    height: h.min(size.height),
                    ..size
                }),
            );
        }
        if app.frame == g.rect && v.geometry.width == g.width && v.geometry.height == g.height {
            return Ok(());
        }
        group.next_revision(slot);
        let (sender, g) = (Arc::clone(&group.sender), *g);
        tokio::task::spawn_blocking(move || sender.resize_slot(slot, g))
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(|| Some(UNAVAILABLE.into()))?;
        app.stand(standing);
        app.point = None;
        app.session.input_active = false;
        let view = app.session.view.clone();
        self.input(InputCommand::WindowShareRelease {
            session_id: view.id.clone(),
        });
        self.publish_app(&view);
        if self
            .streams
            .send(
                view.peer,
                &Action::Geometry {
                    id: view.id.clone(),
                    geometry: view.geometry,
                    source_display_key: None,
                },
            )
            .is_err()
        {
            self.interrupted_control().await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> WindowRect {
        WindowRect { x, y, width, height }
    }

    /// A window on this desktop whose picture has a slot of a connection.
    fn sent((connection, slot): (u8, usize), application: &str, rect: WindowRect, scale: f64) -> App {
        let standing = Standing {
            window: WindowInfo {
                id: 7,
                pid: 8,
                app_name: application.into(),
                title: String::new(),
                rect,
            },
            geometry: WindowGeometry {
                revision: 1,
                rtp_timestamp: None,
                rect,
                width: rect.width as u32,
                height: rect.height as u32,
            },
            scale,
        };
        let id = format!("af{connection:022x}000001a{slot}");
        outgoing(DeviceId([4; 32]), id, standing, false)
    }

    #[test]
    fn one_missing_sample_or_a_shelved_but_live_window_does_not_close_the_track() {
        let elsewhere = None;
        assert!(!gone(WATCH, elsewhere));
        assert!(gone(WINDOW_GRACE, elsewhere));
        for absence in [Absence::Unclear, Absence::Minimized] {
            assert!(!gone(Duration::from_secs(90), Some(absence)));
        }
        // A program can hide its window for a moment, or for good in the notification area.
        assert!(!gone(WATCH, Some(Absence::Hidden)));
        assert!(gone(WINDOW_GRACE, Some(Absence::Hidden)));
        assert!(gone(WINDOW_GRACE, Some(Absence::Closed)));
        // A Mac can lose sight of a window for a moment. On Windows it is closed.
        assert_eq!(gone(Duration::ZERO, Some(Absence::Closed)), cfg!(windows));
    }

    #[test]
    fn a_window_that_took_another_size_is_put_into_its_corner_once_more() {
        let stands = (rect(6200., 3400., 1000., 700.), rect(5000., 3000., 2560., 1440.), 0);
        assert_eq!(in_place(stands, true), None);
        assert_eq!(in_place(stands, false), Some(stands));
    }

    #[test]
    fn a_minimized_window_is_told_once_and_comes_back_once() {
        let mut app = sent((1, 0), "Sample", rect(0., 0., 640., 480.), 1.);
        app.viewed(true, true);
        let mut messages = 0;
        let mut look = |app: &mut App, arrives| {
            app.minimized.tell(|| {
                messages += 1;
                arrives
            });
            messages
        };
        // The first message is lost with its connection.
        assert_eq!([false, true, true].map(|arrives| look(&mut app, arrives)), [1, 2, 2]);
        // The viewer's window goes away, and later the person brings it back.
        for (visible, back) in [(true, false), (false, false), (true, true), (true, true)] {
            app.minimized.back |= app.viewed(visible, false);
            assert_eq!(app.minimized.back, back);
        }
        assert_eq!(look(&mut app, true), 2);
        // It has been seen here again, and is minimized once more.
        app.minimized = Minimized::default();
        assert_eq!(look(&mut app, true), 3);
        assert!(!app.minimized.back);
    }

    #[test]
    fn a_new_window_of_a_shared_application_is_found_once_and_belongs_beside_the_first() {
        let window = |id, pid, application: &str, rect| WindowInfo {
            id,
            pid,
            app_name: application.into(),
            title: String::new(),
            rect,
        };
        let unseen = |width, height| rect(5000., 3000., width, height);
        let monitors = [rect(0., 0., 1920., 1080.), rect(-1280., 0., 1280., 1024.)];
        let beside = |window: &WindowInfo, known: &[_]| home_beside(window, known, &monitors);
        let mut known = vec![
            (
                window(1, 10, "Editor", unseen(800., 600.)),
                Some(rect(200., 100., 900., 700.)),
            ),
            (
                window(2, 20, "Browser", unseen(800., 600.)),
                Some(rect(-700., 600., 600., 400.)),
            ),
        ];
        let second = window(3, 10, "Editor", unseen(400., 1300.));
        assert_eq!(beside(&second, &known), Some((rect(224., 24., 400., 1032.), true)));
        let process = window(4, 11, "Editor", unseen(1600., 300.));
        assert_eq!(beside(&process, &known), Some((rect(224., 124., 1600., 300.), true)));
        // It stays on the monitor of the first one.
        let tab = window(5, 20, "Browser", unseen(1000., 700.));
        assert_eq!(beside(&tab, &known), Some((rect(-1024., 300., 1000., 700.), true)));
        // One of another application stays on this computer.
        let link = window(6, 30, "Reader", unseen(800., 600.));
        assert_eq!(beside(&link, &known), Some((rect(224., 124., 800., 600.), false)));
        // The unseen screen begins at the lower right corner of the main one.
        let pushed = window(7, 10, "Editor", rect(1800., 1060., 900., 700.));
        assert_eq!(beside(&pushed, &known), None);
        let maximized = window(8, 10, "Editor", rect(1912., 1072., 1616., 976.));
        assert_eq!(beside(&maximized, &known), Some((rect(224., 80., 1616., 976.), true)));
        assert_eq!(beside(&known[0].0, &known), None);
        // Whether it went to the viewer or could not leave the unseen screen.
        known.push((second.clone(), None));
        assert_eq!(beside(&second, &known), None);
        // The monitor of the first one is gone, or its program has no window any more.
        let main = &monitors[..1];
        let there = home_beside(&tab, &known, main);
        assert_eq!(there, Some((rect(24., 356., 1000., 700.), true)));
        assert_eq!(home_beside(&tab, &[], main), Some((rect(24., 24., 1000., 700.), false)));
        assert_eq!(home_beside(&tab, &known, &[]), None);
    }

    #[test]
    fn a_window_at_150_percent_arrives_in_points_and_is_clicked_at_the_right_pixel() {
        let pixels = rect(3840., 2160., 1200., 900.);
        let mut app = sent((1, 0), "Sample", pixels, 1.5);
        let points = rect(2560., 1440., 800., 600.);
        let view = &app.session.view;
        assert_eq!((view.source_window.rect, view.geometry.rect), (points, points));
        assert_eq!((view.geometry.width, view.geometry.height), (1200, 900));
        assert_eq!(app.on_desktop().rect, pixels);
        assert_eq!(app.under(0., 0.), (3840., 2160.));
        assert_eq!(app.under(1., 1.), (5039., 3059.));

        let next = sent((1, 0), "Sample", rect(3000., 2000., 640., 480.), 1.);
        app.stand(Standing {
            window: next.session.view.source_window.clone(),
            geometry: next.session.view.geometry,
            scale: 2.,
        });
        assert_eq!(app.session.view.geometry.rect, rect(1500., 1000., 320., 240.));
        assert_eq!(app.under(1., 1.), (3639., 2479.));
    }

    #[test]
    fn a_mac_gets_a_connection_for_every_application_and_windows_fills_the_first_one() {
        let ids = [1, 2].map(|connection| format!("af{connection:022x}"));
        let any = rect(0., 0., 640., 480.);
        let mut windows = vec![
            sent((1, 0), "Editor", any, 1.),
            sent((1, 2), "Editor", any, 1.),
            sent((2, 0), "Browser", any, 1.),
        ];
        let free = |windows: &[App], application: Option<&str>| {
            // The second slot of the first connection no longer works.
            let usable = [[true, false, true, true], [true; WINDOW_SLOTS]];
            let connections = ids.iter().map(String::as_str).zip(usable);
            free_slot(connections, windows, application)
        };
        assert_eq!(free(&windows, Some("Editor")), Some((0, 3)));
        assert_eq!(free(&windows, Some("Browser")), Some((1, 1)));
        assert_eq!(free(&windows, Some("Terminal")), None);
        assert_eq!(free(&windows, None), Some((0, 3)));
        windows.push(sent((1, 3), "Editor", any, 1.));
        assert_eq!(free(&windows, Some("Editor")), None);
        assert_eq!(free(&windows, None), Some((1, 1)));
    }

    #[test]
    fn the_smallest_window_stands_in_the_corner_and_the_largest_furthest_from_it() {
        let mut desk = Desk::default();
        for (slot, (width, height)) in [(800., 600.), (1600., 900.), (300., 900.), (800., 600.)]
            .into_iter()
            .enumerate()
        {
            let mut app = sent((1, slot), "Sample", rect(0., 0., width, height), 1.);
            app.original = Some(app.frame);
            desk.windows.push(app);
        }
        let places = |desk: &Desk| (0..4).map(|index| desk.place_in_row(index)).collect::<Vec<_>>();
        assert_eq!(places(&desk), [1, 3, 0, 2]);
        // One that is still on its way leaves no gap.
        desk.windows[2].original = None;
        assert_eq!(places(&desk)[..2], [0, 2]);
    }

    #[test]
    fn the_unseen_screen_has_the_resolution_of_the_monitor_that_shows_its_windows() {
        let monitor = |key: &str, (w, h): (u32, u32), density: u32| DisplayInfo {
            key: key.into(),
            name: key.into(),
            bounds: oink_foundation::Rect::new(0., 0., f64::from(w / density), f64::from(h / density)),
            pixel_width: w,
            pixel_height: h,
            reference_extent: None,
            rotation_deg: 0,
            is_primary: key == "main",
            is_builtin: false,
            is_virtual: false,
        };
        let mode = |points, density, pixels| {
            Some(DisplayMode {
                points,
                density,
                pixels,
            })
        };
        let windows = [monitor("upright", (1440, 2560), 1), monitor("main", (3840, 2160), 1)];
        // The main monitor counts until a window reports another, at 1x until it reports a scale.
        let whole = mode((3840, 2160), 1, (3840, 2160));
        assert_eq!(monitor_mode(&windows, None, None), whole);
        assert_eq!(monitor_mode(&windows, Some("unplugged"), Some(1.25)), whole);
        assert_eq!(
            monitor_mode(&windows, Some("main"), Some(1.5)),
            mode((1920, 1080), 2, (3840, 2160))
        );
        assert_eq!(
            monitor_mode(&windows, Some("upright"), Some(1.)),
            mode((1440, 2560), 1, (1440, 2560))
        );
        // A Mac tells its density at once. A monitor beyond the video limits is fitted into them.
        assert_eq!(
            monitor_mode(&[monitor("main", (2940, 1912), 2)], None, None),
            mode((1470, 956), 2, (2940, 1912))
        );
        assert_eq!(
            monitor_mode(&[monitor("main", (5120, 2880), 2)], None, None),
            mode((1920, 1080), 2, (3840, 2160))
        );
        assert_eq!(monitor_mode(&[], None, None), None);
    }
}
