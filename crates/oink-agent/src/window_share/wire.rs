//! Bounded control data only; captured frames never use the Oink control stream.
use oink_foundation::window_share::*;
use oink_protocol::v1::{self, Message, RawValue, dto, schema::WireDto};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    /// The viewer requests a blank extended display. The source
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
    /// Only the first window of a group carries SDP. Subsequent windows
    /// attach to their already negotiated video track.
    AppOffer {
        id: String,
        window: WindowInfo,
        geometry: WindowGeometry,
        sdp: Option<String>,
        /// The person drags the window across at this moment. It is offered
        /// before there is a picture, with the size that it has now.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        held: Option<f64>,
    },
    /// Source → viewer: the person let go of a window that was offered as held.
    AppReleased {
        id: String,
    },
    /// Source → viewer: the person minimized the window. The viewer's goes away with it. Once
    /// that one is back, `AppVisibility` brings this one back too.
    AppMinimized {
        id: String,
    },
    /// Source → viewer: the icon of the window's application.
    AppIcon {
        id: String,
        png: String,
    },
    /// Reconfirm a specific live window after its control lane was replaced.
    /// This message never opens, selects or authorizes a new window.
    AppResume {
        id: String,
        ticket: String,
        reply: bool,
    },
    AppVisibility {
        id: String,
        visible: bool,
        focused: bool,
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
    /// Viewer → source: the monitor that shows the picture. Not part of the
    /// pointer's surface, as it matters just as much without focus.
    ViewerPlace {
        id: String,
        place: ViewerPlace,
    },
    /// Source → viewer: the person wants the picture on this monitor of the
    /// viewer's computer.
    ShowOn {
        id: String,
        monitor: String,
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
            | Self::AppOffer { id, .. }
            | Self::AppReleased { id }
            | Self::AppMinimized { id }
            | Self::AppIcon { id, .. }
            | Self::AppResume { id, .. }
            | Self::AppVisibility { id, .. }
            | Self::Offer { id, .. }
            | Self::Answer { id, .. }
            | Self::Geometry { id, .. }
            | Self::ViewerSize { id, .. }
            | Self::ViewerPlace { id, .. }
            | Self::ShowOn { id, .. }
            | Self::Close { id, .. } => id,
            Self::Input { input } => &input.session_id,
        }
    }
    pub(crate) fn valid(&self) -> bool {
        valid_session_id(self.id())
            && match self {
                Self::RequestDisplay { .. } => true,
                Self::AppOffer {
                    id,
                    window,
                    geometry,
                    sdp,
                    held,
                } => {
                    independent_slot(id).is_some()
                        && window.valid()
                        && window.id != u32::MAX
                        && geometry.valid()
                        && geometry.rect == window.rect
                        && sdp.as_deref().is_none_or(valid_sdp)
                        && held.is_none_or(valid_hold)
                }
                Self::AppReleased { id } | Self::AppMinimized { id } => independent_slot(id).is_some(),
                Self::AppIcon { id, png } => independent_slot(id).is_some() && valid_icon(png),
                Self::AppResume { id, ticket, .. } => independent_slot(id).is_some() && valid_session_id(ticket),
                Self::AppVisibility { id, .. } => independent_slot(id).is_some(),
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
                Self::ViewerPlace { place, .. } => place.valid(),
                Self::ShowOn { monitor, .. } => valid_monitor_key(monitor),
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
        for key in [
            "12345678-90aB-Cdef-0123-456789ABCDEF",
            r"\\?\DISPLAY#TEST001#5&abc&0&UID7#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}",
        ] {
            let modern = action(Some(key));
            assert_eq!(decode(encode(&modern).unwrap()).unwrap(), modern);
        }
        for invalid in [
            "",
            "42",
            "10,-10",
            "Extended display",
            "00000000-0000-0000-0000-000000000000",
            "12345678-90ab-cdef-0123-456789ABCDEG",
            "0123456789abcdef0123456789abcdef",
            r"\\.\DISPLAY1",
            r"\\?\DISPLAY#",
            r"\\?\ROOT#DISPLAY#0001",
            "\\\\?\\DISPLAY#TEST001\0",
        ] {
            let malformed = action(Some(invalid));
            assert!(encode(&malformed).is_err());
            let payload = serde_json::to_vec(&malformed).unwrap();
            let record = dto::WindowShareRecord::from_raw([(1, RawValue::Bytes(payload))].into()).unwrap();
            assert!(decode(Message::WindowShareRecord(record)).is_err());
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
    fn viewer_place_names_one_monitor_and_nothing_else() {
        let action = Action::ViewerPlace {
            id: "a".repeat(32),
            place: ViewerPlace {
                monitor: "12345678-90AB-CDEF-0123-456789ABCDEF".into(),
                covers: true,
            },
        };
        assert_eq!(decode(encode(&action).unwrap()).unwrap(), action);
        let mut value = serde_json::to_value(&action).unwrap();
        value["place"]["display"] = serde_json::json!("other");
        assert!(serde_json::from_value::<Action>(value).is_err());
        for monitor in [String::new(), "x".repeat(513)] {
            let place = ViewerPlace { monitor, covers: false };
            assert!(
                encode(&Action::ViewerPlace {
                    id: "a".repeat(32),
                    place
                })
                .is_err()
            );
        }
    }

    #[test]
    fn a_wish_for_a_monitor_names_one_and_needs_its_own_agreement() {
        let action = |monitor: &str| Action::ShowOn {
            id: "a".repeat(32),
            monitor: monitor.into(),
        };
        for monitor in [
            "12345678-90AB-CDEF-0123-456789ABCDEF",
            r"\\?\DISPLAY#TEST001#5&abc&0&UID7#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}",
        ] {
            let action = action(monitor);
            assert_eq!(decode(encode(&action).unwrap()).unwrap(), action);
        }
        for monitor in ["", &"x".repeat(513)] {
            assert!(encode(&action(monitor)).is_err());
        }
        // An earlier version closes the connection over an action that it does not know.
        assert!(!v1::registry::BASELINE.contains(&SHOW_ON_CAPABILITY));
        assert!(v1::registry::CAPABILITIES.contains(&SHOW_ON_CAPABILITY));
    }

    #[test]
    fn a_window_is_offered_as_before_unless_it_hangs_on_the_pointer() {
        let id = "af0123456789abcdef012345000001a0".to_owned();
        let rect = WindowRect {
            x: 10.,
            y: -10.,
            width: 640.,
            height: 480.,
        };
        let offer = |held| Action::AppOffer {
            id: id.clone(),
            window: WindowInfo {
                id: 7,
                pid: 7,
                app_name: "Notes".into(),
                title: "List".into(),
                rect,
            },
            geometry: WindowGeometry {
                revision: 1,
                rtp_timestamp: None,
                rect,
                width: 1280,
                height: 960,
            },
            sdp: None,
            held,
        };
        // An earlier viewer refuses a field that it does not know.
        assert!(serde_json::to_value(offer(None)).unwrap().get("held").is_none());
        for held in [Some(0.), Some(0.4), Some(1.)] {
            let action = offer(held);
            assert_eq!(decode(encode(&action).unwrap()).unwrap(), action);
        }
        for held in [-0.1, 1.1, f64::NAN] {
            assert!(encode(&offer(Some(held))).is_err());
        }
        // These are about a single window, never about a display.
        let named = |id: String| [Action::AppReleased { id: id.clone() }, Action::AppMinimized { id }];
        for action in named(id.clone()) {
            assert_eq!(decode(encode(&action).unwrap()).unwrap(), action);
        }
        for action in named("a".repeat(32)) {
            assert!(encode(&action).is_err());
        }
    }

    #[test]
    fn the_largest_icon_fits_one_message_and_nothing_but_a_picture_passes() {
        let icon = |png: String| Action::AppIcon {
            id: "af0123456789abcdef012345000001a0".into(),
            png,
        };
        let largest = format!("{:A<1$}", "iVBORw0KGgo", MAX_ICON_BYTES);
        let action = icon(largest.clone());
        let bytes = v1::frame::encode(&encode(&action).unwrap(), v1::limits::RELIABLE_FRAME).unwrap();
        let decoded = v1::frame::OpaqueFrame::parse_exact(&bytes, v1::limits::RELIABLE_FRAME)
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decode(decoded).unwrap(), action);
        for png in [largest + "A", String::new(), "PHN2Zz4=".into(), "iVBORw0KGgo\"".into()] {
            assert!(encode(&icon(png)).is_err());
        }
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
