//! Takes the person through one macOS privacy grant.
//!
//! macOS asks for some permissions itself. The others are given in a list in
//! System Settings that does not say how. Meldow opens that list, shows the
//! next step in a small window next to it (`native/permission-guide.m`), watches
//! for the grant and comes back to the front when it is there.
use crate::{
    api::{ApiEvent, PermissionKind},
    config::UiLanguage,
    node::{Inner, Node},
};
use oink_foundation::input::PermissionState;
use std::{
    ffi::{CString, c_char},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex, MutexGuard, Weak},
    time::{Duration, Instant},
};

/// How the list takes the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The app is dropped on it.
    Drop,
    /// The app is chosen with the "+" button and what it may do in dialogs.
    Add,
    /// The app is listed, but may control chosen apps only.
    Widen,
    /// The app is listed since it asked. Only its switch is left.
    Switch,
}

/// The first macOS whose lists take no drop. Its requests for Accessibility and
/// Screen Recording show no alert either, see [`must_request_first`].
const ADD_ONLY: (i64, i64) = (27, 3);

/// Accessibility includes listening to the keyboard (Apple DTS:
/// https://developer.apple.com/forums/thread/828052). A separate Input
/// Monitoring grant would add a second list and a forced restart for nothing.
pub(crate) fn granted_by(kind: PermissionKind) -> PermissionKind {
    match kind {
        PermissionKind::InputMonitoring => PermissionKind::Accessibility,
        kind => kind,
    }
}

/// The alert of macOS can give this grant at once. For the others it leads to
/// System Settings anyway, competes with the guide there, and its Deny button
/// blocks Meldow even when the switch is turned on later.
pub(crate) fn asks_by_itself(kind: PermissionKind) -> bool {
    matches!(
        kind,
        PermissionKind::LocalNetwork | PermissionKind::AudioCapture | PermissionKind::Microphone
    )
}

/// From macOS 27.3 a request shows nothing and lists the app for some minutes
/// under Recently Requested, the shortest way through the "+" button.
pub(crate) fn must_request_first() -> bool {
    macos_version() >= ADD_ONLY
}

fn macos_version() -> (i64, i64) {
    let version = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion();
    (version.majorVersion as i64, version.minorVersion as i64)
}

/// `chosen_apps` is the access that macOS grants with the wrong button.
fn step(kind: PermissionKind, macos: (i64, i64), chosen_apps: bool) -> Step {
    if asks_by_itself(kind) {
        Step::Switch
    } else if kind == PermissionKind::Accessibility && chosen_apps {
        Step::Widen
    } else if macos >= ADD_ONLY {
        Step::Add
    } else {
        Step::Drop
    }
}

fn step_now(kind: PermissionKind) -> Step {
    let chosen_apps = oink_input::control_access() == oink_input::ControlAccess::ChosenApps;
    step(kind, macos_version(), chosen_apps)
}

/// What the guide says. `None` leaves the element out.
#[derive(Debug, Default)]
struct Text {
    title: &'static str,
    /// One per line, for a list that takes no drop.
    steps: Option<&'static str>,
    /// The index of the current step while System Settings shows the list, the
    /// choice of the app, the question whether it may control the entire Mac,
    /// the notices about that, and the confirmation.
    scenes: [u8; 5],
    /// The app to drag. With steps it goes to a file picker.
    drag: Option<&'static str>,
    hint: Option<&'static str>,
    /// Replaces the hint when nothing happened for a while.
    late_hint: Option<&'static str>,
    dropped: Option<&'static str>,
    missed: Option<&'static str>,
    done: &'static str,
    done_hint: Option<&'static str>,
    close: &'static str,
}

/// Names of buttons and lists are the ones System Settings shows.
fn text(kind: PermissionKind, step: Step, macos: (i64, i64), language: UiLanguage) -> Text {
    let t = |en: &'static str, zh: &'static str| match language {
        UiLanguage::SimplifiedChinese => zh,
        _ => en,
    };
    let screen = kind == PermissionKind::ScreenRecording;
    let listed = t(
        "Already in the list? Turn on the switch next to it instead.",
        "列表里已经有 Meldow？直接打开它右边的开关。",
    );
    let base = Text {
        done: t("Access granted", "已授权"),
        done_hint: screen.then(|| {
            t(
                "No restart needed. If macOS offers one, choose Later.",
                "不用重新打开 Meldow。系统问起时点「以后」。",
            )
        }),
        close: t("Close guide", "关闭指引"),
        ..Text::default()
    };
    match step {
        Step::Drop => Text {
            title: if screen {
                // The second list on that page is for sound only.
                t(
                    "Drag Meldow into the first list above",
                    "把 Meldow 拖到上面第一个列表里",
                )
            } else {
                t("Drag Meldow into the list above", "把 Meldow 拖到上面的列表里")
            },
            drag: Some(t("Hold and drag it up", "按住，往上拖")),
            hint: Some(listed),
            late_hint: Some(t(
                "Drop not accepted? Click “+” below the list and choose Meldow. Switch already on? Remove Meldow with “−”, then add it again.",
                "拖不进去？点列表下方的「+」选 Meldow。开关已经打开还没反应？先用「−」移除 Meldow，再加一次。",
            )),
            dropped: Some(if screen {
                t(
                    "Confirm if macOS asks. When it offers to quit and reopen Meldow, choose Later.",
                    "按系统要求确认。问是否退出并重新打开 Meldow 时，点「以后」。",
                )
            } else {
                t(
                    "Confirm with your password or Touch ID if macOS asks.",
                    "系统要求确认时，输入密码或用触控 ID。",
                )
            }),
            missed: Some(t(
                "Not in the list yet. Drop the icon on the rows of the list.",
                "还没放进去。把图标拖到列表的格子上再松手。",
            )),
            ..base
        },
        Step::Add => Text {
            title: if screen {
                t("Let Meldow record this screen", "让 Meldow 录制屏幕")
            } else {
                t("Let Meldow control this Mac", "让 Meldow 控制这台 Mac")
            },
            steps: Some(if screen {
                t(
                    "Click “+” below the first list\nDrag the icon into the list of files that opens and click Add\nConfirm with Touch ID or your password if macOS asks. When it offers to quit and reopen Meldow, choose Later",
                    "点第一个列表下方的「+」\n把图标拖进弹出的文件列表，再点「添加」\n系统要求时用触控 ID 或密码确认。问是否退出并重新打开 Meldow 时，点「以后」",
                )
            } else {
                t(
                    "Click “+” below the list\nChoose Meldow under Recently Requested. Not there? Click Choose App…, drag the icon into the list of files and click Add\nClick Override System Protections at the bottom left, not the blue Choose Apps\nRead each notice and click OK, then click Allow System & App Protection Override\nConfirm with Touch ID or your password",
                    "点列表下方的「+」\n在「最近请求」里选 Meldow。没有的话点「选取App…」，把图标拖进文件列表，再点「添加」\n点左下角的「覆盖系统保护」，不是蓝色的「选取App」\n看过每条提示后点「好」，再点「允许系统与App保护覆盖」\n用触控 ID 或密码确认",
                )
            }),
            scenes: if screen { [0, 1, 1, 1, 2] } else { [0, 1, 2, 3, 4] },
            drag: Some(t("Hold and drag it into the list of files", "按住，拖进文件列表")),
            hint: Some(if screen {
                listed
            } else {
                t(
                    "Already in the list? Click ⓘ next to it and choose Control Your Entire Mac and All Apps.",
                    "列表里已经有 Meldow？点它旁边的 ⓘ，选「控制整台Mac和所有App」。",
                )
            }),
            late_hint: Some(t(
                "Still nothing? Remove Meldow with “−” and start again at step 1.",
                "还是没反应？用「−」移除 Meldow，再从第 1 步开始。",
            )),
            dropped: Some(t("Meldow is selected. Click Add.", "已选中 Meldow，点「添加」。")),
            missed: Some(t(
                "Not accepted. Drop the icon on the list of files, which opens with “+”.",
                "没放进去。要拖进点「+」之后打开的文件列表。",
            )),
            ..base
        },
        Step::Widen => Text {
            title: t(
                "Not done yet: allow control of your entire Mac",
                "还没完成：要允许控制整台 Mac",
            ),
            steps: Some(t(
                "Click ⓘ next to Meldow in the list\nChoose Control Your Entire Mac and All Apps\nRead each notice and click OK, then click Allow System & App Protection Override\nConfirm with Touch ID or your password",
                "点列表里 Meldow 旁边的 ⓘ\n选「控制整台Mac和所有App」\n看过每条提示后点「好」，再点「允许系统与App保护覆盖」\n用触控 ID 或密码确认",
            )),
            scenes: [0, 1, 1, 2, 3],
            hint: Some(t(
                "Meldow cannot share the keyboard and mouse with access to chosen apps only.",
                "只允许控制部分 App 时，键鼠没法共用。",
            )),
            ..base
        },
        Step::Switch => Text {
            title: if kind == PermissionKind::AudioCapture {
                t(
                    "Turn on Meldow under System Audio Recording Only",
                    "在「仅系统录音」里打开 Meldow 的开关",
                )
            } else {
                t("Turn on the switch next to Meldow", "打开 Meldow 右边的开关")
            },
            hint: (macos >= ADD_ONLY).then(|| {
                t(
                    "Not in the list? Add Meldow with the “+” button.",
                    "列表里没有 Meldow？点「+」添加。",
                )
            }),
            ..base
        },
    }
}

/// `Meldow Test.app` for its own backend. A bare development binary is in no bundle.
fn app_bundle(executable: &Path) -> Option<PathBuf> {
    let app = executable.ancestors().nth(3)?;
    app.extension().is_some_and(|e| e == "app").then(|| app.to_path_buf())
}

/// The guide on the screen. A new one takes its place under the next number, so
/// whoever still works for an older one stops.
#[derive(Clone, Copy)]
struct Guide {
    number: u64,
    /// The grant it leads to, until it ends.
    kind: Option<PermissionKind>,
    confirmed: Option<Instant>,
}
static CURRENT: Mutex<Guide> = Mutex::new(Guide {
    number: 0,
    kind: None,
    confirmed: None,
});
/// How long a confirmation stays before the list for the next grant opens.
const CONFIRMATION: Duration = Duration::from_millis(900);

fn current() -> MutexGuard<'static, Guide> {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Returns the number of the new guide and the guide it replaces.
fn begin(kind: PermissionKind) -> (u64, Guide) {
    let mut current = current();
    let previous = *current;
    *current = Guide {
        number: previous.number + 1,
        kind: Some(kind),
        confirmed: None,
    };
    (current.number, previous)
}

fn is_open(number: u64) -> bool {
    let current = current();
    current.number == number && current.kind.is_some()
}

fn confirm(number: u64) {
    native::finish(number);
    let mut current = current();
    if current.number == number {
        current.confirmed = Some(Instant::now());
    }
}

/// Returns whether this guide was still open.
fn end(number: u64) -> bool {
    let mut current = current();
    current.number == number && current.kind.take().is_some()
}

extern "C" fn closed(number: u64) {
    end(number);
}

/// Opens the list at `url` and guides the person from there. Blocks until
/// System Settings accepted the address.
pub(crate) fn open(node: &Node, kind: PermissionKind, url: &str) -> std::io::Result<()> {
    // From here on the previous guide leaves the return to Meldow to this one.
    let (guide, previous) = begin(kind);
    // The interface can learn of a grant before the guide for it does.
    let confirmed = previous.confirmed.or_else(|| {
        let granted = crate::agent_api::permission_state(node, previous.kind?) == PermissionState::Granted;
        granted.then(|| {
            native::finish(previous.number);
            Instant::now()
        })
    });
    if let Some(rest) = confirmed.and_then(|at| CONFIRMATION.checked_sub(at.elapsed())) {
        std::thread::sleep(rest);
    }
    let shown = show(node, kind, url, guide);
    if !matches!(shown, Ok(true)) {
        end(guide);
        native::close(previous.number);
    }
    shown.map(|_| ())
}

/// Returns whether there is something to guide the person through.
fn show(node: &Node, kind: PermissionKind, url: &str, guide: u64) -> std::io::Result<bool> {
    let status = Command::new("/usr/bin/open").arg(url).status()?;
    if !status.success() {
        return Err(std::io::Error::other(format!("System Settings did not open: {status}")));
    }
    let Some(app) = app_bundle(&std::env::current_exe()?) else {
        return Ok(false);
    };
    if crate::agent_api::permission_state(node, kind) == PermissionState::Granted {
        return Ok(false);
    }
    let step = step_now(kind);
    let (watched, bundle) = (Arc::downgrade(&node.inner), app.clone());
    std::thread::Builder::new()
        .name("oink-permission-guide".into())
        .spawn(move || watch(watched, kind, guide, step, &bundle))?;
    present(node, guide, kind, step, &app);
    Ok(true)
}

/// Shows the way to the grant from here, unless a newer guide has taken over.
fn present(node: &Node, guide: u64, kind: PermissionKind, step: Step, app: &Path) {
    let text = text(kind, step, macos_version(), node.interface_language());
    let current = current();
    if current.number == guide {
        tracing::info!(?kind, ?step, "permission guide shown");
        native::show(guide, app, &text);
    }
}

fn alive(node: &Weak<Inner>) -> Option<Node> {
    node.upgrade().map(|inner| Node { inner })
}

fn watch(node: Weak<Inner>, kind: PermissionKind, guide: u64, mut step: Step, app: &Path) {
    let started = Instant::now();
    let mut looked = started;
    loop {
        std::thread::sleep(Duration::from_millis(250));
        if !is_open(guide) {
            return;
        }
        // Only System Settings can change the answer, and the guide shows while
        // it is in front. Some answers need a new process, so look rarely else.
        let pause = if native::showing() { 600 } else { 3000 };
        if looked.elapsed() < Duration::from_millis(pause) {
            continue;
        }
        looked = Instant::now();
        let Some(node) = alive(&node) else { return };
        if crate::agent_api::permission_state(&node, kind) == PermissionState::Granted {
            tracing::info!(?kind, seconds = started.elapsed().as_secs(), "permission granted");
            confirm(guide);
            // The interface answers this with the request for the next one.
            crate::agent_api::publish_permissions(&node);
            break;
        }
        // Another button than the described one was used.
        let now = step_now(kind);
        if step != now {
            step = now;
            present(&node, guide, kind, step, app);
        }
    }
    // Screen Recording ends with a question of macOS that has to be read.
    let stay = if kind == PermissionKind::ScreenRecording {
        4000
    } else {
        1500
    };
    std::thread::sleep(Duration::from_millis(stay));
    if end(guide) {
        native::close(guide);
        if let Some(node) = alive(&node) {
            node.emit(ApiEvent::ShowWindow);
        }
    }
}

/// Publishes the answer to an alert as soon as macOS reports it. The regular
/// observers look only every few seconds or when Meldow gets the focus back.
pub(crate) fn await_answer(node: &Node, kind: PermissionKind, before: PermissionState) {
    let node = Arc::downgrade(&node.inner);
    let watcher = std::thread::Builder::new()
        .name("oink-permission-answer".into())
        .spawn(move || {
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(120) {
                std::thread::sleep(Duration::from_millis(250));
                let Some(node) = alive(&node) else { return };
                if crate::agent_api::permission_state(&node, kind) != before {
                    crate::agent_api::publish_permissions(&node);
                    return;
                }
            }
        });
    if let Err(error) = watcher {
        tracing::warn!(%error, "permission answer is left to the regular observers");
    }
}

/// `native/permission-guide.m`. Every call returns at once and does its work on
/// the main thread.
mod native {
    use super::*;

    #[repr(C)]
    struct RawText {
        title: *const c_char,
        steps: *const c_char,
        scenes: [u8; 5],
        drag: *const c_char,
        hint: *const c_char,
        late_hint: *const c_char,
        dropped: *const c_char,
        missed: *const c_char,
        done: *const c_char,
        done_hint: *const c_char,
        close: *const c_char,
    }
    unsafe extern "C" {
        fn oink_permission_guide_show(guide: u64, app: *const c_char, text: *const RawText, closed: extern "C" fn(u64));
        fn oink_permission_guide_finish(guide: u64);
        fn oink_permission_guide_close(guide: u64);
        fn oink_permission_guide_showing() -> bool;
        #[cfg(test)]
        pub(super) fn oink_permission_guide_origin(
            settings: objc2_foundation::NSRect,
            visible: objc2_foundation::NSRect,
            size: objc2_foundation::NSSize,
            beside: bool,
        ) -> objc2_foundation::NSPoint;
        #[cfg(test)]
        pub(super) fn oink_permission_guide_scene(dialog: objc2_foundation::NSSize) -> std::ffi::c_int;
    }

    pub(super) fn show(guide: u64, app: &Path, text: &Text) {
        let Ok(app) = CString::new(app.as_os_str().as_bytes()) else {
            return;
        };
        let own = |value: Option<&str>| value.map(|value| CString::new(value).expect("guide text without NUL"));
        let strings = [
            own(Some(text.title)),
            own(text.steps),
            own(text.drag),
            own(text.hint),
            own(text.late_hint),
            own(text.dropped),
            own(text.missed),
            own(Some(text.done)),
            own(text.done_hint),
            own(Some(text.close)),
        ];
        let [
            title,
            steps,
            drag,
            hint,
            late_hint,
            dropped,
            missed,
            done,
            done_hint,
            close,
        ] = strings
            .each_ref()
            .map(|s| s.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()));
        let raw = RawText {
            title,
            steps,
            scenes: text.scenes,
            drag,
            hint,
            late_hint,
            dropped,
            missed,
            done,
            done_hint,
            close,
        };
        // SAFETY: Every pointer is NULL or a NUL-terminated string that lives
        // through the call, which copies them. `closed` is a static function.
        unsafe { oink_permission_guide_show(guide, app.as_ptr(), &raw, closed) }
    }
    pub(super) fn finish(guide: u64) {
        // SAFETY: Posts work for the numbered guide to the main queue.
        unsafe { oink_permission_guide_finish(guide) }
    }
    pub(super) fn close(guide: u64) {
        // SAFETY: Posts work for the numbered guide to the main queue.
        unsafe { oink_permission_guide_close(guide) }
    }
    pub(super) fn showing() -> bool {
        // SAFETY: Reads one atomic.
        unsafe { oink_permission_guide_showing() }
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use PermissionKind::*;
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    #[test]
    fn one_accessibility_grant_covers_input_monitoring() {
        assert_eq!(granted_by(InputMonitoring), Accessibility);
        for kind in [Accessibility, ScreenRecording, LocalNetwork, AudioCapture, Microphone] {
            assert_eq!(granted_by(kind), kind);
        }
    }

    #[test]
    fn lists_take_a_drop_until_macos_27_3() {
        for macos in [(14, 2), (15, 7), (26, 6), (27, 0), (27, 2)] {
            assert_eq!(step(Accessibility, macos, false), Step::Drop, "{macos:?}");
            assert_eq!(step(ScreenRecording, macos, false), Step::Drop, "{macos:?}");
        }
        for macos in [(27, 3), (27, 10), (28, 0)] {
            assert_eq!(step(Accessibility, macos, false), Step::Add, "{macos:?}");
            assert_eq!(step(ScreenRecording, macos, false), Step::Add, "{macos:?}");
            // Access to chosen apps only is widened, and it is no business of the other lists.
            assert_eq!(step(Accessibility, macos, true), Step::Widen, "{macos:?}");
            assert_eq!(step(ScreenRecording, macos, true), Step::Add, "{macos:?}");
        }
        for macos in [(14, 2), (26, 6), (27, 3)] {
            for kind in [LocalNetwork, AudioCapture, Microphone] {
                assert_eq!(step(kind, macos, true), Step::Switch, "{kind:?} {macos:?}");
            }
        }
    }

    #[test]
    fn every_guide_says_only_what_its_list_can_do() {
        for macos in [(14, 2), (26, 6), (27, 3)] {
            for kind in [Accessibility, ScreenRecording, LocalNetwork, AudioCapture, Microphone] {
                for chosen_apps in [false, macos >= ADD_ONLY] {
                    for language in [UiLanguage::English, UiLanguage::SimplifiedChinese] {
                        let step = step(kind, macos, chosen_apps);
                        let text = text(kind, step, macos, language);
                        let case = format!("{kind:?} {macos:?} {language:?}: {text:?}");
                        assert!(!text.done.is_empty() && !text.close.is_empty(), "{case}");
                        assert_eq!(text.drag.is_some(), matches!(step, Step::Drop | Step::Add), "{case}");
                        assert_eq!(text.dropped.is_some(), text.drag.is_some(), "{case}");
                        assert_eq!(text.missed.is_some(), text.drag.is_some(), "{case}");
                        assert_eq!(text.steps.is_some(), matches!(step, Step::Add | Step::Widen), "{case}");
                        // Every step is the current one at some point, in order.
                        let mut marked = text.scenes.to_vec();
                        marked.dedup();
                        let steps = text.steps.map_or(1, |steps| steps.lines().count());
                        assert_eq!(marked, (0..steps as u8).collect::<Vec<_>>(), "{case}");
                        // Screen Recording is the one grant after which macOS offers a restart.
                        let later = case.contains("「以后」") || case.contains("choose Later");
                        assert_eq!(later, kind == ScreenRecording, "{case}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_current_step_follows_the_dialog_in_front() {
        // SAFETY: Pure arithmetic on values.
        let scene = |w, h| unsafe { native::oink_permission_guide_scene(NSSize::new(w, h)) };
        let [_, choose, scope, notices, confirm] = [0, 1, 2, 3, 4];
        // As measured on macOS 27.3.
        assert_eq!(scene(540., 338.), scope);
        assert_eq!(scene(540., 937.), notices);
        assert_eq!(scene(260., 337.), confirm);
        // The notices are cut to the height of a small screen, and a file picker is resizable.
        assert_eq!(scene(540., 700.), notices);
        assert_eq!(scene(800., 448.), choose);
        assert_eq!(scene(640., 900.), choose);
    }

    #[test]
    fn only_a_bundled_backend_can_be_added_to_a_list() {
        assert_eq!(
            app_bundle(Path::new("/Applications/Meldow Test.app/Contents/MacOS/meldow-backend")),
            Some("/Applications/Meldow Test.app".into())
        );
        assert_eq!(app_bundle(Path::new("/work/target/release/meldow-backend")), None);
        assert_eq!(app_bundle(Path::new("/meldow-backend")), None);
    }

    #[test]
    fn an_older_guide_cannot_end_the_current_one() {
        let (first, _) = begin(LocalNetwork);
        assert!(is_open(first));
        let (second, previous) = begin(Accessibility);
        assert_eq!((previous.number, previous.kind), (first, Some(LocalNetwork)));
        closed(first);
        assert!(!is_open(first) && is_open(second));
        assert!(!end(first));
        // Only the guide that ends itself brings Meldow back to the front.
        assert!(end(second));
        assert!(!end(second) && !is_open(second));
        // An ended guide has no grant left to confirm for the next one.
        assert_eq!(begin(ScreenRecording).1.kind, None);
    }

    #[test]
    fn the_window_stays_below_the_list_and_on_the_screen() {
        // Centered below the content area, right of the sidebar.
        let point = origin(rect(300., 400., 715., 500.), SCREEN, 130., false);
        assert_eq!((point.x, point.y), (543., 260.));
        // System Settings reaches the lower edge: cover it, but stay above the Dock.
        let point = origin(rect(300., 80., 715., 800.), SCREEN, 130., false);
        assert_eq!(point.y, 78.);
        // Partly outside on either side, also on a screen left of the primary one.
        for (settings, visible) in [
            (rect(1200., 400., 715., 500.), SCREEN),
            (rect(-600., 400., 715., 500.), SCREEN),
            (rect(-1900., 300., 715., 500.), rect(-1920., 0., 1920., 1080.)),
        ] {
            let point = origin(settings, visible, 130., false);
            assert!(point.x >= visible.origin.x + 8.);
            assert!(point.x + 452. <= visible.origin.x + visible.size.width - 8.);
        }
    }

    #[test]
    fn the_steps_stay_beside_the_dialogs() {
        // On the right, level with the title bar.
        let point = origin(rect(200., 250., 740., 625.), SCREEN, 330., true);
        assert_eq!((point.x, point.y), (950., 545.));
        // No room there, so on the left.
        let point = origin(rect(700., 250., 740., 625.), SCREEN, 330., true);
        assert_eq!(point.x, 700. - 10. - 304.);
        // A small screen has no room on either side. The guide covers an edge of
        // System Settings then, and the dialogs, 540 wide in its middle, stay free.
        let small = rect(0., 70., 1280., 700.);
        for x in [0., 100., 270., 400., 540.] {
            let point = origin(rect(x, 120., 740., 625.), small, 330., true);
            assert!(point.x >= 8. && point.x + 304. <= 1272., "{x}");
            assert!(point.x >= x + 640. || point.x + 304. <= x + 100., "{x}: {}", point.x);
        }
    }

    const SCREEN: NSRect = rect(0., 70., 1470., 850.);
    const fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
    }
    fn origin(settings: NSRect, visible: NSRect, height: f64, beside: bool) -> NSPoint {
        let size = NSSize::new(if beside { 304. } else { 452. }, height);
        // SAFETY: Pure arithmetic on values.
        unsafe { native::oink_permission_guide_origin(settings, visible, size, beside) }
    }
}
