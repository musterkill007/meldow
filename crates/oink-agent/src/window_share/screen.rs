//! The extended display behind one source session and the window moved onto it.
//! Every method blocks on native display work; call them from blocking threads.
use oink_foundation::{
    DeviceId,
    window_share::{WindowInfo, WindowRect},
};
use oink_video::capture::{self, VirtualDisplay};

pub(crate) struct ExtendedScreen {
    display: Option<VirtualDisplay>,
    window: WindowInfo,
    /// The window's frame before the share; restored when the screen closes.
    original: Option<WindowRect>,
    points: (u32, u32),
}

impl std::fmt::Debug for ExtendedScreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtendedScreen")
            .field("display", &self.display)
            .field("points", &self.points)
            .finish_non_exhaustive()
    }
}

/// A stable display serial per peer keeps the macOS display UUID, and with it
/// Oink's per-screen layout state, the same across sessions.
pub(crate) fn display_serial(peer: DeviceId) -> u32 {
    u32::from_le_bytes([peer.0[0], peer.0[1], peer.0[2], peer.0[3]]).max(1)
}

impl ExtendedScreen {
    /// Creates the display at `points` and moves `window` onto it. Returns the
    /// display's global rectangle. Nothing is left behind on failure.
    pub(crate) fn open(peer: DeviceId, window: &WindowInfo, points: (u32, u32)) -> Result<(Self, WindowRect), String> {
        let display = VirtualDisplay::create(display_serial(peer), points).map_err(|e| e.to_string())?;
        let bounds = display
            .bounds()
            .ok_or_else(|| "The extended display has no position".to_string())?;
        let mut screen = Self {
            display: Some(display),
            window: window.clone(),
            original: None,
            points,
        };
        screen.original = Some(capture::move_window_to_display(window, bounds).map_err(|e| e.to_string())?);
        Ok((screen, bounds))
    }

    pub(crate) fn display_id(&self) -> u32 {
        self.display.as_ref().map_or(0, VirtualDisplay::id)
    }

    pub(crate) fn points(&self) -> (u32, u32) {
        self.points
    }

    /// Changes the display's size in points and returns its new rectangle.
    pub(crate) fn resize(&mut self, points: (u32, u32)) -> Result<WindowRect, String> {
        let display = self
            .display
            .as_ref()
            .ok_or_else(|| "The extended display is closed".to_string())?;
        display.resize(points).map_err(|e| e.to_string())?;
        self.points = points;
        display
            .bounds()
            .ok_or_else(|| "The extended display has no position".to_string())
    }
}

impl Drop for ExtendedScreen {
    /// Puts the window back first, so it does not land wherever macOS moves the
    /// windows of a removed display, then removes the display.
    fn drop(&mut self) {
        if let Some(frame) = self.original.take()
            && !capture::restore_window(&self.window, frame)
        {
            tracing::info!("shared window could not be restored; it may have been closed");
        }
        // Assigning drops the display here, after the window restore above.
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
