//! Window-share session identities and geometry; video bytes never enter these messages.
use crate::{
    DeviceId,
    input::{Gesture, KeyCode, MouseButton, ScrollPhase, SourceKind},
    session::Boot,
};
use serde::{Deserialize, Serialize};

/// The W0 lane and its window-session messages, as first released.
pub const CAPABILITY: &str = "oink.window-share/1";
/// Sessions that show a Mac extended display: larger pictures, viewer sizes,
/// no single source window. A peer with only [`CAPABILITY`] cannot take part.
pub const DISPLAY_CAPABILITY: &str = "oink.display-extension/1";
pub const MAX_SDP_BYTES: usize = 8 * 1024;

/// Largest encoded frame; also the largest extended display in points.
pub const MAX_VIDEO: (u32, u32) = (3840, 2160);
/// Smallest extended display in points; a smaller viewer is letterboxed.
pub const MIN_SCREEN_POINTS: (u32, u32) = (640, 400);
/// Extended display size before the viewer has reported its own size.
pub const DEFAULT_SCREEN_POINTS: (u32, u32) = (1600, 900);

pub fn valid_session_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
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
            && self.width <= MAX_VIDEO.0
            && self.height <= MAX_VIDEO.1
    }
}

/// The viewer's picture area in physical pixels and its display scale (DPI / 96).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewerSize {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}
impl ViewerSize {
    pub fn valid(self) -> bool {
        (1..=16384).contains(&self.width)
            && (1..=16384).contains(&self.height)
            && self.scale.is_finite()
            && (0.5..=4.0).contains(&self.scale)
    }
}

/// Extended-display size in points: the viewer's size in its own logical pixels,
/// so interface elements look the same size on both machines.
pub fn screen_points(viewer: ViewerSize) -> (u32, u32) {
    let fit = |pixels: u32, min: u32, max: u32| ((pixels as f64 / viewer.scale).round() as u32).clamp(min, max);
    (
        fit(viewer.width, MIN_SCREEN_POINTS.0, MAX_VIDEO.0),
        fit(viewer.height, MIN_SCREEN_POINTS.1, MAX_VIDEO.1),
    )
}

/// Encoded frame size for an extended display: the viewer's physical pixels when
/// known (no rescaling on the receiver), otherwise the display's point size,
/// keeping the display's aspect ratio, within [`MAX_VIDEO`], with even sides.
pub fn encode_size(points: (u32, u32), viewer: Option<ViewerSize>) -> (u32, u32) {
    let (pw, ph) = (points.0.max(2) as f64, points.1.max(2) as f64);
    let target = viewer.map_or(pw, |v| v.width as f64);
    let mut scale = target / pw;
    scale = scale.min(MAX_VIDEO.0 as f64 / pw).min(MAX_VIDEO.1 as f64 / ph);
    let even = |value: f64| ((value.floor() as u32) / 2 * 2).max(2);
    (even(pw * scale), even(ph * scale))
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
    /// The session shows the source Mac's extended display rather than one window.
    #[serde(default)]
    pub display: bool,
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
    pub fn valid(&self) -> bool {
        valid_session_id(&self.session_id)
            && self.sequence > 0
            && self.geometry_revision > 0
            && match &self.event {
                WindowInputEvent::Pointer { u, v } => {
                    u.is_finite() && v.is_finite() && (0.0..=1.0).contains(u) && (0.0..=1.0).contains(v)
                }
                WindowInputEvent::Key { code, .. } | WindowInputEvent::Repeat { code, .. } => {
                    code.page() == KeyCode::PAGE_KEYBOARD || code.page() == KeyCode::PAGE_CONSUMER
                }
                WindowInputEvent::ResolvedKey { physical, code, .. } => [physical, code]
                    .into_iter()
                    .all(|key| key.page() == KeyCode::PAGE_KEYBOARD || key.page() == KeyCode::PAGE_CONSUMER),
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
    fn extended_display_follows_viewer_logical_size_within_bounds() {
        let viewer = |width, height, scale| ViewerSize { width, height, scale };
        assert_eq!(screen_points(viewer(2560, 1440, 1.0)), (2560, 1440));
        assert_eq!(screen_points(viewer(2560, 1440, 1.5)), (1707, 960));
        assert_eq!(screen_points(viewer(3840, 2160, 2.0)), (1920, 1080));
        assert_eq!(screen_points(viewer(300, 200, 1.0)), MIN_SCREEN_POINTS);
        assert_eq!(screen_points(viewer(8000, 5000, 1.0)), MAX_VIDEO);
    }
    #[test]
    fn encode_size_matches_viewer_pixels_and_stays_even_and_bounded() {
        let viewer = |width, height, scale| Some(ViewerSize { width, height, scale });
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
                scale: 1.0
            }
            .valid()
        );
        assert!(
            !ViewerSize {
                width: 10,
                height: 10,
                scale: f64::NAN
            }
            .valid()
        );
        assert!(
            ViewerSize {
                width: 1920,
                height: 1080,
                scale: 1.25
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
