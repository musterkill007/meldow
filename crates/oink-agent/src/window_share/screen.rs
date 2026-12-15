//! The extended display behind one source session. It starts empty; people
//! drag any windows onto it and those come back to the main display when it closes.
//! Every method blocks on native display work; call them from blocking threads.
use oink_foundation::{
    DeviceId,
    window_share::{DEFAULT_VIDEO_FPS, DisplayMode, WindowRect},
};
use oink_video::capture::VirtualDisplay;

pub(crate) struct ExtendedScreen {
    display: Option<VirtualDisplay>,
    key: Option<String>,
    // Remember the request separately from the effective rate: if macOS
    // falls back, the same ViewerSize must not cause repeated mode switches.
    requested: (DisplayMode, u32),
}

impl std::fmt::Debug for ExtendedScreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtendedScreen")
            .field("display", &self.display)
            .field("requested", &self.requested)
            .finish()
    }
}

/// A stable display serial per peer keeps the macOS display UUID, and with it
/// Oink's per-screen layout state, the same across sessions.
pub(crate) fn display_serial(peer: DeviceId) -> u32 {
    u32::from_le_bytes([peer.0[0], peer.0[1], peer.0[2], peer.0[3]]).max(1)
}

/// Only the display UUID supplied by CoreGraphics is a layout identity. The
/// per-peer serial is an input to display creation, never a screen key.
#[cfg(target_os = "macos")]
fn native_key(display_id: u32) -> Option<String> {
    oink_display::macos_display_key(display_id)
        .filter(|key| oink_foundation::window_share::valid_source_display_key(key))
}
#[cfg(not(target_os = "macos"))]
fn native_key(_: u32) -> Option<String> {
    None
}

pub(super) const IDENTITY_LOST: &str = "extended_display_identity_lost: the virtual display changed or disconnected";

fn initial_key(mut read: impl FnMut() -> Option<String>, mut wait: impl FnMut()) -> Option<String> {
    // CoreGraphics can enumerate a newly created display one or two callbacks
    // after its handle becomes available. Keep the retry on the blocking thread.
    for _ in 0..5 {
        if let Some(key) = read() {
            return Some(key);
        }
        wait();
    }
    read()
}

fn binding_matches(expected: Option<&str>, current: impl FnOnce() -> Option<String>) -> bool {
    expected.is_none_or(|key| current().as_deref() == Some(key))
}

impl ExtendedScreen {
    /// Creates an empty display at `points` and returns it with its global
    /// rectangle. Nothing is left behind on failure.
    pub(crate) fn open(peer: DeviceId, points: (u32, u32)) -> Result<(Self, WindowRect), String> {
        let display = VirtualDisplay::create(display_serial(peer), points).map_err(|e| e.to_string())?;
        let screen = Self {
            key: initial_key(
                || native_key(display.id()),
                || std::thread::sleep(std::time::Duration::from_millis(40)),
            ),
            display: Some(display),
            requested: (
                DisplayMode {
                    points,
                    pixels: points,
                    density: 1,
                },
                DEFAULT_VIDEO_FPS,
            ),
        };
        let bounds = screen
            .display
            .as_ref()
            .and_then(VirtualDisplay::bounds)
            .ok_or_else(|| "The extended display has no position".to_string())?;
        Ok((screen, bounds))
    }

    pub(crate) fn display_id(&self) -> u32 {
        self.display.as_ref().map_or(0, VirtualDisplay::id)
    }

    pub(super) fn source_display_key(&self) -> Option<String> {
        self.key.clone()
    }

    pub(super) fn verify_binding(&self) -> Result<(), String> {
        if !binding_matches(self.key.as_deref(), || native_key(self.display_id())) {
            return Err(IDENTITY_LOST.into());
        }
        Ok(())
    }

    pub(crate) fn matches(&self, mode: DisplayMode, hz: u32) -> bool {
        self.requested == (mode, hz)
    }

    pub(crate) fn resize(&mut self, mode: DisplayMode, hz: u32) -> Result<(WindowRect, u32), String> {
        self.verify_binding()?;
        let display = self
            .display
            .as_ref()
            .ok_or_else(|| "The extended display is closed".to_string())?;
        let actual = display
            .resize_with_refresh(mode.points, mode.density, hz)
            .map_err(|e| e.to_string())?;
        let rect = display
            .bounds()
            .ok_or_else(|| "The extended display has no position".to_string())?;
        self.verify_binding()?;
        self.requested = (mode, hz);
        Ok((rect, actual))
    }
}

impl Drop for ExtendedScreen {
    /// Brings the windows on the display back to the main display first, so
    /// they do not land wherever macOS puts a removed display's windows, then
    /// removes the display.
    fn drop(&mut self) {
        // With no UUID we still own the retained VirtualDisplay. Native
        // return_plan checks its vendor, model, active, mirror and overlap
        // state before the first move and again for each process.
        if let Some(display) = &self.display
            && self.verify_binding().is_ok()
        {
            let returned = display.return_windows();
            tracing::info!(
                moved = returned.moved,
                left = returned.left,
                outcome = ?returned.outcome,
                "returned windows from the extended display"
            );
        }
        // Assigning drops the display here, after the windows have moved.
        self.display = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delayed_uuid_is_retried_but_missing_identity_never_invents_a_key() {
        let mut attempts = [None, None, Some("uuid".into())].into_iter();
        let mut waits = 0;
        assert_eq!(
            initial_key(|| attempts.next().unwrap(), || waits += 1).as_deref(),
            Some("uuid")
        );
        assert_eq!(waits, 2);
        waits = 0;
        assert_eq!(initial_key(|| None, || waits += 1), None);
        assert_eq!(waits, 5);
        assert!(binding_matches(None, || None));
        assert!(binding_matches(Some("current"), || Some("current".into())));
        assert!(!binding_matches(Some("current"), || None));
        assert!(!binding_matches(Some("current"), || Some("replacement".into())));
    }

    #[test]
    fn display_serial_is_stable_per_peer_and_never_zero() {
        let peer = DeviceId([7; 32]);
        assert_eq!(display_serial(peer), display_serial(peer));
        assert_ne!(display_serial(peer), display_serial(DeviceId([8; 32])));
        assert_eq!(display_serial(DeviceId([0; 32])), 1);
    }
}
