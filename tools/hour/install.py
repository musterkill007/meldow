"""Throwaway: put the first hour beside the saved trial of this system, which is installed already."""
from pathlib import Path
import shutil
import sys

HERE = Path(__file__).resolve().parent
AGENT = HERE.parent.parent / "crates/oink-agent/src"
TESTS = AGENT / "two_nodes_tests"
WHICH = sys.argv[1]
# Another system only checks whether the part of a Mac compiles.
CHECK = "--check" in sys.argv
SAVED, MINE = f"{WHICH}_give", f"{WHICH}_hour"


def swap(text, old, new):
    if text.count(old) != 1:
        raise SystemExit(f"hook {old!r} {text.count(old)}")
    return text.replace(old, new)


def change(path, old, new):
    path.write_text(swap(path.read_text(encoding="utf-8"), old, new), encoding="utf-8", newline="\n")


only = "" if CHECK else {"win": "#[cfg(windows)]\n", "mac": '#[cfg(target_os = "macos")]\n'}[WHICH]
hook = "mod audio;\nmod computer_use;\n"
change(AGENT / "two_nodes_tests.rs", hook, f"{hook}{only}mod {MINE};\n")

# The other computer of the trial is compiled for this system. Its router takes its own rules all the same.
driver = AGENT / "threads/input/driver.rs"
if "TRIAL_PLAYS" not in driver.read_text(encoding="utf-8"):
    made = '        let mut config = RouterConfig::new(boot, "", os);\n'
    change(driver, made, """        #[cfg(test)]
        let os = match std::env::var("TRIAL_PLAYS").as_deref() {
            Ok("windows") => Os::Windows,
            Ok("macos") => Os::MacOS,
            _ => os,
        };
""" + made)

trial = (TESTS / f"{SAVED}.rs").read_text(encoding="utf-8")
trial = swap(trial, "use super::*;\nuse crate::api", "use super::*;\nmod hour;\nuse crate::api")
plays = {"win": "macos", "mac": "windows"}[WHICH]
made = f'    net.os = "{plays}".into();\n'
trial = swap(trial, made, made + f'    hour::keyboard(dir.path(), name, "{plays}");\n')
# A key that is held repeats, as on a real keyboard.
trial = swap(trial, "        capture_reports_key_repeat: false,\n", "        capture_reports_key_repeat: true,\n")
name, start = {
    "win": ("async fn windows_of_a_pc() {", '    if parts.contains("display") {\n'),
    "mac": ("async fn windows_of_a_mac_go_away() {", "    open_documents();\n    t.spread();\n"),
}[WHICH]
trial = swap(trial, name, "async fn first_hour() {")
if CHECK:
    left = "        pub const Left: Self = Self(0);\n"
    trial = swap(trial, left, left + "        pub const Right: Self = Self(1);\n")
swap(trial, start, "")
trial = trial[:trial.index(start)] + "    hour::run(&mut t).await;\n    viewer.abort();\n    t.a.node.shutdown().await;\n}\n"
(TESTS / f"{MINE}.rs").write_text(trial, encoding="utf-8", newline="\n")
(TESTS / MINE / "hour").mkdir(parents=True, exist_ok=True)
shutil.copyfile(HERE / "hour.rs", TESTS / MINE / "hour.rs")
shutil.copyfile(HERE / f"desk_{WHICH}.rs", TESTS / MINE / "hour/desk.rs")
print("installed", MINE)
