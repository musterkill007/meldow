//! The extended display behind one source session. It starts empty; people
//! drag any windows onto it and those come back to the main display when it closes.
//! Every method blocks on native display work; call them from blocking threads.
use oink_foundation::{DeviceId, window_share::WindowRect};
use oink_video::capture::VirtualDisplay;

pub(crate) struct ExtendedScreen {
    display: Option<VirtualDisplay>,
    points: (u32, u32),
}

impl std::fmt::Debug for ExtendedScreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtendedScreen")
            .field("display", &self.display)
            .field("points", &self.points)
            .finish()
    }
}

/// A stable display serial per peer keeps the macOS display UUID, and with it
/// Oink's per-screen layout state, the same across sessions.
pub(crate) fn display_serial(peer: DeviceId) -> u32 {
    u32::from_le_bytes([peer.0[0], peer.0[1], peer.0[2], peer.0[3]]).max(1)
}

impl ExtendedScreen {
    /// Creates an empty display at `points` and returns it with its global
    /// rectangle. Nothing is left behind on failure.
    pub(crate) fn open(peer: DeviceId, points: (u32, u32)) -> Result<(Self, WindowRect), String> {
        let display = VirtualDisplay::create(display_serial(peer), points).map_err(|e| e.to_string())?;
        let screen = Self {
            display: Some(display),
            points,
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

    pub(crate) fn points(&self) -> (u32, u32) {
        self.points
    }

    /// Changes the display's size in points and returns its new rectangle.
    pub(crate) fn resize(&mut self, points: (u32, u32), density: u32) -> Result<WindowRect, String> {
        let display = self
            .display
            .as_ref()
            .ok_or_else(|| "The extended display is closed".to_string())?;
        display
            .resize_with_density(points, density)
            .map_err(|e| e.to_string())?;
        self.points = points;
        display
            .bounds()
            .ok_or_else(|| "The extended display has no position".to_string())
    }
}

impl Drop for ExtendedScreen {
    /// Brings the windows on the display back to the main display first, so
    /// they do not land wherever macOS puts a removed display's windows, then
    /// removes the display.
    fn drop(&mut self) {
        if let Some(display) = &self.display {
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
    fn display_serial_is_stable_per_peer_and_never_zero() {
        let peer = DeviceId([7; 32]);
        assert_eq!(display_serial(peer), display_serial(peer));
        assert_ne!(display_serial(peer), display_serial(DeviceId([8; 32])));
        assert_eq!(display_serial(DeviceId([0; 32])), 1);
    }
}
