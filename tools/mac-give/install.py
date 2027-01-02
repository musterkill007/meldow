"""Throwaway: put the trial into the tests of this disposable checkout."""
from pathlib import Path
import shutil
import sys

HERE = Path(__file__).resolve().parent
TESTS = HERE.parent.parent / "crates/oink-agent/src"
# Another system only checks whether the trial compiles.
CHECK = "--check" in sys.argv


def swap(text, old, new, count=1):
    if text.count(old) != count:
        raise SystemExit(f"hook {old!r} {text.count(old)}")
    return text.replace(old, new)


hook = "mod audio;\nmod computer_use;\n"
only = "" if CHECK else "#[cfg(target_os = \"macos\")]\n"
source = (TESTS / "two_nodes_tests.rs").read_text(encoding="utf-8")
(TESTS / "two_nodes_tests.rs").write_text(swap(source, hook, f"{hook}{only}mod mac_give;\n"), encoding="utf-8")
if CHECK:
    trial = (HERE / "trial.rs").read_text(encoding="utf-8")
    start = trial.index("use objc2_core_graphics::{")
    end = trial.index("};\n", start) + 3
    trial = swap(trial[:start] + (HERE / "shape.rs").read_text(encoding="utf-8") + trial[end:], "use objc2_foundation::NSPoint;\n", "")
    trial = trial.replace("capture::activate_window(", "shape::activate_window(")
    (TESTS / "two_nodes_tests/mac_give.rs").write_text(trial, encoding="utf-8")
    # The part of the product that only a Mac compiles, with the window functions of this system.
    share = (TESTS / "window_share.rs").read_text(encoding="utf-8")
    start = share.index("#[cfg(target_os = \"macos\")]\nmod places;\n")
    end = share.index("pub(crate) use places::settle;\n")
    (TESTS / "window_share.rs").write_text(share[:start] + "mod places;\n" + share[end:], encoding="utf-8")
    places = (TESTS / "window_share/places.rs").read_text(encoding="utf-8")
    places = swap(places, "capture::standing_windows()", "capture::windows()")
    (TESTS / "window_share/places.rs").write_text(swap(places, "capture::monitors()", "Vec::<WindowRect>::new()", 2), encoding="utf-8")
else:
    shutil.copyfile(HERE / "trial.rs", TESTS / "two_nodes_tests/mac_give.rs")
    capture = HERE.parent.parent / "crates/oink-video/native/capture.m"
    capture.write_text(capture.read_text(encoding="utf-8") + (HERE / "busy.m").read_text(encoding="utf-8"), encoding="utf-8")
print("installed")
