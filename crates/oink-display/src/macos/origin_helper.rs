//! Quartz may wait on the main thread of the process that owns a virtual
//! display. The owner keeps its run loop alive while a fresh copy of the same
//! executable performs the session-scoped write. An ordinary physical move can
//! also reposition a virtual sibling, so every native edit uses this path.
use super::arrangement;
use crate::{
    DisplayError,
    arrangement::{ArrangementError, NativeConfiguration, NativeOrigin},
};
use objc2::MainThreadMarker;
use serde::{Deserialize, Serialize};
use std::{
    env,
    ffi::OsStr,
    io::{self, Read, Write},
    net::Shutdown,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::{ffi::OsStrExt, net::UnixStream},
    },
    path::Path,
    process::{Command, ExitCode, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

const ARG: &str = "--meldow-apply-display-origins";
const MAX_BYTES: usize = 256 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(10);
const CHANGED: u8 = 20;
const UNSUPPORTED: u8 = 21;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    expected: NativeConfiguration,
    origins: Vec<NativeOrigin>,
}

/// Handle the private one-shot argument before application startup, telemetry
/// or IPC registration. Only a live parent running this same binary may write.
#[doc(hidden)]
pub fn dispatch() -> Option<ExitCode> {
    let mut args = env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new(ARG)) {
        return None;
    }
    if args.next().is_some() {
        return Some(ExitCode::FAILURE);
    }
    let Ok(request) = receive() else {
        return Some(ExitCode::FAILURE);
    };
    Some(match arrangement::apply(&request.expected, &request.origins) {
        Ok(_) => ExitCode::SUCCESS,
        Err(DisplayError::Arrangement(ArrangementError::Changed)) => ExitCode::from(CHANGED),
        Err(DisplayError::Unsupported) => ExitCode::from(UNSUPPORTED),
        Err(_) => ExitCode::FAILURE,
    })
}

fn same_parent(socket: &UnixStream) -> bool {
    let mut peer: libc::pid_t = 0;
    let mut size = size_of_val(&peer) as libc::socklen_t;
    // SAFETY: the socket is live, and the output and its length point at
    // writable storage of the size required by LOCAL_PEERPID.
    let result = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut peer as *mut libc::pid_t).cast(),
            &mut size,
        )
    };
    // SAFETY: getppid has no preconditions.
    if result != 0 || size as usize != size_of_val(&peer) || peer <= 1 || peer != unsafe { libc::getppid() } {
        return false;
    }
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: valid positive PID and writable path buffer with its actual length.
    let n = unsafe { libc::proc_pidpath(peer, path.as_mut_ptr().cast(), path.len() as u32) };
    if n <= 0 {
        return false;
    }
    let bytes = path.split(|b| *b == 0).next().unwrap_or_default();
    let parent = Path::new(OsStr::from_bytes(bytes));
    // Launch Services, shell symlinks and relative CLI invocations may spell
    // the same executable differently. Compare resolved files, never basenames.
    let Ok(parent) = parent.canonicalize() else {
        return false;
    };
    executable().is_ok_and(|current| current == parent)
}

fn executable() -> io::Result<std::path::PathBuf> {
    env::current_exe()?.canonicalize()
}

fn receive() -> io::Result<Request> {
    let socket = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    if !same_parent(&socket) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    socket.set_read_timeout(Some(TIMEOUT))?;
    let mut data = Vec::new();
    (&socket).take(MAX_BYTES as u64 + 1).read_to_end(&mut data)?;
    if data.len() > MAX_BYTES || !same_parent(&socket) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    serde_json::from_slice(&data).map_err(io::Error::other)
}

fn invoke(mut command: Command, mut data: &[u8], timeout: Duration) -> io::Result<ExitStatus> {
    if data.len() > MAX_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let (mut socket, input) = UnixStream::pair()?;
    socket.set_nonblocking(true)?;
    let deadline = Instant::now() + timeout;
    let mut child = command
        .stdin(Stdio::from(OwnedFd::from(input)))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    drop(command);
    let result = (|| {
        while !data.is_empty() {
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match socket.write(data) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => data = &data[n..],
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(POLL),
                Err(e) => return Err(e),
            }
        }
        socket.shutdown(Shutdown::Write)?;
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            thread::sleep(POLL);
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn submit(request: &Request) -> Result<(), DisplayError> {
    let run = || -> io::Result<ExitStatus> {
        let mut command = Command::new(executable()?);
        command.arg(ARG);
        invoke(command, &serde_json::to_vec(request)?, TIMEOUT)
    };
    let status = run().map_err(|e| DisplayError::Platform(format!("Display arrangement helper: {e}")))?;
    match status.code() {
        Some(0) => Ok(()),
        Some(code) if code == i32::from(CHANGED) => Err(ArrangementError::Changed.into()),
        Some(code) if code == i32::from(UNSUPPORTED) => Err(DisplayError::Unsupported),
        _ => Err(DisplayError::Platform(format!("Display arrangement helper: {status}"))),
    }
}

pub(super) fn apply(
    expected: &NativeConfiguration,
    origins: &[NativeOrigin],
) -> Result<NativeConfiguration, DisplayError> {
    if MainThreadMarker::new().is_some() {
        return Err(DisplayError::Platform(
            "Native layout changes require a worker thread".into(),
        ));
    }
    apply_with(expected, origins, submit, arrangement::configuration)
}

fn apply_with(
    expected: &NativeConfiguration,
    origins: &[NativeOrigin],
    write: impl FnOnce(&Request) -> Result<(), DisplayError>,
    read: impl Fn() -> Result<NativeConfiguration, DisplayError>,
) -> Result<NativeConfiguration, DisplayError> {
    let target = expected.with_origins(origins)?;
    if target == *expected {
        return verify(&target, read()?);
    }
    if expected.displays.iter().any(|d| d.mirror_of.is_some()) {
        return Err(DisplayError::Unsupported);
    }
    let result = write(&Request {
        expected: expected.clone(),
        origins: origins.to_vec(),
    });
    // A failure can still have changed the actual desktop. Force a fresh read
    // even then. The owner publishes its own enumeration for every outcome.
    let observed = read();
    result?;
    let mut observed = observed?;
    // The owner's display callback can lag a successful commit. Only wait for
    // the exact old baseline. Any third state denotes a concurrent change.
    let deadline = Instant::now() + Duration::from_millis(350);
    while observed == *expected && Instant::now() < deadline {
        thread::sleep(POLL);
        observed = read()?;
    }
    verify(&target, observed)
}

fn verify(target: &NativeConfiguration, observed: NativeConfiguration) -> Result<NativeConfiguration, DisplayError> {
    if &observed != target {
        return Err(ArrangementError::Changed.into());
    }
    Ok(observed)
}

#[cfg(test)]
mod tests;
