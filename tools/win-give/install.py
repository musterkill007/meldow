"""Throwaway: put the trial into the tests of this disposable checkout."""
from pathlib import Path
import shutil

HERE = Path(__file__).resolve().parent
TESTS = HERE.parent.parent / "crates/oink-agent/src"
source = (TESTS / "two_nodes_tests.rs").read_text(encoding="utf-8")
hook = "mod audio;\nmod computer_use;\n"
if source.count(hook) != 1:
    raise SystemExit("hook")
source = source.replace(hook, "mod audio;\nmod computer_use;\n#[cfg(windows)]\nmod win_give;\n")
(TESTS / "two_nodes_tests.rs").write_text(source, encoding="utf-8", newline="\n")
shutil.copyfile(HERE / "trial.rs", TESTS / "two_nodes_tests/win_give.rs")
# The interface program of an installation is also its backend. Here the agent stands in for it.
main = (TESTS / "main.rs").read_text(encoding="utf-8")
hook = "fn main_inner() -> ExitCode {\n"
if main.count(hook) != 1:
    raise SystemExit("main")
main = main.replace(hook, hook + """    #[cfg(windows)]
    if std::env::args().nth(1).as_deref() == Some("--service") {
        oink_agent::logs::init_service();
        return ExitCode::from(oink_agent::host::run_service());
    }
""")
(TESTS / "main.rs").write_text(main, encoding="utf-8", newline="\n")
print("installed")
