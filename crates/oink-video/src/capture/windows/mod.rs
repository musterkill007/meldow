//! A display ID names a single live lease. A recycled GDI name or a later
//! session with the same PnP path must never revive an old capture handle.
mod convert;
mod cursor;
mod duplication;
mod encoder;
mod icon;
mod session;
#[cfg(test)]
mod test_window;
mod timer;
mod wgc;
mod window;

pub(crate) use cursor::CursorSampler;
pub use icon::application_icon_png;
pub use session::{CaptureSession, start_display, start_window};
pub(crate) use session::{start_sender_display, start_window_only};
pub use window::{
    absence, ensure_window_focus, gather_dialog, leave_full_screen, left_drag_point, move_window_to_display,
    observed_window, onto_stage, park_window, resize_window, restore_window, unminimize_window, window_at_point,
    window_geometry, window_info, window_info as shown_window, window_on, window_scale, window_takes, windows,
};

use super::{ReturnOutcome, ReturnedWindows};
use anyhow::{Context, Result, ensure};
use oink_foundation::window_share::{WindowRect, valid_windows_display_key};
use oink_vdisplay::{lease::Lease, settings::select_mode, topology::Target};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use std::time::{Duration, Instant};

static ACTIVE: Mutex<Weak<Binding>> = Mutex::new(Weak::new());
static NEXT: AtomicU32 = AtomicU32::new(1);

struct Binding {
    id: u32,
    key: String,
    lease: Lease,
    closed: AtomicBool,
    cursor: Mutex<Option<CursorOutput>>,
}

#[derive(Clone, Copy)]
struct CursorOutput {
    rect: WindowRect,
    monitor: usize,
    seen: Instant,
}

impl Binding {
    fn target(&self) -> Result<Target> {
        ensure!(!self.closed.load(Ordering::Acquire), "the extended display has closed");
        let target = self.lease.target()?;
        ensure!(
            target.key == self.key && !self.closed.load(Ordering::Acquire),
            "display identity changed"
        );
        Ok(target)
    }
}

fn target(id: u32) -> Result<Target> {
    let display = ACTIVE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .upgrade()
        .filter(|current| current.id == id)
        .context("the extended display is no longer active")?;
    display.target()
}

pub fn display_key(id: u32) -> Option<String> {
    target(id).ok().map(|target| target.key)
}

pub fn is_extended_display(id: u32) -> bool {
    target(id).is_ok()
}

/// Where the extended display stands, and an error once it is gone.
pub fn extended_display_place(id: u32) -> Result<Option<WindowRect>> {
    Ok(Some(rect(&target(id)?)).filter(|rect| rect.valid()))
}

fn rect(target: &Target) -> WindowRect {
    WindowRect {
        x: target.x.into(),
        y: target.y.into(),
        width: target.width.into(),
        height: target.height.into(),
    }
}

pub struct VirtualDisplay {
    binding: Arc<Binding>,
    returned: AtomicBool,
}

impl std::fmt::Debug for VirtualDisplay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VirtualDisplay")
            .field("id", &self.id())
            .finish_non_exhaustive()
    }
}

impl VirtualDisplay {
    pub fn create(_serial: u32, points: (u32, u32)) -> Result<Self> {
        ensure!(points.0 > 0 && points.1 > 0, "invalid display dimensions");
        Self::from_lease(Lease::acquire()?, points)
    }

    /// Transfer the agent's activation to the display, so every early
    /// return and the normal screen teardown release exactly one lease.
    pub fn from_lease(lease: Lease, points: (u32, u32)) -> Result<Self> {
        ensure!(points.0 > 0 && points.1 > 0, "invalid display dimensions");
        let target = lease.target()?;
        ensure!(valid_windows_display_key(&target.key), "unsupported monitor path");
        let display = Self {
            binding: Arc::new(Binding {
                id: NEXT.fetch_add(1, Ordering::Relaxed),
                key: target.key,
                lease,
                closed: AtomicBool::new(false),
                cursor: Mutex::new(None),
            }),
            returned: AtomicBool::new(false),
        };
        display.resize(points)?;
        *ACTIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::downgrade(&display.binding);
        Ok(display)
    }

    pub fn id(&self) -> u32 {
        self.binding.id
    }

    pub fn bounds(&self) -> Option<WindowRect> {
        self.binding
            .target()
            .ok()
            .map(|target| rect(&target))
            .filter(|rect| rect.valid())
    }

    pub fn resize(&self, points: (u32, u32)) -> Result<()> {
        self.resize_with_density(points, 1)
    }

    pub fn resize_with_density(&self, points: (u32, u32), density: u32) -> Result<()> {
        self.resize_with_refresh(points, density, 60).map(|_| ())
    }

    pub fn resize_with_refresh(&self, points: (u32, u32), density: u32, hz: u32) -> Result<u32> {
        ensure!(
            points.0 > 0 && points.1 > 0 && matches!(density, 1 | 2) && (30..=240).contains(&hz),
            "invalid extended display mode"
        );
        let pixels = (points.0.saturating_mul(density), points.1.saturating_mul(density));
        let selected = select_mode(pixels, hz);
        let before = self.binding.target()?;
        if (before.width, before.height, before.hz) == (selected.width, selected.height, selected.hz) {
            return Ok(before.hz);
        }
        let actual = self.binding.lease.set_mode(selected)?;
        ensure!(actual.key == self.binding.key, "display identity changed during resize");
        tracing::info!(requested = ?pixels, requested_hz = hz, width = actual.width, height = actual.height,
            actual_hz = actual.hz, "verified extended display mode");
        Ok(actual.hz)
    }

    pub fn return_windows(&self) -> ReturnedWindows {
        if self.returned.swap(true, Ordering::AcqRel) {
            return ReturnedWindows::default();
        }
        match self.binding.lease.return_windows() {
            Ok((moved, left)) => ReturnedWindows {
                moved,
                left,
                outcome: ReturnOutcome::Done,
            },
            Err(error) => {
                tracing::warn!(%error, "could not safely return extended display windows");
                ReturnedWindows {
                    outcome: ReturnOutcome::NotDedicated,
                    ..Default::default()
                }
            }
        }
    }
}

impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        // Also cover preparation errors and cancellations before the agent
        // has had a chance to store the display in its session.
        self.return_windows();
        self.binding.closed.store(true, Ordering::Release);
    }
}

// The cursor poller runs more often than capture. Use only the output
// confirmed by the live capture session, without re-enumerating devices.
fn cursor_monitor(display: u32, rect: WindowRect) -> Option<usize> {
    let binding = ACTIVE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .upgrade()?;
    if binding.id != display
        || binding.closed.load(Ordering::Acquire)
        || binding.lease.cancelled().load(Ordering::Acquire)
    {
        return None;
    }
    let output = (*binding.cursor.lock().unwrap_or_else(std::sync::PoisonError::into_inner))?;
    (output.rect == rect && output.seen.elapsed() < Duration::from_millis(500)).then_some(output.monitor)
}
