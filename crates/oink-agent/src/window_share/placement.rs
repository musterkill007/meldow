//! A fullscreen viewer can enlarge its Mac display into a paired computer's
//! space. Resolve that collision on the dedicated display before the layout
//! observer gets a chance to translate a whole computer.
use crate::node::Node;
use oink_display::{
    arrangement::{NativeConfiguration, NativeOrigin, snap_avoiding},
    layout::Layout,
};
use oink_foundation::{DeviceId, Point, Rect, window_share::WindowRect};

/// Retain the user's position across automatic corrections. A manual move
/// between mode changes becomes the new preference.
#[derive(Default)]
pub(super) struct Placement {
    adjusted: Option<(Point, Point)>,
}

fn origin(rect: WindowRect) -> Point {
    Point::new(rect.x, rect.y)
}

impl Placement {
    fn desired(&self, before: Option<WindowRect>, current: WindowRect) -> Point {
        if let Some((preferred, applied)) = self.adjusted
            && before.map(origin) == Some(applied)
        {
            return preferred;
        }
        origin(current)
    }

    /// Called under the platform observation gate, on the blocking worker.
    /// No valid plan (including a mirrored or stale display) means no OS edit.
    pub(super) fn arrange(&mut self, node: &Node, key: &str, before: Option<WindowRect>, current: WindowRect) {
        let desired = self.desired(before, current);
        self.adjusted = None;
        let Some(backend) = node.inner.display_backend.as_ref() else {
            return;
        };
        let Ok(native) = backend.native_configuration() else {
            return;
        };
        let Some(target) = native.sources().find(|d| d.key == key) else {
            return;
        };
        if target.bounds != Rect::new(current.x, current.y, current.width, current.height) {
            return;
        }
        let (layout, _, _) = node.layout();
        let Some(origins) = plan(&layout, node.id(), &native, key, desired) else {
            return;
        };
        let Some(next) = origins.iter().find(|o| o.key == key).map(|o| o.origin) else {
            return;
        };
        if next != origin(current) {
            // The backend revalidates the snapshot and writes in another
            // process. Moving it from its owning Quartz process can deadlock.
            if let Err(error) = backend.apply_native_origins(&native, &origins) {
                tracing::warn!(%error, "could not place the extended display clear of paired screens");
                return;
            }
            tracing::info!("positioned the extended display to preserve cross-screen routes");
        }
        if next != desired {
            self.adjusted = Some((desired, next));
        }
    }
}

fn plan(
    layout: &Layout,
    local: DeviceId,
    native: &NativeConfiguration,
    key: &str,
    desired: Point,
) -> Option<Vec<NativeOrigin>> {
    if native.displays.iter().any(|d| d.mirror_of.is_some()) {
        return None;
    }
    let moving = native.displays.iter().position(|d| d.key == key && !d.primary)?;
    let (offset, scale) = layout.device_transform(local)?;
    if !scale.is_finite() || scale <= 0. {
        return None;
    }
    let occupied: Vec<_> = layout
        .screens
        .iter()
        .filter(|s| s.id.device != local)
        .map(|s| {
            let r = s.rect;
            Rect::new(
                (r.x - offset.x) / scale,
                (r.y - offset.y) / scale,
                r.w / scale,
                r.h / scale,
            )
        })
        .collect();
    let bounds: Vec<_> = native.sources().map(|d| d.bounds).collect();
    let next = snap_avoiding(&bounds, moving, desired, &occupied).ok()?;
    let origins = native
        .sources()
        .enumerate()
        .map(|(i, d)| NativeOrigin {
            key: d.key.clone(),
            origin: if i == moving {
                next
            } else {
                Point::new(d.bounds.x, d.bounds.y)
            },
        })
        .collect::<Vec<_>>();
    native.with_origins(&origins).ok()?;
    Some(origins)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oink_display::{
        arrangement::NativeDisplay,
        layout::{ScreenId, ScreenPos},
    };
    use oink_foundation::display::DisplayInfo;

    const MAC: DeviceId = DeviceId([1; 32]);
    const WIN: DeviceId = DeviceId([2; 32]);
    const MAIN: Rect = Rect::new(0., 0., 1470., 956.);
    const EXTERNAL: Rect = Rect::new(-450., -1080., 1920., 1080.);
    const VIEWER: Rect = Rect::new(0., 0., 2560., 1440.);
    const WINDOWED: Rect = Rect::new(1470., -965., 1600., 900.);

    fn display(key: &str, bounds: Rect) -> DisplayInfo {
        DisplayInfo {
            key: key.into(),
            name: key.into(),
            bounds,
            pixel_width: bounds.w as u32,
            pixel_height: bounds.h as u32,
            reference_extent: None,
            rotation_deg: 0,
            is_primary: matches!(key, "main" | "viewer"),
            is_builtin: key == "main",
            is_virtual: key == "extension",
        }
    }

    fn mac(rect: Rect) -> Vec<DisplayInfo> {
        vec![
            display("main", MAIN),
            display("upper", EXTERNAL),
            display("extension", rect),
        ]
    }

    fn native(rect: Rect) -> NativeConfiguration {
        NativeConfiguration {
            displays: mac(rect)
                .into_iter()
                .map(|d| NativeDisplay {
                    key: d.key,
                    bounds: d.bounds,
                    primary: d.is_primary,
                    mirror_of: None,
                    mode: String::new(),
                })
                .collect(),
        }
    }

    fn desktop() -> Layout {
        // Windows aligned with the Mac's right edge, approximately 65 Mac points
        // above the main screen. The windowed extension just clears the viewer.
        let mut layout = Layout::auto(&[(MAC, mac(WINDOWED)), (WIN, vec![display("viewer", VIEWER)])]);
        let scale = 0.7045705743146736 / 1470.;
        layout.place_device(MAC, Point::default(), scale, true);
        layout.place_device(
            WIN,
            Point::new(1470. * scale, -65. * scale),
            0.8702623906705538 / 2560.,
            true,
        );
        layout
    }

    fn proposed(layout: &Layout, rect: Rect, desired: Point) -> Rect {
        let native = native(rect);
        let Some(origins) = plan(layout, MAC, &native, "extension", desired) else {
            return rect;
        };
        let next = native.with_origins(&origins).unwrap();
        for d in native.sources().filter(|d| d.key != "extension") {
            assert!(next.displays.contains(d), "the real displays must stay fixed");
        }
        next.sources().find(|d| d.key == "extension").unwrap().bounds
    }

    fn left_edge(layout: &Layout) -> Vec<Option<ScreenId>> {
        let topology = layout.topology(&Default::default());
        (0..1440)
            .map(|y| {
                let pos = ScreenPos {
                    screen: ScreenId::new(WIN, "viewer"),
                    local: Point::new(0., f64::from(y)),
                };
                topology.exit_through_edge(&pos, (-8., 0.)).map(|p| p.screen)
            })
            .collect()
    }

    #[test]
    fn fullscreen_preserves_the_windows_left_edge_including_the_lower_return_path() {
        let mut layout = desktop();
        let before = left_edge(&layout);
        assert_eq!(before[1062], Some(ScreenId::new(MAC, "main")));
        let enlarged = Rect::new(WINDOWED.x, WINDOWED.y, VIEWER.w, VIEWER.h);
        let mut unadjusted = layout.clone();
        unadjusted.sync_device(MAC, &mac(enlarged));
        assert_eq!(left_edge(&unadjusted)[1062], None);

        let desired = Point::new(WINDOWED.x, WINDOWED.y);
        let full = proposed(&layout, enlarged, desired);
        layout.sync_device(MAC, &mac(full));
        let after = left_edge(&layout);
        assert_eq!(after[1062], before[1062]);
        assert!(after == before, "at least one return route changed");
        let restored = proposed(&layout, Rect::new(full.x, full.y, WINDOWED.w, WINDOWED.h), desired);
        assert_eq!(restored, WINDOWED);
    }

    #[test]
    fn first_open_and_repeated_mode_changes_keep_other_computers_stationary() {
        let mut layout = desktop();
        layout.sync_device(MAC, &mac(WINDOWED)[..2]);
        let third = DeviceId([3; 32]);
        layout.sync_device(third, &[display("viewer", VIEWER)]);
        let (win, scale) = layout.device_transform(WIN).unwrap();
        layout.place_device(third, Point::new(win.x + VIEWER.w * scale, win.y), scale, true);
        let before = left_edge(&layout);
        let transforms = |l: &Layout| [MAC, WIN, third].map(|id| l.device_transform(id));
        let initial = transforms(&layout);
        let desired = Point::new(1470., 0.);
        let mut x = desired.x;
        let mut y = desired.y;
        for (w, h) in [
            (1600., 900.),
            (2560., 1440.),
            (1920., 1080.),
            (3840., 2160.),
            (1600., 900.),
        ] {
            let placed = proposed(&layout, Rect::new(x, y, w, h), desired);
            layout.sync_device(MAC, &mac(placed));
            assert_eq!(transforms(&layout), initial);
            assert!(left_edge(&layout) == before);
            x = placed.x;
            y = placed.y;
        }
        layout.sync_device(MAC, &mac(WINDOWED)[..2]);
        assert_eq!(transforms(&layout), initial);
    }

    #[test]
    fn manual_drag_replaces_automatic_position_and_an_existing_legal_origin_is_preserved() {
        let preferred = Point::new(1470., -965.);
        let applied = Point::new(1470., -1505.);
        let placement = Placement {
            adjusted: Some((preferred, applied)),
        };
        let window = |p: Point| WindowRect {
            x: p.x,
            y: p.y,
            width: 1600.,
            height: 900.,
        };
        assert_eq!(placement.desired(Some(window(applied)), window(applied)), preferred);
        let dragged = Point::new(-2050., -900.);
        assert_eq!(placement.desired(Some(window(dragged)), window(dragged)), dragged);
        let rect = Rect::new(dragged.x, dragged.y, 1600., 900.);
        assert_eq!(proposed(&desktop(), rect, dragged), rect);
    }

    #[test]
    fn missing_identity_primary_or_mirroring_never_authorize_an_automatic_move() {
        let layout = desktop();
        let mut config = native(WINDOWED);
        for key in ["absent", "main"] {
            assert!(plan(&layout, MAC, &config, key, Point::default()).is_none());
        }
        config.displays[1].mirror_of = Some("main".into());
        assert!(plan(&layout, MAC, &config, "extension", Point::default()).is_none());
    }
}
