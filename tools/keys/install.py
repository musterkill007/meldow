"""Throwaway: put the trial into the tests of this disposable checkout."""
from pathlib import Path
import shutil

HERE = Path(__file__).resolve().parent
AGENT = HERE.parent.parent / "crates/oink-agent/src"
TESTS = AGENT / "two_nodes_tests"


def swap(text, old, new):
    if text.count(old) != 1:
        raise SystemExit(f"hook {old!r} {text.count(old)}")
    return text.replace(old, new)


def change(path, old, new):
    path.write_text(swap(path.read_text(encoding="utf-8"), old, new), encoding="utf-8")


hook = "mod audio;\nmod computer_use;\n"
change(AGENT / "two_nodes_tests.rs", hook, f'{hook}#[cfg(target_os = "macos")]\nmod mac_give;\n')
# The PC of the trial is compiled on a Mac. Its router takes the rules of Windows all the same.
made = '        let mut config = RouterConfig::new(boot, "", os);\n'
plays = "        #[cfg(test)]\n        let os = if std::env::var_os(\"TRIAL_PLAYS_WINDOWS\").is_some() { Os::Windows } else { os };\n"
change(AGENT / "threads/input/driver.rs", made, plays + made)

trial = (HERE / "trial.rs").read_text(encoding="utf-8")
trial = swap(trial, "use super::*;\n", "use super::*;\nmod keys;\n")
trial = swap(trial, '    net.os = "windows".into();\n', '    net.os = "windows".into();\n    keys::as_windows(dir.path(), name);\n')
start = trial.index("    open_documents();\n    t.spread();\n")
trial = trial[:start] + "    keys::run(&mut t).await;\n    viewer.abort();\n    t.a.node.shutdown().await;\n}\n"
(TESTS / "mac_give.rs").write_text(trial, encoding="utf-8")
(TESTS / "mac_give").mkdir()
shutil.copyfile(HERE / "keys.rs", TESTS / "mac_give/keys.rs")
print("installed")
