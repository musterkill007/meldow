//! Bounded control data only; captured frames never use the Oink control stream.
use oink_foundation::window_share::*;
use oink_protocol::v1::{self, Message, RawValue, dto, schema::WireDto};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    /// Windows asks the paired Mac for a blank extended display. The source
    /// selects and owns the screen and decides whether access is permitted.
    RequestDisplay {
        id: String,
    },
    Offer {
        id: String,
        window: WindowInfo,
        geometry: WindowGeometry,
        sdp: String,
    },
    Answer {
        id: String,
        sdp: String,
    },
    Geometry {
        id: String,
        geometry: WindowGeometry,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_display_key: Option<String>,
    },
    /// Viewer → source: the picture area the extended display should match.
    ViewerSize {
        id: String,
        size: ViewerSize,
    },
    Input {
        input: WindowInput,
    },
    Close {
        id: String,
        reason: Option<String>,
    },
}
impl Action {
    pub(crate) fn id(&self) -> &str {
        match self {
            Self::RequestDisplay { id }
            | Self::Offer { id, .. }
            | Self::Answer { id, .. }
            | Self::Geometry { id, .. }
            | Self::ViewerSize { id, .. }
            | Self::Close { id, .. } => id,
            Self::Input { input } => &input.session_id,
        }
    }
    pub(crate) fn valid(&self) -> bool {
        valid_session_id(self.id())
            && match self {
                Self::RequestDisplay { .. } => true,
                Self::Offer {
                    window, geometry, sdp, ..
                } => window.valid() && geometry.valid() && valid_sdp(sdp),
                Self::Answer { sdp, .. } => valid_sdp(sdp),
                Self::Geometry {
                    geometry,
                    source_display_key,
                    ..
                } => geometry.valid() && source_display_key.as_deref().is_none_or(valid_source_display_key),
                Self::ViewerSize { size, .. } => size.valid(),
                Self::Input { input } => input.valid(),
                Self::Close { reason, .. } => reason.as_ref().is_none_or(|r| r.len() <= 1024),
            }
    }
}
pub(crate) fn valid_sdp(s: &str) -> bool {
    s.starts_with("v=0") && s.len() <= MAX_SDP_BYTES && !s.as_bytes().contains(&0)
}
pub(crate) fn encode(action: &Action) -> v1::Result<Message> {
    if !action.valid() {
        return Err(v1::ErrorCode::UnsupportedValue.into());
    }
    let payload = serde_json::to_vec(action).map_err(|_| v1::Error::from(v1::ErrorCode::UnsupportedValue))?;
    Ok(Message::WindowShareRecord(dto::WindowShareRecord::from_raw(
        [(1, RawValue::Bytes(payload))].into(),
    )?))
}
pub(crate) fn decode(message: Message) -> v1::Result<Action> {
    let Message::WindowShareRecord(record) = message else {
        return Err(v1::ErrorCode::InvalidChannel.into());
    };
    let action: Action =
        serde_json::from_slice(&record.payload()?.0).map_err(|_| v1::Error::from(v1::ErrorCode::UnsupportedValue))?;
    if !action.valid() {
        return Err(v1::ErrorCode::UnsupportedValue.into());
    }
    Ok(action)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn display_requests_carry_only_a_session_id_and_never_select_a_source_display() {
        let action = Action::RequestDisplay { id: "a".repeat(32) };
        assert_eq!(decode(encode(&action).unwrap()).unwrap(), action);
        let mut value = serde_json::to_value(action).unwrap();
        value["source_display_key"] = serde_json::json!("external");
        assert!(serde_json::from_value::<Action>(value).is_err());
        assert!(
            encode(&Action::RequestDisplay {
                id: "../request".into()
            })
            .is_err()
        );
        assert!(!v1::registry::BASELINE.contains(&DISPLAY_REQUEST_CAPABILITY));
        assert!(v1::registry::CAPABILITIES.contains(&DISPLAY_REQUEST_CAPABILITY));
    }

    #[test]
    fn geometry_keeps_legacy_shape_and_rejects_surrogate_display_keys() {
        let geometry = WindowGeometry {
            revision: 1,
            rtp_timestamp: None,
            rect: WindowRect {
                x: 10.,
                y: -10.,
                width: 640.,
                height: 480.,
            },
            width: 640,
            height: 480,
        };
        let action = |key: Option<&str>| Action::Geometry {
            id: "0123456789abcdef0123456789abcdef".into(),
            geometry,
            source_display_key: key.map(str::to_owned),
        };
        let legacy = serde_json::to_value(action(None)).unwrap();
        assert!(legacy.get("source_display_key").is_none());
        assert_eq!(serde_json::from_value::<Action>(legacy).unwrap(), action(None));
        let modern = action(Some("12345678-90aB-Cdef-0123-456789ABCDEF"));
        assert_eq!(decode(encode(&modern).unwrap()).unwrap(), modern);
        for invalid in [
            "",
            "42",
            "10,-10",
            "Extended display",
            "00000000-0000-0000-0000-000000000000",
            "12345678-90ab-cdef-0123-456789ABCDEG",
            "0123456789abcdef0123456789abcdef",
        ] {
            assert!(encode(&action(Some(invalid))).is_err());
        }
    }

    #[test]
    fn window_share_requires_its_optional_capability_without_expanding_baseline() {
        use v1::{
            admission::{Agreement, Context, Phase},
            registry::Transport,
        };
        assert!(!v1::registry::BASELINE.contains(&oink_foundation::window_share::CAPABILITY));
        let action = Action::Close {
            id: "0123456789abcdef0123456789abcdef".into(),
            reason: None,
        };
        let bytes = v1::frame::encode(&encode(&action).unwrap(), v1::limits::RELIABLE_FRAME).unwrap();
        let baseline = Agreement::new(v1::registry::BASELINE.iter().map(|s| s.to_string())).unwrap();
        let context = Context {
            kind: 16,
            transport: Transport::Reliable,
            phase: Phase::Member,
            agreement: &baseline,
            direct: true,
            old_member_lane: false,
        };
        assert!(
            context
                .decode(v1::frame::OpaqueFrame::parse_exact(&bytes, v1::limits::RELIABLE_FRAME).unwrap())
                .is_err()
        );
        let modern = Agreement::new(
            v1::registry::BASELINE
                .iter()
                .map(|s| s.to_string())
                .chain([oink_foundation::window_share::CAPABILITY.to_string()]),
        )
        .unwrap();
        let context = Context {
            agreement: &modern,
            ..context
        };
        assert!(
            context
                .decode(v1::frame::OpaqueFrame::parse_exact(&bytes, v1::limits::RELIABLE_FRAME).unwrap())
                .is_ok()
        );
    }
    #[test]
    fn rejected_envelopes_never_reach_session_owners() {
        let action = Action::Close {
            id: "../viewer".into(),
            reason: None,
        };
        assert!(encode(&action).is_err());
        let action = Action::Answer {
            id: "0123456789abcdef0123456789abcdef".into(),
            sdp: "v=0\r\n".repeat(2000),
        };
        assert!(encode(&action).is_err());
    }
    #[test]
    fn viewer_size_roundtrips_and_rejects_unbounded_values() {
        let action = Action::ViewerSize {
            id: "0123456789abcdef0123456789abcdef".into(),
            size: ViewerSize {
                width: 2560,
                height: 1440,
                scale: 1.5,
                refresh_hz: 144,
            },
        };
        let bytes = v1::frame::encode(&encode(&action).unwrap(), v1::limits::RELIABLE_FRAME).unwrap();
        let decoded = v1::frame::OpaqueFrame::parse_exact(&bytes, v1::limits::RELIABLE_FRAME)
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decode(decoded).unwrap(), action);
        let invalid = Action::ViewerSize {
            id: "0123456789abcdef0123456789abcdef".into(),
            size: ViewerSize {
                width: 0,
                height: 1440,
                scale: 1.5,
                refresh_hz: 144,
            },
        };
        assert!(encode(&invalid).is_err());
    }
    #[test]
    fn bounded_control_roundtrips_without_video_payload() {
        let action = Action::Close {
            id: "0123456789abcdef0123456789abcdef".into(),
            reason: Some("closed".into()),
        };
        let bytes = v1::frame::encode(&encode(&action).unwrap(), v1::limits::RELIABLE_FRAME).unwrap();
        let decoded = v1::frame::OpaqueFrame::parse_exact(&bytes, v1::limits::RELIABLE_FRAME)
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decode(decoded).unwrap(), action);
    }
}
