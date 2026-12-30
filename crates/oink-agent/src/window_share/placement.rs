//! Where a virtual display stands on this desktop. The system wants every display to touch
//! another one. The extended display stands beside the real screens, as near as possible to
//! the monitor that shows it on the desk. A window dragged towards that monitor then arrives
//! on it. The screen of independent windows is seen by nobody. It hangs on the far corner of
//! the desktop by a single pixel, so that no edge leads there.
//!
//! The system can push the real screens aside for a new display, or put them where they once
//! stood beside it. They go back to where the person has them.
use crate::node::Node;
use oink_display::{
    arrangement::{NativeConfiguration, NativeDisplay, NativeOrigin, snap, snap_beside, validate_rectangles},
    layout::Layout,
};
use oink_foundation::{DeviceId, Point, Rect, window_share::WindowRect};

/// Right of and below every desktop. The nearest place to it is the free corner.
const FAR: Point = Point::new(1e6, 1e6);

/// How the displays stand before one comes or takes another mode.
pub(super) fn desktop(node: &Node) -> Option<NativeConfiguration> {
    node.inner.display_backend.as_ref()?.native_configuration().ok()
}

/// Called under the platform observation gate, on the blocking worker.
/// `shown` names the viewer and its monitor, if anybody sees the display. The real screens go
/// back to where they stood `before`.
/// No valid plan (including a mirrored or stale display) means no OS edit.
pub(super) fn arrange(
    node: &Node,
    key: &str,
    current: WindowRect,
    shown: Option<(DeviceId, Option<&str>)>,
    before: Option<&NativeConfiguration>,
) {
    let Some(backend) = node.inner.display_backend.as_ref() else {
        return;
    };
    let Ok(native) = backend.native_configuration() else {
        return;
    };
    let current = Rect::new(current.x, current.y, current.width, current.height);
    if !native.sources().any(|d| d.key == key && d.bounds == current) {
        return;
    }
    let (layout, _, _) = node.layout();
    let plan = |before| plan(&layout, node.id(), &native, key, shown, before);
    // With another size by now they may no longer fit together there.
    let Some(origins) = plan(before).or_else(|| plan(None)) else {
        return;
    };
    let astray = |now: &NativeConfiguration| {
        let stands = |d: &NativeDisplay| origins.iter().any(|o| o.key == d.key && at(o.origin, d.bounds));
        now.sources().filter(|d| !stands(d)).count()
    };
    let moved = astray(&native);
    if moved == 0 {
        return;
    }
    // Both backends revalidate the snapshot. On macOS a separate
    // process writes it to avoid blocking the owning Quartz process.
    let seen = shown.is_some();
    let result = backend.apply_native_origins(&native, &origins);
    let placed = || backend.native_configuration().is_ok_and(|now| astray(&now) == 0);
    match result {
        Err(error) if !placed() => tracing::warn!(%error, seen, moved, "could not place the virtual display"),
        _ => tracing::info!(seen, moved, "placed the virtual display"),
    }
}

/// macOS turns a contact of one pixel into one at the corner, which serves as well.
fn at(origin: Point, bounds: Rect) -> bool {
    (bounds.x - origin.x).abs() <= 1. && (bounds.y - origin.y).abs() <= 1.
}

fn plan(
    layout: &Layout,
    local: DeviceId,
    native: &NativeConfiguration,
    key: &str,
    shown: Option<(DeviceId, Option<&str>)>,
    before: Option<&NativeConfiguration>,
) -> Option<Vec<NativeOrigin>> {
    if native.displays.iter().any(|d| d.mirror_of.is_some()) {
        return None;
    }
    let moving = native.displays.iter().position(|d| d.key == key && !d.primary)?;
    let mut bounds: Vec<_> = native.sources().map(|d| d.bounds).collect();
    if let Some(before) = before {
        for (display, bounds) in native.sources().zip(&mut bounds) {
            if let Some(stood) = before.sources().find(|d| d.key == display.key && d.key != key) {
                (bounds.x, bounds.y) = (stood.bounds.x, stood.bounds.y);
            }
        }
        // The system can have given one of them another size. The virtual display must not be what
        // holds them together.
        let mut monitors = bounds.clone();
        monitors.remove(moving);
        validate_rectangles(&monitors).ok()?;
    }
    let next = match shown {
        Some((viewer, monitor)) => {
            let (center, size) = (monitor_center(layout, local, viewer, monitor)?, bounds[moving]);
            let desired = Point::new(center.x - size.w / 2., center.y - size.h / 2.);
            snap_beside(&bounds, moving, desired)
        }
        None => snap(&bounds, moving, FAR),
    }
    .ok()?;
    let origins = native
        .sources()
        .enumerate()
        .map(|(i, d)| NativeOrigin {
            key: d.key.clone(),
            origin: if i == moving {
                next
            } else {
                Point::new(bounds[i].x, bounds[i].y)
            },
        })
        .collect::<Vec<_>>();
    native.with_origins(&origins).ok()?;
    Some(origins)
}

/// The middle of the viewer's monitor in the coordinates of this desktop.
fn monitor_center(layout: &Layout, local: DeviceId, viewer: DeviceId, monitor: Option<&str>) -> Option<Point> {
    let (offset, scale) = layout.device_transform(local)?;
    if !scale.is_finite() || scale <= 0. {
        return None;
    }
    let screens = || layout.screens.iter().filter(move |s| s.id.device == viewer);
    // The viewer opens on its main monitor and reports another one afterwards.
    let shown = screens()
        .find(|s| Some(s.id.display.as_str()) == monitor)
        .or_else(|| screens().find(|s| s.primary))?;
    let center = shown.rect.center();
    Some(Point::new((center.x - offset.x) / scale, (center.y - offset.y) / scale))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oink_display::arrangement::shares_edge;
    use oink_foundation::display::DisplayInfo;

    const MAC: DeviceId = DeviceId([1; 32]);
    const WIN: DeviceId = DeviceId([2; 32]);
    const MAIN: Rect = Rect::new(0., 0., 1470., 956.);
    const EXTERNAL: Rect = Rect::new(-450., -1080., 1920., 1080.);
    const VIEWER: Rect = Rect::new(0., 0., 2560., 1440.);
    const UPPER: Rect = Rect::new(0., -1440., 2560., 1440.);
    const MAC_SCALE: f64 = 0.7045705743146736 / 1470.;
    const WIN_SCALE: f64 = 0.8702623906705538 / 2560.;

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

    fn native(displays: &[(&str, Rect)]) -> NativeConfiguration {
        NativeConfiguration {
            displays: displays
                .iter()
                .map(|(key, bounds)| NativeDisplay {
                    key: (*key).into(),
                    bounds: *bounds,
                    primary: *key == "main",
                    mirror_of: None,
                    mode: String::new(),
                })
                .collect(),
        }
    }

    /// Two monitors of the Windows PC stand one above the other. The left edge of the
    /// lower one touches the Mac's main screen, 65 points above it.
    fn desk() -> Layout {
        let mut layout = Layout::auto(&[
            (MAC, vec![display("main", MAIN), display("external", EXTERNAL)]),
            (WIN, vec![display("viewer", VIEWER), display("upper", UPPER)]),
        ]);
        layout.place_device(MAC, Point::default(), MAC_SCALE, true);
        layout.place_device(WIN, Point::new(1470. * MAC_SCALE, -65. * MAC_SCALE), WIN_SCALE, true);
        layout
    }

    /// Before the viewer reports a monitor, for its second one, and for one that is gone.
    const MONITORS: [Option<&str>; 3] = [None, Some("upper"), Some("unplugged")];

    /// The extension's new origin. Nothing else may move.
    fn placed(
        layout: &Layout,
        source: DeviceId,
        before: &NativeConfiguration,
        shown: Option<(DeviceId, Option<&str>)>,
    ) -> Point {
        let origins = plan(layout, source, before, "extension", shown, None).unwrap();
        let after = before.with_origins(&origins).unwrap();
        for real in before.sources().filter(|d| d.key != "extension") {
            assert!(after.displays.contains(real), "the real displays must stay fixed");
        }
        origins.iter().find(|o| o.key == "extension").unwrap().origin
    }

    #[test]
    fn the_display_stands_beside_the_screens_at_the_height_of_the_monitor_that_shows_it() {
        // Wherever the system put it at first.
        for at in [Point::new(1470., 0.), Point::new(0., 956.), Point::new(-2560., 0.)] {
            let desktop = native(&[
                ("main", MAIN),
                ("external", EXTERNAL),
                ("extension", Rect::new(at.x, at.y, 2560., 1440.)),
            ]);
            // The main monitor of the viewer counts until it reports another one.
            assert_eq!(
                MONITORS.map(|monitor| placed(&desk(), MAC, &desktop, Some((WIN, monitor)))),
                [
                    Point::new(1470., -274.),
                    Point::new(1470., -1296.),
                    Point::new(1470., -274.)
                ]
            );
        }
    }

    #[test]
    fn a_windows_source_counts_in_its_own_pixels() {
        let mut layout = Layout::auto(&[
            (WIN, vec![display("main", VIEWER)]),
            (MAC, vec![display("viewer", MAIN), display("upper", EXTERNAL)]),
        ]);
        layout.place_device(WIN, Point::default(), WIN_SCALE, true);
        // The Mac stands to the left, 100 pixels below the monitor's upper edge.
        layout.place_device(MAC, Point::new(-1470. * MAC_SCALE, 100. * WIN_SCALE), MAC_SCALE, true);
        let desktop = native(&[("main", VIEWER), ("extension", Rect::new(2560., 0., 2940., 1912.))]);
        // The upper monitor wants it higher, but half of the edge has to stay joined.
        assert_eq!(
            MONITORS.map(|monitor| placed(&layout, WIN, &desktop, Some((MAC, monitor)))),
            [
                Point::new(-2940., -182.),
                Point::new(-2940., -1192.),
                Point::new(-2940., -182.)
            ]
        );
    }

    #[test]
    fn a_screen_that_nobody_sees_hangs_on_the_far_corner_by_one_pixel() {
        let beside = Rect::new(1470., -200., 2560., 1440.);
        let below = Rect::new(0., 956., 1920., 1080.);
        let upright = Rect::new(-1440., 0., 1440., 2560.);
        for (others, corner) in [
            (vec![], Point::new(1469., 956.)),
            (vec![beside], Point::new(4029., 1240.)),
            (vec![EXTERNAL], Point::new(1469., 956.)),
            (vec![EXTERNAL, beside], Point::new(4029., 1240.)),
            (vec![below], Point::new(1920., 2035.)),
            (vec![upright], Point::new(0., 2559.)),
        ] {
            let mut desktop = native(&[("main", MAIN), ("extension", Rect::new(0., -1200., 1920., 1200.))]);
            desktop
                .displays
                .extend(others.iter().enumerate().map(|(i, bounds)| NativeDisplay {
                    key: format!("other {i}"),
                    bounds: *bounds,
                    primary: false,
                    mirror_of: None,
                    mode: String::new(),
                }));
            // It needs no place on the canvas.
            let at = placed(&Layout::default(), MAC, &desktop, None);
            assert_eq!(at, corner, "{others:?}");
            let screen = Rect::new(at.x, at.y, 1920., 1200.);
            // One neighbour, and no second one.
            let mut real = others.iter().chain([&MAIN]);
            assert!(real.any(|r| shares_edge(*r, screen)));
            assert!(!real.any(|r| shares_edge(*r, screen)), "{others:?}");
        }
        // macOS moves it on to the corner itself. It is not moved back from there.
        let corner = Rect::new(MAIN.w, MAIN.h, 1920., 1200.);
        let origin = placed(
            &Layout::default(),
            MAC,
            &native(&[("main", MAIN), ("extension", corner)]),
            None,
        );
        assert!(at(origin, corner) && !at(origin, Rect::new(MAIN.w, 0., 1920., 1200.)));
    }

    #[test]
    fn the_real_screens_go_back_to_where_they_stood_before_the_new_one_came() {
        let of = Rect::new;
        let outer = of(1470., -484., 2560., 1440.);
        let after = |stood: [Rect; 2], now: [Rect; 3]| {
            let before = native(&[("main", stood[0]), ("outer", stood[1])]);
            let now = native(&[("main", now[0]), ("outer", now[1]), ("extension", now[2])]);
            let origins = plan(&Layout::default(), MAC, &now, "extension", None, Some(&before))?;
            let after = now.with_origins(&origins).unwrap();
            Some(["main", "outer", "extension"].map(|key| after.displays.iter().find(|d| d.key == key).unwrap().bounds))
        };
        // The system has put the new one between the two, or knows other places for the three.
        for (pushed, new) in [
            (of(4030., -484., 2560., 1440.), of(1470., 0., 2560., 1440.)),
            (of(1470., 0., 2560., 1440.), of(0., -1440., 2560., 1440.)),
        ] {
            assert_eq!(
                after([MAIN, outer], [MAIN, pushed, new]),
                Some([MAIN, outer, of(4029., 956., 2560., 1440.)])
            );
        }
        // Also one that has another size by now.
        let new = of(3390., 0., 1920., 1080.);
        assert_eq!(
            after([MAIN, outer], [MAIN, of(1470., 0., 1920., 1080.), new]),
            Some([MAIN, of(1470., -484., 1920., 1080.), of(3389., 596., 1920., 1080.)])
        );
        // But not when only the new one would join the two, or they would lie on each other.
        for wide in [1710., 1280.] {
            let stood = [of(0., 0., wide, 956.), of(wide, 0., 1920., 1080.)];
            assert_eq!(after(stood, [MAIN, of(1470., 0., 1920., 1080.), new]), None);
        }
    }

    #[test]
    fn missing_identity_primary_or_mirroring_never_authorize_an_automatic_move() {
        let layout = desk();
        let mut config = native(&[
            ("main", MAIN),
            ("external", EXTERNAL),
            ("extension", Rect::new(1470., 0., 1600., 900.)),
        ]);
        let shown = Some((WIN, None));
        for key in ["absent", "main"] {
            assert!(plan(&layout, MAC, &config, key, shown, None).is_none());
            assert!(plan(&layout, MAC, &config, key, None, None).is_none());
        }
        // Nor without a place for the viewer.
        assert!(
            plan(
                &layout,
                MAC,
                &config,
                "extension",
                Some((DeviceId([3; 32]), None)),
                None
            )
            .is_none()
        );
        config.displays[1].mirror_of = Some("main".into());
        assert!(plan(&layout, MAC, &config, "extension", shown, None).is_none());
        assert!(plan(&layout, MAC, &config, "extension", None, None).is_none());
    }
}
