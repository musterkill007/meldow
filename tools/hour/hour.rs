//! Throwaway: an ordinary first hour with windows of the other computer. A person picks from a menu,
//! selects, copies and types, in three windows and with the mice and keyboards of both computers.
//! What counts is what the programs over there show afterwards.
use super::*;

mod desk;

const WORDS: &str = "alpha bravo charlie delta echo foxtrot golf hotel";
const BACKSPACE: KeyCode = KeyCode::keyboard(0x2a);
const ESCAPE: u16 = 0x29;
/// It writes into its title which rows are chosen, where the pointer is and what is typed.
const PAGE: &str = r#"<!doctype html><title>Page|</title><body style="margin:0;font:20px sans-serif;user-select:none">
<div id="rows"></div><script>
const chosen = new Set(); let at = '', typed = '';
function say() { document.title = `Page|rows ${[...chosen].sort().join(',')}|at ${at}|typed ${typed}|`; }
for (let n = 0; n < 12; n++) {
  const row = document.createElement('div');
  row.textContent = `row ${n}`; row.style = 'height:40px;line-height:40px;padding-left:20px';
  row.onclick = (e) => {
    if (!(e.metaKey || e.ctrlKey)) chosen.clear();
    chosen.add(n); say();
    for (const [m, other] of [...row.parentNode.children].entries()) other.style.background = chosen.has(m) ? '#8cf' : '';
  };
  document.getElementById('rows').append(row);
}
window.onmousemove = (e) => { at = `${Math.round(e.clientX)} ${Math.round(e.clientY)}`; say(); };
window.onkeydown = (e) => { if (e.key.length === 1) { typed += e.key; say(); } };
say();
</script>"#;

/// The name and the key table with which a computer of this system starts.
pub(super) fn keyboard(folder: &std::path::Path, name: &str, os: &str) {
    let mut config = crate::config::AgentConfig::load_from(folder).unwrap();
    config
        .update(|settings| {
            settings.device_name = Some(name.into());
            settings.input_transform = oink_foundation::input_transform::InputTransform::initial(os);
        })
        .unwrap();
}

fn usage(letter: char) -> u16 {
    letter as u16 - 'a' as u16 + 4
}

fn titled(start: &str) -> Option<WindowInfo> {
    let mut all = capture::windows().unwrap_or_default().into_iter();
    all.find(|w| w.title.trim_start_matches('*').starts_with(start))
}

fn three() -> Option<[WindowInfo; 3]> {
    Some([titled("One")?, titled("Two")?, titled("Page|")?])
}

/// What came of a step. Whatever was pressed has to be up again over there.
fn told(t: &Trial, g: &Given, round: u32, what: &str, expected: Value, saw: Value) {
    static WRONG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let down = desk::down();
    let right = expected == saw && down.is_empty();
    found(
        &format!("hour: {what}"),
        json!({"right": right, "round": round, "expected": expected, "saw": saw, "still_down": down}),
    );
    if !right {
        let n = WRONG.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if n < 5 {
            picture(&format!("hour-{n}"));
            t.seen.keep(&format!("hour-{n}"), &g.id);
        }
    }
}

/// The person has clicked on this window over there. That click only gives it the focus.
fn front(t: &Trial, g: &Given) {
    let id = g.id.clone();
    t.wish(|wishes| wishes.front = Some(id));
    pause(400);
}

/// A text of its own for each step, so that a mistake does not reach the next one.
fn fresh(t: &Trial, g: &Given, text: &str) {
    front(t, g);
    desk::write(&g.window, text);
    pause(300);
}

fn press(t: &Trial, button: MouseButton, pressed: bool) {
    t.a.input.feed(&CapturedEvent {
        physical: true,
        event: InputEvent::Button { button, pressed },
        source: SourceKind::Mouse,
        time_us: 0,
        cursor: t.a.input.cursor_position().ok(),
    });
    pause(40);
}

/// The viewer's own mouse, at a place counted from the corner of the window.
fn click(t: &Trial, g: &Given, at: Point, button: MouseButton, times: u32) {
    t.over(&g.id, at.x, at.y);
    pause(200);
    for _ in 0..times {
        press(t, button, true);
        press(t, button, false);
    }
    pause(300);
}

/// Where a word stands in its window: at 0 before its first letter, at 1 behind its last one.
fn spot(g: &Given, word: &str, share: f64) -> Option<Point> {
    let (r, w) = (desk::place(&g.window, word)?, frame(&g.window)?);
    Some(Point::new(
        r.x - w.x + 1. + (r.width - 2.) * share,
        r.y - w.y + r.height / 2.,
    ))
}

/// What is selected, once it is what the person wants or two seconds have passed.
fn chosen(g: &Given, wanted: &str) -> Value {
    let now = || desk::chosen(&g.window).trim().to_owned();
    wait(2000, || (now() == wanted).then_some(()));
    json!(now())
}

/// A double click on a word, and an entry of the menu that the right button opens on it.
fn menu(t: &Trial, round: u32, one: &Given) -> Option<()> {
    fresh(t, one, WORDS);
    let at = spot(one, "bravo", 0.5)?;
    click(t, one, at, MouseButton::Left, 2);
    let saw = chosen(one, "bravo");
    told(t, one, round, "a double click selects the word", json!("bravo"), saw);
    click(t, one, at, MouseButton::Right, 1);
    let entry = wait(5000, || desk::entry(&one.window, "Cut"));
    pause(500);
    let window = frame(&one.window)?;
    if let Some(r) = entry {
        let at = Point::new(r.x + r.width / 2. - window.x, r.y + r.height / 2. - window.y);
        println!("   the entry is at {at:?} of a window of {}x{}", window.width, window.height);
        click(t, one, at, MouseButton::Left, 1);
    }
    let gone = wait(2500, || (!desk::text(&one.window).contains("bravo")).then_some(()));
    let open = desk::entry(&one.window, "Cut").is_some();
    let text = desk::text(&one.window);
    told(
        t,
        one,
        round,
        "an entry of the right button's menu does its work",
        json!({"menu": true, "closed": true, "word_gone": true, "rest": true}),
        json!({"menu": entry.is_some(), "closed": !open, "word_gone": gone.is_some(), "rest": text.contains("alpha") && text.contains("charlie")}),
    );
    if open {
        t.keys(None, &[ESCAPE]);
        pause(400);
    }
    Some(())
}

/// Selecting with a held button, and with Shift.
fn marks(t: &Trial, round: u32, one: &Given) -> Option<()> {
    fresh(t, one, WORDS);
    let (from, to) = (spot(one, "charlie", 0.)?, spot(one, "delta", 1.)?);
    let (first, last) = (spot(one, "alpha", 0.)?, spot(one, "echo", 1.)?);
    t.over(&one.id, from.x, from.y);
    pause(200);
    press(t, MouseButton::Left, true);
    pause(100);
    t.over(&one.id, to.x, to.y);
    pause(150);
    press(t, MouseButton::Left, false);
    let saw = chosen(one, "charlie delta");
    told(t, one, round, "dragging over two words selects them", json!("charlie delta"), saw);
    click(t, one, first, MouseButton::Left, 1);
    key(&t.a.input, KeyCode::LEFT_SHIFT, true);
    pause(60);
    click(t, one, last, MouseButton::Left, 1);
    key(&t.a.input, KeyCode::LEFT_SHIFT, false);
    pause(100);
    let wanted = "alpha bravo charlie delta echo";
    let saw = chosen(one, wanted);
    told(t, one, round, "a click with Shift selects up to there", json!(wanted), saw);
    Some(())
}

/// A part of what the page writes into its title.
fn says(page: &Given, what: &str) -> String {
    let title = now(&page.window).map(|w| w.title).unwrap_or_default();
    let mut parts = title.split('|');
    let part = parts.find_map(|part| part.trim().strip_prefix(what));
    part.unwrap_or_default().trim().to_owned()
}

/// Several rows of a list with Command or Control.
fn rows(t: &Trial, round: u32, page: &Given) -> Option<()> {
    front(t, page);
    // The page says where the pointer is in it. So its rows are found without knowing its borders.
    t.over(&page.id, 330., 330.);
    t.over(&page.id, 300., 300.);
    pause(800);
    let said = says(page, "at");
    let (x, y) = said.split_once(' ')?;
    let corner = Point::new(300. - x.parse::<f64>().ok()?, 300. - y.parse::<f64>().ok()?);
    let row = |n: f64| Point::new(corner.x + 120., corner.y + 40. * n + 20.);
    click(t, page, row(2.), MouseButton::Left, 1);
    key(&t.a.input, desk::COMMAND, true);
    pause(60);
    click(t, page, row(4.), MouseButton::Left, 1);
    key(&t.a.input, desk::COMMAND, false);
    pause(100);
    wait(2000, || (says(page, "rows") == "2,4").then_some(()));
    told(t, page, round, "a click with Command or Control adds a row", json!("2,4"), json!(says(page, "rows")));
    Some(())
}

fn copies(t: &Trial, round: u32, one: &Given, two: &Given) -> Option<()> {
    fresh(t, one, WORDS);
    click(t, one, spot(one, "delta", 0.5)?, MouseButton::Left, 2);
    chosen(one, "delta");
    t.keys(Some(desk::COMMAND), &[usage('c')]);
    pause(500);
    fresh(t, two, "start here");
    click(t, two, spot(two, "start", 1.)?, MouseButton::Left, 1);
    t.keys(Some(desk::COMMAND), &[usage('v')]);
    // Some programs put a space around a word that is pasted.
    let saw = || desk::text(&two.window).split_whitespace().collect::<String>();
    wait(3000, || (saw() == "startdeltahere").then_some(()));
    told(t, two, round, "copied in one picture, pasted in another", json!("startdeltahere"), json!(saw()));
    Some(())
}

/// Three windows in turn, a click and a letter in each.
fn turns(t: &Trial, round: u32, [one, two, page]: [&Given; 3]) -> Option<()> {
    fresh(t, one, "one");
    fresh(t, two, "two");
    let before = says(page, "typed").len();
    for _ in 0..3 {
        for (g, letter) in [(one, 'x'), (two, 'y'), (page, 'z')] {
            front(t, g);
            click(t, g, Point::new(300., 300.), MouseButton::Left, 1);
            t.keys(None, &[usage(letter)]);
        }
    }
    let own = |g: &Given| desk::text(&g.window).replace(['o', 'n', 'e', 't', 'w'], "").trim().to_owned();
    let saw = || {
        let typed = says(page, "typed");
        json!({"one": own(one), "two": own(two), "page": typed.get(before..).unwrap_or_default()})
    };
    let wanted = json!({"one": "xxx", "two": "yyy", "page": "zzz"});
    wait(2500, || (saw() == wanted).then_some(()));
    told(t, one, round, "three windows in turn get their own letters", wanted, saw());
    Some(())
}

/// The person gives the window at the viewer another size. The one over there follows.
async fn resize(t: &Trial, g: &Given, width: f64, height: f64) {
    let (id, size) = (
        g.id.clone(),
        ViewerSize {
            width: width as u32,
            height: height as u32,
            scale: 1.,
            refresh_hz: 60,
        },
    );
    let asked = api(&t.a.node, move |node| node.window_share_viewer_size(id, size)).await;
    println!("   another size: {asked:?}");
}

/// Backspace is held while the window gets another size.
async fn held_key(t: &Trial, round: u32, one: &Given) -> Option<()> {
    fresh(t, one, &vec!["a".repeat(40); 14].join(desk::LINE));
    let size = frame(&one.window)?;
    click(t, one, Point::new(size.width * 0.8, size.height * 0.85), MouseButton::Left, 1);
    let count = || desk::text(&one.window).matches('a').count();
    let before = count();
    let (began, mut at_change) = (Instant::now(), None);
    // The system repeats a key that is held.
    while began.elapsed() < Duration::from_millis(3000) {
        key(&t.a.input, BACKSPACE, true);
        pause(33);
        if at_change.is_none() && began.elapsed() > Duration::from_millis(1200) {
            at_change = Some(count());
            resize(t, one, size.width - 160., size.height - 120.).await;
        }
    }
    let narrow = || frame(&one.window).is_some_and(|now| (now.width - size.width + 160.).abs() < 3.);
    let resized = wait(3000, || narrow().then_some(()));
    let last = count();
    key(&t.a.input, BACKSPACE, false);
    pause(800);
    let after = count();
    pause(1500);
    let later = count();
    println!("   letters: {before}, {at_change:?} at the change, {last} at the end, {after} and {later} after it");
    told(
        t,
        one,
        round,
        "a held Backspace ends with the key, also with another size of the window",
        json!({"deletes": true, "goes_on": false, "another_size": true}),
        json!({"deletes": at_change.is_some_and(|n| n < before), "goes_on": later != after, "another_size": resized.is_some()}),
    );
    let now = frame(&one.window)?;
    click(t, one, Point::new(now.width * 0.8, now.height * 0.85), MouseButton::Left, 1);
    t.keys(None, &[usage('q')]);
    let typed = wait(2500, || desk::text(&one.window).contains('q').then_some(()));
    told(t, one, round, "typing goes on after that", json!(true), json!(typed.is_some()));
    resize(t, one, size.width, size.height).await;
    pause(1500);
    Some(())
}

/// The mouse of the computer that gives the window brings the pointer to a point at the viewer.
fn steer(t: &mut Trial, to: Point) -> bool {
    for _ in 0..700 {
        let at = t.a.input.cursor_position().unwrap();
        let (dx, dy) = (to.x - at.x, to.y - at.y);
        let far = dx.hypot(dy);
        if far < 1.5 {
            return true;
        }
        let part = (10. / far).min(1.);
        desk::own_move(t, dx * part, dy * part);
    }
    false
}

/// Both mice and both keyboards in one picture.
fn both(t: &mut Trial, round: u32, one: &Given) -> Option<()> {
    fresh(t, one, WORDS);
    click(t, one, spot(one, "bravo", 0.)?, MouseButton::Left, 1);
    t.keys(None, &[usage('k')]);
    pause(300);
    desk::own_letter('o');
    pause(400);
    let (at, place) = (spot(one, "golf", 0.)?, area(&t.view(&one.id)?));
    let there = steer(t, Point::new(place.x + at.x, place.y + at.y));
    println!("   the other mouse gets there: {there}, {:?}", t.a.input.cursor_position());
    pause(200);
    desk::own_click(t);
    pause(300);
    desk::own_letter('m');
    pause(400);
    click(t, one, spot(one, "echo", 0.)?, MouseButton::Left, 1);
    t.keys(None, &[usage('n')]);
    let wanted = "alpha kobravo charlie delta necho foxtrot mgolf hotel";
    let saw = || desk::text(&one.window).trim_end().to_owned();
    wait(2500, || (saw() == wanted).then_some(()));
    told(t, one, round, "both mice and both keyboards in one picture", json!(wanted), json!(saw()));
    Some(())
}

/// The viewer's own mouse brings the pointer to its screen, if it is not there.
fn bring_over(t: &Trial) {
    let local = || matches!(t.a.input.mode(), Some(CaptureMode::Local));
    if !local() {
        t.far(Point::new(t.hand.screen.x + t.hand.screen.w - 1., t.height));
    }
    for _ in 0..60 {
        if local() {
            break;
        }
        t.turn(8., 0.);
    }
    println!("   the pointer is at the viewer: {}", local());
}

pub(super) async fn run(t: &mut Trial) {
    println!("== first hour");
    let Some(windows) = desk::open() else {
        found("hour: the documents", json!({"right": false, "saw": format!("{:?}", capture::windows())}));
        picture("hour-no-window");
        return;
    };
    let host = match call("independent_start", json!({"peer": t.peer})) {
        Ok(host) => host,
        Err(error) => {
            found("hour: the unseen screen", json!({"right": false, "saw": error}));
            return;
        }
    };
    // A program that sends keys counts as a person here.
    let set = call("set_input_settings", json!({"settings": {"forward_injected_input": true}}));
    println!("   {:?}", set.err());
    pause(1500);
    desk::settle(t);
    for (n, w) in windows.iter().enumerate() {
        let at = WindowRect {
            x: 60. + 40. * n as f64,
            y: 60. + 30. * n as f64,
            width: 700.,
            height: 500.,
        };
        println!("   {} placed: {}", w.title, capture::restore_window(w, at));
    }
    pause(1000);
    bring_over(t);
    let mut given = Vec::new();
    for w in &windows {
        let w = now(w).unwrap_or_else(|| w.clone());
        given.extend(t.give(&w));
    }
    picture("hour-start");
    if let [one, two, page] = &given[..] {
        let began = Instant::now();
        for round in 1..=3 {
            if round > 1 && began.elapsed() > Duration::from_secs(240) {
                break;
            }
            for (n, name) in ["menu", "marks", "rows", "copies", "turns", "held key", "both"].into_iter().enumerate() {
                println!("== {name}, round {round}, after {} s", began.elapsed().as_secs());
                let done = match n {
                    0 => menu(t, round, one),
                    1 => marks(t, round, one),
                    2 => rows(t, round, page),
                    3 => copies(t, round, one, two),
                    4 => turns(t, round, [one, two, page]),
                    5 => held_key(t, round, one).await,
                    _ => both(t, round, one),
                };
                if done.is_none() {
                    let shows = format!("it was not found, the text is {:?}", desk::text(&one.window));
                    told(t, one, round, name, json!("a place in the window"), json!(shows));
                }
            }
        }
        println!("   all steps took {} s", began.elapsed().as_secs());
    } else {
        found("hour: three windows over there", json!({"right": false, "saw": given.len()}));
    }
    for g in &given {
        t.close("hour: a window goes home", g).await;
    }
    pause(1500);
    let stop = call("window_share_stop", json!({"session_id": host["id"]}));
    found("hour: the end", json!({"right": stop.is_ok() && desk::down().is_empty(), "still_down": desk::down()}));
    desk::first_look(t, &windows[0]);
}
