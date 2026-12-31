//! Window-share session identities and geometry; video bytes never enter these messages.
use crate::{
    DeviceId,
    input::{Gesture, KeyCode, MouseButton, ScrollPhase, SourceKind},
    session::Boot,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// The W0 lane and its window-session messages, as first released.
pub const CAPABILITY: &str = "oink.window-share/1";
/// Sessions that show an extended display: larger pictures, viewer sizes,
/// no single source window. A peer with only [`CAPABILITY`] cannot take part.
pub const DISPLAY_CAPABILITY: &str = "oink.display-extension/1";
pub const MAX_SDP_BYTES: usize = 8 * 1024;

/// Older viewers validate the two dimensions independently.
pub const FLEXIBLE_VIDEO_CAPABILITY: &str = "oink.display-geometry/1";
/// Peers with this capability accept a refresh rate in ViewerSize.
pub const REFRESH_CAPABILITY: &str = "oink.display-refresh/1";
/// The source may identify its virtual display in the acknowledged geometry.
pub const DISPLAY_KEY_CAPABILITY: &str = "meldow.display-key/1";
/// A viewer may ask an authorized source to open a display.
pub const DISPLAY_REQUEST_CAPABILITY: &str = "meldow.display-request/1";
/// Both ends support a viewer on macOS.
pub const MAC_VIEWER_CAPABILITY: &str = "meldow.display-viewer-macos/1";
/// Both ends support a Windows source and its display device path.
pub const WINDOWS_SOURCE_CAPABILITY: &str = "meldow.display-source-windows/1";
/// Independent windows sharing one four-track video transport.
pub const INDEPENDENT_CAPABILITY: &str = "meldow.independent-windows/1";
/// The original four-track capability also covers Mac senders that cannot
/// receive independent windows. A Mac viewer needs this additional agreement,
/// so the computer that sends the windows offers it as well.
pub const INDEPENDENT_MAC_VIEWER_CAPABILITY: &str = "meldow.independent-mac-viewer/1";
/// Tracks per connection are part of the SDP contract, independent of the
/// number of windows the owner can admit.
pub const WINDOW_SLOTS: usize = 4;
/// A resource guard on both ends. Allocate another connection only on demand.
pub const MAX_INDEPENDENT_WINDOWS: usize = 4 * WINDOW_SLOTS;
pub const WINDOW_RESUME_CAPABILITY: &str = "meldow.window-resume/1";
pub const WINDOW_GROUPS_CAPABILITY: &str = "meldow.window-groups/1";
/// The viewer reports which of its monitors shows the picture.
pub const VIEWER_PLACE_CAPABILITY: &str = "meldow.display-place/1";
/// The source may tell the viewer which of its monitors is to show the picture.
pub const SHOW_ON_CAPABILITY: &str = "meldow.display-show-on/1";
/// Either end keeps a running extended display while the control lane is away.
pub const DISPLAY_RESUME_CAPABILITY: &str = "meldow.display-resume/1";
/// The viewer takes a window that is still under the pointer's button, and the
/// icon of a window's application.
pub const WINDOW_CARRY_CAPABILITY: &str = "meldow.window-carry/1";
/// Single windows come from Windows too. A Mac gets every application over a
/// connection of its own, as it shows them in processes of their own.
pub const WINDOW_APPS_CAPABILITY: &str = "meldow.window-apps/1";
/// Base64 text of an icon. With its session id it has to fit one message of the
/// control lane, whose content is limited to 15 KiB.
pub const MAX_ICON_BYTES: usize = 14 * 1024;

/// The prefix identifies one WebRTC connection. Each reuse of a track gets
/// a fresh suffix, so an old viewer cannot issue commands for its successor.
pub fn independent_group(id: &str) -> Option<&str> {
    independent_slot(id).map(|_| &id[..24])
}

pub fn independent_slot(id: &str) -> Option<usize> {
    if !valid_session_id(id) || !id.starts_with("af") || id.as_bytes()[30] != b'a' {
        return None;
    }
    let slot = usize::from(id.as_bytes()[31] - b'0');
    (slot < WINDOW_SLOTS).then_some(slot)
}

pub const DEFAULT_VIDEO_FPS: u32 = 60;
pub const MAX_VIDEO_FPS: u32 = 240;
pub const MAX_VIDEO_EDGE: u32 = 4096;
/// Keep the same pixel budget in landscape and portrait.
pub const MAX_VIDEO: (u32, u32) = (3840, 2160);
/// Smallest extended display in points; a smaller viewer is letterboxed.
pub const MIN_SCREEN_POINTS: (u32, u32) = (640, 400);
/// Extended display size before the viewer has reported its own size.
pub const DEFAULT_SCREEN_POINTS: (u32, u32) = (1600, 900);

pub fn valid_session_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// An opaque monitor interface path from QueryDisplayConfig. Keep it exactly
/// as enumerated for comparison with the owner's display inventory.
pub fn valid_windows_display_key(key: &str) -> bool {
    key.len() <= 256
        && key
            .strip_prefix(r"\\?\DISPLAY#")
            .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|byte| (b' '..=b'~').contains(&byte)))
}

/// The owner identifies its display by a macOS CFUUID or a Windows monitor path.
pub fn valid_source_display_key(key: &str) -> bool {
    if valid_windows_display_key(key) {
        return true;
    }
    key.len() == 36
        && key != "00000000-0000-0000-0000-000000000000"
        && key.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}
impl WindowRect {
    pub fn valid(self) -> bool {
        [self.x, self.y, self.width, self.height]
            .into_iter()
            .all(f64::is_finite)
            && self.width > 0.0
            && self.height > 0.0
            && self.width <= 32768.0
            && self.height <= 32768.0
            && self.x.abs() <= 1_000_000.0
            && self.y.abs() <= 1_000_000.0
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowInfo {
    pub id: u32,
    pub pid: i32,
    pub app_name: String,
    pub title: String,
    pub rect: WindowRect,
}
impl WindowInfo {
    pub fn valid(&self) -> bool {
        self.id != 0 && self.pid > 0 && self.app_name.len() <= 1024 && self.title.len() <= 4096 && self.rect.valid()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowGeometry {
    pub revision: u64,
    #[serde(default)]
    pub rtp_timestamp: Option<u32>,
    pub rect: WindowRect,
    pub width: u32,
    pub height: u32,
}
impl WindowGeometry {
    pub fn valid(self) -> bool {
        self.revision > 0
            && self.rect.valid()
            && self.width > 0
            && self.height > 0
            && self.width <= MAX_VIDEO_EDGE
            && self.height <= MAX_VIDEO_EDGE
            && self.width * self.height <= MAX_VIDEO.0 * MAX_VIDEO.1
    }
}

/// The viewer's picture area in physical pixels and its display scale (DPI / 96).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewerSize {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    /// Zero when the monitor rate is unknown or the peer predates negotiation.
    #[serde(default, skip_serializing_if = "unknown_refresh")]
    pub refresh_hz: u32,
}

/// Which monitor of the viewing computer shows the picture. The picture covers
/// it only in full screen and in front of the person: not in a window, while
/// minimized, on another Space or behind another window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewerPlace {
    /// The monitor's key in the viewing computer's display inventory.
    pub monitor: String,
    pub covers: bool,
}
impl ViewerPlace {
    pub fn valid(&self) -> bool {
        valid_monitor_key(&self.monitor)
    }
}

/// The key of any monitor in a computer's display inventory.
pub fn valid_monitor_key(key: &str) -> bool {
    (1..=512).contains(&key.len())
}

fn unknown_refresh(hz: &u32) -> bool {
    *hz == 0
}

impl ViewerSize {
    /// Older viewers reject unfamiliar fields. Only send the extension after
    /// both ends have negotiated it on the authenticated control link.
    pub fn for_peer(self, refresh_supported: bool) -> Self {
        Self {
            refresh_hz: if refresh_supported { self.refresh_hz } else { 0 },
            ..self
        }
    }

    pub fn valid(self) -> bool {
        (1..=16384).contains(&self.width)
            && (1..=16384).contains(&self.height)
            && (self.refresh_hz == 0 || (30..=MAX_VIDEO_FPS).contains(&self.refresh_hz))
            && self.scale.is_finite()
            && (0.5..=4.0).contains(&self.scale)
    }
}

/// A single decision for macOS display configuration and video capture.
/// Never stretch one axis independently when fitting a larger desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayMode {
    pub points: (u32, u32),
    pub density: u32,
    pub pixels: (u32, u32),
}

impl DisplayMode {
    /// Respect the H.264 level 5.2 macroblock budget without changing the
    /// desktop's size. Use a common monitor rate when we cannot match exactly.
    pub fn video_fps(self, refresh_hz: u32) -> u32 {
        let requested = if refresh_hz == 0 {
            DEFAULT_VIDEO_FPS
        } else {
            refresh_hz.clamp(30, MAX_VIDEO_FPS)
        };
        let (w, h) = self.pixels;
        let blocks = u64::from(w.div_ceil(16)) * u64::from(h.div_ceil(16));
        let limit = (2_073_600 / blocks.max(1)) as u32;
        if requested <= limit {
            return requested;
        }
        [240, 200, 180, 165, 144, 120, 100, 90, 75, 60]
            .into_iter()
            .find(|&fps| fps <= limit)
            .unwrap_or(DEFAULT_VIDEO_FPS)
    }
}

fn fit_video(width: u32, height: u32, flexible: bool) -> (u32, u32) {
    let (w, h) = (width.max(2) as f64, height.max(2) as f64);
    let (max_w, max_h) = if flexible {
        (MAX_VIDEO_EDGE, MAX_VIDEO_EDGE)
    } else {
        MAX_VIDEO
    };
    let scale = 1.0_f64
        .min(max_w as f64 / w)
        .min(max_h as f64 / h)
        .min(((MAX_VIDEO.0 * MAX_VIDEO.1) as f64 / (w * h)).sqrt());
    let even = |v: f64| ((v * scale) as u32 & !1).max(2);
    (even(w), even(h))
}

impl ViewerSize {
    pub fn display_mode(self, flexible: bool) -> DisplayMode {
        let (width, height) = fit_video(self.width, self.height, flexible);
        let (min_w, min_h) = MIN_SCREEN_POINTS;
        // Prefer native pixels to upsampling a 1x desktop. A small window
        // can switch to 1x when a Retina desktop would no longer fit.
        let density = if self.scale >= 1.4 && width >= min_w * 2 && height >= min_h * 2 {
            2
        } else {
            1
        };
        if width >= min_w && height >= min_h {
            return DisplayMode {
                points: (width / density, height / density),
                density,
                pixels: (width, height),
            };
        }
        // Very small windows display a scaled desktop. Bound extreme aspect
        // ratios as well, so dragging to a sliver never creates a huge display.
        let grow = (min_w as f64 / width as f64).max(min_h as f64 / height as f64);
        let points = (
            ((width as f64 * grow).round() as u32).clamp(min_w, MAX_VIDEO_EDGE),
            ((height as f64 * grow).round() as u32).clamp(min_h, MAX_VIDEO_EDGE),
        );
        DisplayMode {
            points,
            density: 1,
            pixels: if points.0 == MAX_VIDEO_EDGE || points.1 == MAX_VIDEO_EDGE {
                encode_size(points, Some(ViewerSize { width, height, ..self }))
            } else {
                (width, height)
            },
        }
    }
}

pub fn screen_points(viewer: ViewerSize) -> (u32, u32) {
    viewer.display_mode(true).points
}

/// Fit an existing display in both dimensions of the available picture area.
pub fn encode_size(points: (u32, u32), viewer: Option<ViewerSize>) -> (u32, u32) {
    let (pw, ph) = (points.0.max(2) as f64, points.1.max(2) as f64);
    let scale = viewer.map_or(1.0, |v| (v.width as f64 / pw).min(v.height as f64 / ph));
    fit_video((pw * scale) as u32, (ph * scale) as u32, true)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowDirection {
    Source,
    Viewer,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowState {
    Connecting,
    Ready,
    Closed,
    Failed,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowSession {
    pub id: String,
    #[serde(with = "device_key")]
    pub peer: DeviceId,
    pub source_window: WindowInfo,
    pub geometry: WindowGeometry,
    pub direction: WindowDirection,
    pub state: WindowState,
    pub offer_sdp: Option<String>,
    pub error: Option<String>,
    /// The session shows the source computer's extended display.
    #[serde(default)]
    pub display: bool,
    /// Owned by this device for Source sessions, by `peer` for Viewer sessions.
    /// Only exposed while a dedicated display is ready and its binding is live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_display_key: Option<String>,
    /// Where the viewer shows a live session, known to both ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<ViewerPlace>,
    /// Viewer only: the window hangs on the pointer until the person lets go. See [`valid_hold`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<f64>,
    /// Viewer only: where the person let go of it, for a viewer that has no window yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released: Option<WindowRelease>,
    /// Viewer only: the icon of the window's application. See [`valid_icon`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<Arc<str>>,
    /// Viewer only: the source's window is minimized, and so is the viewer's
    /// until the person brings that one back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub minimized: bool,
    /// Viewer only: where the person wants an extended display, until it stands there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_in: Option<ShowIn>,
    /// The connection to the peer is interrupted. The session goes on once it is back. Of a single
    /// window only its viewer knows.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
}
impl WindowSession {
    /// The person brings the window here with the pointer, or just did.
    pub fn dragged(&self) -> bool {
        self.held.is_some() || self.released.is_some()
    }

    /// Names what one viewer process on a Mac shows: an extended display by
    /// itself, or all single windows of one media connection, which processes
    /// cannot share. Only the first is a whole session id.
    pub fn viewer_key(&self) -> &str {
        independent_group(&self.id)
            .filter(|_| !self.display)
            .unwrap_or(&self.id)
    }
}

/// The monitor on which the person wants an extended display.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShowIn {
    /// Its bounds, in the units of [`WindowRelease`].
    pub area: WindowRect,
    /// They have just chosen it at the computer that shows the picture. Only then
    /// may the picture take the keyboard there.
    pub here: bool,
}

/// The pointer's global position, as the viewer's system counts it: points from
/// the upper left corner of the primary screen on a Mac, pixels on Windows.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowRelease {
    pub x: f64,
    pub y: f64,
    /// What [`WindowSession::held`] was.
    pub share: f64,
}

/// Where along the width of its title bar the pointer holds a window, from 0 to 1.
pub fn valid_hold(share: f64) -> bool {
    (0.0..=1.0).contains(&share)
}

/// A PNG as Base64 text, recognized by its signature.
pub fn valid_icon(png: &str) -> bool {
    png.len() <= MAX_ICON_BYTES
        && png.starts_with("iVBORw0KGgo")
        && png
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowSurface {
    pub session_id: String,
    pub content_rect: WindowRect,
    pub geometry_revision: u64,
    pub focused: bool,
    pub visible: bool,
    pub media_ready: bool,
    /// Something lies over the picture where the pointer is: the Dock, a
    /// notification or the viewer's own toolbar in full screen. The pointer is
    /// not on the picture then, but the keyboard is meant for it all the same.
    #[serde(default)]
    pub covered: bool,
}
impl WindowSurface {
    pub fn valid(&self) -> bool {
        valid_session_id(&self.session_id) && self.content_rect.valid() && self.geometry_revision > 0
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowInput {
    pub session_id: String,
    pub sequence: u64,
    pub origin: Boot,
    pub geometry_revision: u64,
    pub event: WindowInputEvent,
}
/// Scroll quantities already normalized by the Oink source router.
/// `Lines` is distinct from native wheel notches; preserve the source's choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowScrollAmount {
    Pixels,
    Reference,
    Lines,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WindowInputEvent {
    Pointer {
        u: f64,
        v: f64,
    },
    Key {
        code: KeyCode,
        pressed: bool,
    },
    Repeat {
        code: KeyCode,
        n: u32,
    },
    /// A source-resolved physical key (for example Caps tap/hold); do not map twice.
    ResolvedKey {
        physical: KeyCode,
        code: KeyCode,
        pressed: bool,
    },
    Button {
        button: MouseButton,
        pressed: bool,
    },
    Scroll {
        source: SourceKind,
        dx: f64,
        dy: f64,
        unit: WindowScrollAmount,
        phase: ScrollPhase,
        #[serde(default)]
        wheel_steps: Option<crate::Point>,
    },
    Gesture {
        source: SourceKind,
        gesture: Gesture,
    },
    Release,
}
impl WindowInput {
    /// A viewer must leave unsupported HID pages to the local OS. They
    /// cannot be represented as valid keyboard events on the control lane.
    pub fn supports_key(code: KeyCode) -> bool {
        matches!(code.page(), KeyCode::PAGE_KEYBOARD | KeyCode::PAGE_CONSUMER)
    }

    pub fn valid(&self) -> bool {
        valid_session_id(&self.session_id)
            && self.sequence > 0
            && self.geometry_revision > 0
            && match &self.event {
                WindowInputEvent::Pointer { u, v } => {
                    u.is_finite() && v.is_finite() && (0.0..=1.0).contains(u) && (0.0..=1.0).contains(v)
                }
                WindowInputEvent::Key { code, .. } | WindowInputEvent::Repeat { code, .. } => Self::supports_key(*code),
                WindowInputEvent::ResolvedKey { physical, code, .. } => {
                    Self::supports_key(*physical) && Self::supports_key(*code)
                }
                WindowInputEvent::Scroll {
                    dx, dy, wheel_steps, ..
                } => {
                    [*dx, *dy]
                        .into_iter()
                        .all(|value| value.is_finite() && value.abs() <= 1_000_000.0)
                        && wheel_steps.is_none_or(|steps| {
                            [steps.x, steps.y]
                                .into_iter()
                                .all(|value| value.is_finite() && value.abs() <= 1_000_000.0)
                        })
                }
                WindowInputEvent::Gesture { gesture, .. } => match gesture {
                    Gesture::DockSwipe { progress, velocity, .. } => progress.is_finite() && velocity.is_finite(),
                    Gesture::Magnify { amount, .. } => amount.is_finite() && amount.abs() <= 1000.0,
                    Gesture::Rotate { degrees, .. } => degrees.is_finite() && degrees.abs() <= 36000.0,
                    Gesture::SmartMagnify => true,
                },
                WindowInputEvent::Button { .. } | WindowInputEvent::Release => true,
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_display_keys_preserve_the_native_identities_and_bound_device_paths() {
        let uuid = "12345678-90aB-Cdef-0123-456789ABCDEF";
        assert!(valid_source_display_key(uuid));
        assert!(!valid_windows_display_key(uuid));
        let prefix = r"\\?\DISPLAY#";
        let full = format!("{prefix}{}", "A".repeat(256 - prefix.len()));
        assert!(valid_windows_display_key(&full));
        assert!(!valid_source_display_key(&format!("{full}X")));
        for invalid in [
            "00000000-0000-0000-0000-000000000000",
            "12345678-90ab-cdef-0123-456789ABCDEG",
            r"\\.\DISPLAY1",
            r"\\?\ROOT#DISPLAY#0000",
            prefix,
            r"\\?\DISPLAY#非ASCII",
        ] {
            assert!(!valid_source_display_key(invalid));
        }
        for control in ['\0', '\n', '\r', '\t', '\x1f', '\x7f'] {
            assert!(!valid_source_display_key(&format!("{prefix}TEST{control}")));
        }
    }

    #[test]
    fn normalized_scroll_units_and_optional_raw_steps_roundtrip_without_notch_conversion() {
        let event = WindowInputEvent::Scroll {
            source: SourceKind::Mouse,
            dx: 0.,
            dy: 3.,
            unit: WindowScrollAmount::Lines,
            phase: ScrollPhase::None,
            wheel_steps: Some(crate::Point { x: 0., y: 1. }),
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["unit"], "lines");
        assert_eq!(serde_json::from_value::<WindowInputEvent>(json.clone()).unwrap(), event);
        let mut without_steps = json;
        without_steps.as_object_mut().unwrap().remove("wheel_steps");
        assert!(matches!(
            serde_json::from_value::<WindowInputEvent>(without_steps).unwrap(),
            WindowInputEvent::Scroll { wheel_steps: None, .. }
        ));
    }
    #[test]
    fn scroll_rejects_nonfinite_or_unbounded_raw_steps() {
        let mut input = WindowInput {
            session_id: "0123456789abcdef0123456789abcdef".into(),
            sequence: 1,
            origin: Boot {
                device_id: DeviceId([1; 32]),
                nonce: [1; 16],
            },
            geometry_revision: 1,
            event: WindowInputEvent::Scroll {
                source: SourceKind::Mouse,
                dx: 0.,
                dy: 3.,
                unit: WindowScrollAmount::Lines,
                phase: ScrollPhase::None,
                wheel_steps: Some(crate::Point { x: 0., y: 1. }),
            },
        };
        assert!(input.valid());
        if let WindowInputEvent::Scroll { wheel_steps, .. } = &mut input.event {
            *wheel_steps = Some(crate::Point { x: f64::NAN, y: 1. });
        }
        assert!(!input.valid());
        if let WindowInputEvent::Scroll { wheel_steps, .. } = &mut input.event {
            *wheel_steps = Some(crate::Point { x: 0., y: 1_000_001. });
        }
        assert!(!input.valid());
    }
    #[test]
    fn negotiated_rate_is_bounded_without_changing_the_viewer_pixels() {
        for (width, height, hz, fps) in [
            (2560, 1440, 0, 60),
            (2560, 1440, 60, 60),
            (2560, 1440, 75, 75),
            (2560, 1440, 90, 90),
            (2560, 1440, 120, 120),
            (2560, 1440, 144, 144),
            (2560, 1440, 165, 144),
            (1440, 2560, 165, 144),
            (1920, 1080, 165, 165),
            (1920, 1080, 240, 240),
            (3440, 1440, 144, 100),
            (3840, 2160, 120, 60),
            (2160, 3840, 144, 60),
            (1920, 1080, 50, 50),
        ] {
            let viewer = ViewerSize {
                width,
                height,
                scale: 1.25,
                refresh_hz: hz,
            };
            assert!(viewer.valid());
            let mode = viewer.display_mode(true);
            assert_eq!(mode.pixels, (width, height));
            assert_eq!(mode.video_fps(hz), fps);
            assert!(width.div_ceil(16) * height.div_ceil(16) * fps <= 2_073_600);
        }
    }

    #[test]
    fn a_legacy_viewer_keeps_the_exact_original_wire_shape() {
        let legacy = serde_json::json!({"width":2560,"height":1440,"scale":1.25});
        let old = serde_json::from_value::<ViewerSize>(legacy.clone()).unwrap();
        assert_eq!(old.refresh_hz, 0);
        let modern = ViewerSize { refresh_hz: 144, ..old };
        assert_eq!(serde_json::to_value(modern.for_peer(false)).unwrap(), legacy);
        assert_eq!(serde_json::to_value(modern.for_peer(true)).unwrap()["refresh_hz"], 144);
        for refresh_hz in [1, 29, 241, u32::MAX] {
            assert!(!ViewerSize { refresh_hz, ..old }.valid());
        }
    }

    #[test]
    fn extended_display_is_never_scaled_by_a_fraction() {
        let viewer = |width, height, scale| ViewerSize {
            width,
            height,
            scale,
            refresh_hz: 0,
        };
        assert_eq!(screen_points(viewer(2560, 1440, 1.0)), (2560, 1440));
        // A 2K monitor at 125 %, full screen under the 44 px viewer toolbar.
        assert_eq!(screen_points(viewer(2560, 1385, 1.25)), (2560, 1384));
        assert_eq!(screen_points(viewer(2560, 1440, 1.5)), (1280, 720));
        assert_eq!(screen_points(viewer(3840, 2160, 1.5)), (1920, 1080));
        assert_eq!(screen_points(viewer(3840, 2160, 2.0)), (1920, 1080));
        assert_eq!(screen_points(viewer(5120, 2880, 2.5)), (1920, 1080));
        assert_eq!(screen_points(viewer(300, 200, 1.0)), (640, 427));
        assert_eq!(screen_points(viewer(8000, 5000, 1.0)), (3642, 2276));
        // Capture has the same dimensions as the chosen backing store.
        for (width, height, scale) in [
            (2560, 1385, 1.25),
            (1601, 901, 1.0),
            (3840, 2160, 1.75),
            (2879, 1619, 1.5),
        ] {
            let points = screen_points(viewer(width, height, scale));
            let encoded = encode_size(points, Some(viewer(width, height, scale)));
            let density = if scale >= 1.4 { 2 } else { 1 };
            assert_eq!(
                encoded,
                (points.0 * density, points.1 * density),
                "{width}×{height} at {scale}"
            );
        }
    }
    #[test]
    fn flexible_video_preserves_portrait_ultrawide_and_small_window_aspects() {
        let mode = |width, height, scale| {
            ViewerSize {
                width,
                height,
                scale,
                refresh_hz: 0,
            }
            .display_mode(true)
        };
        for (width, height, scale) in [
            (1920, 1080, 1.0),
            (2560, 1440, 1.25),
            (3440, 1440, 1.25),
            (2160, 3840, 2.0),
            (3840, 2160, 1.5),
            (4096, 1440, 1.0),
            (1080, 1920, 1.5),
        ] {
            let m = mode(width, height, scale);
            assert_eq!(m.pixels, (width, height));
            assert_eq!((m.points.0 * m.density, m.points.1 * m.density), m.pixels);
        }
        assert_eq!(mode(5120, 1440, 1.0).pixels, (4096, 1152));
        assert_eq!(mode(7680, 4320, 2.0).pixels, MAX_VIDEO);
        assert_eq!(mode(480, 270, 1.25).pixels, (480, 270));
        let portrait = ViewerSize {
            width: 2160,
            height: 3840,
            scale: 2.0,
            refresh_hz: 0,
        };
        assert_eq!(portrait.display_mode(false).pixels, (1214, 2160));
        for flexible in [true, false] {
            for width in [1, 31, 320, 639, 640, 1080, 1511, 2160, 3840, 4096, 5120, 16384] {
                for height in [1, 399, 400, 801, 1440, 2160, 3440, 4096, 16384] {
                    let m = ViewerSize {
                        width,
                        height,
                        scale: 1.75,
                        refresh_hz: 0,
                    }
                    .display_mode(flexible);
                    let (w, h) = m.pixels;
                    assert!(w >= 2 && h >= 2 && w % 2 == 0 && h % 2 == 0);
                    assert!(w <= MAX_VIDEO_EDGE && h <= MAX_VIDEO_EDGE && w * h <= MAX_VIDEO.0 * MAX_VIDEO.1);
                    assert!(flexible || (w <= MAX_VIDEO.0 && h <= MAX_VIDEO.1));
                    assert!(m.points.0 >= 640 && m.points.1 >= 400);
                    assert!(w <= width.max(2) && h <= height.max(2));
                }
            }
        }
    }
    #[test]
    fn encode_size_matches_viewer_pixels_and_stays_even_and_bounded() {
        let viewer = |width, height, scale| {
            Some(ViewerSize {
                width,
                height,
                scale,
                refresh_hz: 0,
            })
        };
        assert_eq!(encode_size((1600, 900), None), (1600, 900));
        assert_eq!(encode_size((1707, 960), viewer(2560, 1440, 1.5)), (2560, 1438));
        assert_eq!(encode_size((1920, 1080), viewer(3840, 2160, 2.0)), (3840, 2160));
        assert_eq!(encode_size((2560, 1440), viewer(5120, 2880, 1.0)), MAX_VIDEO);
        assert_eq!(encode_size((1920, 1080), viewer(1280, 720, 1.0)), (1280, 720));
        let (w, h) = encode_size((3840, 2160), viewer(7680, 4320, 2.0));
        assert!(w <= MAX_VIDEO.0 && h <= MAX_VIDEO.1 && w % 2 == 0 && h % 2 == 0);
        assert!(
            !ViewerSize {
                width: 0,
                height: 10,
                scale: 1.0,
                refresh_hz: 0,
            }
            .valid()
        );
        assert!(
            !ViewerSize {
                width: 10,
                height: 10,
                scale: f64::NAN,
                refresh_hz: 0,
            }
            .valid()
        );
        assert!(
            ViewerSize {
                width: 1920,
                height: 1080,
                scale: 1.25,
                refresh_hz: 0,
            }
            .valid()
        );
    }
    #[test]
    fn session_names_and_geometry_reject_unbounded_or_nonfinite_values() {
        assert!(valid_session_id("0123456789abcdef0123456789abcdef"));
        assert!(!valid_session_id("../0123456789abcdef0123456789ab"));
        let mut rect = WindowRect {
            x: -100.,
            y: 10.,
            width: 640.,
            height: 480.,
        };
        assert!(rect.valid());
        rect.width = f64::NAN;
        assert!(!rect.valid());
        rect.width = 0.;
        assert!(!rect.valid());
    }
}

mod device_key {
    use super::*;
    pub fn serialize<S: serde::Serializer>(id: &DeviceId, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&id.to_hex())
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<DeviceId, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.len() != 64 {
            return Err(serde::de::Error::custom("invalid device key"));
        }
        let mut bytes = [0u8; 32];
        for (i, chunk) in text.as_bytes().as_chunks::<2>().0.iter().enumerate() {
            let value = std::str::from_utf8(chunk)
                .ok()
                .and_then(|s| u8::from_str_radix(s, 16).ok())
                .ok_or_else(|| serde::de::Error::custom("invalid device key"))?;
            bytes[i] = value;
        }
        Ok(DeviceId(bytes))
    }
}
