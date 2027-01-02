//! The extended display behind one source session. It starts empty; people
//! drag any windows onto it and those come back to the main display when it closes.
//! Every method blocks on native display work; call them from blocking threads.
use super::{Node, lock, placement, places};
use oink_display::arrangement::NativeConfiguration;
use oink_foundation::{
    DeviceId,
    window_share::{DEFAULT_VIDEO_FPS, DisplayMode, WindowRect},
};
use oink_video::capture::VirtualDisplay;

pub(crate) struct ExtendedScreen {
    display: Option<VirtualDisplay>,
    key: Option<String>,
    /// The computer that shows it, and the monitor there that it was last placed for.
    viewer: DeviceId,
    monitor: Option<String>,
    /// Holds independent windows. Nobody sees the screen itself.
    parked: bool,
    // A native mode can differ from the request. Repeating the same
    // ViewerSize must not cause repeated mode switches.
    requested: (DisplayMode, u32),
    /// The refresh rate that the last request obtained.
    refresh_hz: u32,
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

/// A layout identity comes from the native display inventory. A serial or
/// a process-local number is never accepted as a screen key.
#[cfg(target_os = "macos")]
fn native_key(display_id: u32) -> Option<String> {
    oink_display::macos_display_key(display_id)
        .filter(|key| oink_foundation::window_share::valid_source_display_key(key))
}
#[cfg(windows)]
fn native_key(display_id: u32) -> Option<String> {
    oink_video::capture::display_key(display_id)
        .filter(|key| oink_foundation::window_share::valid_windows_display_key(key))
}
#[cfg(not(any(target_os = "macos", windows)))]
fn native_key(_: u32) -> Option<String> {
    None
}

pub(super) const IDENTITY_LOST: &str = "extended_display_identity_lost: the virtual display changed or disconnected";

fn initial_key(mut read: impl FnMut() -> Option<String>, mut wait: impl FnMut()) -> Option<String> {
    // A native display may acquire its inventory key after its handle
    // becomes available. Keep the retry on the blocking thread.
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
    pub(crate) fn open(
        node: &Node,
        viewer: DeviceId,
        points: (u32, u32),
        parked: bool,
        active: &impl Fn() -> Result<(), String>,
    ) -> Result<(Self, WindowRect), String> {
        // The new display must not be observed before the shared layout knows
        // that it is ours.
        let _observation = lock(&node.inner.profiles.native.observation_gate);
        active()?;
        let before = placement::desktop(node);
        #[cfg(windows)]
        let display = {
            let lease = crate::display_driver::acquire(node, active)?;
            VirtualDisplay::from_lease(lease, points).map_err(|error| {
                tracing::warn!(%error, "could not verify the leased display");
                crate::display_driver::FAILED.to_owned()
            })?
        };
        #[cfg(not(windows))]
        let display = VirtualDisplay::create(display_serial(viewer), points).map_err(|e| e.to_string())?;
        let screen = Self {
            viewer,
            monitor: None,
            parked,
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
            refresh_hz: DEFAULT_VIDEO_FPS,
        };
        #[cfg(windows)]
        if screen.key.is_none() {
            return Err(crate::display_driver::FAILED.into());
        }
        if let (Some(key), Ok(group)) = (&screen.key, node.link_config()) {
            group.place_virtual_display(key.clone(), None);
        }
        active()?;
        let bounds = screen.place(node, before.as_ref())?;
        Ok((screen, bounds))
    }

    pub(super) fn bounds(&self) -> Result<WindowRect, String> {
        self.display
            .as_ref()
            .and_then(VirtualDisplay::bounds)
            .ok_or_else(|| "The extended display has no position".to_string())
    }

    /// Stands the display where it belongs among the displays of this computer, and those back to
    /// where they stood `before` it came or took another mode.
    pub(super) fn place(&self, node: &Node, before: Option<&NativeConfiguration>) -> Result<WindowRect, String> {
        self.verify_binding()?;
        let current = self.bounds()?;
        let Some(key) = self.key.as_deref() else {
            return Ok(current);
        };
        if !oink_video::capture::is_extended_display(self.display_id()) {
            return Ok(current);
        }
        let shown = (!self.parked).then_some((self.viewer, self.monitor.as_deref()));
        placement::arrange(node, key, current, shown, before);
        self.verify_binding()?;
        // Never feed predicted coordinates to the video or input paths.
        self.bounds()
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

    /// Where the display stands now, and nothing while the system is too busy to tell. An error
    /// once it is another one than was opened, or shows more than itself.
    pub(super) fn stands(&self) -> Result<Option<WindowRect>, String> {
        self.verify_binding()?;
        oink_video::capture::extended_display_place(self.display_id()).map_err(|error| error.to_string())
    }

    pub(crate) fn matches(&self, mode: DisplayMode, hz: u32) -> bool {
        self.requested == (mode, hz)
    }

    /// The monitor of the viewer that the display was last placed for.
    pub(crate) fn monitor(&self) -> Option<&str> {
        self.monitor.as_deref()
    }

    /// Gives the display its mode and stands it towards the monitor that shows it, if any.
    pub(crate) fn resize(
        &mut self,
        node: &Node,
        mode: DisplayMode,
        hz: u32,
        monitor: Option<String>,
        active: impl FnOnce() -> bool,
    ) -> Result<(WindowRect, u32), String> {
        self.verify_binding()?;
        let display = self
            .display
            .as_ref()
            .ok_or_else(|| "The extended display is closed".to_string())?;
        // Only its place may be stale.
        let mut before = None;
        if !self.matches(mode, hz) {
            before = placement::desktop(node);
            self.refresh_hz = display
                .resize_with_refresh(mode.points, mode.density, hz)
                .map_err(|e| e.to_string())?;
        }
        self.monitor = monitor;
        let rect = if active() {
            self.place(node, before.as_ref())?
        } else {
            self.verify_binding()?;
            self.bounds()?
        };
        self.requested = (mode, hz);
        Ok((rect, self.refresh_hz))
    }
}

impl Drop for ExtendedScreen {
    /// Return windows while the dedicated display still belongs to the
    /// session. The OS may leave them off screen after detachment.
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
        // The other windows stay in their places.
        let _change = self.parked.then(places::Change::begin);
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
    fn a_late_windows_monitor_key_is_bound_to_its_exact_instance() {
        const KEY: &str = r"\\?\DISPLAY#TEST001#5&abc&0&UID7#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
        let mut reads = 0;
        let key = initial_key(
            || {
                reads += 1;
                (reads == 6).then(|| KEY.to_owned())
            },
            || {},
        );
        assert_eq!(key.as_deref(), Some(KEY));
        assert!(binding_matches(key.as_deref(), || Some(KEY.to_owned())));
        assert!(!binding_matches(key.as_deref(), || Some(KEY.replace("UID7", "UID8"))));
        assert!(!binding_matches(key.as_deref(), || None));
    }

    #[test]
    fn display_serial_is_stable_per_peer_and_never_zero() {
        let peer = DeviceId([7; 32]);
        assert_eq!(display_serial(peer), display_serial(peer));
        assert_ne!(display_serial(peer), display_serial(DeviceId([8; 32])));
        assert_eq!(display_serial(DeviceId([0; 32])), 1);
    }
}
