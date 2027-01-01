//! Throwaway: the person chooses the monitor that shows the PC's screen, in every state of the
//! viewer and with the real page in it. The second monitor stands above the main one.
use super::*;

/// The program that shows the PC's screen, and Meldow's own window.
const SCREEN: &str = "Office PC · Extended display";
const OWN: &str = "Meldow Test";

#[derive(Clone, Copy)]
enum By {
    Mac,
    Office,
}

type Film = Arc<Vec<Vec<u8>>>;

/// A test card of this size, encoded as a real source encodes it.
fn film((width, height): (u32, u32)) -> Film {
    static FILMS: Mutex<Vec<((u32, u32), Film)>> = Mutex::new(Vec::new());
    let mut films = FILMS.lock().unwrap();
    if let Some((_, film)) = films.iter().find(|(size, _)| *size == (width, height)) {
        return Arc::clone(film);
    }
    let file = std::env::temp_dir().join(format!("card-{width}-{height}.h264"));
    let card = std::env::var("TRIAL_CARD").unwrap();
    let told = sh(&format!("'{card}' {width} {height} '{}'", file.display()));
    println!("   a card of {width} x {height}: {told}");
    let data = std::fs::read(&file).unwrap_or_default();
    let mut starts: Vec<usize> = data
        .windows(5)
        .enumerate()
        .filter_map(|(i, chunk)| (chunk == [0, 0, 0, 1, 9]).then_some(i))
        .collect();
    starts.push(data.len());
    let film: Film = Arc::new(
        starts
            .windows(2)
            .map(|pair| data[pair[0] + 6..pair[1]].to_vec())
            .collect(),
    );
    films.push(((width, height), Arc::clone(&film)));
    film
}

/// The size that the viewer asks for, once it has settled, as the PC's virtual display takes it.
fn wanted(id: &str) -> Option<(u32, u32)> {
    let told = TOLD.lock().unwrap();
    let last = told.iter().rev().find_map(|(at, action)| match action {
        Action::ViewerSize { id: of, size } if of == id => Some((*at, *size)),
        _ => None,
    });
    last.filter(|(at, _)| at.elapsed() > Duration::from_millis(300))
        .map(|(_, size)| size.display_mode(true).pixels)
}

fn shape((width, height): (u32, u32), revision: u64) -> WindowGeometry {
    WindowGeometry {
        rect: WindowRect {
            x: 0.,
            y: 0.,
            width: f64::from(width),
            height: f64::from(height),
        },
        width,
        height,
        revision,
        rtp_timestamp: None,
    }
}

async fn feed(sender: Sender, input: EncodedInput, id: String, live: Arc<AtomicBool>) {
    const PICTURE: Duration = Duration::from_millis(33);
    let mut tick = tokio::time::interval(PICTURE);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut size = (1600, 1000);
    let mut pictures = film(size);
    let (mut index, mut asked, mut revision) = (0, 0, 1);
    while live.load(Ordering::Relaxed) {
        tick.tick().await;
        let requests = sender.counters().keyframe_requests;
        if requests > asked {
            asked = requests;
            index = 0;
        }
        if let Some(other) = wanted(&id).filter(|other| *other != size) {
            size = other;
            pictures = film(size);
            revision += 1;
            index = 0;
        }
        let Some(data) = pictures.get(index) else { continue };
        let picture = EncodedFrame {
            data: data.clone(),
            duration: PICTURE,
            timestamp: Instant::now(),
            geometry: shape(size, revision),
        };
        if input.push(picture).is_ok() {
            index = (index + 1) % pictures.len();
        }
    }
}

fn numbers(value: &Value) -> Vec<f64> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_f64)
        .collect()
}

/// Where the Mac last said that the picture is, and whether it covers that monitor.
fn stands(id: &str) -> Option<(String, bool)> {
    let told = TOLD.lock().unwrap();
    told.iter().rev().find_map(|(_, action)| match action {
        Action::ViewerPlace { id: of, place } if of == id => Some((place.monitor.clone(), place.covers)),
        _ => None,
    })
}

/// The clicks that have reached the PC since then, by their place in the picture, and how many letters.
fn arrived(id: &str, from: Instant) -> (Vec<(f64, f64)>, usize) {
    let (mut at, mut clicks, mut letters) = ((-1., -1.), Vec::new(), 0);
    for (when, action) in TOLD.lock().unwrap().iter() {
        let Action::Input { input } = action else { continue };
        if input.session_id != id {
            continue;
        }
        match &input.event {
            WindowInputEvent::Pointer { u, v } => at = (*u, *v),
            WindowInputEvent::Button { pressed: true, .. } if *when >= from => clicks.push(at),
            WindowInputEvent::Key { pressed: true, .. } | WindowInputEvent::ResolvedKey { pressed: true, .. }
                if *when >= from =>
            {
                letters += 1;
            }
            _ => {}
        }
    }
    (clicks, letters)
}

/// Both monitors as pictures without loss, looked at for the test card.
fn seen() -> Value {
    let folder = std::env::temp_dir();
    let (one, two) = (folder.join("seen-1.png"), folder.join("seen-2.png"));
    let (one, two) = (one.display(), two.display());
    sh(&format!(
        "rm -f '{one}' '{two}'; screencapture -x -t png '{one}' '{two}'"
    ));
    desk(&format!("seen '{one}' '{two}'"))
}

fn look(program: &str) -> Value {
    desk(&format!("look '{program}'"))
}

/// The largest window of a program as `look` has told it.
fn largest(look: &Value) -> Value {
    let area = |window: &Value| {
        let frame = numbers(&window["frame"]);
        if frame.len() == 4 { frame[2] * frame[3] } else { 0. }
    };
    let all = look["windows"].as_array().cloned().unwrap_or_default();
    all.into_iter()
        .max_by(|a, b| area(a).total_cmp(&area(b)))
        .unwrap_or_default()
}

/// A click with the mouse on what carries this label, once it is there.
fn click_on(program: &str, label: &str) -> bool {
    let place = wait(5000, || {
        let place = numbers(&desk(&format!("where '{program}' '{label}'"))["frame"]);
        (place.len() == 4 && place[2] > 0.).then_some(place)
    });
    let Some(place) = place else {
        println!("   {program} offers no {label}: {}", look(program));
        return false;
    };
    pause(250);
    desk(&format!(
        "click {} {}",
        place[0] + place[2] / 2.,
        place[1] + place[3] / 2.
    ));
    true
}

/// To the lower edge of the picture until the bar of the viewer is there, and a click on this button.
fn bar(program: &str, at: &DisplayInfo, label: &str) -> bool {
    let b = at.bounds;
    desk(&format!("move {} {}", b.x + b.w / 2., b.y + b.h - 60.));
    desk(&format!("move {} {}", b.x + b.w / 2., b.y + b.h - 1.));
    pause(500);
    click_on(program, label)
}

/// What has crashed since the trial began, and the panics in Meldow's own logs.
fn crashes() -> Vec<String> {
    let home = std::env::var("TRIAL_HOME").unwrap();
    let text = sh(&format!(
        "find ~/Library/Logs/DiagnosticReports -name '*.ips' -newer '{home}/../started' 2>/dev/null; \
         grep -rhaE 'oink_panic|panicked at' '{home}' --include='*.log' | cut -c1-300 | head -5"
    ));
    text.lines().map(str::to_owned).collect()
}

fn stage_manager(on: bool) {
    println!("== Stage Manager: {on}");
    sh(&format!(
        "defaults write com.apple.WindowManager GloballyEnabled -bool {on}; killall WindowManager; sleep 4"
    ));
}

/// Another program of this Mac comes to the front, on the main monitor.
fn write_letter() {
    let letter = std::env::temp_dir().join("Letter.txt");
    std::fs::write(&letter, "Dear Sir or Madam ".repeat(60)).unwrap();
    sh(&format!("open -a TextEdit '{}'", letter.display()));
    pause(2500);
}

struct Monitor(std::process::Child);

impl Monitor {
    fn plug() -> Option<Self> {
        let tool = std::env::var("TRIAL_MONITOR").unwrap();
        let monitor = Self(std::process::Command::new(&tool).spawn().unwrap());
        let there = wait(10_000, || (displays().len() == 2).then_some(()));
        pause(1500);
        println!("   {}", sh(&format!("'{tool}' place 160 -900")));
        pause(2500);
        there.map(|()| monitor)
    }

    fn unplug(mut self) -> bool {
        let _ = self.0.kill();
        let _ = self.0.wait();
        wait(10_000, || (displays().len() == 1).then_some(())).is_some()
    }
}

struct Stage {
    pc: Arc<Pc>,
    main: DisplayInfo,
    far: DisplayInfo,
    id: String,
    live: Arc<AtomicBool>,
    /// The version from before the choice. The window is moved by its title bar there.
    old: bool,
}

impl Stage {
    /// The PC offers its screen. It has to open in a window on this monitor.
    async fn open(&mut self, what: &str, at: &DisplayInfo) -> bool {
        static COUNT: AtomicU32 = AtomicU32::new(1);
        self.id = format!("c{:031x}", COUNT.fetch_add(1, Ordering::Relaxed));
        self.live = Arc::new(AtomicBool::new(true));
        let (tell, id) = (Arc::clone(&self.pc), self.id.clone());
        let opened = Sender::from_encoded(
            Arc::new(move |geometry: WindowGeometry| {
                tell.send(&Action::Geometry {
                    id: id.clone(),
                    geometry,
                    source_display_key: None,
                });
            }),
            Arc::new(|error: String| println!("   the pictures of the screen ended: {error}")),
        );
        let (sender, input) = opened.await.unwrap();
        let from = Instant::now();
        self.pc.send(&Action::Offer {
            id: self.id.clone(),
            window: window(77, 77, "Office PC", "Extended display"),
            geometry: shape((1600, 1000), 1),
            sdp: sender.offer().await.unwrap(),
        });
        let Some((_, sdp)) = wait(25_000, || answer(&self.id)) else {
            found(
                what,
                json!({"right": false, "why": "no answer", "told": told(from), "now": desk("state")}),
            );
            pictures("no-answer");
            return false;
        };
        println!("   answer taken: {:?}", sender.answer(sdp).await);
        tokio::spawn(feed(sender, input, self.id.clone(), Arc::clone(&self.live)));
        self.check(what, from, at, false, 1500)
    }

    fn judge(&self, at: &DisplayInfo, full: bool) -> (bool, Value) {
        let other = if at.key == self.main.key { &self.far } else { &self.main };
        let size = |display: &DisplayInfo| format!("{}x{}", display.bounds.w, display.bounds.h);
        let now = look(SCREEN);
        let shots = seen();
        let (shot, elsewhere) = (&shots[size(at)], &shots[size(other)]);
        let window = largest(&now);
        let (frame, card, edges) = (
            numbers(&window["frame"]),
            numbers(&shot["box"]),
            numbers(&shot["edges"]),
        );
        let b = at.bounds;
        let there = frame.len() == 4
            && if full {
                frame == [b.x, b.y, b.w, b.h]
            } else {
                frame[0] >= b.x - 1.
                    && frame[1] >= b.y - 1.
                    && frame[0] + frame[2] <= b.x + b.w + 1.
                    && frame[1] + frame[3] <= b.y + b.h + 1.
            };
        // Below the title bar and above the bar of the page, or all of the monitor.
        let fills = frame.len() == 4
            && if full {
                edges.len() == 4 && edges.iter().all(|share| *share > 0.97)
            } else {
                let (left, top) = (frame[0] - b.x, frame[1] - b.y);
                card.len() == 4
                    && (card[0] - left).abs() <= 2.
                    && (card[2] - frame[2]).abs() <= 3.
                    && (24. ..=36.).contains(&(card[1] - top))
                    && (card[1] + card[3] - (top + frame[3] - 44.)).abs() <= 3.
            };
        let offers = window["buttons"]
            .as_array()
            .is_some_and(|all| all.iter().any(|button| button == "Full screen"));
        let page = offers != full;
        let alone = elsewhere["box"].is_null();
        let state = now["hidden"] == false && window["away"] == false && window["full"] == full;
        (
            there && fills && page && alone && state,
            json!({"there": there, "fills": fills, "page": page, "alone": alone, "state": state, "look": now, "seen": shots}),
        )
    }

    /// The viewer has to get to this monitor in this state, and to stay so.
    fn check(&self, what: &str, from: Instant, at: &DisplayInfo, full: bool, stay: u64) -> bool {
        let goal = Some((at.key.clone(), full));
        let said = wait(15_000, || {
            (stands(&self.id) == goal).then(|| since(from, Instant::now()))
        });
        if full {
            // At the lower edge the bar of the page would come up.
            desk(&format!(
                "move {} {}",
                at.bounds.x + at.bounds.w * 0.6,
                at.bounds.y + at.bounds.h * 0.4
            ));
        }
        let (mut right, mut state) = self.judge(at, full);
        for _ in 0..6 {
            if right {
                break;
            }
            pause(700);
            (right, state) = self.judge(at, full);
        }
        let after = since(from, Instant::now());
        if right {
            pause(stay);
            (right, state) = self.judge(at, full);
        }
        let last = stands(&self.id);
        if right && said.is_some() && last == goal {
            found(what, json!({"right": true, "said_ms": said, "seen_ms": after}));
            return true;
        }
        static COUNT: AtomicU32 = AtomicU32::new(1);
        let picture = format!("wrong-{}", COUNT.fetch_add(1, Ordering::Relaxed));
        found(
            what,
            json!({
                "right": false, "said_ms": said, "seen_ms": after, "said_last": last, "goal": goal, "picture": picture,
                "state": state, "told": told(from), "front": desk("state")["front"],
            }),
        );
        pictures(&picture);
        false
    }

    fn choose(&self, by: By, at: &DisplayInfo) {
        match by {
            By::Mac if self.old => {
                let (x, y) = (at.bounds.x + 80., at.bounds.y + 30.);
                desk(&format!("place '{SCREEN}' {x} {y}"));
            }
            By::Mac => {
                let chosen = call(
                    "window_share_show_on",
                    json!({"session_id": self.id, "monitor": at.key}),
                );
                if let Err(error) = chosen {
                    println!("   not chosen: {error}");
                }
            }
            By::Office => self.pc.send(&Action::ShowOn {
                id: self.id.clone(),
                monitor: at.key.clone(),
            }),
        }
    }

    fn step(&self, what: &str, by: By, at: &DisplayInfo, full: bool) -> bool {
        let from = Instant::now();
        self.choose(by, at);
        self.check(what, from, at, full, 1200)
    }

    /// Several choices with so many milliseconds between them. The last one counts.
    fn quick(&self, what: &str, way: &[(&DisplayInfo, u64)], full: bool) -> bool {
        let from = Instant::now();
        for (at, rest) in way {
            self.choose(By::Mac, at);
            pause(*rest);
        }
        self.check(what, from, way[way.len() - 1].0, full, 4000)
    }

    fn bar(&self, at: &DisplayInfo, label: &str) -> bool {
        bar(SCREEN, at, label)
    }

    /// Into this state before the next case, whatever the last one has left.
    fn bring(&self, at: &DisplayInfo, full: bool) -> bool {
        for _ in 0..4 {
            if stands(&self.id) == Some((at.key.clone(), full)) && self.judge(at, full).0 {
                return true;
            }
            let now = look(SCREEN);
            let window = largest(&now);
            if now["hidden"] == true || window["away"] == true {
                desk(&format!("tile '{SCREEN}'"));
                pause(3000);
                continue;
            }
            if stands(&self.id).is_none_or(|(monitor, _)| monitor != at.key) {
                self.choose(By::Mac, at);
                pause(4000);
            }
            if (window["full"] == true) != full {
                let shown = if stands(&self.id).is_some_and(|(monitor, _)| monitor == self.far.key) {
                    &self.far
                } else {
                    &self.main
                };
                self.bar(shown, if full { "Full screen" } else { "Exit full screen" });
                pause(1000);
                let b = shown.bounds;
                desk(&format!("move {} {}", b.x + b.w * 0.6, b.y + b.h * 0.4));
                pause(2000);
            }
        }
        println!("   it does not get into this state: {}", look(SCREEN));
        false
    }

    /// Out of full screen by the button of the viewer. Gives what macOS then says of it.
    fn put_away(&self, at: &DisplayInfo) -> Option<Value> {
        let from = Instant::now();
        if !self.bar(at, "Minimize") {
            return None;
        }
        let away = wait(8000, || {
            stands(&self.id)
                .is_some_and(|(_, covers)| !covers)
                .then(|| since(from, Instant::now()))
        });
        pause(1800);
        let now = look(SCREEN);
        let window = largest(&now);
        Some(
            json!({"uncovered_ms": away, "hidden": now["hidden"], "in_the_dock": window["away"], "full": window["full"]}),
        )
    }

    /// A letter without a click before it, then a click on this row of the monitor.
    fn touch(&self, what: &str, at: &DisplayInfo, row: f64) -> bool {
        let b = at.bounds;
        let from = Instant::now();
        desk("letter");
        pause(350);
        let letters = arrived(&self.id, from).1;
        desk(&format!("click {} {}", b.x + b.w * 0.6, b.y + row));
        pause(500);
        let clicks = arrived(&self.id, from).0;
        let hit = clicks.len() == 1 && (clicks[0].1 * b.h - row).abs() < 3.;
        found(
            what,
            json!({"right": letters == 1 && hit, "letters": letters, "clicks": clicks, "row": row}),
        );
        letters == 1 && hit
    }

    /// The uppermost rows, with the pointer coming slowly from below, and again with the system's menu bar slid in.
    fn top(&self, at: &DisplayInfo) {
        let b = at.bounds;
        let x = b.x + b.w * 0.6;
        let mut rows = Vec::new();
        for (row, menu) in [
            (20., false),
            (8., false),
            (3., false),
            (1., false),
            (0., false),
            (30., true),
            (40., true),
            (60., true),
        ] {
            desk(&format!("move {x} {}", b.y + 300.));
            pause(1300);
            let (end, rest) = if menu { (0., 1600) } else { (row, 60) };
            desk(&format!("creep {x} {} 160 {rest}", b.y + end));
            if menu {
                desk(&format!("move {x} {}", b.y + row));
            }
            let from = Instant::now();
            desk("press");
            pause(450);
            let clicks = arrived(&self.id, from).0;
            let hit = clicks.len() == 1 && (clicks[0].1 * b.h - row).abs() < 2.;
            rows.push(json!({"row": row, "menu_bar": menu, "reaches": hit, "clicks": clicks}));
        }
        desk(&format!("move {x} {}", b.y + 300.));
        pause(1300);
        desk(&format!("creep {x} {} 160 1600", b.y));
        let slid_in = seen();
        pictures("menu-bar");
        desk(&format!("move {x} {}", b.y + 300.));
        pause(1300);
        // At the edge itself macOS shows its menu bar. That is known.
        let right = rows
            .iter()
            .all(|row| row["reaches"] == true || row["row"].as_f64() < Some(2.));
        found(
            "clicks on the uppermost rows",
            json!({"right": right, "rows": rows, "with_the_menu_bar": slid_in}),
        );
    }

    /// Put away out of full screen and back in the ways that a person knows, three times each.
    fn rounds(&self, manager: bool, ways: &[&str], at: &DisplayInfo) {
        for way in ways {
            for round in 1..=3 {
                self.bring(at, true);
                let what = format!("Stage Manager {manager}, put away and back by {way}, {round}");
                let Some(away) = self.put_away(at) else {
                    found(&what, json!({"right": false, "why": "it could not be put away"}));
                    pictures("not-away");
                    return;
                };
                let shots = seen();
                let from = Instant::now();
                let how = match *way {
                    "Command+Tab" => desk(&format!("tab '{SCREEN}'")),
                    "the side" => {
                        let side = [&self.main, &self.far].into_iter().find_map(|display| {
                            let place = &shots[format!("{}x{}", display.bounds.w, display.bounds.h)]["side"];
                            let place = numbers(place);
                            (place.len() == 4).then(|| {
                                (
                                    display.bounds.x + place[0] + place[2] / 2.,
                                    display.bounds.y + place[1] + place[3] / 2.,
                                )
                            })
                        });
                        let Some((x, y)) = side else {
                            // Not a fault: a hidden program has no window there.
                            found(&what, json!({"it is not at the side": away}));
                            pictures("not-at-the-side");
                            break;
                        };
                        desk(&format!("click {x} {y}"))
                    }
                    _ => desk(&format!("tile '{SCREEN}'")),
                };
                println!("   away: {away}, back: {how}");
                if self.check(&what, from, at, true, 1500) {
                    self.touch(&format!("{what}: a letter and a click on row 40"), at, 40.);
                }
            }
        }
    }

    fn after_the_end(&self, what: &str, from: Instant, pressed: bool) {
        let gone = wait(10_000, || (!runs(SCREEN)).then(|| since(from, Instant::now())));
        // A crash report takes a moment.
        pause(4000);
        let crashes = crashes();
        found(
            what,
            json!({
                "right": pressed && gone.is_some() && crashes.is_empty(), "pressed": pressed, "gone_ms": gone,
                "the_pc_knows_ms": closed(from, &self.id), "crashes": crashes,
            }),
        );
    }

    /// The person ends it with the last button of the viewer.
    fn end_here(&self, what: &str, at: &DisplayInfo) {
        let from = Instant::now();
        let pressed = self.bar(at, "Stop extended display");
        wait(6000, || closed(from, &self.id));
        self.live.store(false, Ordering::Relaxed);
        self.after_the_end(what, from, pressed);
    }

    /// The PC ends it. The viewer says so and stays until the person closes it.
    fn end_there(&self, what: &str, at: &DisplayInfo) {
        self.pc.send(&Action::Close {
            id: self.id.clone(),
            reason: None,
        });
        self.live.store(false, Ordering::Relaxed);
        pause(3000);
        let from = Instant::now();
        let pressed = self.bar(at, "Close");
        self.after_the_end(what, from, pressed);
    }

    fn in_a_window(&self) {
        println!("== in a window");
        let (main, far) = (&self.main, &self.far);
        self.step("in a window, chosen here", By::Mac, far, false);
        self.step("in a window, chosen at the PC", By::Office, main, false);
        self.quick(
            "in a window, twice there and back at once",
            &[(far, 150), (main, 150), (far, 150), (main, 0)],
            false,
        );
        desk(&format!("put '{SCREEN}' 60 60 1800 980"));
        pause(2500);
        self.step("a window larger than the other monitor", By::Mac, far, false);
        self.step("and back from there", By::Office, main, false);
        write_letter();
        self.step("behind another program, chosen at the PC", By::Office, far, false);
        desk(&format!("hide '{SCREEN}'"));
        pause(1500);
        self.step("hidden, chosen here", By::Mac, main, false);
        let yellow = numbers(&desk(&format!("yellow '{SCREEN}'"))["frame"]);
        if yellow.len() == 4 {
            let (x, y) = (yellow[0] + yellow[2] / 2., yellow[1] + yellow[3] / 2.);
            desk(&format!("click {x} {y}"));
        }
        pause(2000);
        println!("   minimized: {}", largest(&look(SCREEN))["away"]);
        self.step("minimized by the yellow button, chosen here", By::Mac, far, false);
        sh("killall TextEdit");
    }

    fn in_full_screen(&self) {
        println!("== in full screen");
        let (main, far) = (&self.main, &self.far);
        self.bring(main, true);
        self.step("in full screen, chosen here", By::Mac, far, true);
        self.step("in full screen, chosen at the PC", By::Office, main, true);
        for rest in [150, 700, 1200] {
            self.bring(main, true);
            self.quick(
                &format!("in full screen, there and back after {rest} ms"),
                &[(far, rest), (main, 0)],
                true,
            );
        }
        self.bring(main, true);
        write_letter();
        self.step("in full screen behind another program, chosen here", By::Mac, far, true);
        write_letter();
        self.step(
            "in full screen, another program in front, chosen at the PC",
            By::Office,
            main,
            true,
        );
        sh("killall TextEdit");
        self.away_and_chosen("");
        // The button that a person sees, with the mouse.
        for at in [far, main] {
            self.bring(if at.key == far.key { main } else { far }, true);
            sh("open '/Applications/Meldow Test.app'");
            pause(2500);
            let tile = click_on(OWN, &format!("{} × {}", at.bounds.w, at.bounds.h));
            pause(900);
            let from = Instant::now();
            let button = click_on(OWN, "Move the extended display here");
            println!("   the tile: {tile}, the button: {button}");
            if !button {
                pictures("no-button");
            }
            let what = format!("with the button in the arrangement, to {}", at.name);
            self.check(&what, from, at, true, 1500);
        }
        desk(&format!("hide '{OWN}'"));
    }

    fn away_and_chosen(&self, with: &str) {
        for (by, from, to, who) in [
            (By::Mac, &self.main, &self.far, "here"),
            (By::Office, &self.far, &self.main, "at the PC"),
        ] {
            self.bring(from, true);
            println!("   put away: {:?}", self.put_away(from));
            self.step(
                &format!("put away out of full screen{with}, chosen {who}"),
                by,
                to,
                true,
            );
        }
    }
}

/// Two windows of one program of the PC. One of them is closed in full screen, the other one stays in use.
async fn two(pc: &Arc<Pc>) {
    println!("== two windows of one program");
    let notes = Connection::open(pc, 9, "Notes", [240, 120, 30]).await;
    let first = notes.offer(0, "Shopping list", None, true).await;
    wait(20_000, || answer(&first));
    pause(2500);
    let second = notes.offer(1, "Travel plans", None, false).await;
    pause(3500);
    for (round, by) in ["the PC", "the person"].into_iter().enumerate() {
        if round > 0 {
            notes.offer(0, "Shopping list", None, false).await;
            pause(3500);
        }
        desk(&format!("full '{NOTES}' 'Shopping'"));
        let titled = |words: &str| {
            let all = look(NOTES)["windows"].as_array().cloned().unwrap_or_default();
            all.into_iter()
                .find(|w| w["title"].as_str().is_some_and(|title| title.contains(words)))
        };
        let full = wait(8000, || titled("Shopping").filter(|w| w["full"] == true).map(|_| ()));
        pause(2500);
        let before = look(NOTES);
        let from = Instant::now();
        if by == "the person" {
            println!("   its red button: {}", desk(&format!("red '{NOTES}' 'Shopping'")));
            wait(5000, || {
                let told = TOLD.lock().unwrap();
                let close = |(at, action): &(Instant, Action)| *at >= from && matches!(action, Action::Close { .. });
                told.iter().any(close).then_some(())
            });
        }
        notes.close(0);
        let gone = wait(8000, || {
            titled("Shopping").is_none().then(|| since(from, Instant::now()))
        });
        pause(3000);
        let other = titled("Travel");
        let frame = other.as_ref().map(|w| numbers(&w["frame"])).unwrap_or_default();
        let from = Instant::now();
        if frame.len() == 4 {
            desk(&format!(
                "click {} {}",
                frame[0] + frame[2] / 2.,
                frame[1] + frame[3] / 2.
            ));
            pause(500);
            desk("letter");
            pause(500);
        }
        let (clicks, letters) = arrived(&second, from);
        let crashes = crashes();
        found(
            &format!("one of two windows is closed in full screen by {by}, the other one stays in use"),
            json!({
                "right": full.is_some() && gone.is_some() && clicks.len() == 1 && letters == 1 && runs(NOTES) && crashes.is_empty(),
                "was_full": full.is_some(), "gone_ms": gone, "clicks": clicks, "letters": letters, "crashes": crashes,
                "before": before, "other": other,
            }),
        );
        pictures(&format!("two-{round}"));
    }
    notes.close(1);
    let gone = wait(10_000, || (!runs(NOTES)).then_some(()));
    pause(4000);
    found(
        "the last window of the program is closed",
        json!({"right": gone.is_some() && crashes().is_empty(), "crashes": crashes()}),
    );
}

pub(super) async fn run(pc: &Arc<Pc>) {
    let old = std::env::var_os("TRIAL_OLD").is_some();
    println!("== the monitor of an extended display, the version from before: {old}");
    // Meldow's window shows the arrangement once the first steps are done. It looks for that when it starts.
    println!(
        "   the first steps are done: {:?}",
        call("complete_onboarding", Value::Null)
    );
    let home = std::env::var("TRIAL_HOME").unwrap();
    sh(&format!(
        "killall TextEdit; pkill -x meldow; sleep 2; open -g --env 'MELDOW_HOME={home}' '/Applications/{OWN}.app'; sleep 5"
    ));
    let Some(mut monitor) = Monitor::plug() else {
        found("there is no second monitor", screens());
        return;
    };
    println!("   {}", desk("plain"));
    desk(&format!("hide '{OWN}'"));
    let all = displays();
    let main = all.iter().find(|d| d.is_primary).unwrap().clone();
    let far = all.iter().find(|d| !d.is_primary).unwrap().clone();
    found(
        "one monitor above the other",
        json!({"right": far.bounds.y == -far.bounds.h && main.bounds.w == 1920., "screens": screens()}),
    );
    let mut stage = Stage {
        pc: Arc::clone(pc),
        main: main.clone(),
        far: far.clone(),
        id: String::new(),
        live: Arc::default(),
        old,
    };

    // The steps before this have left the picture on the second monitor, moved there by hand.
    let moved = std::env::var("TRIAL_PARTS").is_ok_and(|parts| parts.contains("monitors"));
    let first = if moved && !old { &far } else { &main };
    stage
        .open(
            &format!("the first one opens where the last one was, on {}", first.name),
            first,
        )
        .await;
    if answer(&stage.id).is_none() {
        return;
    }
    // How a full screen ends.
    stage.bring(&main, true);
    stage.touch("a letter and a click in full screen", &main, 40.);
    stage.end_here("ended in full screen by the button of the viewer", &main);
    stage.open("the next one opens on the main monitor", &main).await;
    stage.bring(&main, true);
    stage.end_there("ended in full screen by the PC", &main);
    two(pc).await;

    stage.open("one more", &main).await;
    if !old {
        stage.in_a_window();
        stage.in_full_screen();
    }
    println!("== the uppermost rows");
    stage.bring(&far, false);
    stage.bring(&far, true);
    stage.top(&far);

    println!("== put away and back");
    if !old {
        stage.rounds(false, &["the Dock", "Command+Tab"], &far);
        stage.rounds(false, &["the Dock"], &main);
    }
    stage_manager(true);
    stage.rounds(
        true,
        if old {
            &["the Dock"]
        } else {
            &["the Dock", "Command+Tab", "the side"]
        },
        &far,
    );
    if !old {
        stage.away_and_chosen(" with Stage Manager");
    }
    stage_manager(false);

    println!("== the next session");
    // The picture has to stand there for a while before that counts.
    stage.bring(&far, false);
    pause(5000);
    stage.end_there("ended in a window by the PC", &far);
    stage
        .open("the next one opens where the last one was, the second monitor", &far)
        .await;
    if !old {
        stage.step("back to the main one", By::Mac, &main, false);
        stage.end_here("ended in a window by the button of the viewer", &main);
        stage
            .open("the next one opens where the last one was, the main monitor", &main)
            .await;
        stage.step("and to the second one again", By::Office, &far, false);
    }

    println!("== the second monitor goes and comes back");
    stage.bring(&far, true);
    pause(4000);
    let from = Instant::now();
    let gone = monitor.unplug();
    pause(4000);
    let full = largest(&look(SCREEN))["full"] == true;
    found(
        "the second monitor is gone",
        json!({"right": gone, "full": full, "told": told(from)}),
    );
    stage.check("the picture is on the monitor that is left", from, &main, full, 1500);
    pause(1000);
    let from = Instant::now();
    let Some(again) = Monitor::plug() else {
        found("the second monitor does not come back", screens());
        return;
    };
    monitor = again;
    println!("   {}", desk("plain"));
    pause(4000);
    let full = largest(&look(SCREEN))["full"] == true;
    let on_far = stands(&stage.id).is_some_and(|(key, _)| key == far.key);
    found(
        "the second monitor is back",
        json!({"right": displays().len() == 2, "the_picture_is_on_it": on_far, "full": full, "told": told(from)}),
    );
    let at = if on_far { &far } else { &main };
    stage.check("the picture is whole where it is now", from, at, full, 1500);
    stage.end_there("ended after the second monitor came back", at);
    stage.open("the next one opens on the second monitor again", &far).await;
    stage.end_here("the last one is ended by the button of the viewer", &far);
    monitor.unplug();
}

/// The time as the logs of Meldow write it.
fn clock() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let day = now.as_secs() % 86_400;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        day / 3600,
        day / 60 % 60,
        day % 60,
        now.subsec_millis()
    )
}

/// What the viewers have logged for this trial: what AppKit has answered and when a picture was hidden or shown.
fn noted() -> Vec<String> {
    let home = std::env::var("TRIAL_HOME").unwrap();
    let text = sh(&format!(
        "find '{home}' -name 'oink-ui*.log' -exec cat {{}} + | grep -aE 'trial (notice|change|picture)|viewer native rate'"
    ));
    let line = |line: &str| {
        let time = line
            .split_once('T')
            .map_or("", |(_, rest)| rest.get(..12).unwrap_or(rest));
        let Some((_, rate)) = line.split_once("viewer native rate") else {
            let said = line.find("trial ").map_or("", |at| &line[at..]);
            return format!("{time} {said}");
        };
        let kept = ["pid=", "view=", "visible=", "presented_fps=", "received_fps="];
        let kept: Vec<_> = rate
            .split(' ')
            .filter(|field| kept.iter().any(|name| field.starts_with(name)))
            .collect();
        format!("{time} every 2 s {}", kept.join(" "))
    };
    text.lines().map(line).collect()
}

/// One window of the PC on this Mac.
struct Shown {
    program: &'static str,
    title: &'static str,
    id: String,
    /// Where it lies from the left, so that no other one covers it.
    x: f64,
}

impl Shown {
    const TOP: f64 = 120.;

    fn lay(&self) {
        desk(&format!(
            "lay '{}' '{}' {} {}",
            self.program,
            self.title,
            self.x,
            Self::TOP
        ));
    }

    /// Only a window on a Space that can be seen is there.
    fn find(&self) -> Option<Value> {
        let all = look(self.program)["windows"].as_array().cloned().unwrap_or_default();
        all.into_iter()
            .find(|w| w["title"].as_str().is_some_and(|title| title.contains(self.title)))
    }

    fn full(&self) -> bool {
        self.find().is_some_and(|w| w["full"] == true)
    }

    /// What the part below its title bar shows, twice, and whether that moves.
    fn shows(&self) -> Value {
        let window = self.find().unwrap_or_default();
        let frame = numbers(&window["frame"]);
        if frame.len() != 4 {
            return json!({"picture": false, "shows": "no window"});
        }
        let file = std::env::temp_dir().join("shows.png");
        let file = file.display();
        let part = format!(
            "{} {} {} {}",
            frame[0] + 10.,
            frame[1] + 38.,
            frame[2] - 20.,
            frame[3] - 92.
        );
        let shot = || {
            sh(&format!("rm -f '{file}'; screencapture -x -m -t png '{file}'"));
            desk(&format!("pixels '{file}' {part}"))
        };
        let first = shot();
        pause(250);
        let second = shot();
        let near = |colour: [f64; 3]| {
            let most = numbers(&second["most"]);
            most.len() == 3 && most.iter().zip(colour).all(|(a, b)| (a - b).abs() <= 3.)
        };
        // The page is there without a picture over it, or it says something.
        let shows = if near([8., 8., 8.]) {
            "nothing"
        } else if near([32., 33., 37.]) {
            "a message"
        } else {
            "a picture"
        };
        json!({
            "picture": shows == "a picture", "shows": shows, "moves": first["sum"] != second["sum"],
            "most": second["most"], "share": second["share"],
        })
    }

    /// One click into the picture, a letter, and one more click: how many of them reach the PC.
    fn used(&self) -> (usize, usize, usize) {
        let frame = numbers(&self.find().unwrap_or_default()["frame"]);
        if frame.len() != 4 {
            return (0, 0, 0);
        }
        let from = Instant::now();
        desk(&format!(
            "click {} {}",
            frame[0] + frame[2] * 0.4,
            frame[1] + frame[3] * 0.45
        ));
        pause(700);
        let first = arrived(&self.id, from).0.len();
        let from = Instant::now();
        desk("letter");
        pause(600);
        let letters = arrived(&self.id, from).1;
        let from = Instant::now();
        desk("press");
        pause(600);
        (first, letters, arrived(&self.id, from).0.len())
    }

    /// Its picture before anything is done to it, the first click, a letter, and the picture after that.
    fn check(&self, table: &mut Vec<String>, what: &str) -> bool {
        let before = self.shows();
        let (first, letters, second) = self.used();
        let after = self.shows();
        let right = before["picture"] == true && first == 1 && letters == 1 && after["picture"] == true;
        found(
            what,
            json!({
                "right": right, "before_the_click": before, "first_click": first, "letters": letters, "second_click": second,
                "after": after,
            }),
        );
        let yes = |good: bool| if good { "yes" } else { "NO" };
        table.push(format!(
            "{what} | picture {} | first click {} | letter {} | second click {} | picture after the click {}",
            yes(before["picture"] == true),
            yes(first == 1),
            yes(letters == 1),
            yes(second == 1),
            yes(after["picture"] == true)
        ));
        if !right {
            static COUNT: AtomicU32 = AtomicU32::new(1);
            let name = format!("window-{}", COUNT.fetch_add(1, Ordering::Relaxed));
            println!("   {name}: {:?}, {}", self.find(), desk("state")["front"]);
            pictures(&name);
        }
        right
    }

    /// Whoever leaves such a window alone gets a message after a minute. Is that a way out?
    fn left_alone(&self) {
        let from = Instant::now();
        let mut last = String::new();
        while from.elapsed() < Duration::from_secs(75) && last != "\"a message\"" {
            let now = self.shows()["shows"].to_string();
            if now != last {
                let buttons = self.find().unwrap_or_default()["buttons"].clone();
                println!(
                    "   left alone for {} s it shows {now}, with the buttons {buttons}",
                    from.elapsed().as_secs()
                );
                last = now;
            }
            pause(3000);
        }
        pictures("left-alone");
        let pressed = click_on(self.program, "Resume window");
        pause(2500);
        let (now, used) = (self.shows(), self.used());
        println!("   its button Resume window is there: {pressed}, afterwards {now}, clicks and letters {used:?}");
    }
}

/// Two windows of the PC side by side on the main monitor, of one program or of two.
struct Pair {
    first: Arc<Connection>,
    second: Option<Arc<Connection>>,
    one: Shown,
    other: Shown,
}

impl Pair {
    async fn open(pc: &Arc<Pc>, programs: usize) -> Self {
        static GROUP: AtomicU32 = AtomicU32::new(20);
        // They open on the monitor with the pointer.
        desk("move 960 760");
        let first = Connection::open(pc, GROUP.fetch_add(1, Ordering::Relaxed), "Notes", [240, 120, 30]).await;
        let id = first.offer(0, "Shopping list", None, true).await;
        let one = Shown {
            program: NOTES,
            title: "Shopping list",
            id,
            x: 60.,
        };
        println!(
            "   the first one is answered: {}",
            wait(20_000, || answer(&one.id)).is_some()
        );
        pause(2000);
        let (second, other) = if programs == 2 {
            let second = Connection::open(pc, GROUP.fetch_add(1, Ordering::Relaxed), "Preview", [40, 120, 230]).await;
            let id = second.offer(0, "Holiday.jpg", None, true).await;
            println!(
                "   the second one is answered: {}",
                wait(20_000, || answer(&id)).is_some()
            );
            (Some(second), (PREVIEW, "Holiday.jpg", id))
        } else {
            let id = first.offer(1, "Travel plans", None, false).await;
            (None, (NOTES, "Travel plans", id))
        };
        pause(2500);
        let (program, title, id) = other;
        let other = Shown {
            program,
            title,
            id,
            x: 1000.,
        };
        one.lay();
        other.lay();
        pause(900);
        Self {
            first,
            second,
            one,
            other,
        }
    }

    /// Before anything happens both have to work. The other one is clicked while the first one is in front.
    fn works(&self, table: &mut Vec<String>, what: &str) {
        self.one.check(table, &format!("{what}: before, the first one"));
        self.other.check(table, &format!("{what}: before, the other one"));
    }

    fn full_screen(&self) -> bool {
        desk(&format!("full '{}' '{}'", self.one.program, self.one.title));
        let full = wait(8000, || self.one.full().then_some(())).is_some();
        // The slide of the Spaces is over then.
        pause(2500);
        full
    }

    async fn end(self) {
        self.first.close(0);
        self.first.close(1);
        if let Some(second) = &self.second {
            second.close(0);
        }
        let gone = wait(12_000, || (!runs(NOTES) && !runs(PREVIEW)).then_some(()));
        if gone.is_none() {
            println!("   a program of the PC is still here: {}", desk("state")["programs"]);
        }
        pause(1500);
    }
}

/// How the windows of the PC on this Mac get on when another one goes, or when the person goes to another Space.
async fn pairs(pc: &Arc<Pc>, main: &DisplayInfo, patient: bool) -> Vec<String> {
    let mut table = Vec::new();
    // What the log has from here on until the check is over belongs to the case.
    let act = |what: &str| {
        println!("   {} {what}", clock());
        noted().len()
    };
    let print = |from: usize| {
        for line in noted().into_iter().skip(from) {
            println!("      {line}");
        }
    };
    let gone = |shown: &Shown| {
        let from = Instant::now();
        let gone = wait(8000, || shown.find().is_none().then(|| since(from, Instant::now())));
        println!("   {} it is gone: {gone:?} ms", clock());
        pause(3000);
    };

    println!("== one program, the first window is closed in a window");
    let pair = Pair::open(pc, 1).await;
    pair.works(&mut table, "one program, closed in a window");
    // Once the other way round as well: does a first click arrive in a window that is not in front?
    pair.one.check(
        &mut table,
        "one program, closed in a window: before, the first one again",
    );
    let from = act("the PC closes the first one");
    pair.first.close(0);
    gone(&pair.one);
    pair.other
        .check(&mut table, "one program, closed in a window: the other one");
    print(from);
    pair.end().await;

    println!("== one program, the first window is closed in full screen by the PC");
    let pair = Pair::open(pc, 1).await;
    pair.works(&mut table, "one program, closed in full screen by the PC");
    println!("   {} in full screen: {}", clock(), pair.full_screen());
    let from = act("the PC closes the first one");
    pair.first.close(0);
    gone(&pair.one);
    let right = pair.other.check(
        &mut table,
        "one program, closed in full screen by the PC: the other one",
    );
    print(from);
    if !right && patient {
        pair.other.left_alone();
    }
    pair.end().await;

    println!("== one program, the first window is sent back in full screen by the person");
    let pair = Pair::open(pc, 1).await;
    pair.works(&mut table, "one program, sent back in full screen");
    println!("   {} in full screen: {}", clock(), pair.full_screen());
    let from = act("the person sends the first one back");
    let began = Instant::now();
    let pressed = bar(NOTES, main, "Send back");
    let told = wait(5000, || closed(began, &pair.one.id));
    println!("   pressed: {pressed}, the PC knows it: {}", told.is_some());
    pair.first.close(0);
    gone(&pair.one);
    pair.other
        .check(&mut table, "one program, sent back in full screen: the other one");
    print(from);
    pair.end().await;

    println!("== two programs, the window of the first one is closed in full screen by the PC");
    let pair = Pair::open(pc, 2).await;
    pair.works(&mut table, "two programs, closed in full screen");
    println!("   {} in full screen: {}", clock(), pair.full_screen());
    let from = act("the PC closes the window of the first program");
    pair.first.close(0);
    gone(&pair.one);
    pair.other
        .check(&mut table, "two programs, closed in full screen: the other one");
    print(from);
    pair.end().await;

    println!("== nothing is closed, the first window goes into full screen and out of it");
    let pair = Pair::open(pc, 1).await;
    pair.works(&mut table, "into full screen and out");
    println!("   {} in full screen: {}", clock(), pair.full_screen());
    let from = act("the first one leaves full screen");
    desk(&format!("full '{}' '{}' out", pair.one.program, pair.one.title));
    let out = wait(8000, || pair.one.find().filter(|w| w["full"] == false).map(|_| ()));
    println!("   {} out of full screen: {}", clock(), out.is_some());
    pause(3000);
    pair.other.check(&mut table, "into full screen and out: the other one");
    pair.one.check(&mut table, "into full screen and out: the first one");
    print(from);
    pair.end().await;

    println!("== nothing is closed, the person goes to another Space and comes back");
    let pair = Pair::open(pc, 1).await;
    pair.works(&mut table, "to another Space and back");
    let seen = || {
        let state = desk("state");
        let all = state["windows"].as_array().cloned().unwrap_or_default();
        all.iter()
            .any(|w| w["onscreen"] == true && w["title"].as_str().is_some_and(|title| title.contains("Travel plans")))
    };
    let back = || {
        desk("space left");
        let mut way = "Control and the arrow";
        if wait(4000, || seen().then_some(())).is_none() {
            sh("osascript -e 'tell application \"System Events\" to key code 123 using control down'");
            way = "the arrow from System Events";
        }
        let there = wait(4000, || seen().then_some(())).is_some();
        println!("   {} back by {way}: {there}", clock());
        there
    };
    // A program of this Mac in full screen makes a second Space.
    write_letter();
    println!("   the letter in full screen: {}", desk("full 'TextEdit' 'Letter'"));
    let away = wait(8000, || (!seen()).then_some(())).is_some();
    pause(2500);
    if away && back() {
        pause(3000);
        pair.works(&mut table, "to another Space and back, once");
        let from = act("to the letter by its icon");
        desk("tile 'TextEdit'");
        let away = wait(6000, || (!seen()).then_some(())).is_some();
        println!("   {} away: {away}", clock());
        pause(2500);
        let there = away && back();
        pause(3000);
        if there {
            pair.other
                .check(&mut table, "to another Space and back, twice: the other one");
            pair.one
                .check(&mut table, "to another Space and back, twice: the first one");
        } else {
            table.push("to another Space and back, twice | NOT TESTED".into());
            pictures("no-space");
        }
        print(from);
    } else {
        table.push("to another Space and back | NOT TESTED".into());
        println!("   away: {away}, {}", desk("state"));
        pictures("no-space");
    }
    sh("killall TextEdit; sleep 2");
    pair.end().await;
    table
}

impl Stage {
    /// Meldow's window, the tile of the other monitor and the button in it, all with the mouse.
    fn with_the_button(&self) {
        println!("== the button in the arrangement");
        self.bring(&self.main, true);
        for round in 1..=3 {
            for (from_there, at) in [(&self.main, &self.far), (&self.far, &self.main)] {
                let what = format!("with the button in the arrangement, to {}, {round}", at.name);
                if !self.bring(from_there, true) {
                    found(&what, json!({"right": false, "why": "it does not start as it should"}));
                    pictures("no-start");
                    continue;
                }
                // The Dock is there unless the picture fills this monitor.
                if from_there.key == self.far.key {
                    println!("   its icon: {}", desk(&format!("tile '{OWN}'")));
                    pause(1500);
                }
                let shown = || {
                    let now = look(OWN);
                    (now["active"] == true && now["windows"].as_array().is_some_and(|all| !all.is_empty()))
                        .then_some(())
                };
                if wait(2000, shown).is_none() {
                    sh(&format!("open '/Applications/{OWN}.app'"));
                }
                let mut there = wait(8000, shown).is_some();
                if !there {
                    println!("   by Command+Tab: {}", desk(&format!("tab '{OWN}'")));
                    there = wait(5000, shown).is_some();
                }
                pause(1500);
                let tile = click_on(OWN, &format!("{} × {}", at.bounds.w, at.bounds.h));
                pause(900);
                let from = Instant::now();
                let button = click_on(OWN, "Move the extended display here");
                if !(there && tile && button) {
                    println!("   Meldow's window: {there}, the tile: {tile}, the button: {button}");
                    pictures(&format!("no-button-{round}"));
                }
                self.check(&what, from, at, true, 1500);
            }
        }
        desk(&format!("hide '{OWN}'"));
    }

    fn minimized_for_real(&self) {
        println!("== minimized by the yellow button");
        for (from_there, at) in [(&self.main, &self.far), (&self.far, &self.main)] {
            self.bring(from_there, false);
            let yellow = numbers(&desk(&format!("yellow '{SCREEN}'"))["frame"]);
            let minimized = || largest(&look(SCREEN))["away"] == true;
            let mut after = None;
            if yellow.len() == 4 {
                let (x, y) = (yellow[0] + yellow[2] / 2., yellow[1] + yellow[3] / 2.);
                println!(
                    "   the yellow button is at {x}, {y}, over {}",
                    desk(&format!("under {x} {y}"))
                );
                let from = Instant::now();
                desk(&format!("click {x} {y}"));
                after = wait(4000, || minimized().then(|| since(from, Instant::now())));
            }
            pause(2000);
            let still = minimized();
            println!(
                "   minimized after {after:?} ms, and still so: {still}, {}",
                look(SCREEN)
            );
            if !still {
                pictures("not-minimized");
            }
            let what = format!("minimized by the yellow button ({still}), chosen here, to {}", at.name);
            let shown = self.step(&what, By::Mac, at, false);
            found(
                &format!("it was really minimized before that, to {}", at.name),
                json!({"right": still && shown}),
            );
        }
    }

    /// The monitor with the picture in full screen is taken away. What brings the picture back without it?
    fn without_the_monitor(&self, monitor: Monitor) {
        println!("== the picture without its monitor");
        self.bring(&self.far, true);
        pause(4000);
        let from = Instant::now();
        let gone = monitor.unplug();
        pause(4000);
        let there = || {
            let full = largest(&look(SCREEN))["full"] == true;
            let (right, state) = self.judge(&self.main, full);
            (right, full, state)
        };
        let (right, full, _) = there();
        found(
            "the second monitor is gone, nobody has done anything",
            json!({"right": gone, "the_picture_is_there": right, "full": full, "told": told(from), "front": desk("state")["front"]}),
        );
        pictures("without-the-monitor");
        let mut way_back = None;
        for way in ["its icon in the Dock", "Command+Tab", "the button in the arrangement"] {
            if right {
                break;
            }
            let from = Instant::now();
            let how = match way {
                "its icon in the Dock" => desk(&format!("tile '{SCREEN}'")),
                "Command+Tab" => json!(desk(&format!("tab '{SCREEN}'"))),
                _ => {
                    sh(&format!("open '/Applications/{OWN}.app'"));
                    pause(2500);
                    let b = self.main.bounds;
                    json!([
                        click_on(OWN, &format!("{} × {}", b.w, b.h)),
                        click_on(OWN, "Move the extended display here")
                    ])
                }
            };
            pause(1500);
            let b = self.main.bounds;
            desk(&format!("move {} {}", b.x + b.w * 0.6, b.y + b.h * 0.4));
            let mut now = there();
            while !now.0 && from.elapsed() < Duration::from_secs(12) {
                pause(500);
                now = there();
            }
            let (right, full, state) = now;
            println!("   {way}: {how}");
            println!(
                "   the picture is back by it: {right}, in full screen: {full}, after {} ms",
                since(from, Instant::now())
            );
            if right {
                way_back = Some(way);
                self.touch("a letter and a click without the second monitor", &self.main, 40.);
                break;
            }
            println!("   {state}");
            pictures("not-back");
        }
        found(
            "what brings the picture back without the monitor",
            json!({"right": right || way_back.is_some(), "by_itself": right, "way": way_back}),
        );
    }
}

/// What was left open: the real button, windows beside one that is closed, the unplugged monitor, minimized for real.
/// The second time only the windows.
pub(super) async fn short(pc: &Arc<Pc>, all: bool) {
    println!("== the short trial, all of it: {all}");
    // Meldow's window shows the arrangement once the first steps are done. It looks for that when it starts.
    println!(
        "   the first steps are done: {:?}",
        call("complete_onboarding", Value::Null)
    );
    let home = std::env::var("TRIAL_HOME").unwrap();
    sh(&format!(
        "killall TextEdit; pkill -x meldow; sleep 2; open -g --env 'MELDOW_HOME={home}' '/Applications/{OWN}.app'; sleep 5"
    ));
    let Some(monitor) = Monitor::plug() else {
        found("there is no second monitor", screens());
        return;
    };
    println!("   {}", desk("plain"));
    println!("   Meldow's window is hidden: {}", desk(&format!("hide '{OWN}'")));
    let known = displays();
    let main = known.iter().find(|d| d.is_primary).unwrap().clone();
    let far = known.iter().find(|d| !d.is_primary).unwrap().clone();

    let table = pairs(pc, &main, all).await;
    println!(
        "=== the windows, {}",
        if all { "as they are" } else { "with the line changed" }
    );
    for line in &table {
        println!("=== {line}");
    }
    println!("=== nothing has crashed so far: {:?}", crashes());

    if all {
        let mut stage = Stage {
            pc: Arc::clone(pc),
            main: main.clone(),
            far,
            id: String::new(),
            live: Arc::default(),
            old: false,
        };
        desk("move 960 500");
        if stage.open("the PC's screen opens", &main).await {
            stage.with_the_button();
            stage.minimized_for_real();
            stage.without_the_monitor(monitor);
            stage.bring(&main, false);
            stage.end_here("ended by the button of the viewer", &main);
        } else {
            monitor.unplug();
        }
    } else {
        monitor.unplug();
    }
}

pub(super) fn last_look() {
    pause(15_000);
    let crashes = crashes();
    found(
        "nothing has crashed in the whole trial",
        json!({"right": crashes.is_empty(), "crashes": crashes}),
    );
}
