//! The programs of the PC, and what they show.
use super::*;
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetMenuItemCount, GetMenuItemRect, GetMenuStringW, HMENU, MF_BYPOSITION, SendMessageW, WM_GETTEXT,
    WM_GETTEXTLENGTH, WM_SETTEXT,
};

/// The Mac's Command key arrives as Control.
pub(super) const COMMAND: KeyCode = KeyCode::LEFT_GUI;
pub(super) const LINE: &str = "\r\n";
const EM_GETSEL: u32 = 0xB0;
const EM_SETSEL: u32 = 0xB1;
const EM_POSFROMCHAR: u32 = 0xD6;
const MN_GETHMENU: u32 = 0x1E1;

fn ask(window: HWND, message: u32, w: usize, l: isize) -> isize {
    // SAFETY: these messages carry numbers, or a text of the caller that lives until the answer.
    unsafe { SendMessageW(window, message, Some(WPARAM(w)), Some(LPARAM(l))) }.0
}

fn edit(w: &WindowInfo) -> Option<HWND> {
    // SAFETY: the call only looks for a window.
    unsafe { FindWindowExW(Some(handle(w)), None, w!("Edit"), None) }.ok()
}

pub(super) fn text(w: &WindowInfo) -> String {
    let Some(edit) = edit(w) else {
        return String::new();
    };
    let mut words = vec![0u16; ask(edit, WM_GETTEXTLENGTH, 0, 0).max(0) as usize + 1];
    let length = ask(edit, WM_GETTEXT, words.len(), words.as_mut_ptr() as isize);
    String::from_utf16_lossy(&words[..length.clamp(0, words.len() as isize) as usize])
}

pub(super) fn write(w: &WindowInfo, text: &str) {
    if let Some(edit) = edit(w) {
        let words: Vec<u16> = text.encode_utf16().chain([0]).collect();
        ask(edit, WM_SETTEXT, 0, words.as_ptr() as isize);
        ask(edit, EM_SETSEL, 0, 0);
    }
}

pub(super) fn chosen(w: &WindowInfo) -> String {
    let range = edit(w).map_or(0, |edit| ask(edit, EM_GETSEL, 0, 0)) as usize;
    let (from, to) = (range & 0xffff, (range >> 16) & 0xffff);
    text(w).get(from..to).unwrap_or_default().to_owned()
}

/// Where a word stands on the screen. Another one has to follow it.
pub(super) fn place(w: &WindowInfo, word: &str) -> Option<WindowRect> {
    let edit = edit(w)?;
    let from = text(w).find(word)?;
    let at = |n: usize| {
        let place = ask(edit, EM_POSFROMCHAR, n, 0) as u32;
        let mut p = POINT {
            x: i32::from(place as u16 as i16),
            y: i32::from((place >> 16) as u16 as i16),
        };
        // SAFETY: the system changes this one point.
        unsafe { ClientToScreen(edit, &mut p) }.as_bool().then_some(p)
    };
    let (a, b) = (at(from)?, at(from + word.len())?);
    Some(WindowRect {
        x: a.x.into(),
        y: a.y.into(),
        width: (b.x - a.x).into(),
        height: 14.,
    })
}

/// An entry of the menu that is open.
pub(super) fn entry(_: &WindowInfo, name: &str) -> Option<WindowRect> {
    let mut popup = None;
    loop {
        // SAFETY: the calls only look for a window.
        let (next, shown) = unsafe {
            let next = FindWindowExW(None, popup, w!("#32768"), None).ok()?;
            (next, IsWindowVisible(next).as_bool())
        };
        popup = Some(next);
        if shown {
            break;
        }
    }
    let menu = HMENU(ask(popup?, MN_GETHMENU, 0, 0) as *mut core::ffi::c_void);
    // SAFETY: the calls only read, into locals.
    let count = unsafe { GetMenuItemCount(Some(menu)) };
    (0..count).find_map(|n| {
        let mut label = [0u16; 64];
        let mut r = RECT::default();
        // SAFETY: the calls only read, into locals.
        let (length, read) = unsafe {
            (
                GetMenuStringW(menu, n as u32, Some(&mut label), MF_BYPOSITION),
                GetMenuItemRect(None, menu, n as u32, &mut r).is_ok(),
            )
        };
        let label = String::from_utf16_lossy(&label[..length.max(0) as usize]).replace('&', "");
        (read && label.split('\t').next() == Some(name)).then(|| WindowRect {
            x: r.left.into(),
            y: r.top.into(),
            width: (r.right - r.left).into(),
            height: (r.bottom - r.top).into(),
        })
    })
}

pub(super) fn down() -> Vec<&'static str> {
    let all = [
        (0x01, "left button"),
        (0x02, "right button"),
        (0x08, "Backspace"),
        (0x10, "Shift"),
        (0x11, "Control"),
        (0x12, "Alt"),
        (0x5B, "Windows"),
    ];
    let down = all.into_iter().filter(|(key, _)| super::down(*key));
    down.map(|(_, name)| name).collect()
}

/// A letter on the PC's own keyboard.
pub(super) fn own_letter(letter: char) {
    let (key, place) = if letter == 'o' { (0x4F, 0x18) } else { (0x4D, 0x32) };
    for flags in [KEYBD_EVENT_FLAGS(0), KEYEVENTF_KEYUP] {
        let ki = KEYBDINPUT {
            wVk: VIRTUAL_KEY(key),
            wScan: place,
            dwFlags: flags,
            time: 0,
            dwExtraInfo: 0,
        };
        send(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki },
        });
        pause(40);
    }
}

pub(super) fn own_move(_: &mut Trial, dx: f64, dy: f64) {
    mouse(MOUSEEVENTF_MOVE, dx.round() as i32, dy.round() as i32);
}

pub(super) fn own_click(_: &mut Trial) {
    mouse(MOUSEEVENTF_LEFTDOWN, 0, 0);
    pause(40);
    mouse(MOUSEEVENTF_LEFTUP, 0, 0);
}

/// Pointer and window, read in the order of `Grab::find`, right after the first step of a drag. Each is
/// how far it is from where it stood before.
pub(super) fn first_look(t: &mut Trial, w: &WindowInfo) {
    let mut looks = Vec::new();
    let mut behind = 0;
    for _ in 0..20 {
        // SAFETY: an ordinary request for a window of another process.
        let _ = unsafe { SetForegroundWindow(handle(w)) };
        let Some(before) = frame(w) else { break };
        t.hand.go(Point::new(before.x + before.width * 0.5, before.y + 14.));
        pause(100);
        let press = Hand::here();
        mouse(MOUSEEVENTF_LEFTDOWN, 0, 0);
        pause(90);
        let mi = MOUSEINPUT {
            dx: 10,
            dy: 4,
            mouseData: 0,
            dwFlags: MOUSEEVENTF_MOVE,
            time: 0,
            dwExtraInfo: 0,
        };
        send(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi },
        });
        let sent = Instant::now();
        while Hand::here() == press && sent.elapsed() < Duration::from_millis(50) {
            std::hint::spin_loop();
        }
        let at = capture::left_drag_point();
        let there = at.and_then(|at| capture::window_at_point(at.0, at.1));
        pause(200);
        let later = frame(w);
        mouse(MOUSEEVENTF_MOVE, -10, -4);
        pause(60);
        mouse(MOUSEEVENTF_LEFTUP, 0, 0);
        pause(120);
        let pointer = at.map(|at| [at.0 - press.x, at.1 - press.y]);
        let [window, later] = [there.map(|w| w.rect), later].map(|r| r.map(|r| [r.x - before.x, r.y - before.y]));
        behind += u32::from(window.is_some() && window != pointer);
        looks.push(json!({"pointer": pointer, "window": window, "later": later}));
    }
    found(
        "measure: a window at the first step of a drag",
        json!({"behind_the_pointer": behind, "of": looks.len(), "looks": looks}),
    );
}

pub(super) fn settle(_: &mut Trial) {}

pub(super) fn open() -> Option<[WindowInfo; 3]> {
    let folder = PathBuf::from(std::env::var_os("TRIAL_OUT").unwrap()).join("documents");
    std::fs::create_dir_all(&folder).unwrap();
    for name in ["One", "Two"] {
        let file = folder.join(format!("{name}.txt"));
        std::fs::write(&file, name).unwrap();
        std::process::Command::new("notepad.exe").arg(&file).spawn().unwrap();
        pause(1500);
    }
    let page = folder.join("page.html");
    std::fs::write(&page, PAGE).unwrap();
    let browser = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";
    let started = std::process::Command::new(browser)
        .arg(format!("--user-data-dir={}", folder.join("profile").display()))
        .args(["--no-first-run", "--no-default-browser-check"])
        .arg(format!("--app=file:///{}", page.display().to_string().replace('\\', "/")))
        .spawn();
    println!("   browser: {:?}", started.map(|child| child.id()));
    let all = wait(30_000, three);
    pause(2500);
    all
}
