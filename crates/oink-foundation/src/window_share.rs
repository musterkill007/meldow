//! Window-share session identities and geometry; video bytes never enter these messages.
use crate::{
    DeviceId,
    input::{Gesture, KeyCode, MouseButton, ScrollPhase, SourceKind},
    session::Boot,
};
use serde::{Deserialize, Serialize};

pub const CAPABILITY: &str = "oink.window-share/1";
pub const MAX_SDP_BYTES: usize = 8 * 1024;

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
            && self.width <= 1280
            && self.height <= 720
    }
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
