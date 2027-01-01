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
# Keeps a record of the own steps while the pointer is where a viewer has put it.
WINDOWS = HERE.parent.parent / "crates/oink-input/src/windows"
hook = (WINDOWS / "hook.rs").read_text(encoding="utf-8")
for place, more in [
    ("""        if msg == WM_MOUSEMOVE && stale.is_none() {
            self.watch_after_restore(info);
        }
        let remote = matches!(self.mode, CaptureMode::Remote { .. });
""", """        if remote && msg == WM_MOUSEMOVE {
            super::warp::trial::step(native, info.pt, stale.unwrap_or(cur));
        }
"""),
    ("""    if msg == WM_MOUSEMOVE && inject::own_mouse_tag(info.dwExtraInfo) {
""", """        super::warp::trial::moved(info.pt);
"""),
]:
    if hook.count(place) != 1:
        raise SystemExit("own steps")
    hook = hook.replace(place, place + more)
(WINDOWS / "hook.rs").write_text(hook, encoding="utf-8", newline="\n")
warp = (WINDOWS / "warp.rs").read_text(encoding="utf-8")
warp += """
/// Throwaway: what is made of the own steps while the pointer is where a viewer has put it.
pub(super) mod trial {
    use std::cell::RefCell;
    use std::sync::{Mutex, OnceLock, mpsc};
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    use windows::Win32::Foundation::POINT;

    type Rows = (u128, Vec<[i64; 6]>);

    struct Seen {
        left: POINT,
        target: POINT,
        moved: Instant,
        first: Instant,
        last: Instant,
        rows: Rows,
    }

    thread_local! {
        static SEEN: RefCell<Option<Seen>> = const { RefCell::new(None) };
    }

    /// One of our own placements passes the hook.
    pub fn moved(to: POINT) {
        let now = Instant::now();
        SEEN.with_borrow_mut(|seen| {
            let seen = seen.get_or_insert_with(|| Seen {
                left: to,
                target: to,
                moved: now,
                first: now,
                last: now,
                rows: (0, Vec::new()),
            });
            seen.left = seen.target;
            seen.target = to;
            seen.moved = now;
        });
    }

    /// Milliseconds since the first row, microseconds since the last placement, and then along x: the
    /// place read back, the end of the step, the last placement, and the way that the step is given.
    pub fn step(native: POINT, pt: POINT, base: POINT) {
        let now = Instant::now();
        SEEN.with_borrow_mut(|seen| {
            let Some(seen) = seen else { return };
            if native != seen.target && native != seen.left {
                return;
            }
            if seen.rows.1.len() >= 250 || now.duration_since(seen.last).as_millis() > 100 {
                send(std::mem::take(&mut seen.rows));
            }
            if seen.rows.1.is_empty() {
                seen.first = now;
                seen.rows.0 = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |at| at.as_millis());
            }
            seen.last = now;
            let along = |a: POINT, b: POINT| i64::from(a.x - b.x);
            seen.rows.1.push([
                now.duration_since(seen.first).as_millis() as i64,
                now.duration_since(seen.moved).as_micros().min(999_999) as i64,
                along(native, seen.target),
                along(pt, seen.target),
                along(seen.target, seen.left),
                along(pt, base),
            ]);
        });
    }

    fn send(rows: Rows) {
        static OUT: OnceLock<Mutex<mpsc::Sender<Rows>>> = OnceLock::new();
        if rows.1.is_empty() {
            return;
        }
        let out = OUT.get_or_init(|| {
            let (out, all) = mpsc::channel::<Rows>();
            // The thread of the hook has no log.
            std::thread::spawn(move || {
                for (at, rows) in all {
                    let rows: Vec<String> = rows.iter().map(|row| row.map(|n| n.to_string()).join(":")).collect();
                    tracing::info!("trial steps at={at} {}", rows.join(" "));
                }
            });
            Mutex::new(out)
        });
        let _ = out.lock().unwrap().send(rows);
    }
}
"""
(WINDOWS / "warp.rs").write_text(warp, encoding="utf-8", newline="\n")
print("installed")
