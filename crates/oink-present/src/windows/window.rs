//! The picture's own child window. It only shows pixels: the mouse passes
//! through to the viewer window, which keeps focus and activation.

use crate::Rect;
use anyhow::{Context, Result, bail};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{HBRUSH, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GWLP_USERDATA, GetClientRect, GetWindowThreadProcessId, HTTRANSPARENT, HWND_TOP,
    IDC_ARROW, LoadCursorW, PostMessageW, RegisterClassExW, SW_HIDE, SW_SHOWNA, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE,
    SetWindowLongPtrW, SetWindowPos, ShowWindowAsync, WM_CLOSE, WM_ERASEBKGND, WM_NCDESTROY, WM_NCHITTEST, WM_PAINT,
    WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_NOPARENTNOTIFY,
};
use windows::core::{PCWSTR, w};

const CLASS_NAME: PCWSTR = w!("OinkExtendedDisplayPicture");

/// Whether the window still exists. The window procedure owns one reference
/// through the window's user data and clears the flag when the window goes.
type Alive = AtomicBool;

pub(crate) struct PictureWindow {
    hwnd: isize,
    alive: Arc<Alive>,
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
        let alive = Arc::new(Alive::new(true));
        // SAFETY: the window was just created on this thread; its procedure
        // takes this reference back when the window is destroyed.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Arc::into_raw(Arc::clone(&alive)) as isize) };
        Ok(Self {
            hwnd: hwnd.0 as isize,
            alive,
        })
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
        self.alive.load(Ordering::Acquire).then_some(HWND(self.hwnd as _))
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
        WM_NCDESTROY => {
            // SAFETY: the user data is either null or the reference stored at
            // creation, taken back exactly once here.
            unsafe {
                let alive = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *const Alive;
                if !alive.is_null() {
                    let alive = Arc::from_raw(alive);
                    alive.store(false, Ordering::Release);
                }
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
        }
        // SAFETY: default handling of this window's own message.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}
