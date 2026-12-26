//! Actions sent over a real link. A zoom into nothing reaches the other computer's screens
//! but never its native input or picture.
use super::*;
use crate::computer_use::{Action, Operation, permission, send};

async fn pause(computer: &Node, paused: bool) {
    api(computer, move |node| {
        node.set_local_paused(crate::device_controls::runtime::fresh_request_id(), paused)
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_computer_is_operated_only_while_its_user_allows_it() {
    let a = start("computer-use-a", 0).await;
    let b = start("computer-use-b", 0).await;
    common::pair(&a.node, &b.node).await;
    let zoom = Operation {
        device: None,
        screen: None,
        actions: vec![Action::Zoom {
            region: [9., 9., 1., 1.],
        }],
    };
    let peer = b.node.id().into();
    let refused = send(&a.node, peer, &zoom).await.unwrap_err();
    assert!(refused.contains("Let AI operate this computer"), "{refused}");
    let set = |settings: serde_json::Value| {
        api(&b.node, move |node| {
            node.set_input_settings(serde_json::from_value(settings).unwrap())
        })
    };
    // The switch stays off while the screen may be locked, and an edit that fails turns nothing on,
    set(serde_json::json!({"computer_use": true})).await.unwrap_err();
    b.input.set_session_locked(Some(false));
    let mistake = serde_json::json!({"computer_use": true, "device_gain": 99});
    set(mistake).await.unwrap_err();
    // not even one that fails after its other settings were saved.
    let late = api(&b.node, |node| {
        let _busy = node.inner.profiles.command_gate.lock().unwrap();
        let late = serde_json::json!({"computer_use": true, "gap_travel": true});
        node.set_input_settings(serde_json::from_value(late).unwrap())
    });
    let late = format!("{:?}", late.await.unwrap_err());
    assert!(late.contains("Layout operation in progress"), "{late}");
    assert!(!b.node.input_settings().unwrap().computer_use);
    // Nor does one that was asked for before the screen was locked, however short the lock was.
    let asked = b.node.computer_use_turns();
    b.node.forbid_computer_use();
    assert!(!b.node.allow_computer_use(asked) && !b.node.computer_use());
    // It goes on together with another setting, and an edit of another setting leaves it alone.
    set(serde_json::json!({"computer_use": true, "wake_displays_on_input": false}))
        .await
        .unwrap();
    set(serde_json::json!({"wake_displays_on_input": true})).await.unwrap();
    assert!(b.node.input_settings().unwrap().computer_use);
    let performed = send(&a.node, peer, &zoom).await.unwrap_err();
    assert!(performed.contains("`region`"), "{performed}");
    // Nothing is done while the screen may be locked.
    b.input.set_session_locked(None);
    let refused = send(&a.node, peer, &zoom).await.unwrap_err();
    assert!(refused.contains("locked"), "{refused}");
    b.input.set_session_locked(Some(false));
    // Actions that were let in end when the switch is turned, even if it is turned back at once.
    let allowed = permission(&b.node, || true);
    allowed().unwrap();
    set(serde_json::json!({"computer_use": false})).await.unwrap();
    set(serde_json::json!({"computer_use": true})).await.unwrap();
    assert!(allowed().unwrap_err().contains("Let AI operate this computer"));
    let allowed = permission(&b.node, || true);
    allowed().unwrap();
    for (paused, reason) in [(&b, "paused there"), (&a, "paused on this computer")] {
        pause(&paused.node, true).await;
        wait_for("the pause", 5., || paused.node.fully_paused()).await;
        let refused = send(&a.node, peer, &zoom).await.unwrap_err();
        assert!(refused.contains(reason), "{refused}");
    }
    // The same goes for a pause that has ended: only what comes after it is let in.
    pause(&b.node, false).await;
    wait_for("the end of the pause", 5., || !b.node.fully_paused()).await;
    assert!(allowed().unwrap_err().contains("paused"));
    permission(&b.node, || true)().unwrap();
    b.input.set_session_locked(Some(true));
    wait_for("the locked screen to turn it off", 5., || {
        !b.node.input_settings().unwrap().computer_use
    })
    .await;
    a.node.shutdown().await;
    b.node.shutdown().await;
}
