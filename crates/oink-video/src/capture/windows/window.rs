//! The windows of other programs: the list a person chooses from, the place of
//! a shared window on the extended display and what its input has to know.
//! Everything is in physical pixels of the desktop.
//!
//! A program that hangs must never hold up the caller. Changes are therefore
//! posted to it, and their effect is awaited for a limited time.
mod placement;

pub(super) use placement::Over;

use super::duplication::Dpi;
use crate::capture::{Absence, geometry_at_scale};
use anyhow::{Context, Result, bail};
use oink_foundation::window_share::{WindowGeometry, WindowInfo, WindowRect};
use oink_vdisplay::window::{cloaked, enabled, identity, switchable, top_level};
use placement::{InFront, Kind};
use std::{
    collections::BTreeMap,
    ffi::{OsString, c_void},
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HWND, POINT, RECT},
        Graphics::{
            Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Gdi::{
                GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO,
                MonitorFromRect, MonitorFromWindow,
            },
        },
        Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW},
        System::Threading::{
            GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
        UI::{
            HiDpi::{
                DPI_AWARENESS_PER_MONITOR_AWARE, GetAwarenessFromDpiAwarenessContext, GetDpiForMonitor,
                GetDpiForWindow, GetWindowDpiAwarenessContext, MDT_EFFECTIVE_DPI,
            },
            Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON},
            WindowsAndMessaging::{
                FindWindowExW, GA_ROOT, GW_OWNER, GWL_STYLE, GetAncestor, GetClassNameW, GetCursorPos,
                GetForegroundWindow, GetLastActivePopup, GetWindow, GetWindowLongPtrW, GetWindowPlacement,
                GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed,
                SET_WINDOW_POS_FLAGS, SW_MAXIMIZE, SW_SHOWNOACTIVATE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE,
                SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SetForegroundWindow, SetWindowPos, ShowWindowAsync,
                WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED, WS_THICKFRAME, WindowFromPoint,
            },
        },
    },
    core::{HSTRING, PWSTR},
};

pub(super) const UNAVAILABLE: &str = "window_unavailable: the shared window is no longer available";
const POLL: Duration = Duration::from_millis(20);
/// A second for a program to move or to show its window.
const MOVE: u32 = 50;
/// Input waits for the focus, so give up sooner.
const FOCUS: u32 = 10;

/// Looks for the effect of a posted change until it is there.
pub(super) fn wait(polls: u32, mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..polls {
        if done() {
            return true;
        }
        std::thread::sleep(POLL);
    }
    done()
}

fn area(r: RECT) -> WindowRect {
    WindowRect {
        x: r.left.into(),
        y: r.top.into(),
        width: (r.right - r.left).into(),
        height: (r.bottom - r.top).into(),
    }
}

struct Monitor {
    handle: HMONITOR,
    bounds: WindowRect,
    work: WindowRect,
    dpi: u32,
}

impl Monitor {
    fn read(handle: HMONITOR) -> Option<Self> {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (mut dpi, mut vertical) = (0, 0);
        // SAFETY: a monitor that has gone fails both queries. The outputs are
        // local. The backend is per-monitor aware as a process, on which the
        // reported DPI depends.
        unsafe {
            GetMonitorInfoW(handle, &mut info).ok().ok()?;
            GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dpi, &mut vertical).ok()?;
        }
        Some(Self {
            handle,
            bounds: area(info.rcMonitor),
            work: area(info.rcWork),
            dpi,
        })
    }

    /// The one that shows most of the window, or did before it was minimized.
    fn of(hwnd: HWND) -> Option<Self> {
        // SAFETY: a read-only query.
        Self::read(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) })
    }

    fn under(rect: WindowRect) -> Option<Self> {
        let rect = RECT {
            left: rect.x as i32,
            top: rect.y as i32,
            right: (rect.x + rect.width) as i32,
            bottom: (rect.y + rect.height) as i32,
        };
        // SAFETY: a read-only query with a live rectangle.
        Self::read(unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONULL) })
    }

    fn scale(&self) -> f64 {
        f64::from(self.dpi) / 96.
    }
}

/// The window's handle, as long as it still belongs to the same process.
pub(super) fn owned(window: &WindowInfo) -> Option<HWND> {
    handle(window.id, window.pid).filter(|_| window.valid())
}

pub(super) fn handle(id: u32, pid: i32) -> Option<HWND> {
    // Handles are 32 bit values, sign-extended on a 64-bit system.
    let hwnd = HWND(id as i32 as isize as *mut c_void);
    let mut owner = 0;
    // SAFETY: the query fails for a stale handle. The out-pointer is a u32.
    let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) };
    (thread != 0 && owner == pid as u32).then_some(hwnd)
}

fn process(hwnd: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: a read-only query. The out-pointer is a u32.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// The window with its invisible borders.
fn bounds(hwnd: HWND) -> Option<WindowRect> {
    let mut bounds = RECT::default();
    // SAFETY: a read-only query with a local rectangle.
    unsafe { GetWindowRect(hwnd, &mut bounds) }.ok().map(|()| area(bounds))
}

/// The visible frame. `GetWindowRect` adds invisible borders on three sides.
pub(super) fn frame(hwnd: HWND) -> Option<WindowRect> {
    let mut bounds = RECT::default();
    // SAFETY: the attribute is a RECT, the size of the output buffer.
    let read = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            std::ptr::from_mut(&mut bounds).cast(),
            size_of::<RECT>() as u32,
        )
    };
    read.ok().map(|()| area(bounds)).filter(|frame| frame.valid())
}

fn is_minimized(hwnd: HWND) -> bool {
    // SAFETY: a read-only query.
    unsafe { IsIconic(hwnd) }.as_bool()
}

fn is_maximized(hwnd: HWND) -> bool {
    // SAFETY: a read-only query.
    unsafe { IsZoomed(hwnd) }.as_bool()
}

/// The part of a picture of the window alone that shows its visible frame: where that begins, and its
/// size.
pub(super) fn visible_part(window: &WindowInfo, picture: (u32, u32)) -> ((u32, u32), (u32, u32)) {
    let part = || {
        let hwnd = owned(window)?;
        let frame = frame(hwnd)?;
        let corner = placement::frame_in_picture(picture, bounds(hwnd)?, frame, is_maximized(hwnd))?;
        Some((corner, (frame.width as u32, frame.height as u32)))
    };
    part().unwrap_or(((0, 0), picture))
}

/// The frame a minimized window will have, and whether it will be maximized.
/// The frame still includes the invisible borders. They cannot be measured
/// before the window is back.
fn behind_icon(hwnd: HWND) -> Option<(WindowRect, bool)> {
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure is local and carries its own size.
    unsafe { GetWindowPlacement(hwnd, &mut placement) }.ok()?;
    let monitor = Monitor::of(hwnd)?;
    if placement.flags.contains(WPF_RESTORETOMAXIMIZED) {
        return Some((monitor.work, true));
    }
    let normal = area(placement.rcNormalPosition);
    // Counted from the work area, unlike all other rectangles here.
    let normal = WindowRect {
        x: normal.x + monitor.work.x - monitor.bounds.x,
        y: normal.y + monitor.work.y - monitor.bounds.y,
        ..normal
    };
    Some((normal, false))
}

/// The program a process runs, `None` when it may not be asked.
pub(super) fn program(pid: u32) -> Option<PathBuf> {
    let mut path = [0u16; 32768];
    let mut length = path.len() as u32;
    // SAFETY: a query-only handle, closed after its only use. The length
    // covers the whole buffer and returns the number of units written.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let read = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut length);
        let _ = CloseHandle(process);
        read.ok()?;
    }
    Some(OsString::from_wide(&path[..length as usize]).into())
}

/// Meldow's own windows are not for sharing. All its programs are in one folder.
fn ours(program_path: &Path) -> bool {
    // SAFETY: a query without arguments.
    let own = program(unsafe { GetCurrentProcessId() });
    let own = own.as_deref().and_then(Path::parent).map(Path::as_os_str);
    let other = program_path.parent().map(Path::as_os_str);
    own.zip(other)
        .is_some_and(|(own, other)| own.eq_ignore_ascii_case(other))
}

/// The description in a program's file, "Microsoft Word" for WINWORD.EXE.
fn description(program: &Path) -> Option<String> {
    let path = HSTRING::from(program);
    // SAFETY: the buffer has the size that the first call asks for. Every
    // value lies inside it, and its length was reported along with it.
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            return None;
        }
        let mut block = vec![0u32; size.div_ceil(4) as usize];
        GetFileVersionInfoW(&path, None, size, block.as_mut_ptr().cast()).ok()?;
        let value = |key: &str| {
            let (mut value, mut length) = (std::ptr::null_mut(), 0);
            VerQueryValueW(block.as_ptr().cast(), &HSTRING::from(key), &mut value, &mut length)
                .as_bool()
                .then_some((value.cast::<u16>(), length as usize))
        };
        let (translation, bytes) = value(r"\VarFileInfo\Translation")?;
        if bytes < 4 {
            return None;
        }
        let [language, page] = translation.cast::<[u16; 2]>().read();
        let (text, units) = value(&format!(r"\StringFileInfo\{language:04x}{page:04x}\FileDescription"))?;
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(text, units));
        let text = text.trim_matches(|c: char| c == '\0' || c.is_whitespace());
        (!text.is_empty()).then(|| text.to_owned())
    }
}

/// The beginning of the name. None that this program knows is longer.
fn class(hwnd: HWND) -> String {
    let mut class = [0u16; 32];
    // SAFETY: a read-only query with a local buffer.
    let length = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
    String::from_utf16_lossy(&class[..length])
}

/// Many Store apps have no window of their own. One system process shows them
/// all, each in a frame.
pub(super) fn in_store_frame(hwnd: HWND) -> bool {
    class(hwnd) == "ApplicationFrameWindow"
}

/// The name of the application as a person knows it.
fn app_name(hwnd: HWND, program: &Path) -> String {
    let name = if in_store_frame(hwnd) {
        title(hwnd)
    } else {
        // Every click and scroll step asks for the window under the pointer,
        // so read each file only once.
        static NAMES: Mutex<BTreeMap<PathBuf, String>> = Mutex::new(BTreeMap::new());
        NAMES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(program.to_owned())
            .or_insert_with(|| {
                description(program)
                    .unwrap_or_else(|| program.file_stem().unwrap_or_default().to_string_lossy().into_owned())
            })
            .clone()
    };
    // At most the 1024 bytes that a `WindowInfo` takes.
    name.chars().take(256).collect()
}

/// Windows keeps a copy of the title, so the program is not asked.
fn title(hwnd: HWND) -> String {
    // At most the 4096 bytes of UTF-8 that a `WindowInfo` takes.
    let mut text = [0u16; 1366];
    // SAFETY: a read-only query with a local buffer.
    let length = unsafe { GetWindowTextW(hwnd, &mut text) };
    String::from_utf16_lossy(&text[..length as usize])
}

fn describe(hwnd: HWND, pid: u32, app_name: String) -> Option<WindowInfo> {
    let rect = if is_minimized(hwnd) {
        behind_icon(hwnd)?.0
    } else {
        frame(hwnd)?
    };
    let info = WindowInfo {
        id: hwnd.0 as usize as u32,
        pid: pid as i32,
        app_name,
        title: title(hwnd),
        rect,
    };
    info.valid().then_some(info)
}

/// The process of a window for the list. A window that its own dialog disables
/// has to wait for that.
fn selectable(hwnd: HWND) -> Option<u32> {
    switchable(hwnd).filter(|_| enabled(hwnd)).map(|(pid, _)| pid)
}

/// The windows a person finds in Alt+Tab, front to back. Without Meldow's own
/// and those of a program with more rights, which this one cannot control.
pub fn windows() -> Result<Vec<WindowInfo>> {
    let _dpi = Dpi::enter()?;
    // SAFETY: a query without arguments.
    let me = unsafe { GetCurrentProcessId() };
    let (user, band) = identity(me).context("cannot verify local token")?;
    let windows = top_level()?.into_iter().filter_map(|hwnd| {
        let pid = selectable(hwnd)?;
        let (owner, level) = identity(pid)?;
        let program = program(pid)?;
        if owner != user || level > band || ours(&program) {
            return None;
        }
        describe(hwnd, pid, app_name(hwnd, &program))
    });
    Ok(windows.take(256).collect())
}

/// An application window on the monitor `display` that is `wanted`. Its own dialog may disable it.
pub fn window_on(display: WindowRect, wanted: impl Fn(&WindowInfo) -> bool) -> Option<WindowInfo> {
    let _dpi = Dpi::enter().ok()?;
    let monitor = Monitor::under(display)?;
    top_level().ok()?.into_iter().find_map(|hwnd| {
        let (pid, _) = switchable(hwnd)?;
        // SAFETY: a read-only query.
        if unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) } != monitor.handle {
            return None;
        }
        describe(hwnd, pid, app_name(hwnd, &program(pid)?)).filter(&wanted)
    })
}

/// Refresh metadata only for the original window and owning process.
pub fn window_info(window: &WindowInfo) -> Option<WindowInfo> {
    let _dpi = Dpi::enter().ok()?;
    let hwnd = owned(window)?;
    let pid = window.pid as u32;
    let app_name = if window.app_name.is_empty() {
        app_name(hwnd, &program(pid)?)
    } else {
        window.app_name.clone()
    };
    describe(hwnd, pid, app_name)
}

/// The window as it can be seen right now. A window that its own dialog
/// disables is still observed, or nobody could answer that dialog.
/// Without one, [`absence`] says why.
pub fn observed_window(window: &WindowInfo) -> Option<WindowInfo> {
    seen(owned(window)?)?;
    window_info(window)
}

/// Where the window can be seen, unless another one covers it.
pub(super) fn seen(hwnd: HWND) -> Option<WindowRect> {
    // SAFETY: a read-only query.
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() || is_minimized(hwnd) {
        return None;
    }
    match frame(hwnd) {
        Some(frame) => (!cloaked(hwnd)).then_some(frame),
        // DWM may not know a drop-down list, which is a child of the desktop.
        None => bounds(hwnd),
    }
}

pub(super) fn window_still_exists(window: &WindowInfo) -> bool {
    owned(window).is_some()
}

/// Asks Windows, never the program.
pub fn absence(window: &WindowInfo) -> Absence {
    let Some(hwnd) = owned(window) else {
        return Absence::Closed;
    };
    // Also one that its program has hidden after that. It can come back in the same way.
    if is_minimized(hwnd) {
        return Absence::Minimized;
    }
    // SAFETY: a read-only query.
    if unsafe { IsWindowVisible(hwnd) }.as_bool() {
        Absence::Unclear
    } else {
        Absence::Hidden
    }
}

/// Brings a minimized window back to where it was, without activating it. Its program is not
/// waited for.
pub fn unminimize_window(window: &WindowInfo) {
    if let Some(hwnd) = owned(window).filter(|&hwnd| is_minimized(hwnd)) {
        // SAFETY: a request posted to the window's own thread.
        let _ = unsafe { ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE) };
    }
}

/// Full screen is a frame like any other here.
pub fn leave_full_screen(_: WindowRect) -> bool {
    false
}

/// Every window of a screen is shown here.
pub fn onto_stage(_: &[u32], _: WindowRect) -> u32 {
    0
}

/// The part of a monitor on which a window stands.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Part {
    pub(super) monitor: HMONITOR,
    pub(super) monitor_size: (u32, u32),
    pub(super) corner: (u32, u32),
    pub(super) size: (u32, u32),
}

/// What lies over the window, and where on its monitor it stands. `None` when
/// it does not stand on one monitor as a whole.
pub(super) fn over(window: &WindowInfo) -> Option<(Part, Over<HWND>)> {
    let hwnd = owned(window)?;
    let shared = frame(hwnd)?;
    let monitor = Monitor::of(hwnd).filter(|monitor| placement::contains(monitor.bounds, shared))?;
    let in_front = above(hwnd)?.into_iter().filter_map(|front| {
        let frame = seen(front).filter(|frame| placement::touch(*frame, shared))?;
        // `oink-input` keeps it over the pointer while its mouse is away. Nobody can see it.
        if class(front) == "MeldowCursorCover" {
            return None;
        }
        in_front_of(front, frame, hwnd, window)
    });
    let over = placement::over(shared, in_front);
    let part = Part {
        monitor: monitor.handle,
        monitor_size: (monitor.bounds.width as u32, monitor.bounds.height as u32),
        corner: (
            (shared.x - monitor.bounds.x) as u32,
            (shared.y - monitor.bounds.y) as u32,
        ),
        size: (shared.width as u32, shared.height as u32),
    };
    Some((part, over))
}

/// What the window `front` with this `frame` is to the shared one. `None` for what a person does not
/// see as something in front of it.
fn in_front_of(front: HWND, frame: WindowRect, shared: HWND, window: &WindowInfo) -> Option<InFront<HWND>> {
    let owner = root_owner(front);
    let kind = match class(front).as_str() {
        // The desktop comes to the front when a person asks for it, and a
        // hidden taskbar leaves a strip at the edge of its monitor.
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" => return None,
        // The emoji panel and the lists of some input methods. The system
        // shows them in a layer that is as large as the monitor.
        "Windows.UI.Core.CoreWindow" => Kind::Own,
        _ if owner == shared => Kind::Own,
        _ if switchable(owner).is_some() => Kind::Ordinary,
        _ if process(front) == window.pid as u32 => Kind::Own,
        _ => Kind::Foreign,
    };
    Some(InFront {
        window: front,
        frame,
        kind,
    })
}

/// The windows in front of this one, from front to back. `None` when it has
/// gone, or when one of the others closes during every attempt.
fn above(hwnd: HWND) -> Option<Vec<HWND>> {
    (0..3).find_map(|_| {
        let mut windows = Vec::new();
        loop {
            // `EnumWindows` leaves out windows of the system, like the list of
            // an input method.
            // SAFETY: a read-only query. It fails after a window that has gone.
            let next = unsafe { FindWindowExW(None, windows.last().copied(), None, None) }.ok()?;
            if next == hwnd {
                return Some(windows);
            }
            windows.push(next);
        }
    })
}

/// The window that this one belongs to in the end. `GA_ROOTOWNER` stops at a
/// dialog without `WS_POPUP`, although that has an owner.
fn root_owner(mut hwnd: HWND) -> HWND {
    loop {
        // SAFETY: read-only queries. The second one fails without an owner.
        unsafe {
            hwnd = GetAncestor(hwnd, GA_ROOT);
            match GetWindow(hwnd, GW_OWNER) {
                Ok(owner) => hwnd = owner,
                Err(_) => return hwnd,
            }
        }
    }
}

/// The application window that a click here reaches. A menu, a drop-down list,
/// a tooltip or a dialog counts as the window it belongs to.
fn application_at(point: POINT) -> Option<(HWND, u32)> {
    // SAFETY: read-only queries. They return null for a window that is gone.
    let candidates = unsafe {
        let hit = WindowFromPoint(point);
        let front = GetForegroundWindow();
        let same_thread = GetWindowThreadProcessId(hit, None) == GetWindowThreadProcessId(front, None);
        [
            GetAncestor(hit, GA_ROOT),
            root_owner(hit),
            // Some context menus and tooltips have no owner.
            if same_thread {
                root_owner(front)
            } else {
                HWND::default()
            },
        ]
    };
    candidates
        .into_iter()
        .find_map(|hwnd| switchable(hwnd).map(|(pid, _)| (hwnd, pid)))
}

/// Where the pointer is while the left button is down.
pub fn left_drag_point() -> Option<(f64, f64)> {
    let _dpi = Dpi::enter().ok()?;
    let mut at = POINT::default();
    // SAFETY: read-only queries, the second one with a local output.
    unsafe {
        if GetAsyncKeyState(VK_LBUTTON.0.into()) >= 0 {
            return None;
        }
        GetCursorPos(&mut at).ok()?;
    }
    Some((at.x.into(), at.y.into()))
}

/// Topmost application window at this point. Never look through an overlay.
pub fn window_at_point(x: f64, y: f64) -> Option<WindowInfo> {
    let _dpi = Dpi::enter().ok()?;
    let (hwnd, pid) = application_at(POINT {
        x: x.floor() as i32,
        y: y.floor() as i32,
    })?;
    let program = program(pid).filter(|program| !ours(program))?;
    describe(hwnd, pid, app_name(hwnd, &program))
}

/// Whether a click at this point goes to `window` or to what its picture shows over it: a menu, a
/// dialog or the list of an input method, which another program can have opened.
pub fn window_takes(window: &WindowInfo, x: f64, y: f64) -> bool {
    let opened_over = || {
        let _dpi = Dpi::enter().ok()?;
        let hwnd = owned(window)?;
        let point = POINT {
            x: x.floor() as i32,
            y: y.floor() as i32,
        };
        // SAFETY: read-only queries. They return null for a window that is gone.
        let hit = unsafe { GetAncestor(WindowFromPoint(point), GA_ROOT) };
        let front = in_front_of(hit, seen(hit)?, hwnd, window)?;
        Some(placement::over(frame(hwnd)?, [front]) == Over::Something)
    };
    window_at_point(x, y).is_some_and(|found| found.id == window.id && found.pid == window.pid)
        || opened_over().unwrap_or(false)
}

/// Bring only the selected window or its open dialog to the front, if needed.
/// Its frame must still match the input mapping both before and after that.
pub fn ensure_window_focus(window: &WindowInfo, expected: WindowRect) -> bool {
    let Some(hwnd) = owned(window) else { return false };
    let Ok(_dpi) = Dpi::enter() else { return false };
    let in_place = || frame(hwnd) == Some(expected);
    let dialog = || {
        // SAFETY: read-only queries.
        unsafe {
            let popup = GetLastActivePopup(hwnd);
            if IsWindowVisible(popup).as_bool() { popup } else { hwnd }
        }
    };
    let in_front = || {
        // SAFETY: a query without arguments.
        let front = unsafe { GetForegroundWindow() };
        // A menu can have no owner. It would close if the window came to the front.
        let menu = || {
            let found = in_front_of(front, seen(front)?, hwnd, window)?;
            let own = matches!(found.kind, Kind::Own) && process(front) == window.pid as u32;
            Some(own && Monitor::of(front)?.handle == Monitor::of(hwnd)?.handle)
        };
        front == hwnd || front == dialog() || menu().unwrap_or(false)
    };
    in_place()
        && (in_front() || {
            // SAFETY: the window belongs to the verified process. Activation
            // is posted to its thread.
            let _ = unsafe { SetForegroundWindow(dialog()) };
            wait(FOCUS, in_front) && in_place()
        })
}

/// The picture has the window's physical size, within the H.264 budget.
pub fn window_geometry(window: &WindowInfo, revision: u64) -> Option<WindowGeometry> {
    geometry_at_scale(window, revision, 1.)
}

/// How many desktop units make one point of the viewer. This is the scale of
/// the monitor: the DPI of a window that Windows enlarges stays at 96.
pub fn window_scale(window: &WindowInfo) -> f64 {
    let scale = || {
        let _dpi = Dpi::enter().ok()?;
        Some(Monitor::of(owned(window)?)?.scale())
    };
    scale().unwrap_or(1.)
}

/// A window without a sizing border has one size, like most dialogs.
fn resizable(hwnd: HWND) -> bool {
    // SAFETY: a read-only query.
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
    style & WS_THICKFRAME.0 != 0
}

/// The window with its invisible borders, and its visible frame. A move between
/// the two queries would pass for a border, so that is measured again.
fn borders(hwnd: HWND) -> Option<(WindowRect, WindowRect)> {
    (0..MOVE).find_map(|_| {
        let before = bounds(hwnd)?;
        let frame = frame(hwnd)?;
        (bounds(hwnd)? == before).then_some((before, frame))
    })
}

fn post_frame(hwnd: HWND, target: WindowRect) -> bool {
    let Some((window, frame)) = borders(hwnd) else {
        return false;
    };
    let to = placement::with_borders(target, window, frame);
    let size = if resizable(hwnd) {
        SET_WINDOW_POS_FLAGS(0)
    } else {
        SWP_NOSIZE
    };
    // SAFETY: plain values, posted to the thread that owns the window.
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            to.x as i32,
            to.y as i32,
            to.width as i32,
            to.height as i32,
            size | SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
        )
    }
    .is_ok()
}

/// Returns the frame the program settles on. That can be another one than
/// `target`: a terminal, for example, only takes whole characters.
fn set_frame(hwnd: HWND, target: WindowRect) -> Option<WindowRect> {
    let before = frame(hwnd);
    let mut now = before;
    let mut unchanged = 0;
    let settled = || {
        let next = frame(hwnd);
        unchanged = if next == now && next != before {
            unchanged + 1
        } else {
            0
        };
        now = next;
        now == Some(target) || unchanged == 5
    };
    if post_frame(hwnd, target) {
        wait(MOVE, settled);
    }
    now
}

/// The frame of the window once it is neither minimized nor maximized. This
/// does not activate it.
pub(super) fn normal_frame(hwnd: HWND) -> Option<WindowRect> {
    let mut last = None;
    let steady = wait(MOVE, || {
        let normal = !is_minimized(hwnd) && !is_maximized(hwnd);
        if !normal {
            // A minimized window may become maximized first, so this repeats.
            // SAFETY: a request posted to the window's own thread.
            let _ = unsafe { ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE) };
        }
        let now = frame(hwnd).filter(|_| normal);
        let steady = now.is_some() && now == last;
        last = now;
        steady
    });
    last.filter(|_| steady)
}

/// Moves the window to a monitor and waits until it belongs there. A program
/// that scales its own content chooses a new size on the way.
fn cross(hwnd: HWND, target: WindowRect, monitor: &Monitor) -> bool {
    // SAFETY: read-only queries.
    let scales = unsafe {
        GetAwarenessFromDpiAwarenessContext(GetWindowDpiAwarenessContext(hwnd)) == DPI_AWARENESS_PER_MONITOR_AWARE
    };
    post_frame(hwnd, target)
        && wait(MOVE, || {
            // SAFETY: read-only queries.
            unsafe {
                MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) == monitor.handle
                    && (!scales || GetDpiForWindow(hwnd) == monitor.dpi)
            }
        })
}

/// Into the lower right corner of `area`. The program has the last word on the
/// size, so the corner is found once more for the size it took.
fn park(hwnd: HWND, size: (f64, f64), area: WindowRect) -> bool {
    let Some(taken) = set_frame(hwnd, placement::corner(size, area)) else {
        return false;
    };
    let flush = placement::corner((taken.width, taken.height), area);
    taken == flush || set_frame(hwnd, flush).is_some()
}

/// Parks a normal window on `monitor`, with the size in points it has now.
fn park_on(hwnd: HWND, now: WindowRect, monitor: &Monitor) -> bool {
    let Some(from) = Monitor::of(hwnd) else { return false };
    let size = placement::rescaled(now, from.scale(), monitor.scale());
    cross(hwnd, placement::corner(size, monitor.work), monitor) && park(hwnd, size, monitor.work)
}

/// The dialog of a window that has to be seen together with it. A palette on another monitor can
/// stay there, but not what the window waits for.
fn dialog_of(hwnd: HWND) -> Option<HWND> {
    // SAFETY: read-only queries.
    let (dialog, together) = unsafe {
        let dialog = GetLastActivePopup(hwnd);
        let monitor = |hwnd| MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        (dialog, monitor(dialog) == monitor(hwnd))
    };
    (dialog != hwnd && (together || !enabled(hwnd))).then_some(dialog)
}

fn bring_dialog(dialog: HWND, hwnd: HWND) -> Option<bool> {
    let now = seen(dialog)?;
    let inside = placement::inside(now, frame(hwnd)?);
    Some(now != inside && post_frame(dialog, inside))
}

/// Brings the dialog of a window into its frame, as nothing else is in the picture. Windows puts a
/// message into the middle of the monitor.
pub fn gather_dialog(window: &WindowInfo) {
    let gathered = || {
        let _dpi = Dpi::enter().ok()?;
        let hwnd = owned(window)?;
        bring_dialog(dialog_of(hwnd)?, hwnd)
    };
    let _ = gathered();
}

/// Puts a window back into the lower right corner of its monitor, as far away from it as its
/// `place` in the row of windows there asks. Says whether it had to move. One that fills the
/// monitor stays.
pub fn park_window(window: &WindowInfo, place: u32) -> bool {
    let parked = || {
        let _dpi = Dpi::enter().ok()?;
        let hwnd = owned(window)?;
        let now = frame(hwnd)?;
        let monitor = Monitor::of(hwnd)?;
        let size = (now.width, now.height);
        let area = placement::row(monitor.work, place, monitor.scale());
        let stays = now == placement::corner(size, area) || now == monitor.bounds;
        if stays || is_minimized(hwnd) || is_maximized(hwnd) {
            return None;
        }
        Some(park(hwnd, size, area))
    };
    parked().unwrap_or(false)
}

/// Request a size in desktop units. Read the actual frame back with `window_info`.
pub fn resize_window(window: &WindowInfo, width: f64, height: f64) -> bool {
    let resized = || {
        let _dpi = Dpi::enter().ok()?;
        let hwnd = owned(window)?;
        let now = frame(hwnd)?;
        let valid = WindowRect { width, height, ..now }.valid();
        if !valid || !resizable(hwnd) || is_minimized(hwnd) || is_maximized(hwnd) {
            return None;
        }
        let area = placement::up_to_corner(now, Monitor::of(hwnd)?.work);
        Some(park(hwnd, (width, height), area))
    };
    resized().unwrap_or(false)
}

/// The frames under maximized windows that stand on another display, for their way home.
static NORMAL: Mutex<BTreeMap<u32, WindowRect>> = Mutex::new(BTreeMap::new());

/// Moves `window` onto `display` without activating it. Returns the window's
/// previous frame for [`restore_window`].
pub fn move_window_to_display(window: &WindowInfo, display: WindowRect) -> Result<WindowRect> {
    let _dpi = Dpi::enter()?;
    let hwnd = owned(window).context(UNAVAILABLE)?;
    let target = Monitor::under(display)
        .filter(|monitor| monitor.bounds == display)
        .context("invalid virtual display bounds")?;
    let maximized = is_maximized(hwnd) || is_minimized(hwnd) && behind_icon(hwnd).is_some_and(|(_, full)| full);
    let full = Monitor::of(hwnd).filter(|_| maximized).map(|monitor| monitor.work);
    let now = normal_frame(hwnd).context("window_move_failed: the shared window could not be moved")?;
    let home = full.unwrap_or(now);
    let mut normal = NORMAL.lock().unwrap_or_else(PoisonError::into_inner);
    // The system uses the number of a window again.
    match full {
        Some(_) => normal.insert(window.id, now),
        None => normal.remove(&window.id),
    };
    drop(normal);
    if !park_on(hwnd, now, &target) {
        restore_window(window, home);
        bail!("window_move_failed: the shared window did not move to the extended display");
    }
    Ok(home)
}

/// Best effort: the window may have been closed during the share.
pub fn restore_window(window: &WindowInfo, frame: WindowRect) -> bool {
    let restored = || {
        let _dpi = Dpi::enter().ok()?;
        let hwnd = owned(window)?;
        let home = Monitor::under(frame)?;
        let dialog = dialog_of(hwnd);
        let now = normal_frame(hwnd)?;
        let place = |frame| cross(hwnd, frame, &home) && set_frame(hwnd, frame).is_some();
        let restored = if placement::was_maximized(frame, home.work) {
            let normal = NORMAL.lock().unwrap_or_else(PoisonError::into_inner).remove(&window.id);
            let normal = normal.filter(|normal| Monitor::under(*normal).is_some_and(|on| on.handle == home.handle));
            let placed = normal.map_or_else(|| park_on(hwnd, now, &home), place);
            // SAFETY: a request posted to the window's own thread.
            placed && unsafe { ShowWindowAsync(hwnd, SW_MAXIMIZE) }.as_bool()
        } else {
            place(frame)
        };
        // It would stay on the screen that nobody sees.
        if let Some(dialog) = dialog {
            bring_dialog(dialog, hwnd);
        }
        Some(restored)
    };
    restored().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::super::test_window::{CLASS, TITLE, TestWindow, desktop, note, show, show_as};
    use super::*;
    use oink_vdisplay::window::application;
    use windows::{
        Win32::UI::{
            Input::KeyboardAndMouse::SetActiveWindow,
            WindowsAndMessaging::{
                DestroyWindow, SW_HIDE, SW_SHOWMINNOACTIVE, WINDOW_EX_STYLE, WS_DISABLED, WS_EX_NOACTIVATE,
                WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_POPUP,
            },
        },
        core::w,
    };

    /// The monitor under the test's window stands in for the extended display.
    #[test]
    fn a_window_is_parked_in_the_corner_and_returns_to_its_place() {
        const NAME: &str = "parking a window";
        if !desktop(NAME) {
            return;
        }
        let _dpi = Dpi::enter().unwrap();
        let mut test = TestWindow::open(80, 60, 420, 320);
        let shown = normal_frame(test.hwnd()).expect("a window on the screen");
        let window = window_info(&test.info()).expect("a live window");
        assert_eq!(window.rect, shown);
        assert_eq!((window.id, window.pid), (test.info().id, test.info().pid));
        assert_eq!(window.title, TITLE);
        assert!(!window.app_name.is_empty());
        assert_eq!(observed_window(&window).as_ref(), Some(&window));
        assert!(window_scale(&window) >= 1.);
        // This program runs from the folder of the test, so its window is never offered.
        assert!(windows().expect("window list").iter().all(|w| w.id != window.id));

        let screen = Monitor::of(test.hwnd()).expect("monitor");
        assert_eq!(window_on(screen.bounds, |w| w.id == window.id).as_ref(), Some(&window));
        assert_eq!(window_on(screen.bounds, |_| false), None);
        let home = move_window_to_display(&window, screen.bounds).expect("parked window");
        assert_eq!(home, window.rect);
        let place = |rect: WindowRect| placement::corner((rect.width, rect.height), screen.work);
        assert_eq!(window_info(&window).unwrap().rect, place(home));
        // Refused before anything comes to the front: the frame is another one by now.
        assert!(!ensure_window_focus(&window, home));

        let larger = WindowRect {
            width: home.width + 101.,
            height: home.height + 53.,
            ..home
        };
        assert!(resize_window(&window, larger.width, larger.height));
        assert_eq!(window_info(&window).unwrap().rect, place(larger));
        assert!(!park_window(&window, 0));
        // It goes back after a move, and further away behind smaller ones.
        assert_eq!(set_frame(test.hwnd(), larger), Some(larger));
        assert!(park_window(&window, 0));
        assert_eq!(window_info(&window).unwrap().rect, place(larger));
        assert!(park_window(&window, 2));
        let row = placement::row(screen.work, 2, screen.scale());
        let behind = placement::corner((larger.width, larger.height), row);
        assert_eq!(window_info(&window).unwrap().rect, behind);
        assert!(restore_window(&window, home));
        assert_eq!(window_info(&window).unwrap().rect, home);

        // The frame alone tells a maximized window, and it returns as one.
        // SAFETY: a request for the test's own window.
        let _ = unsafe { ShowWindowAsync(test.hwnd(), SW_MAXIMIZE) };
        assert!(wait(MOVE, || window_info(&window).is_some_and(|w| w.rect == screen.work)));
        assert_eq!(move_window_to_display(&window, screen.bounds).unwrap(), screen.work);
        assert!(!is_maximized(test.hwnd()));
        assert!(resize_window(&window, larger.width, larger.height));
        assert!(restore_window(&window, screen.work));
        assert!(wait(MOVE, || is_maximized(test.hwnd())));
        // Beneath, it has the place and the size from before it was maximized.
        assert_eq!(normal_frame(test.hwnd()), Some(home));
        assert!(restore_window(&window, home));
        assert_eq!(window_info(&window).unwrap().rect, home);

        let become_absent = |state, why: Absence| {
            // SAFETY: a request for the test's own window, which stays inactive.
            let _ = unsafe { ShowWindowAsync(test.hwnd(), state) };
            assert!(wait(MOVE, || observed_window(&window).is_none()));
            assert_eq!(absence(&window), why);
        };
        become_absent(SW_SHOWMINNOACTIVE, Absence::Minimized);
        unminimize_window(&window);
        assert!(wait(MOVE, || observed_window(&window).is_some_and(|w| w.rect == home)));
        become_absent(SW_SHOWMINNOACTIVE, Absence::Minimized);
        assert!(!resize_window(&window, home.width, home.height));
        assert_eq!(window_info(&window).unwrap().rect.y, home.y);
        assert_eq!(move_window_to_display(&window, screen.bounds).unwrap(), home);
        assert_eq!(observed_window(&window).unwrap().rect, place(home));
        // As a program does that goes on in the notification area. Its window returns unseen.
        become_absent(SW_HIDE, Absence::Hidden);
        assert!(restore_window(&window, home));
        assert_eq!(absence(&window), Absence::Hidden);
        let (now, _) = borders(test.hwnd()).expect("a hidden window");
        assert!((now.x - home.x).abs() < 32. && (now.y - home.y).abs() < 32., "{now:?}");

        test.close();
        assert_eq!(absence(&window), Absence::Closed);
        assert!(window_info(&window).is_none());
        note(&format!("RAN: {NAME}"));
    }

    #[test]
    fn a_click_on_a_menu_reaches_its_window_even_while_a_dialog_disables_that() {
        const NAME: &str = "a click on a menu";
        if !desktop(NAME) {
            return;
        }
        let _dpi = Dpi::enter().unwrap();
        let popup = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let window = show(
            WINDOW_EX_STYLE(0),
            WS_OVERLAPPEDWINDOW | WS_DISABLED,
            (90, 70, 300, 200),
            None,
        );
        let menu = show(popup, WS_POPUP, (120, 110, 60, 40), Some(window));
        // An owner alone, without `WS_POPUP`.
        let dialog = show(WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, (200, 110, 150, 120), Some(window));
        let on_menu = application_at(POINT { x: 150, y: 130 });
        let on_dialog = application_at(POINT { x: 270, y: 190 });
        let listed = selectable(window);
        // SAFETY: the windows of this thread. The other two go with their owner.
        let _ = unsafe { DestroyWindow(window) };
        let me = Some((window, std::process::id()));
        assert_eq!((on_menu, on_dialog), (me, me), "menu {menu:?}, dialog {dialog:?}");
        assert_eq!(listed, None);
        note(&format!("RAN: {NAME}"));
    }

    #[test]
    fn a_click_goes_to_what_is_open_over_the_window_and_not_to_another_window() {
        const NAME: &str = "a click over a window";
        if !desktop(NAME) {
            return;
        }
        let _dpi = Dpi::enter().unwrap();
        let popup = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let test = TestWindow::open_as(WS_EX_TOPMOST, WS_POPUP, (480, 240, 240, 180), None);
        let window = window_info(&test.info()).expect("a live window");
        // Without an owner and from a thread of its own, like the list of an input method.
        let mut list = TestWindow::open_as(popup, WS_POPUP, (520, 280, 80, 40), None);
        let takes = |x, y| window_takes(&window, x, y);
        assert!(takes(500., 260.) && takes(560., 300.));
        list.close();
        let mut other = TestWindow::open_as(WS_EX_TOPMOST, WS_POPUP, (520, 280, 80, 40), None);
        assert!(wait(MOVE, || !takes(560., 300.)));
        assert!(takes(500., 260.));
        other.close();
        assert!(wait(MOVE, || takes(560., 300.)));
        // Outside of it.
        assert!(!takes(470., 230.));
        note(&format!("RAN: {NAME}"));
    }

    #[test]
    fn the_cover_of_the_own_pointer_is_not_something_open_over_the_window() {
        const NAME: &str = "the cover of the own pointer";
        if !desktop(NAME) {
            return;
        }
        let _dpi = Dpi::enter().unwrap();
        let popup = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let hwnd = show(WS_EX_TOPMOST, WS_POPUP, (80, 480, 240, 180), None);
        let window = describe(hwnd, std::process::id(), String::new()).expect("a live window");
        let found = [CLASS, w!("MeldowCursorCover")].map(|class| {
            let front = show_as(class, popup, WS_POPUP, (40, 440, 200, 120), None);
            let found = over(&window).map(|(_, over)| over);
            // SAFETY: a window of this thread.
            let _ = unsafe { DestroyWindow(front) };
            found
        });
        // SAFETY: a window of this thread.
        let _ = unsafe { DestroyWindow(hwnd) };
        assert_eq!(found, [Some(Over::Something), Some(Over::Nothing)]);
        note(&format!("RAN: {NAME}"));
    }

    #[test]
    fn a_dialog_in_the_middle_of_the_monitor_comes_into_its_window_and_goes_home_with_it() {
        const NAME: &str = "a dialog outside of its window";
        if !desktop(NAME) {
            return;
        }
        let _dpi = Dpi::enter().unwrap();
        let normal = WINDOW_EX_STYLE(0);
        let hwnd = show(normal, WS_OVERLAPPEDWINDOW | WS_DISABLED, (80, 60, 420, 320), None);
        let dialog = show(normal, WS_OVERLAPPEDWINDOW, (620, 480, 200, 120), Some(hwnd));
        let window = describe(hwnd, std::process::id(), String::new()).expect("a live window");
        let gathered = || {
            gather_dialog(&window);
            frame(dialog).expect("a live dialog")
        };
        let outside = frame(dialog).expect("a live dialog");
        // Only an active one counts, as that is where a person has to answer.
        let palette = gathered();
        // SAFETY: a window of this thread.
        let _ = unsafe { SetActiveWindow(dialog) };
        let within = gathered();
        let larger = WindowRect {
            width: 600.,
            height: 200.,
            ..outside
        };
        assert!(post_frame(dialog, larger));
        let cut = gathered();
        let home = WindowRect {
            x: 300.,
            y: 200.,
            ..window.rect
        };
        let restored = restore_window(&window, home);
        let along = frame(dialog).expect("a live dialog");
        // SAFETY: the window of this thread. The dialog goes with its owner.
        let _ = unsafe { DestroyWindow(hwnd) };
        assert_eq!(palette, outside);
        assert!(
            placement::contains(window.rect, within),
            "{within:?} in {:?}",
            window.rect
        );
        assert_eq!((within.width, within.height), (outside.width, outside.height));
        assert_eq!(cut, placement::inside(larger, window.rect));
        assert!(restored);
        assert_eq!(along, placement::inside(cut, home));
        note(&format!("RAN: {NAME}"));
    }

    #[test]
    fn a_window_without_a_title_bar_is_offered_and_found_under_the_pointer() {
        const NAME: &str = "a window without a title bar";
        if !desktop(NAME) {
            return;
        }
        let _dpi = Dpi::enter().unwrap();
        let window = show(WS_EX_TOPMOST, WS_POPUP, (560, 70, 120, 90), None);
        let found = application_at(POINT { x: 620, y: 115 });
        let listed = selectable(window);
        let returned = application(window);
        // SAFETY: the window of this thread.
        let _ = unsafe { DestroyWindow(window) };
        let me = std::process::id();
        assert_eq!((found, listed), (Some((window, me)), Some(me)));
        // It is left to Windows when the extended display goes, as before.
        assert_eq!(returned, None);
        note(&format!("RAN: {NAME}"));
    }
}
