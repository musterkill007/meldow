//! A copy that another clipboard synchronizer brings over is not announced
//! again (`oink_clipboard::echo`).
use super::*;
use crate::node::Node;
use crate::snapshot_tests::{Displays, common, start_with_clip};
use oink_clipboard::{ClipData, Sensitivity};
use oink_test_support::clipboard::FakeClipboard;

fn text(value: &str) -> Vec<ClipData> {
    vec![ClipData::Text(value.into())]
}
/// Wait until the actor has finished with the clipboard's last change. A copy
/// that arrived is written first and recorded right after, which is done by then.
async fn looked_at(node: &Node, clipboard: &FakeClipboard) {
    let handle = node.inner.clip.get().unwrap();
    for _ in 0..500 {
        let (tx, rx) = oneshot::channel();
        handle.tx.send(Input::CaptureSettled(tx)).unwrap();
        if rx.await.unwrap() == Some(clipboard.change_count()) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the clipboard change was never looked at");
}
async fn has_offer(node: &Node) -> bool {
    let (tx, rx) = oneshot::channel();
    node.inner
        .clip
        .get()
        .unwrap()
        .tx
        .send(Input::HasOutboundOffer(tx))
        .unwrap();
    rx.await.unwrap()
}
async fn pair(root: &std::path::Path) -> (Node, Arc<FakeClipboard>, Node, Arc<FakeClipboard>) {
    let first = Arc::new(FakeClipboard::new());
    let second = Arc::new(FakeClipboard::new());
    let a = start_with_clip(
        &oink_test_support::network_config(root.join("a"), "a", 0),
        &Displays::new("a"),
        Some(first.clone()),
    )
    .await;
    let b = start_with_clip(
        &oink_test_support::network_config(root.join("b"), "b", 0),
        &Displays::new("b"),
        Some(second.clone()),
    )
    .await;
    common::pair(&a, &b).await;
    common::active(&[&a, &b]).await;
    (a, first, b, second)
}

#[test]
fn a_copy_brought_over_by_another_program_is_not_announced_again() {
    crate::test_watchdog::run(
        module_path!(),
        "a_copy_brought_over_by_another_program_is_not_announced_again",
        Some(4),
        async {
            let root = tempfile::tempdir().unwrap();
            let (a, first, b, second) = pair(root.path()).await;
            first.copy(text("copied on the first computer"), Sensitivity::Normal);
            common::until("the copy reached the second computer", || {
                second.items() == first.items()
            })
            .await;
            looked_at(&a, &first).await;
            let written = first.change_count();
            let announced = a.inner.clip.get().unwrap().activity().len();

            // The other program delivers the same text on the second computer,
            // with the line ending of that system. It does so twice.
            for _ in 0..2 {
                second.copy(text("copied on the first computer\r\n"), Sensitivity::Normal);
                looked_at(&b, &second).await;
                assert!(!has_offer(&b).await, "the copy that came back was announced");
            }
            assert!(has_offer(&a).await, "the original stays announced");
            assert_eq!(first.change_count(), written, "the original was replaced");
            assert_eq!(first.items(), text("copied on the first computer"));

            // What the user copies on the second computer is a new copy as before.
            second.copy(text("copied on the second computer"), Sensitivity::Normal);
            common::until("the new copy reached the first computer", || {
                first.items() == text("copied on the second computer")
            })
            .await;
            looked_at(&a, &first).await;
            assert_eq!(
                a.inner.clip.get().unwrap().activity().len(),
                announced + 1,
                "exactly the new copy arrived"
            );
            a.shutdown().await;
            b.shutdown().await;
        },
    );
}

#[test]
fn a_late_copy_from_another_program_does_not_replace_what_was_copied_since() {
    crate::test_watchdog::run(
        module_path!(),
        "a_late_copy_from_another_program_does_not_replace_what_was_copied_since",
        Some(4),
        async {
            let root = tempfile::tempdir().unwrap();
            let (a, first, b, second) = pair(root.path()).await;
            first.copy(text("first"), Sensitivity::Normal);
            common::until("the first copy reached the second computer", || {
                second.items() == text("first")
            })
            .await;
            first.copy(text("second"), Sensitivity::Normal);
            common::until("the second copy reached the second computer", || {
                second.items() == text("second")
            })
            .await;
            looked_at(&a, &first).await;
            let written = first.change_count();

            // The other program is still carrying the first copy and delivers
            // it now, then the second.
            for late in ["first", "second"] {
                second.copy(text(late), Sensitivity::Normal);
                looked_at(&b, &second).await;
                assert!(!has_offer(&b).await, "{late} came back and was announced");
            }
            assert_eq!(
                first.change_count(),
                written,
                "the first computer's clipboard was replaced"
            );
            assert_eq!(first.items(), text("second"));
            assert!(has_offer(&a).await);
            a.shutdown().await;
            b.shutdown().await;
        },
    );
}

#[test]
fn an_offer_that_arrives_while_a_returned_copy_waits_to_be_looked_at_is_applied() {
    crate::test_watchdog::run(
        module_path!(),
        "an_offer_that_arrives_while_a_returned_copy_waits_to_be_looked_at_is_applied",
        Some(4),
        async {
            let root = tempfile::tempdir().unwrap();
            let (a, first, b, second) = pair(root.path()).await;
            first.copy(text("first"), Sensitivity::Normal);
            common::until("the first copy reached the second computer", || {
                second.items() == text("first")
            })
            .await;
            looked_at(&a, &first).await;
            // The other program writes the first copy on the second computer
            // in many steps. Each step restarts the wait before the change is
            // looked at, and offers that arrive during the wait are not taken.
            // Meanwhile the user copies again on the first computer.
            second.copy(text("first"), Sensitivity::Normal);
            first.copy(text("second"), Sensitivity::Normal);
            for _ in 0..30 {
                tokio::time::sleep(Duration::from_millis(30)).await;
                second.copy(text("first"), Sensitivity::Normal);
            }
            common::until("the offer that was held back is applied", || {
                second.items() == text("second")
            })
            .await;
            looked_at(&b, &second).await;
            assert!(!has_offer(&b).await);
            assert_eq!(first.items(), text("second"));
            a.shutdown().await;
            b.shutdown().await;
        },
    );
}

#[test]
fn the_same_content_is_a_new_copy_when_this_computer_copied_last() {
    crate::test_watchdog::run(
        module_path!(),
        "the_same_content_is_a_new_copy_when_this_computer_copied_last",
        Some(4),
        async {
            let root = tempfile::tempdir().unwrap();
            let (a, first, b, second) = pair(root.path()).await;
            first.copy(text("from the first"), Sensitivity::Normal);
            common::until("the copy reached the second computer", || {
                second.items() == text("from the first")
            })
            .await;
            // The user copies on the second computer. That copy is the newest.
            second.copy(text("from the second"), Sensitivity::Normal);
            common::until("the copy reached the first computer", || {
                first.items() == text("from the second")
            })
            .await;
            looked_at(&a, &first).await;
            // The first computer's text now appears on the second one. It
            // replaced what the user copied there, so every computer follows.
            let before = a.inner.clip.get().unwrap().activity().len();
            second.copy(text("from the first"), Sensitivity::Normal);
            common::until("the change was announced", || {
                first.items() == text("from the first") && a.inner.clip.get().unwrap().activity().len() == before + 1
            })
            .await;
            assert!(has_offer(&b).await);
            a.shutdown().await;
            b.shutdown().await;
        },
    );
}

#[test]
fn a_secret_carries_no_content_key_and_comes_back_as_a_new_copy() {
    crate::test_watchdog::run(
        module_path!(),
        "a_secret_carries_no_content_key_and_comes_back_as_a_new_copy",
        Some(4),
        async {
            let root = tempfile::tempdir().unwrap();
            let (a, first, b, second) = pair(root.path()).await;
            first.copy(text("a password"), Sensitivity::Concealed);
            // The receiver also writes the mark that says not to keep it.
            common::until("the secret reached the second computer", || {
                second.items().contains(&ClipData::Text("a password".into()))
                    && second.sensitivity() == Some(Sensitivity::Concealed)
            })
            .await;
            looked_at(&a, &first).await;
            let before = a.inner.clip.get().unwrap().activity().len();
            second.copy(text("a password"), Sensitivity::Normal);
            common::until("the change was announced", || {
                a.inner.clip.get().unwrap().activity().len() == before + 1
            })
            .await;
            assert!(has_offer(&b).await);
            a.shutdown().await;
            b.shutdown().await;
        },
    );
}
