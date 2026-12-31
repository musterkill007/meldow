//! Paired nodes use real owner traffic and injected display/session state.
use super::*;
use crate::api::{DeviceKey, ScreenKey};
use oink_foundation::{
    DeviceId,
    window_share::{WindowDirection, WindowGeometry, WindowInfo, WindowRect, WindowSession, WindowState},
};

const EXTENDED: &str = "10A04512-985A-460F-8599-7C6D9C4FC7C9";

fn session(peer: DeviceId, direction: WindowDirection) -> WindowSession {
    let rect = WindowRect {
        x: 100.,
        y: 0.,
        width: 100.,
        height: 100.,
    };
    WindowSession {
        id: "00112233445566778899aabbccddeeff".into(),
        peer,
        source_window: WindowInfo {
            id: 71,
            pid: 19,
            app_name: "Source".into(),
            title: "Display".into(),
            rect,
        },
        geometry: WindowGeometry {
            revision: 1,
            rtp_timestamp: Some(1),
            rect,
            width: 100,
            height: 100,
        },
        direction,
        state: WindowState::Ready,
        offer_sdp: None,
        error: None,
        display: true,
        source_display_key: Some(EXTENDED.into()),
        place: None,
        held: None,
        released: None,
        icon: None,
        minimized: false,
        show_in: None,
        interrupted: false,
    }
}

fn install_fixture(node: &Node, value: Option<WindowSession>) {
    *lock(&node.inner.profiles.extension_fixture) = value;
}

fn screen(owner: &Node) -> ScreenKey {
    ScreenKey {
        device: owner.id().into(),
        display: EXTENDED.into(),
    }
}

fn move_request(state: &LayoutProfilesState, key: ScreenKey) -> Request {
    let snapshot = state.snapshot.as_ref().unwrap();
    let placement = snapshot.placements.iter().find(|p| p.device == key.device).unwrap();
    // Pairing can put the other device on either side. Pick a free edge.
    let mut proposed = snapshot.native.iter().find(|n| n.device == key.device).unwrap().clone();
    let origin = [Point::new(-100., 0.), Point::new(0., 100.), Point::new(0., -100.)]
        .into_iter()
        .find(|p| {
            proposed.screens.iter_mut().find(|s| s.screen == key).unwrap().origin = *p;
            crate::layout_profiles::extension::move_one(snapshot, &key, &proposed).is_ok()
        })
        .unwrap();
    Request::PreviewSystemArrangement(PreviewRequest {
        sequence: "1".into(),
        expected_token: state.token.clone(),
        device: key.device,
        moved_screen: key,
        desired_canvas_origin: Point::new(
            placement.origin.x + origin.x * placement.scale,
            placement.origin.y + origin.y * placement.scale,
        ),
    })
}

fn commit(state: &LayoutProfilesState, preview: &PreviewReply, id: &str) -> Request {
    Request::CommitArrangement(CommitRequest {
        request_id: id.into(),
        expected_token: state.token.clone(),
        native_plan_tokens: vec![preview.plan_token.clone()],
        disabled: vec![],
        screen_shared: vec![],
        placements: state.snapshot.as_ref().unwrap().placements.clone(),
    })
}

#[test]
fn extension_viewer_can_move_only_its_live_virtual_screen_and_undo_in_session() {
    crate::test_watchdog::run(module_path!(), "extension owner and viewer", Some(6), async {
        let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let displays = Displays::new();
        {
            let mut config = lock(&displays.state);
            config.displays[1].key = EXTENDED.into();
            config.canonicalize();
        }
        displays.virtual_display.store(true, Ordering::SeqCst);
        let owner = start(dirs[0].path(), displays.clone()).await;
        let viewer = start(dirs[1].path(), Displays::new()).await;
        let default = query(&viewer).await.active_profile_id.unwrap();
        common::pair(&owner, &viewer).await;
        common::profile_handoff(&[&owner, &viewer], &default).await;
        let key = screen(&owner);
        let original = query(&viewer).await;
        assert!(original.devices.iter().all(|d| d.editable_extension.is_none()));
        assert!(owner.projected_extension().is_none());
        let source_view = session(viewer.id(), WindowDirection::Source);
        let receiver_view = session(owner.id(), WindowDirection::Viewer);
        install_fixture(&owner, Some(source_view.clone()));
        install_fixture(&viewer, Some(receiver_view.clone()));
        assert_eq!(owner.projected_extension().as_deref(), Some(EXTENDED));
        assert!(viewer.projected_extension().is_none());
        let state = query(&viewer).await;
        assert_ne!(state.token, original.token);
        let local_state = query(&owner).await;
        for (editor, current) in [(&owner, &local_state), (&viewer, &state)] {
            let source = current.devices.iter().find(|d| d.device == key.device).unwrap();
            assert!(!source.can_edit_screens && !source.sync_system_arrangement);
            assert_eq!(source.editable_extension.as_ref(), Some(&key));
            let mut bad = key.clone();
            bad.display = "main".into();
            let denied: serde_json::Value = call(
                editor,
                Request::PreviewSystemArrangement(PreviewRequest {
                    sequence: "1".into(),
                    expected_token: current.token.clone(),
                    device: key.device,
                    moved_screen: bad,
                    desired_canvas_origin: Point::default(),
                }),
            )
            .await;
            assert_eq!(denied["error"]["code"], "setting_disabled");
        }
        let preview: PreviewReply = call(&viewer, move_request(&state, key.clone())).await;
        assert_eq!(displays.calls.load(Ordering::SeqCst), 0);
        let edited: OperationReply = call(&viewer, commit(&state, &preview, "extension-edit")).await;
        let operation = edited.state.operation.clone().unwrap();
        assert_eq!(operation.status, OperationStatus::Applied, "{operation:?}");
        assert_eq!(displays.calls.load(Ordering::SeqCst), 1);
        assert_eq!(operation.native_restore_devices, vec![key.device]);
        assert_eq!(
            operation.after.as_ref().unwrap().placements,
            operation.before.placements
        );
        let undo = |id: &str, token: String| {
            Request::ReplayArrangement(ReplayRequest {
                request_id: id.into(),
                expected_token: token,
                from: operation.after.clone().unwrap(),
                target: operation.before.clone(),
                native_restore_devices: operation.native_restore_devices.clone(),
                direction: Direction::Undo,
                original_kind: HistoryKind::Edit,
            })
        };
        let undone: OperationReply = call(&viewer, undo("extension-undo", edited.state.token)).await;
        assert_eq!(undone.state.operation.unwrap().status, OperationStatus::Applied);
        assert_eq!(displays.calls.load(Ordering::SeqCst), 2);
        let redone: OperationReply = call(
            &viewer,
            Request::ReplayArrangement(ReplayRequest {
                request_id: "extension-redo".into(),
                expected_token: undone.state.token,
                from: operation.before.clone(),
                target: operation.after.clone().unwrap(),
                native_restore_devices: operation.native_restore_devices.clone(),
                direction: Direction::Redo,
                original_kind: HistoryKind::Edit,
            }),
        )
        .await;
        assert_eq!(redone.state.operation.unwrap().status, OperationStatus::Applied);
        assert_eq!(displays.calls.load(Ordering::SeqCst), 3);
        let mut other_source = source_view;
        let mut other_viewer = receiver_view;
        other_source.id = "aa".repeat(16);
        other_viewer.id.clone_from(&other_source.id);
        install_fixture(&owner, Some(other_source));
        install_fixture(&viewer, Some(other_viewer));
        let replacement = query(&viewer).await;
        let refused: serde_json::Value = call(&viewer, undo("extension-stale", replacement.token)).await;
        assert_eq!(refused["error"]["code"], "native_changed");
        assert_eq!(displays.calls.load(Ordering::SeqCst), 3);
        owner.shutdown().await;
        viewer.shutdown().await;
    });
}

#[test]
fn extension_windows_source_binds_only_the_enumerated_monitor_path() {
    crate::test_watchdog::run(module_path!(), "Windows display binding", Some(6), async {
        const PATH: &str = r"\\?\DISPLAY#TEST001#5&abc&0&UID7#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
        let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let displays = Displays::new();
        {
            let mut config = lock(&displays.state);
            config.displays[1].key = PATH.into();
            config.canonicalize();
        }
        displays.virtual_display.store(true, Ordering::SeqCst);
        let owner = start_on(dirs[0].path(), displays.clone(), "windows").await;
        let viewer = start_on(dirs[1].path(), Displays::new(), "macos").await;
        let default = query(&viewer).await.active_profile_id.unwrap();
        common::pair(&owner, &viewer).await;
        common::profile_handoff(&[&owner, &viewer], &default).await;
        let key = ScreenKey {
            device: owner.id().into(),
            display: PATH.into(),
        };
        let mut source = session(viewer.id(), WindowDirection::Source);
        source.source_display_key = Some(PATH.into());
        let mut receiver = session(owner.id(), WindowDirection::Viewer);
        receiver.source_display_key = Some(PATH.into());
        install_fixture(&owner, Some(source));
        install_fixture(&viewer, Some(receiver.clone()));
        assert_eq!(owner.projected_extension().as_deref(), Some(PATH));
        assert!(viewer.projected_extension().is_none());
        let state = query(&viewer).await;
        let device = state.devices.iter().find(|device| device.device == key.device).unwrap();
        assert_eq!(device.editable_extension.as_ref(), Some(&key));
        let preview: PreviewReply = call(&viewer, move_request(&state, key)).await;
        let moved: OperationReply = call(&viewer, commit(&state, &preview, "windows-extension")).await;
        assert_eq!(moved.state.operation.unwrap().status, OperationStatus::Applied);
        assert_eq!(displays.calls.load(Ordering::SeqCst), 1);

        // The OS may assign a new instance to the same model. A syntactically
        // valid key for a different instance must not confer any editing rights.
        receiver.source_display_key = Some(PATH.replace("UID7", "UID8"));
        install_fixture(&viewer, Some(receiver));
        assert!(viewer.active_extension(viewer.id().into()).is_none());
        owner.shutdown().await;
        viewer.shutdown().await;
    });
}

#[test]
fn extension_owner_rechecks_peer_scope_and_revocation_before_native_io() {
    crate::test_watchdog::run(module_path!(), "extension request fences", Some(6), async {
        let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let displays = Displays::new();
        lock(&displays.state).displays[1].key = EXTENDED.into();
        displays.virtual_display.store(true, Ordering::SeqCst);
        let owner = start(dirs[0].path(), displays.clone()).await;
        let viewer = start(dirs[1].path(), Displays::new()).await;
        let default = query(&viewer).await.active_profile_id.unwrap();
        common::pair(&owner, &viewer).await;
        common::profile_handoff(&[&owner, &viewer], &default).await;
        let view = session(viewer.id(), WindowDirection::Source);
        install_fixture(&owner, Some(view.clone()));
        assert!(owner.active_extension(DeviceKey(DeviceId([39; 32]))).is_none());
        let state = query(&owner).await;
        let preview: PreviewReply = call(&owner, move_request(&state, screen(&owner))).await;
        for (id, pretending_viewer, revoked, patch) in [
            ("viewer-reusing-owner", true, false, false),
            ("stopped", false, true, false),
            ("smuggled-visibility", false, false, true),
        ] {
            let bits = if patch {
                vec![Disabled {
                    screen: ScreenKey {
                        device: owner.id().into(),
                        display: "main".into(),
                    },
                    disabled: true,
                }]
            } else {
                vec![]
            };
            let request = owner
                .make_arrangement_request(id, owner.id().into(), Some(&preview.native), &bits)
                .unwrap();
            let mut live = view.clone();
            if revoked {
                live.source_display_key = None;
            }
            install_fixture(&owner, Some(live));
            let n = owner.clone();
            let peer = if pretending_viewer { viewer.id() } else { owner.id() };
            let reply = tokio::task::spawn_blocking(move || n.owner_arrangement(peer.into(), request))
                .await
                .unwrap();
            assert_eq!(reply.outcome(), Ok(super::super::native::FAILED));
            assert_eq!(displays.calls.load(Ordering::SeqCst), 0);
        }
        install_fixture(&owner, Some(view));
        let ready = query(&owner).await;
        let preview: PreviewReply = call(&owner, move_request(&ready, screen(&owner))).await;
        let moved: OperationReply = call(&owner, commit(&ready, &preview, "local-extension")).await;
        assert_eq!(moved.state.operation.unwrap().status, OperationStatus::Applied);
        assert_eq!(displays.calls.load(Ordering::SeqCst), 1);
        owner.shutdown().await;
        viewer.shutdown().await;
    });
}
