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
for index in range(4):
    shutil.copyfile(ROOT / f"tools/independent-window-trial/receiver/card-{index}.h264", AGENT / f"two_nodes_tests/card-{index}.h264")
print("installed")
