//! Throwaway: the keyboard of a PC that this test plays, while the PC shows windows of this Mac.
use super::*;
use oink_foundation::input::Disposition;

const TAB: KeyCode = KeyCode::keyboard(0x2b);
const LETTER_C: KeyCode = KeyCode::keyboard(0x06);
const TAP: [&str; 2] = ["Option down", "Option up"];
const ROUNDS: usize = 3;

/// The name and the key table that a PC starts with.
pub(super) fn as_windows(folder: &std::path::Path, name: &str) {
    let mut config = crate::config::AgentConfig::load_from(folder).unwrap();
    config
        .update(|settings| {
            settings.device_name = Some(name.into());
            settings.input_transform = oink_foundation::input_transform::InputTransform::initial("windows");
        })
        .unwrap();
}

/// Another program of the Mac that hears its keys. One tap of Option opens its panel.
struct Ear {
    program: std::process::Child,
    file: PathBuf,
}

impl Drop for Ear {
    fn drop(&mut self) {
        let _ = self.program.kill();
        let _ = self.program.wait();
    }
}

impl Ear {
    fn new() -> Self {
        let file = std::env::temp_dir().join("trial-ear.txt");
        let _ = std::fs::remove_file(&file);
        let program = std::process::Command::new(std::env::var_os("TRIAL_EAR").unwrap())
            .arg(&file)
            .spawn()
            .unwrap();
        let ear = Self { program, file };
        let hears = wait(10_000, || ear.lines().first().map(|line| line["hears"] == true));
        if hears != Some(true) {
            found("the ear hears", json!({"right": false, "saw": hears}));
        }
        pause(300);
        ear
    }

    fn lines(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(&self.file).unwrap_or_default();
        text.lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    fn mark(&self) -> usize {
        self.lines().len()
    }

    /// The keys of the Mac since then.
    fn keys(&self, from: usize) -> Vec<String> {
        let lines = self.lines();
        let since = lines.iter().skip(from);
        since
            .filter_map(|line| {
                let name: String = match line["key"].as_u64()? {
                    58 | 61 => "Option".into(),
                    59 | 62 => "Control".into(),
                    56 | 60 => "Shift".into(),
                    54 | 55 => "Command".into(),
                    code => format!("key {code}"),
                };
                Some(format!("{name} {}", if line["down"] == true { "down" } else { "up" }))
            })
            .collect()
    }

    /// The last change of the panel since then: where it is open now, or that it is closed.
    fn panel(&self, from: usize) -> Option<Option<WindowRect>> {
        let lines = self.lines();
        let mut since = lines.iter().skip(from).rev();
        since.find(|line| !line["panel"].is_null()).map(rect_of)
    }
}

/// A key of the PC goes down or comes up. Says whether the programs of the PC get it.
fn feed(t: &Trial, code: KeyCode, pressed: bool) -> bool {
    let taken = t.a.input.feed(&CapturedEvent {
        physical: true,
        event: InputEvent::Key { code, pressed },
        source: SourceKind::Keyboard,
        time_us: 0,
        cursor: None,
    });
    taken == Disposition::Pass
}

fn tap(t: &Trial, code: KeyCode) -> Vec<bool> {
    let down = feed(t, code, true);
    pause(70);
    let up = feed(t, code, false);
    pause(50);
    vec![down, up]
}

fn typed(t: &Trial, word: &str) -> Vec<bool> {
    let letters = word
        .bytes()
        .map(|letter| KeyCode::keyboard(u16::from(letter - b'a') + 4));
    letters.flat_map(|letter| tap(t, letter)).collect()
}

/// The modifiers that are down on the Mac.
fn held() -> u64 {
    CGEventSource::flags_state(CGEventSourceStateID::CombinedSessionState).0 & 0x1e_0000
}

fn window(title: &str) -> Option<WindowInfo> {
    let mut all = capture::windows().unwrap_or_default().into_iter();
    all.find(|w| w.title.starts_with(title))
}

/// Types a word on the PC. The text of the window has to be the old one with the word at its end.
fn write(t: &Trial, what: &str, round: usize, one: &Given, word: &str) {
    let wanted = text(&one.window, "One") + word;
    typed(t, word);
    let there = wait(2500, || (text(&one.window, "One") == wanted).then_some(()));
    let saw = text(&one.window, "One");
    found(
        what,
        json!({"right": there.is_some(), "round": round, "expected": wanted, "saw": saw}),
    );
}

async fn tell(t: &Trial, id: &str, (width, height): (u32, u32), covers: bool) {
    let size = ViewerSize {
        width,
        height,
        scale: 1.,
        refresh_hz: 60,
    };
    let (x, y) = if covers { (0., 0.) } else { (80., 60.) };
    let place = WindowRect {
        x,
        y,
        width: f64::from(width),
        height: f64::from(height),
    };
    let id = id.to_owned();
    let told = api(&t.a.node, move |node| {
        (
            node.window_share_viewer_size(id.clone(), size),
            node.window_share_viewer_place(id, place, covers),
        )
    });
    println!("   the viewer has {width}x{height} now: {:?}", told.await);
}

/// The viewer fills the screen of the PC. The window keeps a size of its own, and the panel of
/// another program has to open where the person sees it.
async fn full_screen(t: &mut Trial) {
    println!("== full screen");
    let unseen = screens().into_iter().find(|(name, _)| name.ends_with("primary false"));
    let (Some(w), Some((_, screen))) = (window("Fixed"), unseen) else {
        found(
            "full screen",
            json!({"right": false, "saw": "no window or no unseen screen"}),
        );
        return;
    };
    let Some(given) = t.give(&w) else {
        return;
    };
    t.front(&given.id);
    let corner = WindowRect {
        x: screen.x + screen.w - 1200.,
        y: screen.y + screen.h - 4. - 620.,
        width: 1200.,
        height: 620.,
    };
    let ear = Ear::new();
    for round in 1..=ROUNDS {
        tell(t, &given.id, (1600, 1000), true).await;
        pause(4000);
        let stands = frame(&w);
        found(
            "full screen: the window stands in its corner",
            json!({
                "right": stands.is_some_and(|now| near(now, corner)), "round": round, "expected": four(corner),
                "saw": stands.map(four),
            }),
        );
        t.click(&given.id, 600., 300.);
        let mark = ear.mark();
        tap(t, KeyCode::LEFT_ALT);
        let panel = wait(2000, || ear.panel(mark).flatten());
        // Its picture is on its way to the PC.
        pause(2500);
        let (heard, stands) = (ear.keys(mark), frame(&w));
        let inside = panel.zip(stands).is_some_and(|(p, w)| {
            p.x >= w.x && p.y >= w.y && p.x + p.width <= w.x + w.width && p.y + p.height <= w.y + w.height
        });
        found(
            "full screen: one tap of Option opens a panel inside the window",
            json!({
                "right": inside && heard == TAP, "round": round, "expected": TAP, "heard": heard,
                "panel": panel.map(four), "window": stands.map(four), "pointer": format!("{:?}", Hand::here()),
            }),
        );
        t.show(&format!("panel-{round}"), &given.id);
        tap(t, KeyCode::LEFT_ALT);
        pause(700);
        tell(t, &given.id, (1200, 620), false).await;
        pause(1500);
    }
    drop(ear);
    t.close("the window with its own size goes home", &given).await;
}

/// The pointer lies beside the picture. The picture has the keyboard all the same.
fn beside(t: &Trial, one: &Given) {
    println!("== the pointer beside the picture");
    let ear = Ear::new();
    let words = [("hello", "outside"), ("second", "beside"), ("third", "distant")];
    for (n, (inside, outside)) in words.into_iter().enumerate() {
        let round = n + 1;
        t.front(&one.id);
        t.click(&one.id, 200., 200.);
        write(t, "typing with the pointer in the picture", round, one, inside);
        t.over(&one.id, 1320., 840.);
        pause(400);
        let mark = ear.mark();
        let passed = tap(t, KeyCode::LEFT_ALT);
        let panel = wait(2000, || ear.panel(mark).flatten());
        let heard = ear.keys(mark);
        found(
            "one tap of Option with the pointer beside the picture",
            json!({
                "right": heard == TAP && panel.is_some(), "round": round, "expected": TAP, "heard": heard,
                "panel": panel.map(four), "passed_on_the_pc": passed,
            }),
        );
        write(t, "typing with the pointer beside the picture", round, one, outside);
        let mark = ear.mark();
        tap(t, KeyCode::LEFT_ALT);
        let closed = wait(2000, || ear.panel(mark).filter(Option::is_none));
        found(
            "the second tap closes the panel",
            json!({"right": closed.is_some(), "round": round, "expected": TAP, "heard": ear.keys(mark)}),
        );
    }
}

/// The person clicks on another window of the PC. The Mac hears nothing of the keys after that.
fn elsewhere(t: &Trial, one: &Given, ear: &Ear, round: usize) {
    println!("== a click elsewhere on the PC");
    t.front(&one.id);
    t.click(&one.id, 200., 200.);
    t.over(&one.id, 1320., 840.);
    pause(400);
    let before = text(&one.window, "One");
    let mark = ear.mark();
    t.press(MouseButton::Left, true);
    t.wish(|wishes| wishes.front = Some("another program".into()));
    pause(60);
    t.press(MouseButton::Left, false);
    pause(400);
    let mut passed = typed(t, "away");
    passed.extend(tap(t, KeyCode::LEFT_ALT));
    passed.push(feed(t, KeyCode::LEFT_CTRL, true));
    pause(50);
    passed.extend(tap(t, LETTER_C));
    passed.push(feed(t, KeyCode::LEFT_CTRL, false));
    pause(800);
    let (heard, after) = (ear.keys(mark), text(&one.window, "One"));
    let right = heard.is_empty() && after == before && passed.iter().all(|passed| *passed) && held() == 0;
    found(
        "a click elsewhere takes the keyboard along",
        json!({
            "right": right, "round": round, "expected": "nothing on the Mac, all of it on the PC", "heard": heard,
            "passed_on_the_pc": passed, "text_is_the_same": after == before, "held_on_the_mac": held(),
        }),
    );
}

/// Alt+Tab on the PC, out of the picture. Option goes down on the Mac and may not come up alone.
fn another_window(t: &Trial, one: &Given, ear: &Ear, round: usize) {
    println!("== Alt+Tab");
    t.front(&one.id);
    t.click(&one.id, 200., 200.);
    let mark = ear.mark();
    t.a.input.take_injected();
    let mut pc = Vec::new();
    for (code, pressed, ms) in [
        (KeyCode::LEFT_ALT, true, 90),
        (TAB, true, 60),
        (TAB, false, 60),
        (KeyCode::LEFT_ALT, false, 700),
    ] {
        let passed = feed(t, code, pressed);
        pause(ms);
        for event in t.a.input.take_injected() {
            if let InjectEvent::Key { code, pressed } = event {
                pc.push((code, pressed));
            }
        }
        if passed {
            pc.push((code, pressed));
        }
        if code == TAB && pressed {
            // The list of windows of the PC takes the focus from the picture.
            t.wish(|wishes| wishes.front = Some("another program".into()));
            pause(150);
        }
    }
    let (heard, panel) = (ear.keys(mark), ear.panel(mark));
    let masked = ["Option down", "Control down", "Control up", "Option up"];
    let expected = [
        (KeyCode::LEFT_ALT, true),
        (TAB, true),
        (TAB, false),
        (KeyCode::LEFT_ALT, false),
    ];
    found(
        "Alt+Tab leaves no lone tap of Option on the Mac",
        json!({
            "right": heard == masked && panel.is_none() && held() == 0, "round": round, "expected": masked,
            "heard": heard,
            "panel": panel.map(|open| open.map(four)), "held_on_the_mac": held(),
        }),
    );
    found(
        "the PC gets Alt+Tab",
        json!({
            "right": pc == expected, "round": round, "expected": format!("{expected:?}"), "saw": format!("{pc:?}"),
        }),
    );
}

/// The person has typed in a picture and drags another window of the Mac over, with the PC's mouse
/// and a key of the PC that is held from the start.
fn drag_with_a_key(t: &Trial, one: &Given, round: usize) -> Option<Given> {
    println!("== a window drag with a held key after typing in a picture");
    let set = call("set_input_settings", json!({"settings": {"window_drag": "key_held"}}));
    println!("   the setting: {:?}", set.err());
    t.front(&one.id);
    t.click(&one.id, 200., 200.);
    write(t, "typing before the drag", round, one, "again");
    let local = || matches!(t.a.input.mode(), Some(CaptureMode::Local));
    for _ in 0..200 {
        if !local() {
            break;
        }
        t.turn(-14., 0.);
    }
    let two = window("Two")?;
    let before = frame(&two)?;
    // Not on the title: with this key held it opens a menu there.
    let reached = t.far(Point::new(before.x + before.width * 0.3, before.y + 14.));
    pause(150);
    feed(t, KeyCode::RIGHT_CTRL, true);
    pause(80);
    t.press(MouseButton::Left, true);
    pause(90);
    let edge = t.hand.screen.x + t.hand.screen.w - 1.;
    t.far(Point::new(edge, t.height));
    let at_edge = frame(&two);
    let began = Instant::now();
    for _ in 0..45 {
        t.turn(8., 0.);
    }
    let over = wait(1500, || local().then(Instant::now));
    let arrived = wait(3000, || t.seen.arrived(began));
    for _ in 0..80 {
        t.turn(3., 2.);
        pause(10);
    }
    let let_go = Instant::now();
    t.press(MouseButton::Left, false);
    feed(t, KeyCode::RIGHT_CTRL, false);
    t.arrival(
        &format!("drag-with-a-held-key-{round}"),
        &two,
        before,
        arrived,
        (began, over, let_go),
        json!({"title_bar_reached": reached, "at_the_edge": at_edge.map(four)}),
    )
}

/// Two empty texts and the application with a size of its own. Says where that one keeps its record.
fn open() -> PathBuf {
    let folder = PathBuf::from(std::env::var("TRIAL_HOME").unwrap()).join("documents");
    std::fs::create_dir_all(&folder).unwrap();
    for name in ["One", "Two"] {
        std::fs::write(folder.join(format!("{name}.txt")), "").unwrap();
    }
    let record = folder.join("record.txt");
    let fixed = std::env::var("TRIAL_FIXED").unwrap();
    sh(&format!(
        "open -a TextEdit '{0}/One.txt' '{0}/Two.txt'; open '{fixed}' --args '{1}'",
        folder.display(),
        record.display()
    ));
    let all = ["One", "Two", "Fixed"];
    if wait(90_000, || all.iter().all(|title| window(title).is_some()).then_some(())).is_none() {
        picture("no-window");
        println!("   the Mac shows {:?}", capture::windows());
    }
    pause(2500);
    record
}

pub(super) async fn run(t: &mut Trial) {
    let record = open();
    t.whole_screen();
    t.spread();
    let Some(host) = unseen(t) else {
        return;
    };
    t.whole_screen();
    t.spread();
    println!("   windows: {:?}", capture::windows());
    t.hand.home();
    t.over_there();
    picture("start");
    full_screen(t).await;
    let told = std::fs::read_to_string(record).unwrap_or_default();
    println!("   the window with its own size went {}", told.replace('\n', ", "));
    if let Some(one) = window("One").and_then(|w| t.give(&w)) {
        beside(t, &one);
        let ear = Ear::new();
        for round in 1..=ROUNDS {
            elsewhere(t, &one, &ear, round);
        }
        for round in 1..=ROUNDS {
            another_window(t, &one, &ear, round);
        }
        drop(ear);
        for round in 1..=ROUNDS {
            let two = drag_with_a_key(t, &one, round);
            found(
                "no modifier stays down on the Mac",
                json!({"right": held() == 0, "round": round, "saw": held()}),
            );
            if let Some(two) = &two {
                t.close("the dragged window goes home", two).await;
            }
        }
        t.close("the first window goes home", &one).await;
    }
    pause(1500);
    put_away(&host);
    picture("end");
}
