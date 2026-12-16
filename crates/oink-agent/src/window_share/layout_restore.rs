//! Puts the viewing peer back where it was in the shared layout after the
//! extended display, which Oink publishes like any new Mac screen, pushed it aside.
use crate::{layout_sync::Source, node::Node};
use oink_display::layout::{Layout, ScreenId};
use oink_foundation::{DeviceId, Point};
use std::{collections::BTreeSet, time::Duration};

type Transform = (Point, f64);

/// Layout sync after a display change is debounced (about 300 ms) and then committed.
const SETTLE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(100);

/// Dropping the guard (on any path: close, failure, cancellation) restores the
/// peer's position once the extended display has left the layout.
pub(crate) struct LayoutGuard {
    node: Node,
    state: Option<Snapshot>,
}

#[derive(Debug)]
struct Snapshot {
    session_id: String,
    local: DeviceId,
    peer: DeviceId,
    /// Local screens before the extended display existed.
    before_keys: BTreeSet<String>,
    display: Option<ScreenId>,
    before: Option<Transform>,
    /// Where the peer was once the extended display entered the layout.
    shifted: Option<Transform>,
}

impl std::fmt::Debug for LayoutGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LayoutGuard")
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

fn local_keys(layout: &Layout, local: DeviceId) -> BTreeSet<String> {
    layout
        .screens
        .iter()
        .filter(|s| s.id.device == local)
        .map(|s| s.id.display.clone())
        .collect()
}

fn same_origin(a: Transform, b: Transform) -> bool {
    // Origins are in layout units. Half a native pixel is a fraction of
    // the peer's scale, while half a layout unit can span a whole screen.
    let tolerance = 0.5 * a.1.min(b.1);
    (a.0.x - b.0.x).abs() < tolerance && (a.0.y - b.0.y).abs() < tolerance
}

/// The transform to restore: only when the extended display moved the peer and
/// nobody has moved it since. A manual arrangement during the share wins.
fn restore_target(
    before: Option<Transform>,
    shifted: Option<Transform>,
    current: Option<Transform>,
) -> Option<Transform> {
    let (before, shifted, current) = (before?, shifted?, current?);
    // Collision repair only translates the peer. A resize, even during
    // display registration, cannot be attributed to this session.
    let same_scale = |scale: f64| (scale - before.1).abs() <= before.1 * 1e-10;
    (same_scale(shifted.1) && same_scale(current.1) && !same_origin(before, shifted) && same_origin(shifted, current))
        .then_some(before)
}

async fn wait_for_display(node: &Node, display: &ScreenId, present: bool) -> Option<Layout> {
    let deadline = tokio::time::Instant::now() + SETTLE;
    loop {
        let (layout, _, _) = node.layout();
        if layout.screen(display).is_some() == present {
            return Some(layout);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(POLL).await;
    }
}

impl LayoutGuard {
    pub(crate) fn capture(node: &Node, peer: DeviceId, session_id: &str) -> Self {
        let local = node.id();
        let (layout, _, _) = node.layout();
        Self {
            node: node.clone(),
            state: Some(Snapshot {
                local,
                peer,
                before_keys: local_keys(&layout, local),
                session_id: session_id.into(),
                display: None,
                before: layout.device_transform(peer),
                shifted: None,
            }),
        }
    }

    /// Call once the extended display exists; records where the peer ended up.
    pub(crate) async fn opened(&mut self, key: Option<&str>) {
        let (Some(state), Some(key)) = (self.state.as_mut(), key) else {
            return;
        };
        if state.before_keys.contains(key) {
            return;
        }
        let display = ScreenId::new(state.local, key);
        if let Some(layout) = wait_for_display(&self.node, &display, true).await
            && state.inventory_matches(&layout, Some(key))
        {
            state.display = Some(display);
            state.shifted = layout.device_transform(state.peer);
        }
    }
}

impl Snapshot {
    fn inventory_matches(&self, layout: &Layout, added: Option<&str>) -> bool {
        let mut keys = local_keys(layout, self.local);
        added.is_none_or(|key| keys.remove(key)) && keys == self.before_keys
    }

    fn current(&self, node: &Node) -> bool {
        node.inner.window_share.get().is_some_and(|handle| {
            handle.sessions().iter().any(|s| {
                s.id == self.session_id && s.peer == self.peer && s.direction == super::WindowDirection::Source
            })
        })
    }

    async fn restore(self, node: Node) {
        let Some(display) = self.display.as_ref() else {
            return;
        };
        if !self.current(&node) || wait_for_display(&node, display, false).await.is_none() {
            return;
        }
        let Ok(group) = node.link_config() else {
            return;
        };
        let expected = group.applied();
        if !self.inventory_matches(&expected.layout, None) || !expected.members.contains(&self.peer) {
            return;
        }
        let edit = Box::new(move |layout: &mut Layout| {
            if self.current(&node)
                && self.inventory_matches(layout, None)
                && let Some((origin, scale)) =
                    restore_target(self.before, self.shifted, layout.device_transform(self.peer))
            {
                layout.place_device(self.peer, origin, scale, false);
            }
        });
        if let Err(error) =
            tokio::task::spawn_blocking(move || group.edit_layout_if_current(expected, edit, Source::Default.into()))
                .await
                .map_err(|e| e.to_string())
                .and_then(|result| result.map_err(|e| e.to_string()))
        {
            tracing::info!(%error, "could not restore the peer's layout position after the extended display");
        }
    }
}

impl Drop for LayoutGuard {
    fn drop(&mut self) {
        if let Some(state) = self.state.take()
            && state.shifted.is_some()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(state.restore(self.node.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn equal_counts_do_not_identify_an_extension_or_authorize_restoring_a_replaced_monitor() {
        use oink_display::layout::{ScreenPlacement, SizeSource};
        use oink_foundation::Rect;
        let local = DeviceId([1; 32]);
        let peer = DeviceId([2; 32]);
        let mut snapshot = Snapshot {
            local,
            peer,
            session_id: "a".repeat(32),
            display: None,
            before_keys: ["built-in".to_owned()].into(),
            before: None,
            shifted: None,
        };
        let placement = |device, key: &str| ScreenPlacement {
            id: ScreenId::new(device, key),
            name: "Same name".into(),
            local: Rect::new(0., 0., 640., 480.),
            rect: Rect::new(0., 0., 640., 480.),
            size_source: SizeSource::Manual,
            primary: false,
            builtin: false,
        };
        let mut layout = Layout {
            screens: vec![placement(local, "built-in"), placement(peer, "extension")],
            ..Layout::default()
        };
        assert!(snapshot.inventory_matches(&layout, None));
        assert!(!snapshot.inventory_matches(&layout, Some("extension")));
        layout.screens.push(placement(local, "external"));
        assert!(!snapshot.inventory_matches(&layout, Some("extension")));
        layout.screens[2] = placement(local, "extension");
        assert!(snapshot.inventory_matches(&layout, Some("extension")));
        // The previous session may not have left the layout yet. A reused
        // native UUID cannot authorize restoring its predecessor's displacement.
        snapshot.before_keys.insert("extension".into());
        assert!(!snapshot.inventory_matches(&layout, Some("extension")));
        snapshot.before_keys.remove("extension");
        layout.screens.remove(0);
        assert!(!snapshot.inventory_matches(&layout, None));
    }

    #[test]
    fn restores_normalized_peer_displacement_but_keeps_manual_edits() {
        let mac_scale = 0.70457 / 1470.0;
        let win_scale = 0.87026 / 2560.0;
        let before = Some((Point::new(0.44938, -0.06398), win_scale));
        let displaced = Point::new(0.44938, -0.06398 + 900.0 * mac_scale);
        let shifted = Some((displaced, win_scale));
        assert_eq!(restore_target(before, shifted, shifted), before);

        // A single Windows pixel of movement after the automatic shift wins.
        let moved = Some((Point::new(displaced.x + win_scale, displaced.y), win_scale));
        assert_eq!(restore_target(before, shifted, moved), None);
        let resized = Some((displaced, win_scale * 1.001));
        assert_eq!(restore_target(before, shifted, resized), None);
        assert_eq!(restore_target(before, resized, resized), None);

        let noise = Some((Point::new(displaced.x, displaced.y - 0.25 * win_scale), win_scale));
        assert_eq!(restore_target(before, shifted, noise), before);
    }

    fn t(x: f64, y: f64) -> Transform {
        (Point::new(x, y), 0.5)
    }
    #[test]
    fn restores_only_a_peer_that_the_extended_display_moved_and_nobody_moved_since() {
        let before = Some(t(1470., 0.));
        let shifted = Some(t(3070., 0.));
        assert_eq!(restore_target(before, shifted, shifted), before);
        // Not pushed aside: nothing to undo.
        assert_eq!(restore_target(before, before, before), None);
        // Rearranged by hand during the share: keep the person's choice.
        assert_eq!(restore_target(before, shifted, Some(t(-1600., 0.))), None);
        // Unknown states never move anything.
        assert_eq!(restore_target(None, shifted, shifted), None);
        assert_eq!(restore_target(before, None, shifted), None);
        assert_eq!(restore_target(before, shifted, None), None);
        // Sub-pixel noise from the layout transform still counts as unchanged.
        assert_eq!(restore_target(before, shifted, Some(t(3070.2, 0.1))), before);
    }
}
