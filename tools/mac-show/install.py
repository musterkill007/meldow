"""Throwaway: put the stand-in for a Windows computer into the tests of this disposable checkout."""
from pathlib import Path
import shutil
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
AGENT = ROOT / "crates/oink-agent/src"
VIDEO = ROOT / "crates/oink-video/src/sender"
# Another system only checks whether the trial compiles.
CHECK = "--check" in sys.argv


def swap(path, old, new):
    text = path.read_text(encoding="utf-8")
    if text.count(old) != 1:
        raise SystemExit(f"hook in {path.name}: {old!r} {text.count(old)}")
    path.write_text(text.replace(old, new), encoding="utf-8")


swap(AGENT / "two_nodes_tests.rs", "mod audio;\nmod computer_use;\n",
     "mod audio;\nmod computer_use;\n" + ("" if CHECK else "#[cfg(target_os = \"macos\")]\n") + "pub(crate) mod mac_show;\n")
system = "" if CHECK else ", target_os = \"macos\""
kept = "        delivered.retain(|(peer, action)| self.permits(*peer, action, false));\n"
swap(AGENT / "streams/window_share.rs", kept, kept + (
    f"        #[cfg(all(test, debug_assertions{system}))]\n"
    "        crate::two_nodes_tests::mac_show::take(&mut delivered);\n"))
# The address of this Mac in its network, as between two computers.
address = """std::env::var("TRIAL_MEDIA").ok().and_then(|ip| ip.parse::<std::net::IpAddr>().ok())
            .map_or(SocketAddr::from(([127, 0, 0, 1], 0)), |ip| SocketAddr::new(ip, 0))"""
swap(VIDEO / "native/app_windows.rs", "Self::open(SocketAddr::from(([127, 0, 0, 1], 0)), on_geometry, on_error)",
     f"Self::open({address}, on_geometry, on_error)")
swap(VIDEO / "native.rs", "let sender = Self::new(SocketAddr::from(([127, 0, 0, 1], 0)), on_geometry, on_error, cursor)",
     f"let sender = Self::new({address}, on_geometry, on_error, cursor)")
trial = (HERE / "trial.rs").read_text(encoding="utf-8")
if CHECK:
    start = trial.index("use objc2_core_graphics::{")
    end = trial.index("};\n", start) + 3
    shape = (HERE.parent / "mac-give/shape.rs").read_text(encoding="utf-8")
    trial = (trial[:start] + shape + trial[end:]).replace("use objc2_foundation::NSPoint;\n", "")
    trial = trial.replace("capture::activate_window(", "shape::activate_window(")
(AGENT / "two_nodes_tests/mac_show.rs").write_text(trial, encoding="utf-8")
(AGENT / "two_nodes_tests/mac_show").mkdir()
shutil.copyfile(HERE / "choice.rs", AGENT / "two_nodes_tests/mac_show/choice.rs")
for index in range(4):
    shutil.copyfile(ROOT / f"tools/independent-window-trial/receiver/card-{index}.h264", AGENT / f"two_nodes_tests/card-{index}.h264")

# For the log only: what AppKit answers for every viewer when it says something and between that, and when a
# picture is hidden or shown. None of it changes what the viewer does.
FUNCTIONS = """fn trial_state(window: &WebviewWindow) -> Option<(bool, bool, bool)> {
    let native = native_window(window)?;
    Some((native.isOnActiveSpace(), in_front(window), native.isKeyWindow()))
}

fn trial_notice(app: &AppHandle, name: &str, object: Option<&AnyObject>) {
    let object: Option<*mut std::ffi::c_void> = object.map(|o| std::ptr::from_ref(o).cast_mut().cast());
    let pid = std::process::id();
    for (label, window) in app.webview_windows() {
        let about = window.ns_window().ok() == object;
        let title = window.title().unwrap_or_default();
        let Some((space, front, key)) = trial_state(&window) else { continue };
        tracing::info!(pid, view = %label, %title, %name, about, space, front, key, "trial notice");
    }
}

fn trial_watch(app: &AppHandle) {
    static LAST: std::sync::Mutex<Vec<(String, (bool, bool, bool))>> = std::sync::Mutex::new(Vec::new());
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(40)).await;
            crate::app::on_main(&app, |app| {
                let mut now = Vec::new();
                for (label, window) in app.webview_windows() {
                    let Some(state) = trial_state(&window) else { continue };
                    now.push((label, state));
                }
                let mut last = LAST.lock().unwrap();
                for (label, state) in &now {
                    if !last.iter().any(|(of, before)| of == label && before == state) {
                        let (pid, (space, front, key)) = (std::process::id(), *state);
                        tracing::info!(pid, view = %label, space, front, key, "trial change");
                    }
                }
                *last = now;
            });
        }
    });
}

"""
if not CHECK:
    viewer = ROOT / "apps/oink/src-tauri/src"
    first = '    if name == "NSApplicationDidBecomeActiveNotification" {\n'
    swap(viewer / "viewer/macos.rs", first, "    trial_notice(app, name, object);\n" + first)
    center = "    let center = NSNotificationCenter::defaultCenter();\n"
    swap(viewer / "viewer/macos.rs", center, "    trial_watch(app);\n" + center)
    after = "// Leave an already visible toolbar alone as the pointer moves onto a\n"
    swap(viewer / "viewer/macos.rs", after, FUNCTIONS + after)
    swap(viewer / "native_viewer.rs", "        if self.shared.visible.swap(visible, Ordering::Relaxed) && !visible {\n",
         "        let before = self.shared.visible.swap(visible, Ordering::Relaxed);\n"
         "        if before != visible {\n"
         "            tracing::info!(pid = std::process::id(), view = %self.shared.label, visible, \"trial picture\");\n"
         "        }\n"
         "        if before && !visible {\n")
    swap(viewer / "native_viewer.rs", "            view = %shared.label,\n",
         "            pid = std::process::id(),\n            view = %shared.label,\n")
print("installed")
