//! The separate cursor is a small, click-through child of the picture window.
//! Moving it neither touches the video texture nor wakes the decoder.

use super::window::client_size;
use crate::{CursorBitmap, CursorOverlay, cursor_origin, fit};
use anyhow::{Context, Result, bail, ensure};
use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HGDIOBJ, SelectObject, ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HTTRANSPARENT, MA_NOACTIVATE, PostMessageW, RegisterClassExW,
    SW_HIDE, SW_SHOWNA, SWP_NOACTIVATE, SWP_NOSENDCHANGING, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, ShowWindow,
    ULW_ALPHA, UpdateLayeredWindow, WM_APP, WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_NCHITTEST, WM_PAINT, WNDCLASSEXW,
    WS_CHILD, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOPARENTNOTIFY, WS_EX_TRANSPARENT,
};
use windows::core::{PCWSTR, w};

const CLASS_NAME: PCWSTR = w!("MeldowExtendedDisplayCursor");
pub(super) const UPDATE_CURSOR: u32 = WM_APP + 1;
const MAX_CURSOR_SIDE: u16 = 256;
const MAX_LAYER_SIDE: u64 = 512;

#[derive(Clone, Default)]
struct Applied {
    bitmap: Option<Arc<CursorBitmap>>,
    size: (i32, i32),
    origin: Option<(i32, i32)>,
    visible: bool,
}

#[derive(Default)]
struct Updates {
    picture: Option<(u32, u32)>,
    cursor: Option<CursorOverlay>,
    posted: bool,
    applied: Applied,
}

pub(super) struct CursorWindow {
    // An integer handle can be kept alongside the thread-safe mailbox. The
    // picture window owns the native child and every drawn update.
    hwnd: isize,
    updates: Mutex<Updates>,
}

impl CursorWindow {
    /// On the picture window's thread. Exercise alpha composition before
    /// advertising the capability, even though the child starts hidden.
    pub(super) fn create(parent: HWND) -> Result<Self> {
        // SAFETY: no arguments; this process owns the registered class.
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }?.0);
        static CLASS: OnceLock<bool> = OnceLock::new();
        let registered = *CLASS.get_or_init(|| {
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(cursor_procedure),
                hInstance: instance,
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            // SAFETY: class is live, and the procedure is static.
            unsafe { RegisterClassExW(&class) != 0 }
        });
        if !registered {
            bail!("the cursor window class could not be registered");
        }
        // SAFETY: parent is a live window on this thread and the class exists.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_NOPARENTNOTIFY,
                CLASS_NAME,
                PCWSTR::null(),
                WS_CHILD,
                0,
                0,
                1,
                1,
                Some(parent),
                None,
                Some(instance),
                None,
            )
        }
        .context("the cursor window could not be created")?;
        if let Err(error) = upload(hwnd, (1, 1), (1, 1), &[0; 4]) {
            // SAFETY: this thread created the child and has not exposed it.
            let _ = unsafe { DestroyWindow(hwnd) };
            return Err(error);
        }
        Ok(Self {
            hwnd: hwnd.0 as isize,
            updates: Mutex::new(Updates::default()),
        })
    }

    pub(super) fn set_cursor(&self, parent: HWND, cursor: Option<CursorOverlay>) {
        self.change(parent, |updates| {
            if same_cursor(updates.cursor.as_ref(), cursor.as_ref()) {
                return false;
            }
            updates.cursor = cursor;
            true
        });
    }

    pub(super) fn picture_size(&self, parent: HWND, picture: (u32, u32)) {
        self.change(parent, |updates| {
            if updates.picture == Some(picture) {
                return false;
            }
            updates.picture = Some(picture);
            // A queued cursor may have been sampled for the previous picture.
            // Let the receiver provide a new sample after its revision matches.
            updates.cursor.take().is_some()
        });
    }

    pub(super) fn window_resized(&self, parent: HWND) {
        self.change(parent, |updates| updates.cursor.is_some());
    }

    /// At most one wake-up is pending. The window thread always takes the
    /// latest position, even if it was busy for several updates.
    fn change(&self, parent: HWND, update: impl FnOnce(&mut Updates) -> bool) {
        let mut updates = super::lock(&self.updates);
        if update(&mut updates) && !updates.posted {
            // SAFETY: posting is nonblocking and a concurrently closed window
            // only fails the call. The message has no pointer payload.
            updates.posted = unsafe { PostMessageW(Some(parent), UPDATE_CURSOR, WPARAM(0), LPARAM(0)) }.is_ok();
        }
    }

    /// On the owning thread. Release the mailbox before making window calls.
    pub(super) fn apply(&self, parent: HWND) {
        let (picture, cursor, mut applied) = {
            let mut updates = super::lock(&self.updates);
            updates.posted = false;
            (updates.picture, updates.cursor.clone(), updates.applied.clone())
        };
        let hwnd = HWND(self.hwnd as _);

        let next =
            picture
                .zip(client_size(parent.0 as isize))
                .zip(cursor)
                .filter(|(((pw, ph), (width, height)), cursor)| {
                    *pw > 0 && *ph > 0 && *width > 0 && *height > 0 && valid_bitmap(&cursor.bitmap)
                });
        if let Some(((picture, window), cursor)) = next {
            let result = apply_cursor(hwnd, &mut applied, picture, window, cursor);
            if let Err(error) = result {
                tracing::debug!(%error, "the separate cursor could not be drawn");
                hide(hwnd, &mut applied);
            }
        } else {
            hide(hwnd, &mut applied);
        }
        super::lock(&self.updates).applied = applied;
    }
}

fn same_cursor(first: Option<&CursorOverlay>, second: Option<&CursorOverlay>) -> bool {
    match (first, second) {
        (Some(a), Some(b)) => a.x == b.x && a.y == b.y && Arc::ptr_eq(&a.bitmap, &b.bitmap),
        (None, None) => true,
        _ => false,
    }
}

fn valid_bitmap(bitmap: &CursorBitmap) -> bool {
    (1..=MAX_CURSOR_SIDE).contains(&bitmap.width)
        && (1..=MAX_CURSOR_SIDE).contains(&bitmap.height)
        && bitmap.hot_x < bitmap.width
        && bitmap.hot_y < bitmap.height
        && bitmap.bgra.len() == usize::from(bitmap.width) * usize::from(bitmap.height) * 4
}

fn apply_cursor(
    hwnd: HWND,
    applied: &mut Applied,
    picture: (u32, u32),
    window: (u32, u32),
    cursor: CursorOverlay,
) -> Result<()> {
    let bitmap = cursor.bitmap;
    let rect = fit(picture, window);
    let width = layer_size(bitmap.width, rect.width, picture.0);
    let height = layer_size(bitmap.height, rect.height, picture.1);
    let size = (width, height);
    if applied.size != size
        || !applied
            .bitmap
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &bitmap))
    {
        upload(
            hwnd,
            (i32::from(bitmap.width), i32::from(bitmap.height)),
            size,
            &bitmap.bgra,
        )?;
        applied.bitmap = Some(Arc::clone(&bitmap));
        applied.size = size;
    }
    let hot_x = layer_hot_spot(bitmap.hot_x, bitmap.width, width);
    let hot_y = layer_hot_spot(bitmap.hot_y, bitmap.height, height);
    let origin = cursor_origin(rect, (cursor.x, cursor.y), (hot_x, hot_y));
    if applied.origin != Some(origin) {
        // SAFETY: the child is owned by this thread. The position is in the
        // picture's client pixels, so the toolbar and other windows are clipped.
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                origin.0,
                origin.1,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSENDCHANGING | SWP_NOSIZE | SWP_NOZORDER,
            )
        }?;
        applied.origin = Some(origin);
    }
    if !applied.visible {
        // SAFETY: this thread owns the child and does not activate it.
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWNA) };
        applied.visible = true;
    }
    Ok(())
}

fn layer_size(source: u16, fitted: i32, picture: u32) -> i32 {
    let picture = u64::from(picture);
    let pixels = (u64::from(source) * fitted as u64 + picture / 2) / picture;
    pixels.clamp(1, MAX_LAYER_SIDE) as i32
}

fn layer_hot_spot(source: u16, bitmap: u16, target: i32) -> u16 {
    ((u32::from(source) * target as u32 + u32::from(bitmap) / 2) / u32::from(bitmap)).min(target as u32 - 1) as u16
}

fn hide(hwnd: HWND, applied: &mut Applied) {
    if applied.visible {
        // SAFETY: this thread owns the child.
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        applied.visible = false;
    }
}

fn upload(hwnd: HWND, source: (i32, i32), (width, height): (i32, i32), bgra: &[u8]) -> Result<()> {
    // SAFETY: this private DC, its selected top-down DIB and the blend
    // arguments live through UpdateLayeredWindow. The selected object is
    // restored before the DIB and the memory DC are deleted.
    unsafe {
        let dc = CreateCompatibleDC(None);
        ensure!(!dc.is_invalid(), "the cursor device context is unavailable");
        let result = (|| {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut pixels = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut pixels, None, 0)?;
            let object = HGDIOBJ(bitmap.0);
            let previous = SelectObject(dc, object);
            let result = (|| {
                ensure!(
                    !previous.is_invalid() && !pixels.is_null(),
                    "the cursor bitmap is unavailable"
                );
                // A 32-bit row is always aligned to four bytes.
                let pixels = std::slice::from_raw_parts_mut(pixels.cast(), (width * height * 4) as usize);
                copy_bitmap(source, (width, height), bgra, pixels);
                let size = SIZE { cx: width, cy: height };
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                UpdateLayeredWindow(
                    hwnd,
                    None,
                    None,
                    Some(&size),
                    Some(dc),
                    Some(&POINT::default()),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                )
                .context("the cursor pixels could not be uploaded")
            })();
            if !previous.is_invalid() {
                SelectObject(dc, previous);
            }
            let _ = DeleteObject(object);
            result
        })();
        let _ = DeleteDC(dc);
        result
    }
}

/// Composing a small resized bitmap preserves premultiplied alpha. This is
/// only called for a new shape or a size change, never on cursor movement.
fn copy_bitmap(source: (i32, i32), target: (i32, i32), bgra: &[u8], pixels: &mut [u8]) {
    if source == target {
        pixels.copy_from_slice(bgra);
        return;
    }
    for y in 0..target.1 {
        let row = (y * source.1 / target.1) * source.0;
        for x in 0..target.0 {
            let sample = ((row + x * source.0 / target.0) * 4) as usize;
            let output = ((y * target.0 + x) * 4) as usize;
            pixels[output..output + 4].copy_from_slice(&bgra[sample..sample + 4]);
        }
    }
}

extern "system" fn cursor_procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            // SAFETY: the system passes the layer's own handle.
            let _ = unsafe { ValidateRect(Some(hwnd), None) };
            LRESULT(0)
        }
        // SAFETY: default handling of the layer's own message.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}
