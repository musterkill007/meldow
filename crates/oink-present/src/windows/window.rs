//! The picture's own child window. It only shows pixels: the mouse passes
//! through to the viewer window, which keeps focus and activation.

use super::cursor::{CursorWindow, UPDATE_CURSOR};
use crate::{CursorOverlay, Rect};
use anyhow::{Context, Result, bail};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, HBRUSH, SetWindowRgn, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, GetWindowThreadProcessId,
    HTTRANSPARENT, HWND_TOP, IDC_ARROW, LoadCursorW, PostMessageW, RegisterClassExW, SW_HIDE, SW_SHOWNA,
    SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SetWindowLongPtrW, SetWindowPos, ShowWindowAsync, WM_APP, WM_CLOSE,
    WM_ERASEBKGND, WM_NCDESTROY, WM_NCHITTEST, WM_PAINT, WM_SIZE, WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS,
    WS_EX_NOPARENTNOTIFY,
};
use windows::core::{PCWSTR, w};

const CLASS_NAME: PCWSTR = w!("MeldowExtendedDisplayPicture");
const UPDATE_CLIP: u32 = WM_APP + 2;
const UNCLIPPED: i32 = -1;

/// The window procedure owns one reference through the window's user data and
/// clears the flag when the window goes.
struct Shared {
    alive: AtomicBool,
    clip: AtomicI32,
    cursor: Option<CursorWindow>,
}

pub(crate) struct PictureWindow {
    hwnd: isize,
    shared: Arc<Shared>,
    refresh_hz: AtomicU32,
}

impl PictureWindow {
    /// Creates the hidden window as a child of `parent`. Call on the thread
    /// that owns `parent`; that thread's message loop serves this window too.
    pub fn create(parent: isize) -> Result<Self> {
        // SAFETY: no arguments; the returned handle is this module's, valid for the process lifetime.
        let module = unsafe { GetModuleHandleW(None) }.context("module handle is unavailable")?;
        let instance = HINSTANCE(module.0);
        static CLASS: OnceLock<bool> = OnceLock::new();
        let registered = *CLASS.get_or_init(|| {
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(window_procedure),
                hInstance: instance,
                // SAFETY: a null instance with a predefined identifier loads a system cursor.
                hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
                // No background brush: the swap chain covers every pixel.
                hbrBackground: HBRUSH::default(),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            // SAFETY: `class` is fully initialized and its strings are static.
            unsafe { RegisterClassExW(&class) != 0 }
        });
        if !registered {
            bail!("the picture window class could not be registered");
        }
        // As large as the viewer from the start: the first picture is then
        // drawn at a real size even if it arrives before the first placement.
        let (width, height) = client_size(parent).unwrap_or((1, 1));
        // SAFETY: the class is registered, `parent` is the caller's live window on this thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOPARENTNOTIFY,
                CLASS_NAME,
                PCWSTR::null(),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                width.max(1) as i32,
                height.max(1) as i32,
                Some(HWND(parent as _)),
                None,
                Some(instance),
                None,
            )
        }
        .context("the picture window could not be created")?;
        let cursor = match CursorWindow::create(hwnd) {
            Ok(cursor) => Some(cursor),
            Err(error) => {
                tracing::debug!(%error, "the separate cursor is unavailable");
                None
            }
        };
        let shared = Arc::new(Shared {
            alive: AtomicBool::new(true),
            clip: AtomicI32::new(UNCLIPPED),
            cursor,
        });
        // SAFETY: the window was just created on this thread; its procedure
        // takes this reference back when the window is destroyed.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Arc::into_raw(Arc::clone(&shared)) as isize) };
        Ok(Self {
            hwnd: hwnd.0 as isize,
            shared,
            refresh_hz: AtomicU32::new(0),
        })
    }

    pub fn set_refresh_hz(&self, hz: u32) {
        self.refresh_hz.store(hz, Ordering::Relaxed);
    }

    pub fn refresh_hz(&self) -> u32 {
        self.refresh_hz.load(Ordering::Relaxed)
    }

    pub fn handle(&self) -> isize {
        self.hwnd
    }

    /// The thread that owns the window, while it exists.
    pub fn thread(&self) -> Option<u32> {
        let hwnd = self.hwnd()?;
        // SAFETY: querying a window handle has no preconditions; a stale one yields 0.
        let thread = unsafe { GetWindowThreadProcessId(hwnd, None) };
        (thread != 0).then_some(thread)
    }

    fn hwnd(&self) -> Option<HWND> {
        self.shared
            .alive
            .load(Ordering::Acquire)
            .then_some(HWND(self.hwnd as _))
    }

    pub fn cursor_available(&self) -> bool {
        self.hwnd().is_some() && self.shared.cursor.is_some()
    }

    pub fn set_cursor(&self, cursor: Option<CursorOverlay>) {
        if let Some((window, overlay)) = self.hwnd().zip(self.shared.cursor.as_ref()) {
            overlay.set_cursor(window, cursor);
        }
    }

    pub fn picture_size(&self, size: (u32, u32)) {
        if let Some((window, overlay)) = self.hwnd().zip(self.shared.cursor.as_ref()) {
            overlay.picture_size(window, size);
        }
    }

    /// Moves the window to `rect` above its siblings and shows or hides it.
    /// A hidden window keeps its place and size, so pictures drawn meanwhile
    /// are right when it appears. Safe from any thread: both requests are
    /// queued to the owning thread.
    pub fn place(&self, rect: Rect, visible: bool) {
        let Some(hwnd) = self.hwnd() else {
            return;
        };
        if rect.width > 0 && rect.height > 0 {
            // SAFETY: the handle is this live window's; a window destroyed meanwhile only fails the call.
            let moved = unsafe {
                SetWindowPos(
                    hwnd,
                    Some(HWND_TOP),
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
                )
            };
            if let Err(error) = moved {
                tracing::debug!(%error, "picture window could not be placed");
            }
        }
        self.show(visible && rect.width > 0 && rect.height > 0);
    }

    /// Keep the surface and cursor coordinates stable as the controls appear.
    pub fn clip_height(&self, height: Option<i32>) {
        let height = height.unwrap_or(UNCLIPPED);
        if let Some(hwnd) = self.hwnd()
            && self.shared.clip.swap(height, Ordering::AcqRel) != height
        {
            // SAFETY: no pointers cross threads. The owner reads the latest height.
            let _ = unsafe { PostMessageW(Some(hwnd), UPDATE_CLIP, WPARAM(0), LPARAM(0)) };
        }
    }

    /// Hides the window where it is.
    pub fn hide(&self) {
        self.show(false);
    }

    fn show(&self, visible: bool) {
        if let Some(hwnd) = self.hwnd() {
            // Shown without activation: the viewer window keeps the focus.
            // SAFETY: as in `place`; the request is posted, never waited for.
            let _ = unsafe { ShowWindowAsync(hwnd, if visible { SW_SHOWNA } else { SW_HIDE }) };
        }
    }

    /// The window's size in pixels; `None` once it no longer exists.
    pub fn client_size(&self) -> Option<(u32, u32)> {
        client_size(self.hwnd()?.0 as isize)
    }
}

impl Drop for PictureWindow {
    fn drop(&mut self) {
        if let Some(hwnd) = self.hwnd() {
            // The owning thread destroys the window when it handles the message.
            // SAFETY: posting to a window handle is safe from any thread.
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
    }
}

/// The client size of `hwnd` in pixels, if the window exists.
pub(super) fn client_size(hwnd: isize) -> Option<(u32, u32)> {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid out-pointer; an invalid handle only fails the call.
    unsafe { GetClientRect(HWND(hwnd as _), &mut rect) }.ok()?;
    Some((
        (rect.right - rect.left).max(0) as u32,
        (rect.bottom - rect.top).max(0) as u32,
    ))
}

extern "system" fn window_procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        // The viewer window underneath handles the mouse, on the same thread.
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            // SAFETY: the system passes this window's own live handle.
            let _ = unsafe { ValidateRect(Some(hwnd), None) };
            LRESULT(0)
        }
        UPDATE_CLIP => {
            if let Some(state) = shared_for_message(hwnd) {
                apply_clip(hwnd, state.clip.load(Ordering::Acquire));
            }
            LRESULT(0)
        }
        UPDATE_CURSOR | WM_SIZE => {
            if let Some(state) = shared_for_message(hwnd)
                && let Some(cursor) = &state.cursor
            {
                if message == UPDATE_CURSOR {
                    cursor.apply(hwnd);
                } else {
                    cursor.window_resized(hwnd);
                }
            }
            if message == UPDATE_CURSOR {
                LRESULT(0)
            } else {
                // SAFETY: retaining the picture window's normal size handling.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
        }
        WM_NCDESTROY => {
            // SAFETY: the user data is either null or the reference stored at
            // creation, taken back exactly once here.
            unsafe {
                let shared = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *const Shared;
                if !shared.is_null() {
                    let shared = Arc::from_raw(shared);
                    shared.alive.store(false, Ordering::Release);
                }
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
        }
        // SAFETY: default handling of this window's own message.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn apply_clip(hwnd: HWND, height: i32) {
    // SAFETY: on the HWND owner thread. A successful SetWindowRgn takes
    // ownership of the region; a failed one leaves it for us to release.
    unsafe {
        if height == UNCLIPPED {
            SetWindowRgn(hwnd, None, true);
            return;
        }
        // Only the lower edge is clipped, even if the client width changes.
        let region = CreateRectRgn(0, 0, 32_768, height);
        if region.is_invalid() || SetWindowRgn(hwnd, Some(region), true) == 0 {
            if !region.is_invalid() {
                let _ = DeleteObject(region.into());
            }
            // The controls must remain reachable even when GDI is out of resources.
            let _ = ShowWindowAsync(hwnd, SW_HIDE);
            tracing::warn!("could not expose the full-screen toolbar over the picture");
        }
    }
}

fn shared_for_message(hwnd: HWND) -> Option<Arc<Shared>> {
    // SAFETY: only this window's thread reads or replaces GWLP_USERDATA. Keep a
    // reference in case a call made while handling this message closes it.
    unsafe {
        let shared = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Shared;
        if shared.is_null() {
            return None;
        }
        Arc::increment_strong_count(shared);
        Some(Arc::from_raw(shared))
    }
}
