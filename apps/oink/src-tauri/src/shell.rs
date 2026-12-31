//! One UI event loop owns every product WebView and its activation policy.
use std::sync::Mutex;

use oink_agent::backend::PanelAnchor;
#[cfg(any(windows, test))]
use oink_foundation::window_share::ViewerSize;
use oink_foundation::window_share::WindowRect;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

use crate::shell_policy::{Activation, OpenTrigger, PANEL_HEIGHT, PANEL_WIDTH, View, panel_bounds};

#[derive(Default)]
pub struct Shell {
    anchor: Mutex<Option<PanelAnchor>>,
    creation: crate::creation_queue::CreationQueue<WindowRequest>,
    window_ready: Mutex<crate::shell_policy::WindowReadyGate>,
    activation: Mutex<std::collections::HashMap<String, Activation>>,
    #[cfg(target_os = "macos")]
    idle_exit: Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
}

#[tauri::command]
pub async fn shell_titlebar_center(window: tauri::WebviewWindow) -> Result<Option<f64>, String> {
    #[cfg(target_os = "macos")]
    {
        if window.label() != "main" {
            return Ok(None);
        }
        let (send, receive) = tokio::sync::oneshot::channel();
        window
            .with_webview(move |webview| {
                // SAFETY: with_webview runs on AppKit's main thread and lends the
                // live WKWebView, which inherits NSView, for this callback only.
                let view = unsafe { &*webview.inner().cast::<objc2_app_kit::NSView>() };
                let center = view
                    .window()
                    .and_then(|native| crate::main_window_macos::traffic_light_center(&native, view));
                let _ = send.send(center);
            })
            .map_err(|error| error.to_string())?;
        receive.await.map_err(|error| error.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        Ok(None)
    }
}

enum WindowRequest {
    Normal(
        View,
        Activation,
        Option<tokio::sync::oneshot::Sender<Result<(), String>>>,
    ),
    Panel(PanelAnchor),
    Viewer(String),
}

fn enqueue(app: &AppHandle, request: WindowRequest) {
    if !app.state::<Shell>().creation.submit(request) {
        return;
    }
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        handle.state::<Shell>().creation.drain(|mut request| {
            let (label, reply) = match &mut request {
                WindowRequest::Normal(view, _, reply) => (view.label().to_owned(), reply.take()),
                WindowRequest::Panel(_) => (View::Panel.label().to_owned(), None),
                WindowRequest::Viewer(label) => (label.clone(), None),
            };
            #[cfg(windows)]
            let result = execute_request(&handle, request);
            #[cfg(target_os = "macos")]
            let result = {
                let request_handle = handle.clone();
                on_ui(&handle, move || execute_request(&request_handle, request))
            };
            let result = result.map_err(|error| error.to_string());
            if let Err(error) = &result {
                tracing::error!(view = label, %error, "could not open product window");
                crate::viewer::remove(&handle, &label);
            }
            if let Some(reply) = reply {
                let _ = reply.send(result);
            }
        });
    });
}

fn execute_request(app: &AppHandle, request: WindowRequest) -> tauri::Result<()> {
    match request {
        WindowRequest::Normal(view, activation, _) => {
            app.state::<Shell>()
                .activation
                .lock()
                .unwrap()
                .insert(view.label().into(), activation);
            on_ui(app, {
                let app = app.clone();
                move || {
                    if activation == Activation::User {
                        close_panel_on_main(&app);
                    }
                    Ok(())
                }
            })?;
            let result = create_normal(app, view);
            if result.is_err() {
                let app = app.clone();
                let _ = on_ui(&app.clone(), move || {
                    sync_activation(&app);
                    Ok(())
                });
            }
            result
        }
        WindowRequest::Panel(anchor) => create_or_close_panel(app, anchor),
        WindowRequest::Viewer(label) => create_viewer(app, &label),
    }
}

/// UI callbacks must only enqueue. WebView2's native creation pump can reenter
/// IPC/tray/window callbacks while Wry owns its WebContext mutex. One worker
/// drains all normal and panel requests, with no gate held across construction.
/// AppKit constructors are dispatched to its main thread by that worker; the
/// reentrant UI thread never waits for the worker or starts another constructor.
pub fn open_normal(app: &AppHandle, view: View) {
    debug_assert!(view.normal());
    open_with_activation(app, view, OpenTrigger::Launch.activation());
}

pub fn open_with_activation(app: &AppHandle, view: View, activation: Activation) {
    enqueue(app, WindowRequest::Normal(view, activation, None));
}

pub(crate) fn open_viewer(app: &AppHandle, label: String) {
    enqueue(app, WindowRequest::Viewer(label));
}

#[tauri::command]
pub async fn shell_open(app: AppHandle, view: View) -> Result<(), String> {
    if !view.normal() {
        // Only a status-item/tray click supplies a trustworthy monitor anchor.
        return Ok(());
    }
    let (send, receive) = tokio::sync::oneshot::channel();
    enqueue(
        &app,
        WindowRequest::Normal(view, OpenTrigger::WindowAction.activation(), Some(send)),
    );
    receive.await.map_err(|error| {
        tracing::error!(view = view.label(), %error, "window creation worker ended without a result");
        error.to_string()
    })?
}

#[tauri::command]
pub fn shell_close(app: AppHandle, window: tauri::WebviewWindow) {
    let label = window.label().to_owned();
    crate::app::on_main(&app, move |app| {
        if label == "panel" {
            close_panel_on_main(app);
        } else if let Some(window) = app.get_webview_window(&label) {
            let _ = window.destroy();
        }
    });
}

#[tauri::command]
pub fn shell_resize_panel(app: AppHandle, window: tauri::WebviewWindow, width: f64, height: f64) {
    if window.label() != "panel" || !(240.0..=800.0).contains(&width) || !(100.0..=1000.0).contains(&height) {
        return;
    }
    crate::app::on_main(&app, move |app| {
        let Some(anchor) = *app.state::<Shell>().anchor.lock().unwrap() else {
            return;
        };
        let Some(rect) = panel_bounds(anchor, width, height) else {
            return;
        };
        #[cfg(target_os = "macos")]
        crate::panel_macos::resize(&window, rect);
        #[cfg(windows)]
        if let Some(panel) = app.get_webview_window("panel") {
            let _ = panel.set_size(tauri::PhysicalSize::new(rect.width, rect.height));
            let _ = panel.set_position(tauri::PhysicalPosition::new(rect.x, rect.y));
        }
    });
}

#[tauri::command]
pub fn shell_show_panel(app: AppHandle, window: tauri::WebviewWindow) {
    if window.label() != "panel" {
        return;
    }
    #[cfg(target_os = "macos")]
    crate::app::on_main(&app, move |_| crate::panel_macos::show(&window));
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

pub fn toggle_panel(app: &AppHandle, anchor: PanelAnchor) {
    enqueue(app, WindowRequest::Panel(anchor));
}

fn create_or_close_panel(app: &AppHandle, anchor: PanelAnchor) -> tauri::Result<()> {
    if app.get_webview_window("panel").is_some() {
        return on_ui(app, {
            let app = app.clone();
            move || {
                close_panel_on_main(&app);
                Ok(())
            }
        });
    }
    let Some(rect) = panel_bounds(anchor, PANEL_WIDTH, PANEL_HEIGHT) else {
        return Ok(());
    };
    *app.state::<Shell>().anchor.lock().unwrap() = Some(anchor);
    let builder = builder(app, View::Panel)
        .inner_size(PANEL_WIDTH, PANEL_HEIGHT)
        .decorations(false)
        .resizable(false)
        .skip_taskbar(true)
        .visible(false)
        .focused(false);
    #[cfg(windows)]
    let builder = builder.always_on_top(true);
    // Tauri/Wry clears both native and WebView backings. The macOS panel paints
    // while invisible and is destroyed on close, so no hidden view keeps running.
    #[cfg(target_os = "macos")]
    let builder = builder
        .transparent(true)
        .background_color(tauri::window::Color(0, 0, 0, 0))
        .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
        .shadow(false);
    let result = builder.build().and_then(|window| {
        let handle = app.clone();
        on_ui(app, move || {
            #[cfg(target_os = "macos")]
            {
                let _ = window;
                crate::panel_macos::prepare(&handle, rect, anchor)
            }
            #[cfg(windows)]
            {
                let _ = handle;
                crate::cursor_dispatch_windows::prepare(&window)?;
                crate::redraw_windows::prepare(&window)?;
                window.set_position(tauri::PhysicalPosition::new(rect.x, rect.y))?;
                window.set_size(tauri::PhysicalSize::new(rect.width, rect.height))?;
                show_windows(&window, OpenTrigger::Tray.activation())
            }
        })
    });
    if result.is_err() {
        let handle = app.clone();
        let _ = on_ui(app, move || {
            close_panel_on_main(&handle);
            Ok(())
        });
    }
    result
}

pub fn close_panel(app: &AppHandle) {
    crate::app::on_main(app, close_panel_on_main);
}

fn close_panel_on_main(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    crate::panel_macos::close();
    if let Some(panel) = app.get_webview_window("panel") {
        let _ = panel.destroy();
    }
    *app.state::<Shell>().anchor.lock().unwrap() = None;
    crate::live_views::closed(app, "panel");
}

fn builder(app: &AppHandle, view: View) -> WebviewWindowBuilder<'_, tauri::Wry, AppHandle> {
    // App URLs preserve the query in both devUrl and the embedded asset protocol.
    let path = format!("index.html?view={}", view.label());
    let builder = WebviewWindowBuilder::new(app, view.label(), WebviewUrl::App(path.into()))
        .title("Meldow Test")
        .initialization_script(crate::app::ERROR_REPORTER)
        .initialization_script(crate::system_locale::initialization_script());
    #[cfg(windows)]
    let builder = builder.data_directory(oink_foundation::paths::data_dir().join("WebView2"));
    builder
}

pub(crate) fn viewer_title(window: &str, source: &str) -> String {
    const SUFFIX: &str = " — Meldow";
    // Identifying the source comes first when several displays are open.
    let title = if source.trim().is_empty() {
        window.to_owned()
    } else if window.trim().is_empty() || window == source {
        source.to_owned()
    } else {
        format!("{source} · {window}")
    };
    let mut title: String = title.chars().take(160 - SUFFIX.chars().count()).collect();
    title.push_str(SUFFIX);
    title
}

pub(crate) fn extended_display_title(source: &str, language: oink_agent::config::UiLanguage) -> String {
    let language = match language {
        oink_agent::config::UiLanguage::Auto => crate::system_locale::auto_language(),
        chosen => chosen,
    };
    viewer_title(&oink_agent::native_controls::extended_display(source, language), "")
}

/// The frame of an extended display's viewer: in the middle of its monitor, and
/// no larger than the work area there.
pub(crate) fn centered(size: (f64, f64), work: WindowRect) -> WindowRect {
    let (width, height) = (size.0.min(work.width), size.1.min(work.height));
    WindowRect {
        x: work.x + ((work.width - width) * 0.5).floor(),
        y: work.y + ((work.height - height) * 0.5).floor(),
        width,
        height,
    }
}

/// Puts an extended display's viewer on the monitor with these bounds.
#[cfg(windows)]
pub(crate) fn place_display(window: &tauri::WebviewWindow, area: WindowRect) -> tauri::Result<()> {
    let center = (area.x + area.width * 0.5, area.y + area.height * 0.5);
    let Some(monitor) = window.monitor_from_point(center.0, center.1)? else {
        return Ok(());
    };
    let work = monitor.work_area();
    let (client, outer) = (window.inner_size()?, window.outer_size()?);
    let relative = monitor.scale_factor() / window.scale_factor()?;
    let there = |pixels: u32| f64::from(pixels) * relative;
    let frame = centered(
        (there(outer.width), there(outer.height)),
        WindowRect {
            x: work.position.x.into(),
            y: work.position.y.into(),
            width: work.size.width.into(),
            height: work.size.height.into(),
        },
    );
    // Windows changes the size on the way to another scale.
    window.set_position(tauri::PhysicalPosition::new(frame.x, frame.y))?;
    window.set_size(tauri::PhysicalSize::new(
        frame.width - there(outer.width.saturating_sub(client.width)),
        frame.height - there(outer.height.saturating_sub(client.height)),
    ))
}

/// Size an application viewer in physical pixels, including its toolbar but
/// excluding the OS frame. Leave the title bars accessible when opening
/// several large windows together. The desktop position is local to Windows.
#[cfg(any(windows, test))]
pub(crate) fn app_placement(
    slot: usize,
    picture: (u32, u32),
    work: (u32, u32),
    frame: (u32, u32),
    scale: f64,
) -> ((u32, u32), (u32, u32)) {
    let pixels = |css: f64| (css * scale).round() as u32;
    let bar = pixels(44.);
    let room = (work.0.saturating_sub(frame.0), work.1.saturating_sub(frame.1));
    // If the original pixels fit, reduce the offset before shrinking the image.
    let fits = picture.0 <= room.0 && picture.1 <= room.1.saturating_sub(bar);
    let step = |available: u32, original: u32, minimum: u32| {
        let reserve = if fits { original.max(minimum) } else { minimum };
        pixels(28.).min(available.saturating_sub(reserve) / 3)
    };
    let dx = step(room.0, picture.0, pixels(320.));
    let dy = step(room.1, picture.1 + bar, pixels(240.));
    let width = room.0 - 3 * dx;
    let height = room.1 - 3 * dy;
    let fit = (f64::from(width) / f64::from(picture.0.max(1)))
        .min(f64::from(height.saturating_sub(bar)) / f64::from(picture.1.max(1)))
        .min(1.);
    let client = (
        ((f64::from(picture.0) * fit).round() as u32)
            .max(pixels(320.))
            .min(width),
        ((f64::from(picture.1) * fit).round() as u32 + bar)
            .max(pixels(240.))
            .min(height),
    );
    let column = (slot % 4) as u32;
    let row = ((slot % 4 + slot / 4) % 4) as u32;
    (
        client,
        ((width - client.0) / 2 + dx * column, (height - client.1) / 2 + dy * row),
    )
}

/// How large the picture opens for a window from another computer to keep its
/// size: that computer fits the window to the picture, at the density it
/// chooses for this monitor. The first pictures may have another density.
#[cfg(any(windows, test))]
pub(crate) fn app_picture(source: WindowRect, monitor: (u32, u32), scale: f64) -> (u32, u32) {
    let viewer = ViewerSize {
        width: monitor.0,
        height: monitor.1,
        scale,
        refresh_hz: 0,
    };
    let density = f64::from(viewer.display_mode(true).density);
    (
        (source.width * density).round() as u32,
        (source.height * density).round() as u32,
    )
}

#[cfg(windows)]
fn place_app_window(window: &tauri::WebviewWindow, slot: usize, source: WindowRect) -> tauri::Result<()> {
    let monitor = window
        .cursor_position()
        .ok()
        .and_then(|point| window.monitor_from_point(point.x, point.y).ok().flatten())
        .or_else(|| window.current_monitor().ok().flatten());
    let Some(monitor) = monitor else { return Ok(()) };
    let work = monitor.work_area();
    let client = window.inner_size()?;
    let outer = window.outer_size()?;
    let scale = monitor.scale_factor();
    let relative = scale / window.scale_factor()?;
    let border = |out: u32, inside: u32| (f64::from(out.saturating_sub(inside)) * relative).round() as u32;
    let (size, offset) = app_placement(
        slot,
        app_picture(source, (monitor.size().width, monitor.size().height), scale),
        (work.size.width, work.size.height),
        (border(outer.width, client.width), border(outer.height, client.height)),
        scale,
    );
    if size.0 > 0 && size.1 > 0 {
        window.set_position(tauri::PhysicalPosition::new(
            work.position.x.saturating_add_unsigned(offset.0),
            work.position.y.saturating_add_unsigned(offset.1),
        ))?;
        window.set_size(tauri::PhysicalSize::new(size.0, size.1))?;
    }
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IconWindow {
    id: u32,
    pid: i32,
}

#[derive(serde::Serialize)]
pub(crate) struct WindowIcon {
    id: u32,
    pid: i32,
    png_base64: String,
}

fn picker_icons(windows: Vec<IconWindow>, read: impl Fn(u32, i32) -> Option<String>) -> Vec<WindowIcon> {
    if windows.len() > 8 {
        return vec![];
    }
    windows
        .into_iter()
        .filter(|w| w.id != 0 && w.id != u32::MAX && w.pid > 0)
        .filter_map(|IconWindow { id, pid }| {
            Some(WindowIcon {
                id,
                pid,
                png_base64: read(id, pid)?,
            })
        })
        .collect()
}

#[tauri::command]
pub(crate) async fn independent_window_icons(
    window: tauri::WebviewWindow,
    windows: Vec<IconWindow>,
) -> Vec<WindowIcon> {
    if window.label() != "main" || !option_env!("OINK_RELEASE_VERSION").is_some_and(|v| v.ends_with("-test")) {
        return vec![];
    }
    tauri::async_runtime::spawn_blocking(move || {
        picker_icons(windows, |id, pid| {
            oink_video::capture::application_icon_png(id, pid, 64)
        })
    })
    .await
    .unwrap_or_default()
}

#[test]
fn application_icons_only_resolve_valid_local_batches_and_skip_lost_windows() {
    let w = |id| IconWindow { id, pid: 7 };
    assert!(picker_icons((1..=9).map(w).collect(), |_, _| panic!()).is_empty());
    let result = picker_icons(vec![w(0), w(1), w(2), w(u32::MAX)], |id, pid| {
        assert_eq!(pid, 7);
        assert!((1..=2).contains(&id));
        (id == 2).then(|| "png".to_string())
    });
    assert_eq!(result.len(), 1);
    assert_eq!((result[0].id, result[0].pid), (2, 7));
}

fn create_viewer(app: &AppHandle, label: &str) -> tauri::Result<()> {
    if app.get_webview_window(label).is_some() {
        return Ok(());
    }
    let generation = app.state::<Shell>().window_ready.lock().unwrap().begin_creation(label);
    let Some(session) = crate::viewer::preparing(app, label, generation) else {
        return Ok(());
    };
    // The backend starts a process for a viewer in the background unless the
    // person asked for that display on this computer, or dragged the window here.
    let own_process = crate::viewer::own_process(app);
    let activation = if own_process && !std::env::args().any(|arg| arg == "--background") {
        Activation::User
    } else {
        Activation::Background
    };
    app.state::<Shell>()
        .activation
        .lock()
        .unwrap()
        .insert(label.to_owned(), activation);
    #[cfg(target_os = "macos")]
    {
        crate::app_icon::dock(app, true);
        app.set_activation_policy(tauri::ActivationPolicy::Regular)?;
    }
    let title = if session.display {
        extended_display_title(&session.source_window.app_name, oink_agent::config::UiLanguage::Auto)
    } else {
        viewer_title(&session.source_window.title, &session.source_window.app_name)
    };
    let width = (session.geometry.width as f64).clamp(480.0, 1280.0);
    let height =
        (width * session.geometry.height as f64 / session.geometry.width.max(1) as f64 + 44.0).clamp(320.0, 900.0);
    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App("index.html?view=viewer".into()))
        .title(title)
        .inner_size(width, height)
        .min_inner_size(320.0, 240.0)
        // A narrow screen, such as an upright one, is smaller than the picture.
        .prevent_overflow()
        .visible(false)
        .focused(false)
        .decorations(true)
        // Two processes must not share one store on disk.
        .incognito(own_process)
        .initialization_script(crate::app::ERROR_REPORTER)
        .initialization_script(crate::system_locale::initialization_script())
        .initialization_script(format!(
            "Object.defineProperty(window, '__OINK_WINDOW_GENERATION__', {{value: {generation}}});"
        ));
    let slot = crate::viewer::placement_index(app, label);
    let builder = if slot.is_some() {
        builder.background_color(tauri::window::Color(32, 33, 37, 255))
    } else {
        builder
    };
    // Tauri's default visible title bar extends the backing view underneath
    // the title. WebKit subtracts that area but the native video cannot.
    #[cfg(target_os = "macos")]
    let builder = builder.title_bar_style(tauri::TitleBarStyle::Transparent);
    #[cfg(windows)]
    let builder = builder
        .center()
        .data_directory(oink_foundation::paths::data_dir().join("WebView2"));
    // The person waits for this one under their pointer. It is shown there as
    // soon as it exists, before its page is ready.
    crate::viewer::held::follow(app, label, &session);
    #[cfg(windows)]
    let builder = if session.dragged() {
        builder.window_classname(crate::viewer::held::window_class(label))
    } else {
        builder
    };
    let window = builder.build()?;
    if let Some(slot) = slot {
        #[cfg(target_os = "macos")]
        crate::viewer::macos::prepare_application(&window, slot, session.geometry.rect);
        #[cfg(windows)]
        if !session.dragged()
            && let Err(error) = place_app_window(&window, slot, session.geometry.rect)
        {
            tracing::warn!(%error, "could not position application window on the selected monitor");
        }
    }
    if slot.is_none() {
        let area = session.show_in.map(|wish| wish.area);
        #[cfg(target_os = "macos")]
        crate::viewer::macos::prepare_display(&window, area);
        #[cfg(windows)]
        if let Some(area) = area
            && let Err(error) = place_display(&window, area)
        {
            tracing::warn!(%error, "could not open the extended display on its monitor");
        }
    }
    #[cfg(windows)]
    return finish_normal_windows(app, window, true, false);
    #[cfg(target_os = "macos")]
    {
        let reveal = app.state::<Shell>().window_ready.lock().unwrap().created(label);
        if reveal {
            show_normal(app, &window)?;
        }
        Ok(())
    }
}

#[tauri::command]
pub fn shell_ready(app: AppHandle, window: tauri::WebviewWindow, generation: u32) {
    if !View::from_label(window.label()).is_some_and(View::normal) && !crate::viewer::registered(&app, window.label()) {
        return;
    }
    crate::app::on_main(&app, move |app| {
        let ready = {
            let shell = app.state::<Shell>();
            let mut gate = shell.window_ready.lock().unwrap();
            gate.ready(window.label(), generation)
        };
        if ready && let Err(error) = show_normal(app, &window) {
            tracing::error!(view = window.label(), %error, "could not reveal ready product window");
        }
    });
}

fn create_normal(app: &AppHandle, view: View) -> tauri::Result<()> {
    debug_assert!(view.normal());
    #[cfg(target_os = "macos")]
    {
        crate::app_icon::dock(app, true);
        app.set_activation_policy(tauri::ActivationPolicy::Regular)?;
        crate::app_icon::dock(app, true);
    }
    let label = view.label();
    let created = app.get_webview_window(label).is_none();
    if created {
        tracing::info!(view = label, "creating product window");
        let (width, height) = match view {
            View::Main => (1040.0, 680.0),
            View::About => (360.0, 500.0),
            View::Quit => (480.0, 320.0),
            View::Panel => unreachable!(),
        };
        // The transparent gutter contains only the web silhouette's shadow.
        // Keep the actual product content at its original size/minimum.
        let gutter = if view == View::Main { 24.0 } else { 0.0 };
        let builder = builder(app, view)
            .inner_size(width + gutter * 2.0, height + gutter * 2.0)
            .center()
            .visible(false)
            .focused(false);
        let builder = if view == View::Main {
            builder
                .min_inner_size(820.0 + gutter * 2.0, 560.0 + gutter * 2.0)
                .visible(false)
                // Tauri/Wry clears both the native backing and WebView backing
                // (including WKWebView drawsBackground/underPageBackgroundColor).
                // Disabling the system shadow avoids a rounded rectangle behind
                // the CSS superellipse. About keeps its ordinary native frame.
                .transparent(true)
                .background_color(tauri::window::Color(0, 0, 0, 0))
                .shadow(false)
        } else {
            builder
                .resizable(false)
                .maximizable(false)
                .minimizable(view != View::About)
        };
        #[cfg(target_os = "macos")]
        let builder = builder
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true)
            // Keep the prototype's inset. The web toolbar aligns to the actual
            // native control bounds via shell_titlebar_center: this inset alone
            // produces different visible centres on macOS 14 and 26.
            .traffic_light_position(tauri::LogicalPosition::new(18.0 + gutter, 24.0 + gutter));
        #[cfg(windows)]
        let builder = builder.decorations(view == View::About).shadow(view != View::Main);
        #[cfg(windows)]
        let builder = if view == View::Main {
            // Our receiver follows late/reparented browser HWNDs. Wry 0.57's
            // one-shot registration races those windows on Windows 11.
            builder.disable_drag_drop_handler()
        } else {
            builder
        };
        let generation = app.state::<Shell>().window_ready.lock().unwrap().begin_creation(label);
        let builder = builder.initialization_script(format!(
            "Object.defineProperty(window, '__OINK_WINDOW_GENERATION__', {{value: {generation}}});"
        ));
        let window = match builder.build() {
            Ok(window) => window,
            Err(error) => {
                app.state::<Shell>().window_ready.lock().unwrap().forget(label);
                return Err(error);
            }
        };
        #[cfg(windows)]
        if view == View::Main {
            crate::local_drop_windows::attach(&window)?;
        }
        #[cfg(target_os = "macos")]
        if view == View::Main {
            crate::main_window_macos::prepare(&window)?;
            crate::local_drop::attach(&window)?;
        }
        // Keep the native window ordered out until React commits its initial
        // DOM/theme and fonts. No alpha-zero orderFront or WebKit rAF wait:
        // invisible/occluded WKWebViews can stop frames even with background
        // throttling disabled (observed on macOS 26). The DOM-ready IPC runs
        // without a frame; showing/activating then permits the first paint.
    }
    if let Some(window) = app.get_webview_window(label) {
        tracing::info!(view = label, "product window prepared");
        #[cfg(windows)]
        return finish_normal_windows(app, window, created, created && view == View::Main);
        #[cfg(target_os = "macos")]
        {
            let reveal = {
                let shell = app.state::<Shell>();
                let mut gate = shell.window_ready.lock().unwrap();
                if created {
                    gate.created(label)
                } else {
                    gate.can_show(label)
                }
            };
            if reveal {
                show_normal(app, &window)?;
            }
        }
    }
    Ok(())
}

/// The worker may wait for native UI work, but UI callbacks never wait for the
/// creation queue. The one-slot channel also supports an inline main-thread call.
fn on_ui(app: &AppHandle, f: impl FnOnce() -> tauri::Result<()> + Send + 'static) -> tauri::Result<()> {
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    app.run_on_main_thread(move || {
        let _ = send.send(f());
    })?;
    receive.recv().map_err(|_| tauri::Error::FailedToReceiveMessage)?
}

#[cfg(windows)]
fn finish_normal_windows(
    app: &AppHandle,
    window: tauri::WebviewWindow,
    created: bool,
    prepare_main: bool,
) -> tauri::Result<()> {
    let handle = app.clone();
    on_ui(app, move || {
        crate::cursor_dispatch_windows::prepare(&window)?;
        crate::redraw_windows::prepare(&window)?;
        if created {
            crate::viewer::own_button(&handle, &window);
        }
        // Win32 child creation and subclassing require the owning UI thread.
        if prepare_main {
            crate::main_window_windows::prepare(&window)?;
        }
        let reveal = {
            let shell = handle.state::<Shell>();
            let mut gate = shell.window_ready.lock().unwrap();
            if created {
                gate.created(window.label())
            } else {
                gate.can_show(window.label())
            }
        };
        if reveal {
            show_normal(&handle, &window)?;
        }
        Ok(())
    })
}

fn show_normal(_app: &AppHandle, window: &tauri::WebviewWindow) -> tauri::Result<()> {
    // First, because a viewer that hung on the pointer may have the focus already.
    #[cfg(windows)]
    crate::app_icon::prepare_window(_app, window);
    // Startup, retained ShowWindow and LaunchServices Reopen can request the
    // same view. Restore only when needed; an already focused window needs no
    // further activation (and no second initial reveal).
    if window.is_visible()? && window.is_focused()? {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if crate::viewer::macos::reveal_application(_app, window) {
        // For the same reason as below.
        crate::app_icon::dock(_app, true);
        return Ok(());
    }
    #[cfg(not(windows))]
    window.unminimize()?;
    #[cfg(target_os = "macos")]
    {
        // SAFETY: the requesting NSWindow is live on AppKit's main thread.
        let native = unsafe { &*window.ns_window()?.cast::<objc2_app_kit::NSWindow>() };
        native.setIgnoresMouseEvents(false);
        native.setAlphaValue(1.0);
    }
    let activation = _app
        .state::<Shell>()
        .activation
        .lock()
        .unwrap()
        .get(window.label())
        .copied()
        .unwrap_or(Activation::Background);
    #[cfg(windows)]
    show_windows(window, activation)?;
    #[cfg(not(windows))]
    window.show()?;
    #[cfg(target_os = "macos")]
    {
        if crate::viewer::registered(_app, window.label()) {
            // The Dock can miss an icon that is set before it knows the application,
            // and this window may never get the focus that sets it again.
            crate::app_icon::dock(_app, true);
            // Remote sharing creates a visible receiver without stealing focus
            // from the user's current local application.
            if activation == Activation::Background {
                return Ok(());
            }
        }
        // AppKit activation and all native preparation stay on its main thread.
        let mtm = objc2::MainThreadMarker::new().expect("normal window on main thread");
        objc2_app_kit::NSApplication::sharedApplication(mtm).activate();
    }
    #[cfg(not(windows))]
    focus_window(window)?;
    tracing::info!(view = window.label(), "ready product window shown");
    crate::live_views::refresh(_app);
    Ok(())
}

#[cfg(windows)]
fn show_windows(window: &tauri::WebviewWindow, activation: Activation) -> tauri::Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, ShowWindow};
    let hwnd = windows::Win32::Foundation::HWND(window.hwnd()?.0);
    // Tao show/unminimize may activate before our policy runs. Reveal/restore
    // without activation first, then use only SetForegroundWindow for explicit
    // user actions. Never use Tao's Alt-injection fallback or AttachThreadInput.
    // Windows 10/11 documented API; interactive verification is still pending.
    // SAFETY: the live product HWND belongs to this UI thread.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    if activation == Activation::User {
        focus_window(window)?;
    }
    Ok(())
}

pub(crate) fn focus_window(window: &tauri::WebviewWindow) -> tauri::Result<()> {
    #[cfg(windows)]
    {
        // Tao's set_focus falls back to injecting Alt down/up when Windows
        // refuses foreground activation. Input sharing can forward those keys
        // to another device. Respect the foreground policy without synthesizing
        // input; a visible window remains available from the taskbar if denied.
        let hwnd = windows::Win32::Foundation::HWND(window.hwnd()?.0);
        // SAFETY: this is the live product HWND on its owning UI thread.
        unsafe {
            if !windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd).as_bool() {
                tracing::warn!(view = window.label(), "Windows declined foreground activation");
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    window.set_focus()
}

pub fn sync_activation(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    {
        // A viewer also counts while its window is still being made.
        let normal = crate::viewer::busy(app)
            || app.webview_windows().keys().any(|label| {
                View::from_label(label).is_some_and(View::normal) || crate::viewer::registered(app, label)
            });
        let policy = if normal {
            tauri::ActivationPolicy::Regular
        } else {
            tauri::ActivationPolicy::Accessory
        };
        if normal {
            crate::app_icon::dock(app, true);
        }
        if let Err(error) = app.set_activation_policy(policy) {
            tracing::error!(%error, "activation policy failed");
        }
        let shell = app.state::<Shell>();
        let mut timer = shell.idle_exit.lock().unwrap();
        if let Some(timer) = timer.take() {
            timer.abort();
        }
        if app.webview_windows().is_empty() {
            let app = app.clone();
            *timer = Some(tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                crate::app::on_main(&app, |app| {
                    if app.webview_windows().is_empty() {
                        app.exit(0);
                    }
                });
            }));
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

pub fn shutdown(app: &AppHandle) {
    crate::viewer::shutdown(app);
    app.state::<crate::app::Backend>().control.lock().unwrap().take();
    close_panel_on_main(app);
    if let Some(remote) = &app.state::<crate::app::Backend>().remote {
        remote.stop_following();
    }
    crate::app::shutdown_capture(app);
}

#[cfg(windows)]
pub fn panel_lost_focus(app: &AppHandle) {
    use windows::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
    let mut point = POINT::default();
    // SAFETY: GetCursorPos writes one POINT and never changes pointer position.
    let at_status = unsafe { GetCursorPos(&mut point) }.is_ok()
        && app.state::<Shell>().anchor.lock().unwrap().is_some_and(|a| {
            point.x as f64 >= a.rect.x
                && (point.x as f64) < a.rect.x + a.rect.width
                && point.y as f64 >= a.rect.y
                && (point.y as f64) < a.rect.y + a.rect.height
        });
    if !at_status {
        close_panel(app);
    }
}

pub fn panel_visible(app: &AppHandle) -> bool {
    app.state::<Shell>().anchor.lock().unwrap().is_some() && app.get_webview_window("panel").is_some()
}

pub fn window_destroyed(app: &AppHandle, label: &str) {
    app.state::<Shell>().window_ready.lock().unwrap().forget(label);
    #[cfg(target_os = "macos")]
    if label == "main" {
        crate::main_window_macos::closed();
    }
    if label == "panel" {
        #[cfg(target_os = "macos")]
        crate::panel_macos::close();
        *app.state::<Shell>().anchor.lock().unwrap() = None;
    }
    sync_activation(app);
}

#[test]
fn viewer_titles_keep_source_and_product_for_long_window_names() {
    let title = viewer_title(&"文".repeat(200), "工作室 Mac");
    assert_eq!(title.chars().count(), 160);
    assert!(title.starts_with("工作室 Mac · "));
    assert!(title.ends_with(" — Meldow"));
}

#[test]
fn extended_display_titles_use_the_viewing_devices_language() {
    use oink_agent::config::UiLanguage;
    for (language, label) in [
        (UiLanguage::English, "Extended display"),
        (UiLanguage::SimplifiedChinese, "扩展屏"),
    ] {
        for source in ["工作室 Mac", "Office PC"] {
            assert_eq!(
                extended_display_title(source, language),
                format!("{source} · {label} — Meldow")
            );
        }
        assert_eq!(extended_display_title("  ", language), format!("{label} — Meldow"));
    }
    assert_eq!(
        extended_display_title("Studio", UiLanguage::Auto),
        extended_display_title("Studio", crate::system_locale::auto_language())
    );
}

#[test]
fn application_windows_preserve_pixels_and_cascade_in_the_work_area() {
    let position = |slot, picture| app_placement(slot, picture, (2560, 1392), (24, 58), 1.5);
    let offsets: std::collections::HashSet<_> = (0..oink_foundation::window_share::MAX_INDEPENDENT_WINDOWS)
        .map(|i| position(i, (1280, 720)).1)
        .collect();
    assert_eq!(offsets.len(), oink_foundation::window_share::MAX_INDEPENDENT_WINDOWS);
    let (size, initial) = position(0, (1280, 720));
    assert_eq!(size, (1280, 720 + 66));
    assert_eq!(app_placement(3, (1280, 720), (1440, 865), (16, 39), 1.0).0, (1280, 764));
    let (next_size, next) = position(1, (1280, 720));
    assert_eq!(next_size, size);
    assert_eq!(next, (initial.0 + 42, initial.1 + 42));
    for slot in 0..4 {
        let ((w, h), (x, y)) = position(slot, (3840, 2160));
        assert!(x + w + 24 <= 2560 && y + h + 58 <= 1392);
        assert!((f64::from(w) / f64::from(h - 66) - 16. / 9.).abs() < 0.002);
    }
    assert_eq!(app_placement(3, (3840, 2160), (480, 360), (12, 38), 2.).0, (468, 322));
}

#[test]
fn an_extended_display_opens_in_the_middle_of_its_monitor_and_ends_at_the_edges() {
    let work = |x, y, width, height| WindowRect { x, y, width, height };
    assert_eq!(
        centered((1280., 796.), work(-450., -1055., 1920., 1055.)),
        work(-130., -926., 1280., 796.)
    );
    // A tall picture and its title bar are more than a laptop's screen has.
    assert_eq!(
        centered((1280., 875.), work(0., 33., 1470., 843.)),
        work(95., 33., 1280., 843.)
    );
}

#[test]
fn a_window_from_another_computer_opens_as_large_as_it_is_there() {
    let source = WindowRect {
        x: 40.,
        y: 60.,
        width: 1200.,
        height: 800.,
    };
    let picture = |monitor, scale| app_picture(source, monitor, scale);
    assert_eq!(picture((3840, 2160), 1.25), (1200, 800));
    // For a larger scale the other computer sends two pixels for each point.
    assert_eq!(picture((3840, 2160), 1.5), (2400, 1600));
    let opened = app_placement(0, picture((3840, 2160), 1.5), (3840, 2088), (22, 56), 1.5).0;
    assert_eq!(opened, (2400, 1600 + 66));
}

#[test]
fn application_titles_omit_empty_and_repeated_names() {
    assert_eq!(viewer_title("", "TextEdit"), "TextEdit — Meldow");
    assert_eq!(viewer_title("Notes", "Notes"), "Notes — Meldow");
}

#[cfg(all(test, windows))]
#[path = "shell_desktop_tests.rs"]
mod desktop_tests;
