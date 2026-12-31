//! Real windows of the test process, which never take the foreground.
use super::duplication::{DesktopState, Dpi, desktop_state};
use oink_foundation::window_share::{WindowInfo, WindowRect};
use std::{io::Write, sync::mpsc, thread::JoinHandle};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM},
        Graphics::Gdi::{BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect, PAINTSTRUCT},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DispatchMessageW, GWLP_USERDATA, GetMessageW, GetWindowLongPtrW, MSG,
            PostMessageW, PostQuitMessage, RegisterClassW, SW_SHOWNOACTIVATE, SetWindowLongPtrW, ShowWindow,
            WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_DESTROY, WM_PAINT, WNDCLASSW, WS_OVERLAPPEDWINDOW,
        },
    },
    core::{HSTRING, PCWSTR, w},
};

pub(super) const TITLE: &str = "Meldow window test";
pub(super) const CLASS: PCWSTR = w!("MeldowWindowTest");

/// The test runner hides what a passing test prints, but not this.
pub(super) fn note(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}

/// Without a desktop there is nothing to test, for example on a build machine
/// whose session is locked.
pub(super) fn desktop(test: &str) -> bool {
    let state = desktop_state();
    if state != DesktopState::Unlocked {
        note(&format!("SKIP: {test}: the desktop is {state:?}"));
    }
    state == DesktopState::Unlocked
}

extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: the messages of the test's own windows, on their own thread.
    // Painting ends and its brush is released before the call returns.
    unsafe {
        match message {
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let area = BeginPaint(hwnd, &mut paint);
                let brush = CreateSolidBrush(COLORREF(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as u32));
                FillRect(area, &paint.rcPaint, brush);
                let _ = DeleteObject(brush.into());
                let _ = EndPaint(hwnd, &paint);
                return LRESULT(0);
            }
            WM_DESTROY => PostQuitMessage(0),
            _ => {}
        }
        DefWindowProcW(hwnd, message, wparam, lparam)
    }
}

/// A window of the calling thread, shown without being activated.
pub(super) fn show(ex: WINDOW_EX_STYLE, style: WINDOW_STYLE, area: (i32, i32, i32, i32), owner: Option<HWND>) -> HWND {
    show_as(CLASS, ex, style, area, owner)
}

/// The same under another class name, by which this program knows a window.
pub(super) fn show_as(
    class: PCWSTR,
    ex: WINDOW_EX_STYLE,
    style: WINDOW_STYLE,
    area: (i32, i32, i32, i32),
    owner: Option<HWND>,
) -> HWND {
    let definition = WNDCLASSW {
        lpfnWndProc: Some(procedure),
        lpszClassName: class,
        ..Default::default()
    };
    let (x, y, width, height) = area;
    let title = HSTRING::from(TITLE);
    // SAFETY: a plain window. The class name and the procedure are static. Only the first
    // registration of a class succeeds.
    unsafe {
        RegisterClassW(&definition);
        let hwnd = CreateWindowExW(ex, class, &title, style, x, y, width, height, owner, None, None, None)
            .expect("test window");
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        hwnd
    }
}

/// An application window on a thread that answers its messages.
pub(super) struct TestWindow {
    handle: isize,
    thread: Option<JoinHandle<()>>,
}

impl TestWindow {
    pub(super) fn open(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self::open_as(WINDOW_EX_STYLE(0), WS_OVERLAPPEDWINDOW, (x, y, width, height), None)
    }

    pub(super) fn open_as(
        ex: WINDOW_EX_STYLE,
        style: WINDOW_STYLE,
        area: (i32, i32, i32, i32),
        owner: Option<HWND>,
    ) -> Self {
        let (send, created) = mpsc::channel();
        // Only the number may go to another thread.
        let owner = owner.map(|hwnd| hwnd.0 as isize);
        let thread = std::thread::spawn(move || {
            let _dpi = Dpi::enter().expect("physical pixels");
            let hwnd = show(ex, style, area, owner.map(|hwnd| HWND(hwnd as _)));
            send.send(hwnd.0 as isize).expect("the test waits for its window");
            let mut message = MSG::default();
            // SAFETY: a local structure and the messages of this thread, until
            // its only window has been destroyed.
            unsafe {
                while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                    DispatchMessageW(&message);
                }
            }
        });
        Self {
            handle: created.recv().expect("test window"),
            thread: Some(thread),
        }
    }

    pub(super) fn hwnd(&self) -> HWND {
        HWND(self.handle as _)
    }

    /// What the agent knows of a window that it only has the numbers of.
    pub(super) fn info(&self) -> WindowInfo {
        WindowInfo {
            id: self.handle as u32,
            pid: std::process::id() as i32,
            app_name: String::new(),
            title: String::new(),
            rect: WindowRect {
                x: 0.,
                y: 0.,
                width: 1.,
                height: 1.,
            },
        }
    }

    /// Gives the window another colour, 0x00BBGGRR as in GDI.
    pub(super) fn paint(&self, colour: u32) {
        // SAFETY: the test's own window, which keeps its colour in this place.
        unsafe {
            SetWindowLongPtrW(self.hwnd(), GWLP_USERDATA, colour as isize);
            let _ = InvalidateRect(Some(self.hwnd()), None, false);
        }
    }

    /// As a person closes it. Returns when it is gone.
    pub(super) fn close(&mut self) {
        if let Some(thread) = self.thread.take() {
            // SAFETY: a message for the test's own window.
            let _ = unsafe { PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            let _ = thread.join();
        }
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        self.close();
    }
}
