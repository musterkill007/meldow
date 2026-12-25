//! Actions sent over a real link. A zoom into nothing reaches the other computer's screens
//! but never its native input or picture.
use super::*;
use crate::computer_use::{Action, Operation, send};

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
    api(&b.node, |node| {
        node.set_input_settings(serde_json::from_value(serde_json::json!({"computer_use": true})).unwrap())
    })
    .await
    .unwrap();
    let performed = send(&a.node, peer, &zoom).await.unwrap_err();
    assert!(performed.contains("`region`"), "{performed}");
    for (paused, reason) in [(&b, "paused there"), (&a, "paused on this computer")] {
        api(&paused.node, |node| {
            node.set_local_paused(crate::device_controls::runtime::fresh_request_id(), true)
        })
        .await
        .unwrap();
        wait_for("the pause", 5., || paused.node.fully_paused()).await;
        let refused = send(&a.node, peer, &zoom).await.unwrap_err();
        assert!(refused.contains(reason), "{refused}");
    }
    b.input.set_session_locked(Some(true));
    wait_for("the locked screen to turn it off", 5., || {
        !b.node.input_settings().unwrap().computer_use
    })
    .await;
    a.node.shutdown().await;
    b.node.shutdown().await;
}
