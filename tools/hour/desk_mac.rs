//! The programs of the Mac, and what they show.
use super::*;

/// The PC's Control key arrives as Command.
pub(super) const COMMAND: KeyCode = KeyCode::LEFT_CTRL;
pub(super) const LINE: &str = "\n";

/// What the accessibility interface says about the text of a window.
fn ask(what: &str, w: &WindowInfo, more: &[&str]) -> Value {
    let (pid, title) = (w.pid.to_string(), w.title.get(..3).unwrap_or_default());
    let output = std::process::Command::new(std::env::var_os("TRIAL_ASK").unwrap())
        .args([what, &pid, title])
        .args(more)
        .output()
        .unwrap();
    serde_json::from_slice(&output.stdout).unwrap_or(Value::Null)
}

pub(super) fn text(w: &WindowInfo) -> String {
    ask("text", w, &[]).as_str().unwrap_or_default().to_owned()
}

pub(super) fn write(w: &WindowInfo, text: &str) {
    let said = ask("write", w, &[text]);
    if said != json!(0) {
        println!("   the text is not taken: {said}");
    }
}

pub(super) fn chosen(w: &WindowInfo) -> String {
    ask("chosen", w, &[]).as_str().unwrap_or_default().to_owned()
}

/// Where a word stands on the screen.
pub(super) fn place(w: &WindowInfo, word: &str) -> Option<WindowRect> {
    let from = text(w).find(word)?;
    rect_of(&ask("place", w, &[&from.to_string(), &word.len().to_string()]))
}

/// An entry of the menu that is open.
pub(super) fn entry(w: &WindowInfo, name: &str) -> Option<WindowRect> {
    let menu = over_it(w).first().copied()?;
    let r = [menu.x, menu.y, menu.width, menu.height].map(|v| v.to_string());
    rect_of(&look(&["under", &r[0], &r[1], &r[2], &r[3], name]))
}

pub(super) fn down() -> Vec<&'static str> {
    let state = CGEventSourceStateID::CombinedSessionState;
    let flags = CGEventSource::flags_state(state).0;
    let keys = [
        (0x2_0000, "Shift"),
        (0x4_0000, "Control"),
        (0x8_0000, "Option"),
        (0x10_0000, "Command"),
    ];
    let mut down = Vec::new();
    for (bit, name) in keys {
        if flags & bit != 0 {
            down.push(name);
        }
    }
    let buttons = [
        (CGMouseButton::Left, "left button"),
        (CGMouseButton::Right, "right button"),
    ];
    for (button, name) in buttons {
        if CGEventSource::button_state(CGEventSourceStateID::CombinedSessionState, button) {
            down.push(name);
        }
    }
    down
}

/// A letter on the Mac's own keyboard.
pub(super) fn own_letter(letter: char) {
    let place: u16 = if letter == 'o' { 0x1F } else { 0x2E };
    for pressed in [true, false] {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
        let event = CGEvent::new_keyboard_event(source.as_deref(), place, pressed).unwrap();
        CGEvent::set_flags(Some(&event), CGEventFlags(0));
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        pause(40);
    }
}

/// The Mac's own mouse. As with a real one, an event is where the system has its pointer.
fn own(ty: CGEventType, dx: f64, dy: f64) {
    let here = Hand::here();
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
    let at = NSPoint::new(here.x, here.y);
    let event = CGEvent::new_mouse_event(source.as_deref(), ty, at, CGMouseButton::Left).unwrap();
    CGEvent::set_double_value_field(Some(&event), CGEventField::MouseEventDeltaX, dx);
    CGEvent::set_double_value_field(Some(&event), CGEventField::MouseEventDeltaY, dy);
    if ty != CGEventType::MouseMoved {
        CGEvent::set_integer_value_field(Some(&event), CGEventField::MouseEventClickState, 1);
    }
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
    pause(8);
}

pub(super) fn own_move(_: &mut Trial, dx: f64, dy: f64) {
    own(CGEventType::MouseMoved, dx, dy);
}

pub(super) fn own_click(t: &mut Trial) {
    println!("   the Mac has its pointer at {:?}, the hand was last at {:?}", Hand::here(), t.hand.at);
    own(CGEventType::LeftMouseDown, 0., 0.);
    pause(40);
    own(CGEventType::LeftMouseUp, 0., 0.);
}

pub(super) fn first_look(_: &mut Trial, _: &WindowInfo) {}

/// GitHub's Mac falls back to a small screen when another one comes.
pub(super) fn settle(t: &mut Trial) {
    t.whole_screen();
    t.hand.home();
}

pub(super) fn open() -> Option<[WindowInfo; 3]> {
    let home = std::env::var("TRIAL_HOME").unwrap();
    let folder = PathBuf::from(&home).join("documents");
    std::fs::create_dir_all(&folder).unwrap();
    for name in ["One", "Two"] {
        std::fs::write(folder.join(format!("{name}.txt")), name).unwrap();
    }
    let page = folder.join("page.html");
    std::fs::write(&page, PAGE).unwrap();
    println!(
        "   {}",
        sh(&format!(
            "open -F -a TextEdit '{0}/One.txt' '{0}/Two.txt'; open -na 'Google Chrome' --args '--user-data-dir={home}/chrome' \
             --no-first-run --no-default-browser-check --use-mock-keychain '--app=file://{1}'",
            folder.display(),
            page.display()
        ))
    );
    let all = wait(150_000, three);
    pause(2500);
    let there = capture::windows().unwrap_or_default().into_iter();
    println!("   windows: {:?}", there.map(|w| (w.app_name, w.title)).collect::<Vec<_>>());
    all
}
