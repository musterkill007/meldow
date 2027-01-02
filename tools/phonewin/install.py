"""Throwaway: the agent of this disposable checkout stands in for the interface program of an installation."""
from pathlib import Path
main = Path(__file__).resolve().parent.parent.parent / "crates/oink-agent/src/main.rs"
text = main.read_text(encoding="utf-8")
hook = "fn main_inner() -> ExitCode {\n"
if text.count(hook) != 1:
    raise SystemExit("main")
main.write_text(text.replace(hook, hook + """    #[cfg(windows)]
    if std::env::args().nth(1).as_deref() == Some("--service") {
        oink_agent::logs::init_service();
        return ExitCode::from(oink_agent::host::run_service());
    }
"""), encoding="utf-8", newline="\n")
print("installed")
