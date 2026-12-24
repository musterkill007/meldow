//! Whether macOS lets Meldow record the screen right now.
//!
//! CoreGraphics answers its preflight once per process. A grant given while
//! Meldow runs stays invisible to it until a restart, although ScreenCaptureKit
//! serves the running process as soon as the switch is on. A new process gets
//! the current answer, so [`refresh`] starts one. macOS attributes a child to
//! the app that started it, and the child therefore answers for Meldow.
//!
//! Nothing in this module requests access or shows a prompt.
use std::{
    io,
    path::Path,
    process::{Command, ExitCode, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

/// Starts the host executable for this one answer.
const PROBE_FLAG: &str = "--screen-recording-access";
// Exit codes that neither a normal start nor a crash uses.
const ALLOWED: u8 = 40;
const REFUSED: u8 = 41;
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// The latest answer of a new process, 0 before the first one.
static LATEST: AtomicU8 = AtomicU8::new(0);

/// The host calls this before anything else in `main`. Only a process started
/// by [`refresh`] gets an exit code, and it must exit with it at once.
pub fn answer_probe() -> Option<ExitCode> {
    let asked = std::env::args_os().nth(1).is_some_and(|flag| flag == PROBE_FLAG);
    asked.then(|| ExitCode::from(if preflight() { ALLOWED } else { REFUSED }))
}

/// The last known answer. Cheap enough for a status loop.
pub fn allowed() -> bool {
    match LATEST.load(Ordering::Acquire) {
        ALLOWED => true,
        REFUSED => false,
        _ => preflight(),
    }
}

/// Asks macOS again and returns the current answer. This starts a process and
/// takes tens of milliseconds, so keep it off the main thread and out of loops
/// that run all the time.
pub fn refresh() -> bool {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    match std::env::current_exe().and_then(|host| probe(&host, PROBE_TIMEOUT)) {
        Ok(answer) => {
            if LATEST.swap(answer, Ordering::AcqRel) != answer {
                tracing::info!(allowed = answer == ALLOWED, "screen recording access observed");
            }
        }
        Err(error) => tracing::warn!(%error, "screen recording access could not be refreshed"),
    }
    allowed()
}

fn probe(host: &Path, timeout: Duration) -> io::Result<u8> {
    let mut child = Command::new(host)
        .arg(PROBE_FLAG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait()?;
            return Err(io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(4));
    };
    match status.code().and_then(|code| u8::try_from(code).ok()) {
        Some(answer @ (ALLOWED | REFUSED)) => Ok(answer),
        _ => Err(io::Error::other(format!("unexpected answer: {status}"))),
    }
}

fn preflight() -> bool {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
    }
    // SAFETY: A read-only query without arguments. It never asks for access.
    unsafe { CGPreflightScreenCaptureAccess() }
}

// The capture code asks here as well, so both gates always agree.
#[unsafe(no_mangle)]
extern "C" fn oink_video_recording_allowed() -> bool {
    allowed()
}
#[unsafe(no_mangle)]
extern "C" fn oink_video_refresh_recording_allowed() -> bool {
    refresh()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_two_reserved_exit_codes_are_an_answer() {
        // A host that ignored the flag, failed or hung must not turn into an
        // answer: the last known state stays in place instead.
        for host in ["/usr/bin/true", "/usr/bin/false"] {
            let error = probe(Path::new(host), PROBE_TIMEOUT).unwrap_err();
            assert!(error.to_string().contains("unexpected answer"), "{host}: {error}");
        }
        assert!(probe(Path::new("/nonexistent/host"), PROBE_TIMEOUT).is_err());
    }

    #[test]
    fn a_host_that_does_not_answer_is_stopped() {
        let started = Instant::now();
        // `yes` prints the flag forever.
        let error = probe(Path::new("/usr/bin/yes"), Duration::from_millis(50)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
