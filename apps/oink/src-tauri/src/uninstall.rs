//! The UI remains available for preparation errors. The installed native manager
//! owns final cleanup after every other process in the bundle has exited.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Only the running preparation may defer the UI's backend-loss exit.
pub(crate) fn preparing<T>(active: &AtomicBool, run: impl FnOnce() -> T) -> T {
    struct Reset<'a>(&'a AtomicBool);
    impl Drop for Reset<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    active.store(true, Ordering::Release);
    let _reset = Reset(active);
    run()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Step {
    InstalledApp,
    MicrophonePlugin,
    LeaveGroup,
    StopBackend,
    RemoveDomains,
    LoginItem,
    Finalizer,
}

#[derive(Debug, serde::Serialize)]
#[serde(untagged)]
pub(crate) enum Failure {
    Step(Step),
    Microphone {
        step: Step,
        kind: oink_agent::microphone_plugin::MicrophonePluginErrorKind,
        detail: String,
    },
}
impl From<Step> for Failure {
    fn from(step: Step) -> Self {
        Self::Step(step)
    }
}

fn prepare<E>(mut run: impl FnMut(Step) -> Result<(), E>) -> Result<(), E> {
    for step in [
        Step::InstalledApp,
        Step::MicrophonePlugin,
        Step::LeaveGroup,
        Step::StopBackend,
        Step::RemoveDomains,
        Step::LoginItem,
        Step::Finalizer,
    ] {
        run(step)?;
    }
    Ok(())
}

fn installed_bundle(exe: &Path) -> Option<PathBuf> {
    // The earlier Electron app has the same outer bundle name.
    let bundle = Path::new("/Applications/Meldow Test.app");
    matches!(
        exe.strip_prefix(bundle).ok()?.to_str()?,
        "Contents/Helpers/Meldow Test.app/Contents/MacOS/meldow" | "Contents/MacOS/meldow-backend"
    )
    .then(|| bundle.into())
}

#[cfg(unix)]
fn is_direct_path(path: &Path) -> bool {
    path.canonicalize().is_ok_and(|actual| actual == path)
}

#[cfg(unix)]
fn installed_data_root(home: &Path, data: &Path) -> bool {
    data == oink_foundation::paths::StoragePaths::macos(home).data && is_direct_path(data)
}

#[cfg(target_os = "macos")]
#[derive(serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Messages {
    title: String,
    failure: String,
    done: String,
    processes: String,
    privacy: String,
    data: String,
    trash: String,
}

#[cfg(target_os = "macos")]
pub(crate) fn start(remote: &oink_agent::remote::RemoteApi, messages: Messages) -> Result<(), Failure> {
    use oink_agent::api::AgentApi;
    use std::io::{BufRead, Write};
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let exe = std::env::current_exe().map_err(|_| Failure::from(Step::InstalledApp))?;
    let bundle = installed_bundle(&exe).ok_or(Failure::from(Step::InstalledApp))?;
    let manager = bundle.join("Contents/MacOS/meldow-file-provider");
    prepare(|step| {
        if step == Step::MicrophonePlugin {
            // Settings runs its installer in the backend process. Its pending
            // operation must finish before this UI-local synchronous removal.
            if oink_agent::instance::is_running(remote.data_dir()) == Some(true) {
                use oink_agent::microphone_plugin::{MicrophonePluginErrorKind, MicrophonePluginOperation};
                let status = remote.microphone_plugin_status().map_err(|error| Failure::Microphone {
                    step,
                    kind: MicrophonePluginErrorKind::QueryFailed,
                    detail: error.to_string(),
                })?;
                if status.operation != MicrophonePluginOperation::Idle {
                    return Err(Failure::Microphone {
                        step,
                        kind: MicrophonePluginErrorKind::Other,
                        detail: "A microphone plugin operation is already pending; wait for it to finish and retry"
                            .into(),
                    });
                }
            }
            return oink_agent::microphone_plugin::remove_for_app_uninstall(&bundle)
                .map_err(|(kind, detail)| Failure::Microphone { step, kind, detail });
        }
        let result: Result<(), String> = (|| {
            match step {
                Step::InstalledApp => {
                    let home = PathBuf::from(std::env::var_os("HOME").ok_or("home unavailable")?);
                    if !installed_data_root(&home, remote.data_dir())
                        || !is_direct_path(&exe)
                        || !manager.is_file()
                        || !is_direct_path(&manager)
                    {
                        return Err("installed bundle and default data directory required".into());
                    }
                    // Verify the signed host and its nested code before touching
                    // plugins, group membership or any installed helper.
                    oink_agent::microphone_plugin::verify_installed_host(&bundle)?;
                }
                Step::MicrophonePlugin => unreachable!("handled before other preparation"),
                Step::LeaveGroup => {
                    if oink_agent::instance::is_running(remote.data_dir()) == Some(true)
                        && remote.group().map_err(|e| e.to_string())?.members.len() > 1
                    {
                        remote.leave_group().map_err(|e| e.to_string())?;
                        // The existing leave path queues the signed departure on C0.
                        // Keep the transport alive briefly before draining the host.
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
                Step::StopBackend => {
                    if !oink_agent::host::stop_backend(remote.data_dir(), Duration::from_secs(15))
                        .map_err(|e| e.to_string())?
                    {
                        return Err("backend did not stop".into());
                    }
                    // A manager started by warm-up can outlive its backend.
                    // Drain these writers before remove-domain, keeping this UI.
                    let result = Command::new(&manager)
                        .args(["stop-uninstall-workers", &std::process::id().to_string()])
                        .output()
                        .map_err(|e| e.to_string())?;
                    if !result.status.success() {
                        return Err("bundle workers did not stop".into());
                    }
                }
                Step::RemoveDomains | Step::LoginItem => {
                    let command = if step == Step::RemoveDomains {
                        "remove-domain"
                    } else {
                        "unregister-login-item"
                    };
                    let mut task = Command::new(&manager);
                    task.arg(command);
                    if step == Step::RemoveDomains {
                        // Cleanup runs inside the sandboxed extension after its
                        // domains/writers are gone, before the finalizer resets TCC.
                        task.arg("--uninstall");
                    }
                    let result = task.output().map_err(|e| e.to_string())?;
                    if !result.status.success() {
                        return Err(format!("manager exited {}", result.status));
                    }
                }
                Step::Finalizer => {
                    use std::os::unix::process::CommandExt;
                    let mut command = Command::new(&manager);
                    command
                        .arg("finish-uninstall")
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null());
                    // SAFETY: setsid is async-signal-safe and detaches the finalizer
                    // from the UI's lifetime without invoking a shell.
                    unsafe {
                        command.pre_exec(|| {
                            if libc_setsid() == -1 {
                                Err(std::io::Error::last_os_error())
                            } else {
                                Ok(())
                            }
                        });
                    }
                    let mut child = command.spawn().map_err(|e| e.to_string())?;
                    let payload = serde_json::json!({"uiPID": std::process::id(), "messages": messages});
                    child
                        .stdin
                        .take()
                        .ok_or("missing input")?
                        .write_all(&serde_json::to_vec(&payload).map_err(|e| e.to_string())?)
                        .map_err(|e| e.to_string())?;
                    let mut line = String::new();
                    std::io::BufReader::new(child.stdout.take().ok_or("missing output")?)
                        .read_line(&mut line)
                        .map_err(|e| e.to_string())?;
                    if line.trim() != "ready" {
                        let _ = child.wait();
                        return Err("finalizer did not acknowledge".into());
                    }
                    // It now waits for this process to exit before touching user stores.
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                }
            }
            Ok(())
        })();
        result.map_err(|error| {
            tracing::warn!(?step, %error, "uninstall preparation failed");
            Failure::from(step)
        })
    })
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    #[link_name = "setsid"]
    fn libc_setsid() -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_uninstall_restores_backend_stop_handling_at_every_step() {
        for failed in [
            Step::InstalledApp,
            Step::MicrophonePlugin,
            Step::LeaveGroup,
            Step::StopBackend,
            Step::RemoveDomains,
            Step::LoginItem,
            Step::Finalizer,
        ] {
            let active = AtomicBool::new(false);
            let result = preparing(&active, || {
                prepare(|step| {
                    assert!(active.load(Ordering::Acquire));
                    if step == failed { Err(step) } else { Ok(()) }
                })
            });
            assert_eq!(result, Err(failed));
            assert!(
                !active.load(Ordering::Acquire),
                "{failed:?} left product quit suppressed"
            );
        }
    }

    #[test]
    fn unwinding_preparation_cannot_leave_quit_suppressed() {
        let active = AtomicBool::new(false);
        let result = std::panic::catch_unwind(|| preparing(&active, || panic!("preparation failed")));
        assert!(result.is_err());
        assert!(!active.load(Ordering::Acquire));
    }
    #[test]
    fn stops_writers_before_removal_and_hands_off_only_after_success() {
        let mut calls = Vec::new();
        prepare(|step| {
            calls.push(step);
            Ok::<_, Step>(())
        })
        .unwrap();
        assert_eq!(
            calls,
            [
                Step::InstalledApp,
                Step::MicrophonePlugin,
                Step::LeaveGroup,
                Step::StopBackend,
                Step::RemoveDomains,
                Step::LoginItem,
                Step::Finalizer
            ]
        );
        for failure in calls.clone() {
            let mut seen = Vec::new();
            assert_eq!(
                prepare(|step| {
                    seen.push(step);
                    if step == failure { Err(step) } else { Ok(()) }
                }),
                Err(failure)
            );
            assert_eq!(seen.last(), Some(&failure));
            assert_eq!(seen.len(), calls.iter().position(|step| *step == failure).unwrap() + 1);
        }
    }
    #[test]
    fn microphone_presence_cancellation_and_errors_gate_all_destructive_steps_and_retry() {
        use oink_agent::microphone_plugin::MicrophonePluginErrorKind::{Cancelled, Other};
        for present in [false, true] {
            for error in [None, Some(Cancelled), Some(Other)] {
                let active = AtomicBool::new(false);
                let mut calls = Vec::new();
                let mut authorizations = 0;
                let result = preparing(&active, || {
                    prepare(|step| {
                        calls.push(step);
                        if step == Step::MicrophonePlugin && present {
                            authorizations += 1;
                            if let Some(kind) = error {
                                return Err(Failure::Microphone {
                                    step,
                                    kind,
                                    detail: "specific OS error".into(),
                                });
                            }
                        }
                        Ok(())
                    })
                });
                assert!(!active.load(Ordering::Acquire));
                assert_eq!(authorizations, usize::from(present));
                if present && error.is_some() {
                    assert_eq!(calls, [Step::InstalledApp, Step::MicrophonePlugin]);
                    let serialized = serde_json::to_value(result.unwrap_err()).unwrap();
                    assert_eq!(serialized["step"], "microphone_plugin");
                    assert_eq!(
                        serialized["kind"],
                        if error == Some(Cancelled) { "cancelled" } else { "other" }
                    );
                    assert_eq!(serialized["detail"], "specific OS error");
                    // Cancellation/error leaves preparation retryable in this UI.
                    preparing(&active, || prepare(|_| Ok::<_, Failure>(()))).unwrap();
                    assert!(!active.load(Ordering::Acquire));
                } else {
                    result.unwrap();
                    assert_eq!(calls.last(), Some(&Step::Finalizer));
                }
            }
        }
        assert_eq!(
            serde_json::to_value(Failure::from(Step::StopBackend)).unwrap(),
            "stop_backend"
        );
    }

    #[test]
    fn only_the_running_installed_outer_bundle_is_eligible() {
        for path in [
            "/Applications/Meldow Test.app/Contents/Helpers/Meldow Test.app/Contents/MacOS/meldow",
            "/Applications/Meldow Test.app/Contents/MacOS/meldow-backend",
        ] {
            assert_eq!(
                installed_bundle(Path::new(path)),
                Some(PathBuf::from("/Applications/Meldow Test.app")),
                "{path}"
            );
        }
        for path in [
            "/Applications/Oink.app/Contents/Helpers/Oink.app/Contents/MacOS/oink",
            "/Applications/Oink.app/Contents/MacOS/oink-backend",
            "/Applications/Across.app/Contents/MacOS/oink",
            "/Applications/Meldow Test.app/Contents/MacOS/Meldow",
            "/Applications/Meldow Test.app/Contents/MacOS/meldow",
            "/Applications/Meldow Test.app/Contents/MacOS/meldow-file-provider",
            "/Applications/Meldow Test.app/Contents/Helpers/Oink.app/Contents/MacOS/meldow",
            "/Applications/Meldow Test.app/Contents/Helpers/Meldow Test.app/Contents/MacOS/other",
            "/Applications/Meldow Test.app/Contents/Helpers/../MacOS/meldow-backend",
            "/tmp/Meldow Test.app/Contents/MacOS/meldow-backend",
            "/tmp/target/debug/meldow",
        ] {
            assert!(installed_bundle(Path::new(path)).is_none(), "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn uninstall_accepts_only_the_workspace_data_directory() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let support = home.join("Library/Application Support");
        for name in ["Meldow Test", "Meldow", "Oink", "sandbox.noindex"] {
            let data = support.join(name);
            std::fs::create_dir_all(&data).unwrap();
            assert_eq!(installed_data_root(&home, &data), name == "Meldow Test", "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn uninstall_rejects_redirected_helpers_and_data_roots() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let original = root.join("other-app");
        std::fs::create_dir(&original).unwrap();
        let helper = original.join("helper");
        std::fs::write(&helper, []).unwrap();
        let redirected = root.join("Meldow Test");
        symlink(&original, &redirected).unwrap();
        symlink(&helper, root.join("meldow-file-provider")).unwrap();
        assert!(is_direct_path(&helper));
        assert!(!is_direct_path(&root.join("meldow-file-provider")));
        assert!(!is_direct_path(&redirected));
        assert!(!is_direct_path(&redirected.join("helper")));
        assert!(!is_direct_path(&root.join("missing")));
    }
}
