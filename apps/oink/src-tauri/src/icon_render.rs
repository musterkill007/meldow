//! Desktop icons follow light/dark mode. Tray indicators also use the accent.
use oink_agent::config::{ThemeAccent, ThemeMode};
#[cfg(any(windows, test))]
use resvg::{tiny_skia, usvg};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Appearance {
    pub dark: bool,
    pub accent: [u8; 3],
}

impl Appearance {
    pub fn resolve(mode: ThemeMode, accent: &ThemeAccent, system_dark: bool) -> Self {
        Self {
            dark: mode == ThemeMode::Dark || (mode == ThemeMode::System && system_dark),
            accent: accent.resolved(mode, system_dark).rgb(),
        }
    }
}

#[cfg(any(windows, test))]
pub(crate) fn render_windows(dark: bool, size: u32) -> Result<tiny_skia::Pixmap, String> {
    let source = if dark {
        include_str!("../icons/appicon-windows-dark.svg")
    } else {
        include_str!("../icons/appicon-windows.svg")
    };
    render_svg(source, size)
}

#[cfg(any(windows, test))]
pub(crate) fn render_tray(
    look: oink_agent::tray::TrayLook,
    appearance: Appearance,
    size: u32,
) -> Result<tiny_skia::Pixmap, String> {
    let svg = oink_agent::tray::svg(
        look,
        oink_agent::tray::TrayPaint::Windows {
            dark: appearance.dark,
            accent: appearance.accent,
        },
    );
    render_svg(&svg, size)
}

#[cfg(any(windows, test))]
fn render_svg(svg: &str, size: u32) -> Result<tiny_skia::Pixmap, String> {
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).map_err(|e| e.to_string())?;
    let mut pixels = tiny_skia::Pixmap::new(size, size).ok_or("invalid icon dimensions")?;
    let scale = size as f32 / tree.size().width();
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixels.as_mut(),
    );
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oink_agent::config::ThemeColor;

    #[test]
    fn native_tray_render_uses_shared_designer_artwork() {
        use oink_agent::tray::{TrayLook, TrayState};
        let solid = render_tray(
            TrayLook {
                state: TrayState::Cursor,
                solid: true,
            },
            Appearance {
                dark: false,
                accent: [237, 90, 52],
            },
            32,
        )
        .unwrap();
        let hollow = render_tray(
            TrayLook::default(),
            Appearance {
                dark: false,
                accent: [237, 90, 52],
            },
            32,
        )
        .unwrap();
        assert_ne!(solid.data(), hollow.data());
        let paused = render_tray(
            TrayLook {
                state: TrayState::Paused,
                solid: false,
            },
            Appearance {
                dark: false,
                accent: [237, 90, 52],
            },
            32,
        )
        .unwrap();
        assert_ne!(paused.data(), hollow.data());
    }

    #[test]
    fn both_desktop_icons_keep_the_window_controls_and_contrasting_panels() {
        for dark in [false, true] {
            let mac = if dark {
                include_str!("../icons/appicon-macos-dark.svg")
            } else {
                include_str!("../icons/appicon-macos.svg")
            };
            for (image, controls) in [
                (render_svg(mac, 256).unwrap(), [(71, 95), (88, 95), (105, 95)]),
                (render_windows(dark, 256).unwrap(), [(61, 90), (81, 90), (101, 90)]),
            ] {
                for ((x, y), rgb) in controls
                    .into_iter()
                    .zip([[255, 101, 91], [255, 189, 57], [56, 207, 112]])
                {
                    let pixel = image.pixel(x, y).unwrap().demultiply();
                    assert_eq!([pixel.red(), pixel.green(), pixel.blue()], rgb);
                }
                let brightness = |x, y| {
                    let p = image.pixel(x, y).unwrap().demultiply();
                    assert_eq!(p.alpha(), 255);
                    (i32::from(p.red()) + i32::from(p.green()) + i32::from(p.blue())) / 3
                };
                let gap = brightness(128, 128);
                for panel in [brightness(82, 128), brightness(175, 143)] {
                    assert!(if dark { panel - gap > 95 } else { gap - panel > 95 });
                }
                assert_eq!(image.pixel(0, 0).unwrap().alpha(), 0);
            }
        }
    }

    #[test]
    fn taskbar_sizes_keep_the_same_silhouette_in_both_appearances() {
        for size in [16, 24, 32, 48, 256] {
            let a = render_windows(false, size).unwrap();
            let b = render_windows(true, size).unwrap();
            assert_eq!(a.width(), size);
            assert_eq!(a.height(), size);
            assert_ne!(a.data(), b.data());
            // Light and dark rims use different highlights on the same translucent edge.
            for (light, dark) in a.pixels().iter().zip(b.pixels()) {
                assert_eq!(light.alpha() == 0, dark.alpha() == 0);
                assert_eq!(light.alpha() == 255, dark.alpha() == 255);
            }
        }
    }

    #[test]
    fn effective_mode_selects_the_matching_accent_including_system_changes() {
        let pair = ThemeAccent {
            light: ThemeColor::try_from("#12ABCD".to_owned()).unwrap(),
            dark: ThemeColor::try_from("#EF4591".to_owned()).unwrap(),
        };
        for (mode, system, dark) in [
            (ThemeMode::Light, true, false),
            (ThemeMode::Dark, false, true),
            (ThemeMode::System, false, false),
            (ThemeMode::System, true, true),
        ] {
            let appearance = Appearance::resolve(mode, &pair, system);
            assert_eq!(appearance.dark, dark);
            assert_eq!(appearance.accent, if dark { pair.dark.rgb() } else { pair.light.rgb() });
        }
    }
}
