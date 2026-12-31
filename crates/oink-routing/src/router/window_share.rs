//! Window input is a terminal route. It never changes the device pointer holder.
use super::*;
use oink_foundation::session::Boot;
use oink_foundation::window_share::{WindowGeometry, WindowInput, WindowInputEvent, WindowScrollAmount, WindowSurface};

#[derive(Default)]
pub(super) struct State {
    viewer: Option<Viewer>,
    terminal: Option<Terminal>,
    // One recent-session tombstone survives blur, queue failure and reattachment.
    // Session replacement bounds this memory without permitting sequence rollback.
    viewer_sequence: Option<(String, u64)>,
    // Several independent windows can alternate focus on one connection.
    // Reattaching A after B must never rewind A's input sequence.
    independent_sequence: u64,
    terminal_sequence: Option<(String, u64)>,
    // Keep consumed DOWNs until their real UP, even after a viewer loses focus.
    key_debt: HashSet<(DeviceId, KeyCode)>,
    button_debt: HashSet<(DeviceId, MouseButton)>,
    contacts_blocked: HashSet<DeviceId>,
    scrolls: HashMap<DeviceId, ScrollOwners>,
    gestures: HashMap<DeviceId, SequenceOwner>,
}
struct Viewer {
    peer: DeviceId,
    surface: WindowSurface,
    sequence: u64,
    /// The pointer is on the picture and nothing lies between, or a button that went down
    /// there is still down.
    active: bool,
    /// The pointer of the source moves along, from the first move here until `Release`.
    borrowed: bool,
    keys: HashMap<(DeviceId, KeyCode), u32>,
    buttons: HashSet<(DeviceId, MouseButton)>,
}
struct Terminal {
    session: String,
    peer: DeviceId,
    geometry: WindowGeometry,
    sequence: u64,
    position: Option<Point>,
    // The viewer has moved the pointer since the own mouse did.
    leads: bool,
    keys: HashMap<(DeviceId, KeyCode), (KeyCode, u32)>,
    buttons: HashSet<(DeviceId, MouseButton)>,
    gesture: Option<(DeviceId, Gesture)>,
    scrolling: HashMap<DeviceId, ScrollActivity>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SequenceOwner {
    Local,
    Window,
    Retired,
}
impl SequenceOwner {
    fn new(capture: bool) -> Self {
        if capture { Self::Window } else { Self::Local }
    }
    fn retire(&mut self, owner: Self) {
        if *self == owner {
            *self = Self::Retired;
        }
    }
}
#[derive(Default)]
struct ScrollOwners {
    fingers: Option<SequenceOwner>,
    momentum: Option<SequenceOwner>,
    // Finger Ended is not the end of the following inertial sequence.
    pending_momentum: Option<SequenceOwner>,
}
impl ScrollOwners {
    fn owner(&self, phase: ScrollPhase) -> Option<SequenceOwner> {
        match phase {
            ScrollPhase::MomentumBegan => self.pending_momentum,
            ScrollPhase::Momentum | ScrollPhase::MomentumEnded => self.momentum,
            _ => self.fingers.or(self.pending_momentum),
        }
    }
    fn route(&mut self, phase: ScrollPhase, capture: bool) -> SequenceOwner {
        match phase {
            ScrollPhase::None => SequenceOwner::new(capture),
            ScrollPhase::Began => {
                let owner = SequenceOwner::new(capture);
                self.fingers = Some(owner);
                owner
            }
            ScrollPhase::Changed => self.fingers.unwrap_or(SequenceOwner::Local),
            ScrollPhase::Ended => {
                let owner = self.fingers.take().unwrap_or(SequenceOwner::Local);
                self.pending_momentum = Some(owner);
                owner
            }
            ScrollPhase::MomentumBegan => {
                let owner = self.pending_momentum.take().unwrap_or(SequenceOwner::Local);
                self.momentum = Some(owner);
                owner
            }
            ScrollPhase::Momentum => self.momentum.unwrap_or(SequenceOwner::Local),
            ScrollPhase::MomentumEnded => self.momentum.take().unwrap_or(SequenceOwner::Local),
            ScrollPhase::Cancelled => self
                .fingers
                .take()
                .or_else(|| self.pending_momentum.take())
                .unwrap_or(SequenceOwner::Local),
        }
    }
    fn retire(&mut self, owner: SequenceOwner) {
        for sequence in [&mut self.fingers, &mut self.momentum, &mut self.pending_momentum]
            .into_iter()
            .flatten()
        {
            sequence.retire(owner);
        }
    }
}
#[derive(Default)]
struct ScrollActivity {
    fingers: bool,
    momentum: bool,
    pending_momentum: bool,
}
impl ScrollActivity {
    fn accept(&mut self, phase: ScrollPhase) -> bool {
        match phase {
            ScrollPhase::None => true,
            ScrollPhase::Began => {
                self.fingers = true;
                true
            }
            ScrollPhase::Changed => self.fingers,
            ScrollPhase::Ended => {
                let active = std::mem::take(&mut self.fingers);
                self.pending_momentum |= active;
                active
            }
            ScrollPhase::MomentumBegan if self.pending_momentum => {
                self.momentum = true;
                self.pending_momentum = false;
                true
            }
            ScrollPhase::Momentum => self.momentum,
            ScrollPhase::MomentumEnded => std::mem::take(&mut self.momentum),
            ScrollPhase::Cancelled => {
                let active = self.fingers || self.pending_momentum;
                self.fingers = false;
                self.pending_momentum = false;
                active
            }
            _ => false,
        }
    }
}
impl Router {
    pub fn set_window_share_surface(&mut self, peer: DeviceId, surface: WindowSurface) {
        if !surface.valid() || self.paused || self.fully_paused || peer == self.me() {
            self.clear_window_share();
            return;
        }
        let same = self
            .window_share
            .viewer
            .as_ref()
            .is_some_and(|v| v.peer == peer && v.surface.session_id == surface.session_id);
        if !same {
            self.retire_window_viewer();
            let sequence = self
                .window_share
                .viewer_sequence
                .as_ref()
                .filter(|(id, _)| *id == surface.session_id)
                .map_or(0, |(_, sequence)| *sequence);
            let sequence = if oink_foundation::window_share::independent_slot(&surface.session_id).is_some() {
                self.window_share.independent_sequence
            } else {
                sequence
            };
            self.window_share.viewer = Some(Viewer {
                peer,
                surface,
                sequence,
                active: false,
                borrowed: false,
                keys: HashMap::new(),
                buttons: HashSet::new(),
            });
        } else {
            let previous = &self.window_share.viewer.as_ref().unwrap().surface;
            if previous.geometry_revision != surface.geometry_revision
                || !surface.focused
                || !surface.visible
                || !surface.media_ready
            {
                self.release_window_viewer_input();
            }
            self.window_share.viewer.as_mut().unwrap().surface = surface;
        }
        self.window_pointer(self.last_pointer_source.unwrap_or(self.me()));
    }

    /// The ordinary owner installs this only after authenticating the peer and
    /// activating the exact source window. Repeated geometry updates retain seq.
    pub fn set_window_share_source(&mut self, session_id: String, peer: DeviceId, geometry: WindowGeometry) {
        if !oink_foundation::window_share::valid_session_id(&session_id)
            || !geometry.valid()
            || self.paused
            || self.fully_paused
        {
            return;
        }
        if self
            .window_share
            .terminal
            .as_ref()
            .is_some_and(|s| s.session == session_id && s.peer == peer)
        {
            let previous = self.window_share.terminal.as_ref().unwrap().geometry;
            if geometry.revision < previous.revision {
                return;
            }
            if previous.revision != geometry.revision
                || previous.rect != geometry.rect
                || previous.width != geometry.width
                || previous.height != geometry.height
            {
                self.release_window_terminal_input();
                self.window_share.terminal.as_mut().unwrap().geometry = geometry;
            }
            return;
        }
        self.release_window_terminal_input();
        let sequence = self
            .window_share
            .terminal_sequence
            .as_ref()
            .filter(|(id, _)| *id == session_id)
            .map_or(0, |(_, sequence)| *sequence);
        self.window_share.terminal = Some(Terminal {
            session: session_id,
            peer,
            geometry,
            sequence,
            position: None,
            leads: false,
            keys: HashMap::new(),
            buttons: HashSet::new(),
            gesture: None,
            scrolling: HashMap::new(),
        });
    }

    pub fn release_window_share(&mut self, session_id: &str) {
        if self
            .window_share
            .viewer
            .as_ref()
            .is_some_and(|s| s.surface.session_id == session_id)
        {
            self.retire_window_viewer();
        }
        if self
            .window_share
            .terminal
            .as_ref()
            .is_some_and(|s| s.session == session_id)
        {
            self.release_window_terminal_input();
            self.window_share.terminal = None;
        }
    }
    pub fn clear_window_share(&mut self) {
        self.retire_window_viewer();
        self.release_window_terminal_input();
        self.window_share.terminal = None;
    }
    /// A viewer moves this device's pointer, from its first move until it lets
    /// go or the own mouse moves the pointer here. Keys alone do not take the
    /// pointer. A game takes relative motion, which needs the parked pointer and
    /// passes the viewer by.
    pub fn pointer_lent(&self) -> bool {
        !self.game_mode().active
            && self
                .window_share
                .terminal
                .as_ref()
                .is_some_and(|terminal| terminal.leads)
    }
    /// The own mouse moves the pointer. The viewer keeps its place for a press
    /// that comes without a move.
    pub(super) fn window_pointer_taken_back(&mut self) {
        if let Some(terminal) = &mut self.window_share.terminal {
            terminal.leads = false;
        }
    }
    fn retire_window_viewer(&mut self) {
        self.release_window_viewer_input();
        self.window_share.viewer = None;
    }
    fn release_window_viewer_input(&mut self) {
        for scroll in self.window_share.scrolls.values_mut() {
            scroll.retire(SequenceOwner::Window);
        }
        for sequence in self.window_share.gestures.values_mut() {
            sequence.retire(SequenceOwner::Window);
        }
        let active = self
            .window_share
            .viewer
            .as_ref()
            .is_some_and(|v| v.borrowed || !v.keys.is_empty());
        if active {
            self.emit_window_input(self.cfg.boot, WindowInputEvent::Release);
        }
        if let Some(viewer) = &mut self.window_share.viewer {
            viewer.active = false;
            viewer.borrowed = false;
            viewer.keys.clear();
            viewer.buttons.clear();
        }
    }
    /// Once the pointer has left the picture, the source gets its own one back. `Release` lifts
    /// the keys there too, so it waits for the last one that is still down.
    fn return_window_pointer(&mut self) {
        let left = |v: &Viewer| v.borrowed && !v.active && v.keys.is_empty();
        if self.window_share.viewer.as_ref().is_some_and(left) {
            self.release_window_viewer_input();
        }
    }
    fn emit_window_input(&mut self, origin: Boot, event: WindowInputEvent) {
        let Some(viewer) = &mut self.window_share.viewer else {
            return;
        };
        let Some(sequence) = viewer.sequence.checked_add(1) else {
            return;
        };
        viewer.sequence = sequence;
        if oink_foundation::window_share::independent_slot(&viewer.surface.session_id).is_some() {
            self.window_share.independent_sequence = sequence;
        }
        self.window_share.viewer_sequence = Some((viewer.surface.session_id.clone(), sequence));
        self.out.push(Output::WindowInput {
            peer: viewer.peer,
            input: WindowInput {
                session_id: viewer.surface.session_id.clone(),
                sequence,
                origin,
                geometry_revision: viewer.surface.geometry_revision,
                event,
            },
        });
    }
    fn window_viewer_ready(&self) -> bool {
        self.holder == self.me()
            && !self.paused
            && !self.fully_paused
            && !self.game_mode().active
            && self
                .window_share
                .viewer
                .as_ref()
                .is_some_and(|v| v.surface.focused && v.surface.visible && v.surface.media_ready)
    }
    pub(super) fn window_viewer_dragging(&self) -> bool {
        self.window_share.viewer.as_ref().is_some_and(|v| !v.buttons.is_empty())
    }
    pub(super) fn window_local_hotkey_mods(&self) -> Mods {
        let local = self.me();
        Mods::held(
            self.keys
                .keys()
                .copied()
                .chain(self.window_share.viewer.iter().flat_map(|v| {
                    v.keys
                        .keys()
                        .filter_map(move |(origin, code)| (*origin == local).then_some(*code))
                })),
        )
    }
    /// Whether a viewer has taken one of these keys, of any keyboard, and it is still down.
    pub(super) fn window_key_held(&self, keys: &[KeyCode]) -> bool {
        self.window_share.key_debt.iter().any(|(_, code)| keys.contains(code))
    }
    pub(super) fn window_pointer(&mut self, origin: DeviceId) {
        if !self.window_viewer_ready() {
            self.release_window_viewer_input();
            return;
        }
        let Some(point) = self.local_pointer() else {
            return;
        };
        let Some(boot) = self.admitted_boots.get(&origin).copied() else {
            return;
        };
        let viewer = self.window_share.viewer.as_mut().unwrap();
        let r = viewer.surface.content_rect;
        let inside = !viewer.surface.covered
            && point.x >= r.x
            && point.x < r.x + r.width
            && point.y >= r.y
            && point.y < r.y + r.height;
        if !inside && viewer.buttons.is_empty() {
            viewer.active = false;
            self.return_window_pointer();
            return;
        }
        let taking_over = !viewer.active;
        viewer.active = true;
        viewer.borrowed = true;
        if taking_over {
            let blocked = self.retire_window_contacts();
            self.window_share.contacts_blocked.extend(blocked);
            for scroll in self.window_share.scrolls.values_mut() {
                scroll.retire(SequenceOwner::Local);
            }
            for sequence in self.window_share.gestures.values_mut() {
                sequence.retire(SequenceOwner::Local);
            }
        }
        let u = ((point.x - r.x) / r.width).clamp(0.0, 1.0);
        let v = ((point.y - r.y) / r.height).clamp(0.0, 1.0);
        self.emit_window_input(boot, WindowInputEvent::Pointer { u, v });
    }
    fn route_window_event(&mut self, origin: DeviceId, event: WindowInputEvent) -> bool {
        let Some(boot) = self.admitted_boots.get(&origin).copied() else {
            return false;
        };
        // Retired releases belong to the consumed DOWN, never to the viewer OS.
        match &event {
            // macOS exposes Fn/Globe and Do Not Disturb outside the HID
            // pages accepted on the window channel. Leave both edges on the
            // ordinary route. An invalid W0 record would close every viewer.
            WindowInputEvent::Key { code, .. } | WindowInputEvent::ResolvedKey { code, .. }
                if !WindowInput::supports_key(*code) =>
            {
                return false;
            }
            WindowInputEvent::Key { code, pressed: false }
            | WindowInputEvent::ResolvedKey {
                physical: code,
                pressed: false,
                ..
            } => {
                if !self.window_share.key_debt.remove(&(origin, *code)) {
                    return false;
                }
                let live = self
                    .window_share
                    .viewer
                    .as_mut()
                    .is_some_and(|v| v.keys.remove(&(origin, *code)).is_some());
                if live {
                    self.emit_window_input(boot, event);
                    self.return_window_pointer();
                }
                return true;
            }
            WindowInputEvent::Button { button, pressed: false } => {
                if !self.window_share.button_debt.remove(&(origin, *button)) {
                    return false;
                }
                let live = self
                    .window_share
                    .viewer
                    .as_mut()
                    .is_some_and(|v| v.buttons.remove(&(origin, *button)));
                if live {
                    self.emit_window_input(boot, event);
                    self.window_pointer(origin);
                }
                return true;
            }
            _ => {}
        }
        let ready = self.window_viewer_ready();
        if !ready {
            self.release_window_viewer_input();
        }
        let key = match &event {
            WindowInputEvent::Key { code, .. }
            | WindowInputEvent::ResolvedKey { physical: code, .. }
            | WindowInputEvent::Repeat { code, .. } => Some((origin, *code)),
            _ => None,
        };
        // This system has not seen it go down and gets no repeats of it either.
        let owed = key.is_some_and(|key| self.window_share.key_debt.contains(&key));
        // The keyboard belongs to the picture that has the focus, wherever the
        // pointer is. Only a key that comes while a button is down elsewhere
        // belongs to that drag or click. The source refuses the keys of a third
        // computer, so they take their ordinary way.
        let elsewhere = !self.buttons.is_empty() || !self.button_refs.is_empty();
        let local = origin == self.me();
        let viewer = self.window_share.viewer.as_ref().filter(|_| ready);
        let capture = viewer.is_some_and(|v| match key {
            Some(_) => owed || (!elsewhere && (local || origin == v.peer)),
            None => v.active,
        });
        let sequence_owner = match &event {
            WindowInputEvent::Scroll { phase, .. } => Some(
                self.window_share
                    .scrolls
                    .entry(origin)
                    .or_default()
                    .route(*phase, capture),
            ),
            WindowInputEvent::Gesture { gesture, .. } => {
                if matches!(gesture, Gesture::SmartMagnify) {
                    Some(SequenceOwner::new(capture))
                } else {
                    if gesture.starts() {
                        self.window_share.gestures.insert(origin, SequenceOwner::new(capture));
                    }
                    let owner = self
                        .window_share
                        .gestures
                        .get(&origin)
                        .copied()
                        .unwrap_or(SequenceOwner::Local);
                    if gesture.ends() {
                        self.window_share.gestures.remove(&origin);
                    }
                    Some(owner)
                }
            }
            _ => None,
        };
        if let Some(owner) = sequence_owner {
            return match owner {
                SequenceOwner::Window => {
                    self.emit_window_input(boot, event);
                    true
                }
                SequenceOwner::Retired => true,
                SequenceOwner::Local => false,
            };
        }
        if !capture {
            return owed;
        }
        let viewer = self.window_share.viewer.as_mut().unwrap();
        let event = match event {
            WindowInputEvent::ResolvedKey {
                physical,
                code,
                pressed: true,
            } => {
                if !self.window_share.key_debt.insert((origin, physical)) {
                    return true;
                }
                viewer.keys.insert((origin, physical), 0);
                WindowInputEvent::ResolvedKey {
                    physical,
                    code,
                    pressed: true,
                }
            }
            WindowInputEvent::Key { code, pressed: true } => {
                if code.is_volume() || code.is_brightness() {
                    return false;
                }
                // A DOWN retained through blur cannot acquire a new target.
                if owed && !viewer.keys.contains_key(&(origin, code)) {
                    return true;
                }
                self.window_share.key_debt.insert((origin, code));
                if let Some(n) = viewer.keys.get_mut(&(origin, code)) {
                    if !repeatable(code) {
                        return true;
                    }
                    *n = n.saturating_add(1);
                    WindowInputEvent::Repeat { code, n: *n }
                } else {
                    viewer.keys.insert((origin, code), 0);
                    WindowInputEvent::Key { code, pressed: true }
                }
            }
            WindowInputEvent::Button { button, pressed: true } => {
                if self.window_share.button_debt.contains(&(origin, button)) {
                    return true;
                }
                self.window_share.button_debt.insert((origin, button));
                viewer.buttons.insert((origin, button));
                WindowInputEvent::Button { button, pressed: true }
            }
            WindowInputEvent::Repeat { code, n } => {
                let Some(previous) = viewer.keys.get_mut(&(origin, code)) else {
                    return true;
                };
                if n <= *previous || !repeatable(code) {
                    return true;
                }
                *previous = n;
                WindowInputEvent::Repeat { code, n }
            }
            event => event,
        };
        self.emit_window_input(boot, event);
        true
    }
    // A captured Alt (Windows) or Command (macOS) never reached the viewer OS.
    // Release the source first, then replay the complete local switch chord in
    // order. Its physical UPs will follow the injected DOWNs in the key ledger.
    fn window_local_app_switch(&mut self, tab: KeyCode, switch: &[KeyCode]) -> bool {
        let origin = self.me();
        let Some(viewer) = &self.window_share.viewer else {
            return false;
        };
        if !switch.iter().any(|key| viewer.keys.contains_key(&(origin, *key))) {
            return false;
        }
        let modifiers: Vec<_> = viewer
            .keys
            .keys()
            .filter_map(|(o, key)| (*o == origin && key.is_modifier()).then_some(*key))
            .collect();
        self.release_window_viewer_input();
        for key in modifiers {
            self.window_share.key_debt.remove(&(origin, key));
            self.target_mapped_key(origin, key, key, true);
            self.keys.insert(key, vec![Target::LocalInjected]);
        }
        self.target_mapped_key(origin, tab, tab, true);
        self.keys.insert(tab, vec![Target::LocalInjected]);
        true
    }
    pub(super) fn window_local_event(&mut self, ev: &CapturedEvent) -> bool {
        let origin = self.me();
        match ev.event {
            InputEvent::Key { code, pressed } => {
                if !pressed && self.window_share.key_debt.contains(&(origin, code)) {
                    return self.route_window_event(origin, WindowInputEvent::Key { code, pressed });
                }
                // A Tab repeat must retain the original DOWN's route and UP.
                if pressed
                    && code == KeyCode::keyboard(0x2b)
                    && !self.keys.contains_key(&code)
                    && !self.window_share.key_debt.contains(&(origin, code))
                {
                    let switch: &[KeyCode] = match self.cfg.os {
                        Os::Windows => &[KeyCode::LEFT_ALT, KeyCode::RIGHT_ALT],
                        Os::MacOS => &[KeyCode::LEFT_GUI, KeyCode::RIGHT_GUI],
                        Os::Other => &[],
                    };
                    if self.window_local_app_switch(code, switch) {
                        return true;
                    }
                    // A modifier pressed before entering the picture stays local.
                    if switch.iter().any(|key| {
                        self.keys.get(key).is_some_and(|targets| {
                            targets
                                .iter()
                                .any(|target| matches!(target, Target::Local | Target::LocalInjected))
                        })
                    }) {
                        return false;
                    }
                }
                // Global shortcuts remain source-owned.
                if self.keys.contains_key(&code)
                    || (pressed && self.hotkeys.matching(code, self.window_local_hotkey_mods()).is_some())
                {
                    return false;
                }
                if self.keyboard_local() {
                    return false;
                }
                self.route_window_event(origin, WindowInputEvent::Key { code, pressed })
            }
            InputEvent::Button { button, pressed } => {
                if !pressed && self.window_share.button_debt.contains(&(origin, button)) {
                    return self.route_window_event(origin, WindowInputEvent::Button { button, pressed });
                }
                if self.buttons.contains_key(&button) {
                    return false;
                }
                if self.mouse_local() {
                    return false;
                }
                self.route_window_event(origin, WindowInputEvent::Button { button, pressed })
            }
            InputEvent::Scroll {
                dx,
                dy,
                unit,
                phase,
                wheel_steps,
            } if !self.mouse_local() => {
                let peer = self.window_share.viewer.as_ref().map_or(self.me(), |v| v.peer);
                let normalized = self.normalized_scroll(peer, ev.source, dx, dy, unit, phase, wheel_steps);
                self.window_remote_event(origin, &normalized)
            }
            InputEvent::Gesture(gesture) if !self.mouse_local() => self.route_window_event(
                origin,
                WindowInputEvent::Gesture {
                    source: ev.source,
                    gesture,
                },
            ),
            _ => false,
        }
    }
    /// Legacy Windows touch retirement cannot veto a new window-owned sequence.
    pub(super) fn window_owns_scroll(&self, origin: DeviceId, phase: ScrollPhase) -> bool {
        self.window_viewer_ready()
            && self
                .window_share
                .scrolls
                .get(&origin)
                .is_some_and(|scroll| scroll.owner(phase) == Some(SequenceOwner::Window))
    }
    pub(super) fn window_finish_retired_scroll(&mut self, origin: DeviceId, phase: ScrollPhase) {
        if let Some(scroll) = self.window_share.scrolls.get_mut(&origin)
            && scroll.owner(phase) == Some(SequenceOwner::Retired)
        {
            scroll.route(phase, false);
        }
    }
    pub(super) fn window_remote_event(&mut self, origin: DeviceId, msg: &InputMsg) -> bool {
        let event = match msg {
            InputMsg::TouchpadContacts(frame) => {
                let capture = self.window_viewer_ready() && self.window_share.viewer.as_ref().is_some_and(|v| v.active);
                if !capture && !self.window_share.contacts_blocked.contains(&origin) {
                    return false;
                }
                if frame.phase.ends() {
                    self.window_share.contacts_blocked.remove(&origin);
                    if self.multifinger.get(&origin).is_some_and(|state| state.retired) {
                        self.filter_multifinger(origin, contacts::MultiEvent::Contacts(frame.phase));
                    }
                } else {
                    self.window_share.contacts_blocked.insert(origin);
                }
                return true;
            }
            InputMsg::CapsKey { code, pressed } if !self.is_held(origin, HeldItem::Key(KeyCode::CAPS_LOCK)) => {
                WindowInputEvent::ResolvedKey {
                    physical: KeyCode::CAPS_LOCK,
                    code: *code,
                    pressed: *pressed,
                }
            }
            InputMsg::Key { code, pressed } if !self.is_held(origin, HeldItem::Key(*code)) => WindowInputEvent::Key {
                code: *code,
                pressed: *pressed,
            },
            InputMsg::Button { button, pressed } if !self.is_held(origin, HeldItem::Button(*button)) => {
                WindowInputEvent::Button {
                    button: *button,
                    pressed: *pressed,
                }
            }
            InputMsg::KeyRepeat { code, n } if !self.is_held(origin, HeldItem::Key(*code)) => {
                WindowInputEvent::Repeat { code: *code, n: *n }
            }
            InputMsg::Scroll {
                source,
                dx,
                dy,
                unit,
                phase,
                wheel_steps,
            } => WindowInputEvent::Scroll {
                source: *source,
                dx: *dx,
                dy: *dy,
                phase: *phase,
                wheel_steps: *wheel_steps,
                unit: match unit {
                    ScrollAmount::Pixels => WindowScrollAmount::Pixels,
                    ScrollAmount::Reference => WindowScrollAmount::Reference,
                    ScrollAmount::Lines => WindowScrollAmount::Lines,
                },
            },
            InputMsg::Gesture { source, gesture } => WindowInputEvent::Gesture {
                source: *source,
                gesture: *gesture,
            },
            InputMsg::HeldSync { keys, buttons } => {
                if let Some(viewer) = &self.window_share.viewer {
                    let lost_keys: Vec<_> = viewer
                        .keys
                        .keys()
                        .filter_map(|(o, k)| (*o == origin && !keys.contains(k)).then_some(*k))
                        .collect();
                    let lost_buttons: Vec<_> = viewer
                        .buttons
                        .iter()
                        .filter_map(|(o, b)| (*o == origin && !buttons.contains(b)).then_some(*b))
                        .collect();
                    for code in lost_keys {
                        self.route_window_event(origin, WindowInputEvent::Key { code, pressed: false });
                    }
                    for button in lost_buttons {
                        self.route_window_event(origin, WindowInputEvent::Button { button, pressed: false });
                    }
                }
                return false;
            }
            _ => return false,
        };
        self.route_window_event(origin, event)
    }

    /// Authenticated, source-window-approved input. No focus negotiation or forwarding.
    /// Returns true only when this input actually queues a pointer placement.
    pub fn window_share_input(&mut self, input: WindowInput) -> bool {
        if !input.valid()
            || self.paused
            || self.fully_paused
            || self.admitted_boots.get(&input.origin.device_id) != Some(&input.origin)
        {
            return false;
        }
        let Some(terminal) = &mut self.window_share.terminal else {
            return false;
        };
        if terminal.session != input.session_id || input.sequence <= terminal.sequence {
            return false;
        }
        terminal.sequence = input.sequence;
        self.window_share.terminal_sequence = Some((terminal.session.clone(), input.sequence));
        if matches!(input.event, WindowInputEvent::Release) {
            self.release_window_terminal_input();
            return false;
        }
        if input.geometry_revision != terminal.geometry.revision {
            return false;
        }
        let origin = input.origin.device_id;
        match input.event {
            WindowInputEvent::Pointer { u, v } => {
                let r = terminal.geometry.rect;
                let p = Point::new(
                    r.x + (u * r.width).min((r.width - 0.01).max(0.0)),
                    r.y + (v * r.height).min((r.height - 0.01).max(0.0)),
                );
                terminal.position = Some(p);
                terminal.leads = true;
                self.out.push(Output::Inject(InjectEvent::MoveTo { pos: p }));
                return true;
            }
            WindowInputEvent::Key { code, pressed } => {
                let mapped = self.map_key(origin, code);
                self.window_terminal_key(origin, code, mapped, pressed);
            }
            WindowInputEvent::ResolvedKey {
                physical,
                code,
                pressed,
            } => {
                self.window_terminal_key(origin, physical, code, pressed);
            }
            WindowInputEvent::Repeat { code, n } => {
                if let Some((mapped, previous)) = terminal.keys.get_mut(&(origin, code))
                    && n > *previous
                    && repeatable(*mapped)
                {
                    *previous = n;
                    let mapped = *mapped;
                    self.out
                        .push(Output::Inject(self.native_key_event(origin, mapped, true)));
                }
            }
            WindowInputEvent::Button { button, pressed } => {
                if pressed {
                    let Some(pos) = terminal.position else {
                        return false;
                    };
                    if !terminal.buttons.insert((origin, button)) {
                        return false;
                    }
                    terminal.leads = true;
                    self.out.push(Output::Inject(InjectEvent::MoveTo { pos }));
                    let refs = self.button_refs.entry(button).or_default();
                    *refs += 1;
                    if *refs == 1 {
                        // This device's own press, routed to the viewer and back: its
                        // physical button is still held here. The injector delivers it so
                        // that the application receives the DOWN its drag motion follows.
                        let returned = origin == self.me();
                        self.out.push(Output::Inject(if returned {
                            InjectEvent::ReturnedPress { button }
                        } else {
                            InjectEvent::Button { button, pressed }
                        }));
                    }
                    return true;
                } else if terminal.buttons.remove(&(origin, button)) {
                    self.release_button_ref(button);
                }
            }
            WindowInputEvent::Scroll {
                source,
                dx,
                dy,
                unit,
                phase,
                wheel_steps,
            } => {
                if !terminal.scrolling.entry(origin).or_default().accept(phase) {
                    return false;
                }
                let amount = match unit {
                    WindowScrollAmount::Pixels => ScrollAmount::Pixels,
                    WindowScrollAmount::Reference => ScrollAmount::Reference,
                    WindowScrollAmount::Lines => ScrollAmount::Lines,
                };
                self.inject_scroll(origin, source, dx, dy, amount, phase, wheel_steps);
            }
            WindowInputEvent::Gesture { gesture, .. } => {
                if !gesture.starts() && !terminal.gesture.is_some_and(|(owner, _)| owner == origin) {
                    return false;
                }
                terminal.gesture = (!gesture.ends()).then_some((origin, gesture));
                self.out.push(Output::Inject(InjectEvent::Gesture(gesture)));
            }
            WindowInputEvent::Release => unreachable!(),
        }
        false
    }
    fn window_terminal_key(&mut self, origin: DeviceId, physical: KeyCode, mapped: KeyCode, pressed: bool) {
        let Some(terminal) = &mut self.window_share.terminal else {
            return;
        };
        if pressed {
            if terminal.keys.contains_key(&(origin, physical)) {
                return;
            }
            terminal.keys.insert((origin, physical), (mapped, 0));
            if mapped != KeyCode::NONE {
                let refs = self.key_refs.entry(mapped).or_default();
                *refs += 1;
                if *refs == 1 {
                    self.out
                        .push(Output::Inject(self.native_key_event(origin, mapped, true)));
                }
            }
        } else if let Some((mapped, _)) = terminal.keys.remove(&(origin, physical)) {
            self.release_key_ref(mapped);
        }
    }
    /// A modifier that goes down and up with nothing in between has a meaning of its own: it
    /// opens a menu, switches the language of an input method or starts a dictation. The
    /// person has not let go of this one. It was for something on the viewer's computer.
    fn mask_lone_modifiers(&mut self) {
        let control = [KeyCode::LEFT_CTRL, KeyCode::RIGHT_CTRL];
        if self.cfg.os == Os::Windows {
            self.inject_menu_mask();
        } else if !control.iter().any(|key| self.key_refs.contains_key(key)) {
            // A Mac knows no key without a meaning. A Control that comes and goes
            // while another modifier is down has none.
            for pressed in [true, false] {
                self.out.push(Output::Inject(InjectEvent::Key {
                    code: KeyCode::LEFT_CTRL,
                    pressed,
                }));
            }
        }
    }
    fn release_window_terminal_input(&mut self) {
        let Some(terminal) = &mut self.window_share.terminal else {
            return;
        };
        terminal.position = None;
        terminal.leads = false;
        let keys: Vec<_> = terminal.keys.drain().map(|(_, (mapped, _))| mapped).collect();
        let buttons: Vec<_> = terminal.buttons.drain().map(|(_, button)| button).collect();
        let gesture = terminal.gesture.take();
        let (scrolling, momentum) = terminal.scrolling.drain().fold((false, false), |(f, m), (_, state)| {
            (f || state.fingers || state.pending_momentum, m || state.momentum)
        });
        if !keys.is_empty() && keys.iter().all(|key| key.is_modifier()) {
            self.mask_lone_modifiers();
        }
        for key in keys {
            self.release_key_ref(key);
        }
        for button in buttons {
            self.release_button_ref(button);
        }
        if scrolling {
            self.out.push(Output::Inject(InjectEvent::Scroll {
                dx: 0.,
                dy: 0.,
                unit: ScrollUnit::Pixel,
                phase: ScrollPhase::Cancelled,
            }));
        }
        if momentum {
            self.out.push(Output::Inject(InjectEvent::Scroll {
                dx: 0.,
                dy: 0.,
                unit: ScrollUnit::Pixel,
                phase: ScrollPhase::MomentumEnded,
            }));
        }
        if let Some((_, gesture)) = gesture {
            let cancelled = match gesture {
                Gesture::Magnify { .. } => Gesture::Magnify {
                    amount: 0.,
                    phase: GesturePhase::Cancelled,
                },
                Gesture::Rotate { .. } => Gesture::Rotate {
                    degrees: 0.,
                    phase: GesturePhase::Cancelled,
                },
                Gesture::DockSwipe { axis, progress, .. } => Gesture::DockSwipe {
                    axis,
                    progress,
                    velocity: 0.,
                    phase: GesturePhase::Cancelled,
                },
                Gesture::SmartMagnify => return,
            };
            self.out.push(Output::Inject(InjectEvent::Gesture(cancelled)));
        }
    }
    pub(super) fn window_release_origin(&mut self, origin: DeviceId) {
        if self.window_share.viewer.as_ref().is_some_and(|v| {
            v.peer == origin || v.keys.keys().any(|(o, _)| *o == origin) || v.buttons.iter().any(|(o, _)| *o == origin)
        }) {
            self.release_window_viewer_input();
        }
        if self.window_share.terminal.as_ref().is_some_and(|v| {
            v.peer == origin || v.keys.keys().any(|(o, _)| *o == origin) || v.buttons.iter().any(|(o, _)| *o == origin)
        }) {
            self.release_window_terminal_input();
        }
        self.window_share.key_debt.retain(|(o, _)| *o != origin);
        self.window_share.button_debt.retain(|(o, _)| *o != origin);
        self.window_share.contacts_blocked.remove(&origin);
        self.window_share.scrolls.remove(&origin);
        self.window_share.gestures.remove(&origin);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const MAC: DeviceId = DeviceId([1; 32]);
    const SECOND_MAC: DeviceId = DeviceId([3; 32]);
    const WIN: DeviceId = DeviceId([2; 32]);
    const SESSION: &str = "0123456789abcdef0123456789abcdef";
    fn boot(device_id: DeviceId) -> Boot {
        Boot {
            device_id,
            nonce: [device_id.0[0]; 16],
        }
    }
    fn router(me: DeviceId) -> Router {
        paired_router(me, WIN)
    }
    fn mac_pair() -> (Router, Router) {
        (paired_router(SECOND_MAC, SECOND_MAC), paired_router(MAC, SECOND_MAC))
    }
    fn paired_router(me: DeviceId, second: DeviceId) -> Router {
        let os = |id| if id == WIN { Os::Windows } else { Os::MacOS };
        let mut r = Router::new(
            RouterConfig::new(boot(me), "test", os(me)),
            super::super::connection_tests::session_layout(MAC, second),
        );
        let other = if me == MAC { second } else { MAC };
        r.attach_input(boot(other), [other.0[0]; 16], true, false, FeelProfile::default(), 1);
        r.set_peer_os(other, os(other), 1);
        for id in [MAC, second] {
            r.input_transforms.insert(
                id,
                oink_foundation::input_transform::InputTransform::initial(os(id).as_str()),
            );
        }
        r.focus_scope = Some(r.new_focus_scope());
        r.set_local_displays(vec![DisplayInfo {
            key: "screen".into(),
            name: "test".into(),
            bounds: Rect::new(0., 0., 1000., 600.),
            pixel_width: 1000,
            pixel_height: 600,
            reference_extent: None,
            rotation_deg: 0,
            is_primary: true,
            is_builtin: true,
            is_virtual: false,
        }]);
        r.pointer = Some(ScreenPos::new(ScreenId::new(me, "screen"), Point::new(200., 200.)));
        r.epoch = 1;
        r.claim = me;
        r.fresh_join = false;
        r
    }
    fn surface() -> WindowSurface {
        WindowSurface {
            session_id: SESSION.into(),
            content_rect: oink_foundation::window_share::WindowRect {
                x: 100.,
                y: 100.,
                width: 400.,
                height: 300.,
            },
            geometry_revision: 1,
            focused: true,
            visible: true,
            media_ready: true,
            covered: false,
        }
    }
    fn geometry() -> WindowGeometry {
        WindowGeometry {
            revision: 1,
            rtp_timestamp: Some(1),
            rect: oink_foundation::window_share::WindowRect {
                x: 50.,
                y: 70.,
                width: 800.,
                height: 600.,
            },
            width: 800,
            height: 600,
        }
    }
    fn viewer() -> Router {
        let mut win = router(WIN);
        win.set_window_share_surface(MAC, surface());
        win.window_pointer(WIN);
        win.out.clear();
        win
    }
    fn local(event: InputEvent) -> CapturedEvent {
        CapturedEvent {
            physical: true,
            event,
            source: SourceKind::Keyboard,
            time_us: 1,
            cursor: Some(Point::new(200., 200.)),
        }
    }
    fn take_window(r: &mut Router) -> Vec<WindowInput> {
        std::mem::take(&mut r.out)
            .into_iter()
            .filter_map(|o| match o {
                Output::WindowInput { peer, input } => {
                    assert_eq!(peer, MAC);
                    Some(input)
                }
                _ => None,
            })
            .collect()
    }
    fn independent_surface(slot: usize) -> WindowSurface {
        WindowSurface {
            session_id: format!("af{:022x}000001a{slot}", 15),
            ..surface()
        }
    }

    #[test]
    fn window_share_mac_to_mac_keeps_system_keys_local_and_sends_command_unchanged() {
        let (mut viewer, mut source) = mac_pair();
        let window = independent_surface(0);
        source.set_window_share_source(window.session_id.clone(), SECOND_MAC, geometry());
        viewer.set_window_share_surface(MAC, window);
        viewer.out.clear();
        source.out.clear();
        let key = |code, pressed| local(InputEvent::Key { code, pressed });
        for code in [KeyCode::APPLE_FN, KeyCode::new(0x01, 0x9b)] {
            assert_eq!(viewer.on_local_event(&key(code, true), 1), Disposition::Pass);
            assert_eq!(viewer.on_local_event(&key(code, false), 2), Disposition::Pass);
            assert!(take_window(&mut viewer).is_empty());
        }
        let command = KeyCode::LEFT_GUI;
        let c = KeyCode::keyboard(0x06);
        for (code, pressed) in [(command, true), (c, true), (c, false), (command, false)] {
            assert_eq!(viewer.on_local_event(&key(code, pressed), 3), Disposition::Swallow);
            let [input]: [WindowInput; 1] = take_window(&mut viewer).try_into().unwrap();
            assert!(input.valid());
            assert_eq!(input.origin, boot(SECOND_MAC));
            source.window_share_input(input);
            assert_eq!(
                std::mem::take(&mut source.out),
                [Output::Inject(InjectEvent::Key { code, pressed })]
            );
        }
        assert!(source.key_refs.is_empty() && viewer.window_share.key_debt.is_empty());
    }

    #[test]
    fn window_share_mac_to_mac_retina_click_and_scroll_end_when_another_window_takes_focus() {
        let (mut viewer, mut source) = mac_pair();
        viewer.set_peer_scroll_pixels(MAC, true);
        source.cfg.settings.remote_scroll_speed = 1.;
        let first = independent_surface(0);
        let second = independent_surface(1);
        // Window bounds are in points even when the picture has twice as many pixels.
        let display = WindowGeometry {
            width: 1600,
            height: 1200,
            ..geometry()
        };
        source.set_window_share_source(first.session_id.clone(), SECOND_MAC, display);
        source.out.clear();
        viewer.set_window_share_surface(MAC, first.clone());
        let button = |pressed| CapturedEvent {
            source: SourceKind::Mouse,
            ..local(InputEvent::Button {
                button: MouseButton::Left,
                pressed,
            })
        };
        let scroll = |phase| CapturedEvent {
            source: SourceKind::Touchpad,
            ..local(InputEvent::Scroll {
                dx: 0.,
                dy: -2.5,
                unit: ScrollUnit::Pixel,
                phase,
                wheel_steps: None,
            })
        };
        assert_eq!(viewer.on_local_event(&button(true), 1), Disposition::Swallow);
        assert_eq!(
            viewer.on_local_event(&scroll(ScrollPhase::Began), 2),
            Disposition::Swallow
        );
        for input in take_window(&mut viewer) {
            assert_eq!(input.session_id, first.session_id);
            source.window_share_input(input);
        }
        let down = std::mem::take(&mut source.out);
        assert!(down.contains(&Output::Inject(InjectEvent::MoveTo {
            pos: Point::new(250., 270.)
        })));
        assert!(down.contains(&Output::Inject(InjectEvent::Button {
            button: MouseButton::Left,
            pressed: true
        })));
        assert!(down.contains(&Output::Inject(InjectEvent::Scroll {
            dx: 0.,
            dy: -2.5,
            unit: ScrollUnit::Pixel,
            phase: ScrollPhase::Began
        })));

        viewer.set_window_share_surface(MAC, second.clone());
        let focus = take_window(&mut viewer);
        assert_eq!(focus.len(), 2);
        assert_eq!(focus[0].session_id, first.session_id);
        assert_eq!(focus[0].event, WindowInputEvent::Release);
        source.window_share_input(focus[0].clone());
        assert!(source.out.contains(&Output::Inject(InjectEvent::Button {
            button: MouseButton::Left,
            pressed: false
        })));
        assert!(source.out.contains(&Output::Inject(InjectEvent::Scroll {
            dx: 0.,
            dy: 0.,
            unit: ScrollUnit::Pixel,
            phase: ScrollPhase::Cancelled
        })));
        assert_eq!(focus[1].session_id, second.session_id);
        assert!(focus[1].sequence > focus[0].sequence);
        source.set_window_share_source(second.session_id, SECOND_MAC, display);
        assert!(source.window_share_input(focus[1].clone()));
        assert_eq!(viewer.on_local_event(&button(false), 3), Disposition::Swallow);
        for phase in [
            ScrollPhase::Ended,
            ScrollPhase::MomentumBegan,
            ScrollPhase::MomentumEnded,
        ] {
            assert_eq!(viewer.on_local_event(&scroll(phase), 4), Disposition::Swallow);
        }
        assert!(take_window(&mut viewer).is_empty());
        assert!(source.button_refs.is_empty() && viewer.window_share.button_debt.is_empty());
    }

    #[test]
    fn independent_window_release_from_another_group_cannot_drop_the_focused_key() {
        let first = independent_surface(0);
        let second = WindowSurface {
            session_id: format!("af{:022x}000001a0", 16),
            ..first.clone()
        };
        for device in [WIN, SECOND_MAC] {
            let mut viewer = paired_router(device, device);
            let mut source = paired_router(MAC, device);
            for current in [&first, &second] {
                viewer.set_window_share_surface(MAC, current.clone());
                source.set_window_share_source(current.session_id.clone(), device, geometry());
            }
            viewer.out.clear();
            source.out.clear();
            let code = KeyCode::keyboard(0x06);
            let key = |pressed| local(InputEvent::Key { code, pressed });
            assert_eq!(viewer.on_local_event(&key(true), 1), Disposition::Swallow);
            for input in take_window(&mut viewer) {
                assert_eq!(input.session_id, second.session_id);
                source.window_share_input(input);
            }
            assert_eq!(
                std::mem::take(&mut source.out),
                [Output::Inject(InjectEvent::Key { code, pressed: true })]
            );
            viewer.release_window_share(&first.session_id);
            source.release_window_share(&first.session_id);
            assert!(source.out.is_empty() && take_window(&mut viewer).is_empty());
            assert_eq!(viewer.on_local_event(&key(false), 2), Disposition::Swallow);
            for input in take_window(&mut viewer) {
                assert_eq!(input.session_id, second.session_id);
                source.window_share_input(input);
            }
            assert_eq!(source.out, [Output::Inject(InjectEvent::Key { code, pressed: false })]);
        }
    }

    #[test]
    fn independent_window_input_sequences_survive_a_b_a_focus_changes() {
        let mut win = router(WIN);
        let mut previous = 0;
        for i in [0, 1, 0, 2, 1, 3, 0] {
            let focus = independent_surface(i);
            win.set_window_share_surface(MAC, focus.clone());
            win.emit_window_input(boot(WIN), WindowInputEvent::Pointer { u: 0.1, v: 0.3 });
            let last = take_window(&mut win).pop().unwrap();
            assert_eq!(last.session_id, focus.session_id);
            assert!(last.sequence > previous);
            previous = last.sequence;
        }
    }
    #[test]
    fn window_share_preserves_mac_origin_on_return_without_changing_device_holder() {
        let mut win = viewer();
        assert_eq!(win.map_key(MAC, KeyCode::LEFT_GUI), KeyCode::LEFT_CTRL);
        assert!(win.input_message(
            MAC,
            Message::Input(InputMsg::Key {
                code: KeyCode::LEFT_GUI,
                pressed: true
            }),
            5
        ));
        let mut input = take_window(&mut win).remove(0);
        assert_eq!(input.origin, boot(MAC));
        assert!(matches!(
            input.event,
            WindowInputEvent::Key {
                code: KeyCode::LEFT_GUI,
                pressed: true
            }
        ));
        let mut mac = router(MAC);
        mac.holder = WIN;
        mac.claim = WIN;
        mac.set_window_share_source(SESSION.into(), WIN, geometry());
        mac.out.clear();
        mac.window_share_input(input.clone());
        assert_eq!(mac.holder, WIN);
        assert_eq!(
            mac.out
                .iter()
                .filter(|o| matches!(
                    o,
                    Output::Inject(InjectEvent::Key {
                        code: KeyCode::LEFT_GUI,
                        pressed: true
                    })
                ))
                .count(),
            1
        );
        assert!(
            !mac.out
                .iter()
                .any(|o| matches!(o, Output::Send { .. } | Output::SetMode(_) | Output::WindowInput { .. }))
        );
        mac.out.clear();
        mac.window_share_input(input.clone());
        assert!(mac.out.is_empty());
        input.sequence += 1;
        input.event = WindowInputEvent::Key {
            code: KeyCode::LEFT_GUI,
            pressed: false,
        };
        mac.window_share_input(input);
        assert!(matches!(
            &mac.out[..],
            [Output::Inject(InjectEvent::Key {
                code: KeyCode::LEFT_GUI,
                pressed: false
            })]
        ));
    }
    #[test]
    fn a_mac_press_returned_by_the_viewer_is_injected_as_a_returned_press_paired_with_its_drag() {
        let mut mac = router(MAC);
        mac.holder = WIN;
        mac.claim = WIN;
        mac.set_window_share_source(SESSION.into(), WIN, geometry());
        let mut sequence = 0;
        let mut send = |mac: &mut Router, origin: DeviceId, event: WindowInputEvent| {
            sequence += 1;
            mac.out.clear();
            mac.window_share_input(WindowInput {
                session_id: SESSION.into(),
                sequence,
                origin: boot(origin),
                geometry_revision: geometry().revision,
                event,
            });
            std::mem::take(&mut mac.out)
        };
        let left = MouseButton::Left;
        for (origin, returned) in [(MAC, true), (WIN, false)] {
            send(&mut mac, origin, WindowInputEvent::Pointer { u: 0.5, v: 0.05 });
            let down = send(
                &mut mac,
                origin,
                WindowInputEvent::Button {
                    button: left,
                    pressed: true,
                },
            );
            // The DOWN lands where the pointer is; only this Mac's own press is a returned press.
            assert!(matches!(down.first(), Some(Output::Inject(InjectEvent::MoveTo { .. }))));
            let press = down.last().unwrap();
            if returned {
                assert!(matches!(press, Output::Inject(InjectEvent::ReturnedPress { button }) if *button == left));
            } else {
                assert!(
                    matches!(press, Output::Inject(InjectEvent::Button { button, pressed: true }) if *button == left)
                );
            }
            // Held motion stays ordinary absolute motion after the DOWN; the UP is an ordinary release.
            let drag = send(&mut mac, origin, WindowInputEvent::Pointer { u: 0.6, v: 0.2 });
            assert!(matches!(&drag[..], [Output::Inject(InjectEvent::MoveTo { .. })]));
            let up = send(
                &mut mac,
                origin,
                WindowInputEvent::Button {
                    button: left,
                    pressed: false,
                },
            );
            assert!(up.iter().any(
                |o| matches!(o, Output::Inject(InjectEvent::Button { button, pressed: false }) if *button == left)
            ));
            assert!(
                !up.iter()
                    .any(|o| matches!(o, Output::Inject(InjectEvent::ReturnedPress { .. })))
            );
            assert_eq!(mac.holder, WIN);
        }
    }
    /// What the source gets.
    fn sent(r: &mut Router) -> Vec<WindowInputEvent> {
        std::mem::take(&mut r.out)
            .into_iter()
            .filter_map(|o| match o {
                Output::WindowInput { input, .. } => Some(input.event),
                _ => None,
            })
            .collect()
    }
    const OUTSIDE: Point = Point { x: 700., y: 500. };
    const INSIDE: Point = Point { x: 200., y: 200. };

    #[test]
    fn the_keyboard_belongs_to_the_picture_with_the_focus_wherever_the_pointer_is() {
        let code = KeyCode::keyboard(4);
        let typed = [true, false].map(|pressed| WindowInputEvent::Key { code, pressed });
        for (device, peer) in [(WIN, MAC), (MAC, WIN)] {
            let mut viewer = router(device);
            viewer.pointer.as_mut().unwrap().local = OUTSIDE;
            let press = |viewer: &mut Router| {
                [true, false].map(|pressed| viewer.on_local_event(&local(InputEvent::Key { code, pressed }), 1))
            };
            for focused in [true, false, true] {
                viewer.set_window_share_surface(peer, WindowSurface { focused, ..surface() });
                if focused {
                    assert_eq!(press(&mut viewer), [Disposition::Swallow; 2]);
                    // No pointer came along, so there is none to give back.
                    assert_eq!(sent(&mut viewer), typed);
                } else {
                    assert_eq!(press(&mut viewer), [Disposition::Pass; 2]);
                    assert!(sent(&mut viewer).is_empty());
                }
            }
            // The keyboard of the other computer types where its pointer is.
            for pressed in [true, false] {
                viewer.input_message(peer, Message::Input(InputMsg::Key { code, pressed }), 2);
            }
            assert_eq!(sent(&mut viewer), typed);
            // And this one follows the pointer to the other computer.
            viewer.holder = peer;
            viewer.claim = peer;
            assert_eq!(press(&mut viewer), [Disposition::Swallow; 2]);
            let forwarded = viewer.out.iter().filter(|o| {
                matches!(
                    o,
                    Output::Send {
                        msg: Message::Input(InputMsg::Key { .. }),
                        ..
                    }
                )
            });
            assert_eq!(forwarded.count(), 2);
            assert!(sent(&mut viewer).is_empty());
        }
    }
    #[test]
    fn the_keyboard_of_a_third_computer_does_not_type_into_the_picture() {
        let code = KeyCode::keyboard(4);
        let mut win = viewer();
        win.attach_input(boot(SECOND_MAC), [3; 16], true, false, FeelProfile::default(), 1);
        win.out.clear();
        for pressed in [true, false] {
            win.input_message(SECOND_MAC, Message::Input(InputMsg::Key { code, pressed }), 2);
            assert!(win.out.contains(&Output::Inject(InjectEvent::Key { code, pressed })));
            assert!(sent(&mut win).is_empty());
        }
    }
    #[test]
    fn the_source_gets_its_pointer_back_when_the_last_key_is_up() {
        let (shift, letter) = (KeyCode::LEFT_SHIFT, KeyCode::keyboard(4));
        let left = |pressed| {
            local(InputEvent::Button {
                button: MouseButton::Left,
                pressed,
            })
        };
        let mut win = viewer();
        // What follows a key.
        let after = |win: &mut Router, code, pressed| {
            let event = local(InputEvent::Key { code, pressed });
            assert_eq!(win.on_local_event(&event, 1), Disposition::Swallow);
            let input = take_window(win);
            assert_eq!(input[0].origin, boot(WIN));
            assert_eq!(input[0].event, WindowInputEvent::Key { code, pressed });
            input[1..].iter().map(|v| v.event.clone()).collect::<Vec<_>>()
        };
        assert!(after(&mut win, shift, true).is_empty());
        assert!(after(&mut win, letter, true).is_empty());
        move_pointer(&mut win, OUTSIDE);
        win.set_window_share_surface(MAC, surface());
        for pressed in [true, false] {
            assert_eq!(win.on_local_event(&left(pressed), 2), Disposition::Pass);
        }
        assert!(sent(&mut win).is_empty());
        assert!(after(&mut win, letter, false).is_empty());
        assert_eq!(after(&mut win, shift, false), [WindowInputEvent::Release]);
        for pressed in [true, false] {
            assert!(after(&mut win, letter, pressed).is_empty());
        }
        assert_eq!(win.holder, WIN);
        move_pointer(&mut win, INSIDE);
        assert!(matches!(sent(&mut win)[..], [WindowInputEvent::Pointer { .. }]));
    }
    #[test]
    fn a_key_in_the_middle_of_a_drag_from_elsewhere_belongs_to_the_drag() {
        let key = |pressed| {
            local(InputEvent::Key {
                code: KeyCode::LEFT_CTRL,
                pressed,
            })
        };
        let left = MouseButton::Left;
        // With the mouse of each computer.
        for mouse in [WIN, MAC] {
            let mut win = viewer();
            let button = |win: &mut Router, pressed| {
                if mouse == WIN {
                    win.on_local_event(&local(InputEvent::Button { button: left, pressed }), 1);
                } else {
                    win.input_message(MAC, Message::Input(InputMsg::Button { button: left, pressed }), 1);
                }
            };
            move_pointer(&mut win, OUTSIDE);
            button(&mut win, true);
            // On the way it can also pass over the picture.
            for at in [OUTSIDE, INSIDE] {
                move_pointer(&mut win, at);
                sent(&mut win);
                for pressed in [true, false] {
                    assert_eq!(win.on_local_event(&key(pressed), 2), Disposition::Pass);
                }
                assert!(sent(&mut win).is_empty());
            }
            button(&mut win, false);
            assert_eq!(win.on_local_event(&key(true), 3), Disposition::Swallow);
        }
    }
    #[test]
    fn a_key_that_outlives_the_focus_is_not_seen_here_until_the_next_press() {
        let code = KeyCode::LEFT_CTRL;
        let key = |pressed| local(InputEvent::Key { code, pressed });
        let mut win = viewer();
        move_pointer(&mut win, OUTSIDE);
        sent(&mut win);
        assert_eq!(win.on_local_event(&key(true), 1), Disposition::Swallow);
        win.set_window_share_surface(
            MAC,
            WindowSurface {
                focused: false,
                ..surface()
            },
        );
        let down = WindowInputEvent::Key { code, pressed: true };
        assert_eq!(sent(&mut win), [down, WindowInputEvent::Release]);
        for (pressed, disposition) in [
            (true, Disposition::Swallow),
            (false, Disposition::Swallow),
            (true, Disposition::Pass),
            (false, Disposition::Pass),
        ] {
            assert_eq!(win.on_local_event(&key(pressed), 2), disposition);
        }
        assert!(sent(&mut win).is_empty());
    }
    #[test]
    fn a_scroll_that_began_in_the_picture_ends_there_while_a_key_is_down() {
        let mut win = viewer();
        let command = local(InputEvent::Key {
            code: KeyCode::LEFT_GUI,
            pressed: true,
        });
        win.on_local_event(&command, 1);
        sent(&mut win);
        let arrives = |win: &mut Router, phase| {
            win.input_message(MAC, Message::Input(scroll(phase)), 2);
            let events = sent(win);
            events.iter().any(|v| matches!(v, WindowInputEvent::Scroll { .. }))
        };
        assert!(arrives(&mut win, ScrollPhase::Began));
        move_pointer(&mut win, OUTSIDE);
        assert!(arrives(&mut win, ScrollPhase::Changed));
        move_pointer(&mut win, INSIDE);
        assert!(arrives(&mut win, ScrollPhase::Changed));
        assert!(arrives(&mut win, ScrollPhase::Ended));
        // One that began outside does not go on in the picture.
        move_pointer(&mut win, OUTSIDE);
        assert!(!arrives(&mut win, ScrollPhase::Began));
        move_pointer(&mut win, INSIDE);
        assert!(!arrives(&mut win, ScrollPhase::Changed));
    }
    #[test]
    fn window_share_drag_keeps_its_target_outside_content_until_button_up() {
        let mut win = viewer();
        assert_eq!(
            win.on_local_event(
                &local(InputEvent::Button {
                    button: MouseButton::Left,
                    pressed: true
                }),
                1
            ),
            Disposition::Swallow
        );
        assert!(win.window_viewer_dragging());
        assert!(win.leave_blocked());
        move_pointer(&mut win, Point::new(700., 500.));
        let events = take_window(&mut win);
        assert!(
            events
                .iter()
                .any(|v| matches!(v.event, WindowInputEvent::Pointer { u: 1.0, v: 1.0 }))
        );
        assert!(!events.iter().any(|v| matches!(v.event, WindowInputEvent::Release)));
        let up = CapturedEvent {
            cursor: Some(Point::new(700., 500.)),
            ..local(InputEvent::Button {
                button: MouseButton::Left,
                pressed: false,
            })
        };
        assert_eq!(win.on_local_event(&up, 3), Disposition::Swallow);
        let events = take_window(&mut win);
        assert!(matches!(
            &events[..],
            [
                WindowInput {
                    event: WindowInputEvent::Button { pressed: false, .. },
                    ..
                },
                WindowInput {
                    event: WindowInputEvent::Release,
                    ..
                }
            ]
        ));
        assert!(!win.window_viewer_dragging());
        assert!(!win.window_share.viewer.as_ref().unwrap().active);
        // No artificial move after UP: the next stationary outside click is local.
        let down = CapturedEvent {
            cursor: up.cursor,
            ..local(InputEvent::Button {
                button: MouseButton::Left,
                pressed: true,
            })
        };
        assert_eq!(win.on_local_event(&down, 4), Disposition::Pass);
        assert!(take_window(&mut win).is_empty());
    }
    #[test]
    fn a_click_on_what_lies_over_the_picture_stays_here_and_a_key_does_not() {
        let mut win = viewer();
        let covered = |covered| WindowSurface { covered, ..surface() };
        let button = |pressed| {
            local(InputEvent::Button {
                button: MouseButton::Left,
                pressed,
            })
        };
        let wheel = CapturedEvent {
            source: SourceKind::Mouse,
            ..local(InputEvent::Scroll {
                dx: 0.,
                dy: -1.,
                unit: ScrollUnit::Pixel,
                phase: ScrollPhase::None,
                wheel_steps: None,
            })
        };
        let key = local(InputEvent::Key {
            code: KeyCode::keyboard(4),
            pressed: true,
        });
        // A drag that began in the picture goes on over the taskbar.
        assert_eq!(win.on_local_event(&button(true), 1), Disposition::Swallow);
        win.set_window_share_surface(MAC, covered(true));
        assert!(win.window_viewer_dragging());
        assert_eq!(win.on_local_event(&button(false), 2), Disposition::Swallow);
        take_window(&mut win);
        for event in [button(true), button(false), wheel.clone()] {
            assert_eq!(win.on_local_event(&event, 3), Disposition::Pass);
        }
        assert!(take_window(&mut win).is_empty());
        assert_eq!(win.on_local_event(&key, 4), Disposition::Swallow);
        win.set_window_share_surface(MAC, covered(false));
        for event in [wheel, button(true)] {
            assert_eq!(win.on_local_event(&event, 5), Disposition::Swallow);
        }
    }
    #[test]
    fn the_pointer_of_the_source_does_not_move_under_what_lies_over_the_picture() {
        let covered = |covered| WindowSurface { covered, ..surface() };
        let left = |pressed| {
            local(InputEvent::Button {
                button: MouseButton::Left,
                pressed,
            })
        };
        let mut win = viewer();
        win.set_window_share_surface(MAC, covered(true));
        // The source has its own pointer back.
        assert_eq!(sent(&mut win), [WindowInputEvent::Release]);
        move_pointer(&mut win, Point::new(300., 300.));
        assert!(sent(&mut win).is_empty());
        win.set_window_share_surface(MAC, covered(false));
        assert!(matches!(sent(&mut win)[..], [WindowInputEvent::Pointer { .. }]));

        // What is dragged in the picture moves on there.
        assert_eq!(win.on_local_event(&left(true), 1), Disposition::Swallow);
        win.set_window_share_surface(MAC, covered(true));
        sent(&mut win);
        move_pointer(&mut win, INSIDE);
        assert!(matches!(sent(&mut win)[..], [WindowInputEvent::Pointer { .. }]));
        assert_eq!(win.on_local_event(&left(false), 2), Disposition::Swallow);
        assert!(matches!(
            sent(&mut win)[..],
            [
                WindowInputEvent::Button { pressed: false, .. },
                WindowInputEvent::Release
            ]
        ));
    }
    #[test]
    fn window_share_blur_balances_source_press_and_rejects_late_geometry() {
        let mut win = viewer();
        win.window_pointer(WIN);
        win.window_local_event(&local(InputEvent::Key {
            code: KeyCode::LEFT_SHIFT,
            pressed: true,
        }));
        win.window_local_event(&local(InputEvent::Button {
            button: MouseButton::Left,
            pressed: true,
        }));
        let mut mac = router(MAC);
        mac.set_window_share_source(SESSION.into(), WIN, geometry());
        for input in take_window(&mut win) {
            mac.window_share_input(input);
        }
        mac.out.clear();
        let mut blurred = surface();
        blurred.focused = false;
        win.set_window_share_surface(MAC, blurred);
        for input in take_window(&mut win) {
            mac.window_share_input(input);
        }
        assert!(mac.out.contains(&Output::Inject(InjectEvent::Key {
            code: KeyCode::LEFT_SHIFT,
            pressed: false
        })));
        assert!(mac.out.contains(&Output::Inject(InjectEvent::Button {
            button: MouseButton::Left,
            pressed: false
        })));
        mac.out.clear();
        let next = WindowInput {
            session_id: SESSION.into(),
            sequence: 100,
            origin: boot(WIN),
            geometry_revision: 2,
            event: WindowInputEvent::Key {
                code: KeyCode::keyboard(4),
                pressed: true,
            },
        };
        mac.window_share_input(next);
        assert!(mac.out.is_empty());
        mac.window_share_input(WindowInput {
            session_id: SESSION.into(),
            sequence: 99,
            origin: boot(WIN),
            geometry_revision: 1,
            event: WindowInputEvent::Key {
                code: KeyCode::keyboard(4),
                pressed: true,
            },
        });
        assert!(mac.out.is_empty());
    }
    #[test]
    fn window_share_origin_change_moves_the_click_and_rejects_old_points() {
        let mut mac = router(MAC);
        let mut g = geometry();
        g.rect = oink_foundation::window_share::WindowRect {
            x: 1470.,
            y: 956.,
            width: 2560.,
            height: 1440.,
        };
        g.width = 2560;
        g.height = 1440;
        mac.set_window_share_source(SESSION.into(), WIN, g);
        let point = |sequence, geometry_revision| WindowInput {
            session_id: SESSION.into(),
            sequence,
            origin: boot(WIN),
            geometry_revision,
            event: WindowInputEvent::Pointer { u: 0.5, v: 0.5 },
        };
        assert!(mac.window_share_input(point(1, 1)));
        g.rect.x = 0.;
        g.revision = 2;
        mac.set_window_share_source(SESSION.into(), WIN, g);
        mac.out.clear();
        assert!(!mac.window_share_input(point(2, 1)));
        assert!(mac.out.is_empty());
        assert!(mac.window_share_input(point(3, 2)));
        mac.window_share_input(WindowInput {
            event: WindowInputEvent::Button {
                button: MouseButton::Left,
                pressed: true,
            },
            ..point(4, 2)
        });
        assert!(matches!(&mac.out[..],[
            Output::Inject(InjectEvent::MoveTo{pos:a}),
            Output::Inject(InjectEvent::MoveTo{pos:b}),
            Output::Inject(InjectEvent::Button{pressed:true,..})
        ] if *a==Point::new(1280.,1676.) && a==b));
    }

    #[test]
    fn window_share_geometry_mapping_and_session_retirement_are_bounded() {
        let mut mac = router(MAC);
        mac.set_window_share_source(SESSION.into(), WIN, geometry());
        mac.out.clear();
        let input = WindowInput {
            session_id: SESSION.into(),
            sequence: 1,
            origin: boot(WIN),
            geometry_revision: 1,
            event: WindowInputEvent::Pointer { u: 0.5, v: 0.5 },
        };
        mac.window_share_input(input.clone());
        assert_eq!(
            mac.out,
            vec![Output::Inject(InjectEvent::MoveTo {
                pos: Point::new(450., 370.)
            })]
        );
        mac.release_window_share(SESSION);
        mac.out.clear();
        mac.window_share_input(WindowInput { sequence: 2, ..input });
        assert!(mac.out.is_empty());
    }
    #[test]
    fn a_viewer_holds_the_pointer_from_its_first_move_until_it_lets_go() {
        let point = || WindowInputEvent::Pointer { u: 0.5, v: 0.5 };
        let key = |pressed| WindowInputEvent::Key {
            code: KeyCode::keyboard(4),
            pressed,
        };
        let left = |pressed| WindowInputEvent::Button {
            button: MouseButton::Left,
            pressed,
        };
        // The mouse of the viewer, and the one of this device that comes back
        // through the viewer.
        for origin in [MAC, WIN] {
            let mut win = router(WIN);
            win.set_window_share_source(SESSION.into(), MAC, geometry());
            for (sequence, event, lent) in [
                (1, key(true), false),
                (2, left(true), false),
                (3, point(), true),
                (4, left(true), true),
                (5, key(false), true),
                (6, left(false), true),
                (7, WindowInputEvent::Release, false),
                // The keyboard can go on after the pointer has left.
                (8, key(true), false),
                (9, key(false), false),
                // A late copy of the first move.
                (3, point(), false),
                (10, point(), true),
            ] {
                win.window_share_input(WindowInput {
                    session_id: SESSION.into(),
                    sequence,
                    origin: boot(origin),
                    geometry_revision: 1,
                    event,
                });
                assert_eq!(win.pointer_lent(), lent, "{sequence}");
            }
        }
    }
    #[test]
    fn the_own_mouse_takes_the_pointer_back_only_while_it_is_here() {
        let own_step = local(InputEvent::PointerDelta { dx: 1., dy: 0. });
        for (holder, lent) in [(WIN, false), (MAC, true)] {
            let mut win = router(WIN);
            win.set_window_share_source(SESSION.into(), MAC, geometry());
            win.holder = holder;
            for (sequence, event) in [
                (1, WindowInputEvent::Pointer { u: 0.5, v: 0.5 }),
                // The other mouse has rested since, and presses where it is.
                (
                    2,
                    WindowInputEvent::Button {
                        button: MouseButton::Left,
                        pressed: true,
                    },
                ),
            ] {
                assert!(win.window_share_input(WindowInput {
                    session_id: SESSION.into(),
                    sequence,
                    origin: boot(MAC),
                    geometry_revision: 1,
                    event,
                }));
                assert!(win.pointer_lent());
                win.on_local_event(&own_step, sequence);
                assert_eq!(win.pointer_lent(), lent, "{sequence}");
            }
        }
    }
    #[test]
    fn the_pointer_comes_back_however_the_viewer_ends() {
        let moved = WindowGeometry {
            revision: 2,
            ..geometry()
        };
        let ends: [fn(&mut Router, WindowGeometry); 7] = [
            |win, _| win.release_window_share(SESSION),
            |win, _| win.clear_window_share(),
            |win, _| win.set_paused(true),
            |win, _| win.detach_input(MAC),
            |win, moved| win.set_window_share_source(SESSION.into(), MAC, moved),
            |win, moved| win.set_window_share_source(independent_surface(0).session_id, MAC, moved),
            |win, _| {
                // The other device has the input focus, and a game begins there.
                win.holder = MAC;
                win.receive_game_state(MAC, win.epoch, u64::MAX, GameMode::On, false, true, None);
            },
        ];
        for (n, end) in ends.into_iter().enumerate() {
            let mut win = router(WIN);
            win.set_window_share_source(SESSION.into(), MAC, geometry());
            win.window_share_input(WindowInput {
                session_id: SESSION.into(),
                sequence: 1,
                origin: boot(MAC),
                geometry_revision: 1,
                event: WindowInputEvent::Pointer { u: 0.5, v: 0.5 },
            });
            assert!(win.pointer_lent());
            end(&mut win, moved);
            assert!(!win.pointer_lent(), "{n}");
        }
    }
    #[test]
    fn a_key_of_the_picture_is_let_go_when_the_keyboard_is_no_longer_seen() {
        let key = |pressed| {
            local(InputEvent::Key {
                code: KeyCode::LEFT_CTRL,
                pressed,
            })
        };
        // The secure desktop of Windows or a lost permission, and a pause.
        let ends: [fn(&mut Router, bool); 2] = [
            |win, seen| win.set_capture_available(seen),
            |win, seen| win.set_input_suspended(!seen),
        ];
        for (n, end) in ends.into_iter().enumerate() {
            let mut win = viewer();
            assert_eq!(win.on_local_event(&key(true), 1), Disposition::Swallow);
            take_window(&mut win);
            end(&mut win, false);
            assert!(matches!(
                &take_window(&mut win)[..],
                [WindowInput {
                    event: WindowInputEvent::Release,
                    ..
                }]
            ));
            // Nobody has seen it come up. The next press is a new one, and this system gets both ends.
            end(&mut win, true);
            win.release_window_share(SESSION);
            for pressed in [true, false] {
                assert_eq!(win.on_local_event(&key(pressed), 2), Disposition::Pass, "{n}");
            }
        }
    }
    #[test]
    fn window_share_windows_alt_tab_returns_to_local_desktop_with_balanced_modifiers() {
        let mut win = viewer();
        assert_eq!(
            win.on_local_event(
                &local(InputEvent::Key {
                    code: KeyCode::LEFT_ALT,
                    pressed: true
                }),
                1
            ),
            Disposition::Swallow
        );
        win.out.clear();
        assert_eq!(
            win.on_local_event(
                &local(InputEvent::Key {
                    code: KeyCode::keyboard(0x2b),
                    pressed: true
                }),
                2
            ),
            Disposition::Swallow
        );
        assert!(win.out.iter().any(|o| matches!(
            o,
            Output::WindowInput {
                input: WindowInput {
                    event: WindowInputEvent::Release,
                    ..
                },
                ..
            }
        )));
        let local_keys: Vec<_> = win
            .out
            .iter()
            .filter_map(|o| {
                if let Output::Inject(InjectEvent::Key { code, pressed }) = o {
                    Some((*code, *pressed))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            local_keys,
            vec![(KeyCode::LEFT_ALT, true), (KeyCode::keyboard(0x2b), true)]
        );
        win.out.clear();
        assert_eq!(
            win.on_local_event(
                &local(InputEvent::Key {
                    code: KeyCode::keyboard(0x2b),
                    pressed: false
                }),
                3
            ),
            Disposition::Swallow
        );
        assert_eq!(
            win.on_local_event(
                &local(InputEvent::Key {
                    code: KeyCode::LEFT_ALT,
                    pressed: false
                }),
                4
            ),
            Disposition::Swallow
        );
        assert!(win.key_refs.is_empty());
        assert!(win.window_share.key_debt.is_empty());
        assert!(!win.out.iter().any(|o| matches!(o, Output::WindowInput { .. })));
    }
    #[test]
    fn window_share_mac_command_tab_releases_the_source_and_balances_local_keys_after_blur() {
        let tab = KeyCode::keyboard(0x2b);
        for command in [KeyCode::LEFT_GUI, KeyCode::RIGHT_GUI] {
            let mut mac = router(MAC);
            mac.set_window_share_surface(WIN, surface());
            mac.out.clear();
            let key = |code, pressed| local(InputEvent::Key { code, pressed });
            assert_eq!(mac.on_local_event(&key(command, true), 1), Disposition::Swallow);
            assert_eq!(mac.on_local_event(&key(tab, true), 2), Disposition::Swallow);
            let mut windows = router(WIN);
            windows.set_window_share_source(SESSION.into(), MAC, geometry());
            windows.out.clear();
            let mut local_keys = Vec::new();
            for output in std::mem::take(&mut mac.out) {
                match output {
                    Output::WindowInput { peer, input } => {
                        assert_eq!(peer, WIN);
                        assert_eq!(input.origin, boot(MAC));
                        windows.window_share_input(input);
                    }
                    Output::Inject(InjectEvent::Key { code, pressed }) => local_keys.push((code, pressed)),
                    _ => {}
                }
            }
            let mapped = windows.map_key(MAC, command);
            let mask = KeyCode::MENU_MASK;
            assert_eq!(
                windows.out,
                [(mapped, true), (mask, true), (mask, false), (mapped, false)]
                    .map(|(code, pressed)| Output::Inject(InjectEvent::Key { code, pressed }))
            );
            assert_eq!(local_keys, [(command, true), (tab, true)]);
            assert!(windows.key_refs.is_empty());
            mac.set_window_share_surface(
                WIN,
                WindowSurface {
                    focused: false,
                    ..surface()
                },
            );
            assert_eq!(mac.on_local_event(&key(tab, false), 3), Disposition::Swallow);
            assert_eq!(mac.on_local_event(&key(command, false), 4), Disposition::Swallow);
            assert_eq!(
                mac.out,
                vec![
                    Output::Inject(InjectEvent::Key {
                        code: tab,
                        pressed: false
                    }),
                    Output::Inject(InjectEvent::Key {
                        code: command,
                        pressed: false
                    }),
                ]
            );
            assert!(mac.keys.is_empty());
            assert!(mac.key_refs.is_empty());
            assert!(mac.window_share.key_debt.is_empty());
        }
    }

    #[test]
    fn a_modifier_that_the_person_still_holds_does_not_come_up_alone() {
        let (alt, letter) = (KeyCode::LEFT_ALT, KeyCode::keyboard(4));
        for (device, peer, mask) in [(MAC, WIN, KeyCode::LEFT_CTRL), (WIN, MAC, KeyCode::MENU_MASK)] {
            let mut source = router(device);
            source.set_window_share_source(SESSION.into(), peer, geometry());
            let mut sequence = 0;
            // What comes up when the viewer lets go after these keys.
            let mut lifted = |keys: &[(KeyCode, bool)]| {
                let keys = keys
                    .iter()
                    .map(|&(code, pressed)| WindowInputEvent::Key { code, pressed });
                for event in keys.chain([WindowInputEvent::Release]) {
                    source.out.clear();
                    sequence += 1;
                    source.window_share_input(WindowInput {
                        session_id: SESSION.into(),
                        sequence,
                        origin: boot(peer),
                        geometry_revision: 1,
                        event,
                    });
                }
                let mut lifted = Vec::new();
                for output in &source.out {
                    if let Output::Inject(InjectEvent::Key { code, pressed }) = output {
                        lifted.push((*code, *pressed));
                    }
                }
                lifted
            };
            assert_eq!(lifted(&[(alt, true)]), [(mask, true), (mask, false), (alt, false)]);
            // The person has let go of it, or a key that is not a modifier is down with it.
            assert!(lifted(&[(alt, true), (alt, false)]).is_empty());
            let mut both = lifted(&[(alt, true), (letter, true)]);
            both.sort();
            assert_eq!(both, [(letter, false), (alt, false)]);
            // This one is Control at the source. A Mac has nothing to put into it.
            let control = lifted(&[(KeyCode::LEFT_GUI, true)]);
            assert_eq!(control.last(), Some(&(KeyCode::LEFT_CTRL, false)));
            assert_eq!(control.len(), if device == MAC { 1 } else { 3 });
        }
    }

    #[test]
    fn window_share_mac_command_held_before_entry_keeps_tab_local() {
        let mut mac = router(MAC);
        let command = KeyCode::RIGHT_GUI;
        let tab = KeyCode::keyboard(0x2b);
        let key = |code, pressed| local(InputEvent::Key { code, pressed });
        assert_eq!(mac.on_local_event(&key(command, true), 1), Disposition::Pass);
        mac.set_window_share_surface(WIN, surface());
        mac.out.clear();
        assert_eq!(mac.on_local_event(&key(tab, true), 2), Disposition::Pass);
        assert_eq!(mac.on_local_event(&key(tab, false), 3), Disposition::Pass);
        assert_eq!(mac.on_local_event(&key(command, false), 4), Disposition::Pass);
        assert!(
            !mac.out
                .iter()
                .any(|o| matches!(o, Output::WindowInput { .. } | Output::Inject(_)))
        );
        assert!(mac.keys.is_empty());
        assert!(mac.window_share.key_debt.is_empty());
    }

    #[test]
    fn window_share_mac_option_tab_is_forwarded_to_the_source() {
        let mut mac = router(MAC);
        mac.set_window_share_surface(WIN, surface());
        mac.out.clear();
        let tab = KeyCode::keyboard(0x2b);
        let option = KeyCode::LEFT_ALT;
        for (code, pressed) in [(option, true), (tab, true), (tab, false), (option, false)] {
            assert_eq!(
                mac.on_local_event(&local(InputEvent::Key { code, pressed }), 1),
                Disposition::Swallow
            );
            let mut events = mac.out.iter().filter_map(|output| match output {
                Output::WindowInput { peer: WIN, input } => Some(&input.event),
                _ => None,
            });
            assert_eq!(events.next(), Some(&WindowInputEvent::Key { code, pressed }));
            assert!(events.next().is_none());
            mac.out.clear();
        }
        assert!(mac.window_share.key_debt.is_empty());
    }

    #[test]
    fn window_share_held_tab_cannot_be_reassigned_by_a_later_switch_modifier() {
        let tab = KeyCode::keyboard(0x2b);
        for (device, peer, modifier) in [(MAC, WIN, KeyCode::LEFT_GUI), (WIN, MAC, KeyCode::LEFT_ALT)] {
            let mut viewer = router(device);
            viewer.set_window_share_surface(peer, surface());
            viewer.out.clear();
            for (code, pressed) in [
                (tab, true),
                (modifier, true),
                (tab, true),
                (tab, false),
                (modifier, false),
            ] {
                assert_eq!(
                    viewer.on_local_event(&local(InputEvent::Key { code, pressed }), 1),
                    Disposition::Swallow
                );
            }
            assert!(viewer.out.iter().any(|output| matches!(output, Output::WindowInput {
                input: WindowInput { event: WindowInputEvent::Repeat { code, n: 1 }, .. }, ..
            } if *code == tab)));
            assert!(!viewer.out.iter().any(|output| matches!(output, Output::Inject(_))));
            assert!(viewer.keys.is_empty());
            assert!(viewer.key_refs.is_empty());
            assert!(viewer.window_share.key_debt.is_empty());
        }
    }

    #[test]
    fn window_share_reattachment_does_not_reuse_input_sequence() {
        let mut win = viewer();
        win.window_pointer(WIN);
        let before = take_window(&mut win).last().unwrap().sequence;
        win.release_window_share(SESSION);
        win.out.clear();
        win.set_window_share_surface(MAC, surface());
        let after = take_window(&mut win).last().unwrap().sequence;
        assert!(after > before);
        let mut mac = router(MAC);
        mac.set_window_share_source(SESSION.into(), WIN, geometry());
        let input = WindowInput {
            session_id: SESSION.into(),
            sequence: 20,
            origin: boot(WIN),
            geometry_revision: 1,
            event: WindowInputEvent::Pointer { u: 0.1, v: 0.1 },
        };
        mac.window_share_input(input.clone());
        mac.release_window_share(SESSION);
        mac.set_window_share_source(SESSION.into(), WIN, geometry());
        mac.out.clear();
        mac.window_share_input(input);
        assert!(mac.out.is_empty());
    }
    #[test]
    fn window_share_resolved_caps_mapping_is_not_transformed_twice() {
        let mut win = viewer();
        assert!(win.input_message(
            MAC,
            Message::Input(InputMsg::CapsKey {
                code: KeyCode::LEFT_SHIFT,
                pressed: true
            }),
            5
        ));
        let input = take_window(&mut win).pop().unwrap();
        assert!(matches!(
            input.event,
            WindowInputEvent::ResolvedKey {
                physical: KeyCode::CAPS_LOCK,
                code: KeyCode::LEFT_SHIFT,
                pressed: true
            }
        ));
        let mut mac = router(MAC);
        mac.input_transforms.get_mut(&MAC).unwrap().macos.keyboard.table.push(
            oink_foundation::input_transform::KeyMapping {
                from: KeyCode::LEFT_SHIFT,
                to: KeyCode::LEFT_ALT,
            },
        );
        mac.set_window_share_source(SESSION.into(), WIN, geometry());
        mac.out.clear();
        mac.window_share_input(input);
        assert!(mac.out.contains(&Output::Inject(InjectEvent::Key {
            code: KeyCode::LEFT_SHIFT,
            pressed: true
        })));
        assert!(!mac.out.contains(&Output::Inject(InjectEvent::Key {
            code: KeyCode::LEFT_ALT,
            pressed: true
        })));
        win.input_message(
            MAC,
            Message::Input(InputMsg::CapsKey {
                code: KeyCode::LEFT_SHIFT,
                pressed: false,
            }),
            6,
        );
        mac.out.clear();
        for input in take_window(&mut win) {
            mac.window_share_input(input);
        }
        assert!(mac.out.contains(&Output::Inject(InjectEvent::Key {
            code: KeyCode::LEFT_SHIFT,
            pressed: false
        })));
    }
    fn move_pointer(win: &mut Router, point: Point) {
        let before = win.local_pointer().unwrap();
        win.on_local_event(
            &CapturedEvent {
                physical: true,
                source: SourceKind::Mouse,
                time_us: 10,
                cursor: Some(point),
                event: InputEvent::PointerDelta {
                    dx: point.x - before.x,
                    dy: point.y - before.y,
                },
            },
            10,
        );
        assert_eq!(win.local_pointer(), Some(point));
    }
    fn scroll(phase: ScrollPhase) -> InputMsg {
        InputMsg::Scroll {
            source: SourceKind::Touchpad,
            dx: 0.,
            dy: 5.,
            unit: ScrollAmount::Pixels,
            phase,
            wheel_steps: None,
        }
    }
    #[test]
    fn window_share_wheel_preserves_source_line_setting_and_native_step_option() {
        for by_lines in [true, false] {
            let mut win = viewer();
            win.feel.wheel_lines_per_notch = Some(3.);
            win.cfg.settings.forward_wheel_by_lines = by_lines;
            let event = CapturedEvent {
                source: SourceKind::Mouse,
                ..local(InputEvent::Scroll {
                    dx: 0.,
                    dy: 1.,
                    unit: ScrollUnit::Line,
                    phase: ScrollPhase::None,
                    wheel_steps: Some(Point::new(0., 1.)),
                })
            };
            assert_eq!(win.on_local_event(&event, 5), Disposition::Swallow);
            let input = take_window(&mut win).pop().unwrap();
            assert!(matches!(
                input.event,
                WindowInputEvent::Scroll {
                    dy: 3.0,
                    unit: WindowScrollAmount::Lines,
                    ..
                }
            ));
            if let WindowInputEvent::Scroll { wheel_steps, .. } = &input.event {
                assert_eq!(*wheel_steps, (!by_lines).then_some(Point::new(0., 1.)));
            }
            let mut mac = router(MAC);
            mac.cfg.settings.remote_scroll_speed = 1.;
            mac.cfg.settings.scroll_output = Some(ScrollUnit::Pixel);
            mac.set_window_share_source(SESSION.into(), WIN, geometry());
            mac.out.clear();
            mac.window_share_input(input);
            let expected = if by_lines {
                (96., ScrollUnit::Pixel)
            } else {
                (1., ScrollUnit::Line)
            };
            assert!(mac.out.contains(&Output::Inject(InjectEvent::Scroll {
                dx: 0.,
                dy: expected.0,
                unit: expected.1,
                phase: ScrollPhase::None
            })));
        }
    }
    #[test]
    fn window_share_preserves_incoming_scroll_units_without_intermediate_conversion() {
        let mut win = viewer();
        let msg = InputMsg::Scroll {
            source: SourceKind::Mouse,
            dx: 0.125,
            dy: -0.25,
            unit: ScrollAmount::Reference,
            phase: ScrollPhase::None,
            wheel_steps: None,
        };
        assert!(win.input_message(MAC, Message::Input(msg), 5));
        assert!(matches!(
            take_window(&mut win).pop().unwrap().event,
            WindowInputEvent::Scroll {
                unit: WindowScrollAmount::Reference,
                dx: 0.125,
                dy: -0.25,
                wheel_steps: None,
                ..
            }
        ));
    }
    #[test]
    fn window_share_consumes_native_contact_tail_until_lift_then_restores_windows() {
        use oink_foundation::contacts::{Contact, Frame, Phase, Sample, Surface};
        let mut win = router(WIN);
        win.set_touchpad_contacts(Some(5));
        win.accept_contacts = true;
        win.cfg.settings.mac_scroll_feel = false;
        let mut sample = Sample {
            device: 7,
            time_us: 1,
            surface: Surface {
                width: 10_000,
                height: 10_000,
            },
            len: 1,
            ..Sample::default()
        };
        sample.contacts[0] = Contact {
            id: 1,
            x: 1000,
            y: 1000,
        };
        let begin = Frame::between(None, &sample);
        win.out.clear();
        assert!(win.input_message(MAC, Message::Input(InputMsg::TouchpadContacts(begin)), 2));
        assert!(win.out.contains(&Output::Inject(InjectEvent::TouchpadContacts(begin))));
        win.out.clear();
        win.set_window_share_surface(MAC, surface());
        assert!(
            win.out
                .iter()
                .any(|o| matches!(o,Output::Inject(InjectEvent::TouchpadContacts(f)) if f.phase==Phase::Cancel))
        );
        win.out.clear();
        let changed = Frame {
            phase: Phase::Move,
            ..begin
        };
        win.input_message(MAC, Message::Input(InputMsg::TouchpadContacts(changed)), 3);
        assert!(
            !win.out
                .iter()
                .any(|o| matches!(o, Output::Inject(InjectEvent::TouchpadContacts(_))))
        );
        move_pointer(&mut win, Point::new(700., 500.));
        win.out.clear();
        win.input_message(MAC, Message::Input(InputMsg::TouchpadContacts(changed)), 4);
        assert!(
            !win.out
                .iter()
                .any(|o| matches!(o, Output::Inject(InjectEvent::TouchpadContacts(_))))
        );
        let ended = Frame::between(
            Some(&sample),
            &Sample {
                len: 0,
                time_us: 5,
                ..sample
            },
        );
        win.input_message(MAC, Message::Input(InputMsg::TouchpadContacts(ended)), 5);
        assert!(!win.window_share.contacts_blocked.contains(&MAC));
        win.out.clear();
        win.input_message(MAC, Message::Input(InputMsg::TouchpadContacts(begin)), 6);
        assert!(win.out.contains(&Output::Inject(InjectEvent::TouchpadContacts(begin))));
    }
    #[test]
    fn window_share_retired_scroll_tail_cannot_resume_after_reentry_or_new_fingers() {
        let mut win = viewer();
        for phase in [ScrollPhase::Began, ScrollPhase::Ended] {
            win.input_message(MAC, Message::Input(scroll(phase)), 1);
        }
        take_window(&mut win);
        move_pointer(&mut win, Point::new(700., 500.));
        take_window(&mut win);
        move_pointer(&mut win, Point::new(200., 200.));
        take_window(&mut win);
        // A new finger gesture may precede the old gesture's MomentumBegan.
        win.input_message(MAC, Message::Input(scroll(ScrollPhase::Began)), 2);
        assert!(take_window(&mut win).iter().any(|v| matches!(
            v.event,
            WindowInputEvent::Scroll {
                phase: ScrollPhase::Began,
                ..
            }
        )));
        for phase in [ScrollPhase::MomentumBegan, ScrollPhase::Momentum] {
            win.input_message(MAC, Message::Input(scroll(phase)), 3);
            assert!(take_window(&mut win).is_empty());
        }
        win.input_message(MAC, Message::Input(scroll(ScrollPhase::Changed)), 4);
        assert!(take_window(&mut win).iter().any(|v| matches!(
            v.event,
            WindowInputEvent::Scroll {
                phase: ScrollPhase::Changed,
                ..
            }
        )));
        win.input_message(MAC, Message::Input(scroll(ScrollPhase::Ended)), 5);
        take_window(&mut win);
        win.input_message(MAC, Message::Input(scroll(ScrollPhase::MomentumEnded)), 6);
        assert!(take_window(&mut win).is_empty());
        win.input_message(MAC, Message::Input(scroll(ScrollPhase::MomentumBegan)), 7);
        assert!(take_window(&mut win).iter().any(|v| matches!(
            v.event,
            WindowInputEvent::Scroll {
                phase: ScrollPhase::MomentumBegan,
                ..
            }
        )));
        move_pointer(&mut win, Point::new(700., 500.));
        take_window(&mut win);
        move_pointer(&mut win, Point::new(200., 200.));
        take_window(&mut win);
        win.input_message(MAC, Message::Input(scroll(ScrollPhase::Momentum)), 8);
        assert!(take_window(&mut win).is_empty());
        let wheel = InputMsg::Scroll {
            source: SourceKind::Mouse,
            dx: 0.,
            dy: 1.,
            unit: ScrollAmount::Lines,
            phase: ScrollPhase::None,
            wheel_steps: None,
        };
        win.input_message(MAC, Message::Input(wheel), 9);
        assert!(take_window(&mut win).iter().any(|v| matches!(
            v.event,
            WindowInputEvent::Scroll {
                phase: ScrollPhase::None,
                ..
            }
        )));
    }
    #[test]
    fn window_share_retired_gesture_changed_waits_for_a_new_begin() {
        let mut win = viewer();
        let gesture = |phase| {
            Message::Input(InputMsg::Gesture {
                source: SourceKind::Touchpad,
                gesture: Gesture::Magnify { amount: 0.1, phase },
            })
        };
        win.input_message(MAC, gesture(GesturePhase::Began), 1);
        take_window(&mut win);
        move_pointer(&mut win, Point::new(700., 500.));
        take_window(&mut win);
        move_pointer(&mut win, Point::new(200., 200.));
        take_window(&mut win);
        for phase in [GesturePhase::Changed, GesturePhase::Ended] {
            win.input_message(MAC, gesture(phase), 2);
            assert!(take_window(&mut win).is_empty());
        }
        win.input_message(MAC, gesture(GesturePhase::Began), 3);
        assert!(take_window(&mut win).iter().any(|v| matches!(
            v.event,
            WindowInputEvent::Gesture {
                gesture: Gesture::Magnify {
                    phase: GesturePhase::Began,
                    ..
                },
                ..
            }
        )));
    }
    #[test]
    fn window_share_new_scroll_survives_an_older_windows_momentum_retirement() {
        let mut win = router(WIN);
        win.set_touchpad_contacts(Some(5));
        win.accept_contacts = true;
        win.cfg.settings.mac_scroll_feel = false;
        for phase in [ScrollPhase::Began, ScrollPhase::Ended, ScrollPhase::MomentumBegan] {
            win.input_message(MAC, Message::Input(scroll(phase)), 1);
        }
        assert!(win.multifinger.contains_key(&MAC));
        win.set_window_share_surface(MAC, surface());
        take_window(&mut win);
        assert!(win.multifinger.get(&MAC).is_some_and(|state| state.retired));
        win.input_message(MAC, Message::Input(scroll(ScrollPhase::Began)), 2);
        take_window(&mut win);
        win.input_message(MAC, Message::Input(scroll(ScrollPhase::Changed)), 3);
        assert!(take_window(&mut win).iter().any(|v| matches!(
            v.event,
            WindowInputEvent::Scroll {
                phase: ScrollPhase::Changed,
                ..
            }
        )));
        win.input_message(MAC, Message::Input(scroll(ScrollPhase::MomentumEnded)), 4);
        assert!(take_window(&mut win).is_empty());
        win.input_message(MAC, Message::Input(scroll(ScrollPhase::Changed)), 5);
        assert!(take_window(&mut win).iter().any(|v| matches!(
            v.event,
            WindowInputEvent::Scroll {
                phase: ScrollPhase::Changed,
                ..
            }
        )));
    }
    #[test]
    fn window_share_cleanup_cancels_gestures_without_replaying_the_previous_delta() {
        use oink_foundation::input::SwipeAxis;
        let cases = [
            (
                Gesture::Magnify {
                    amount: 0.25,
                    phase: GesturePhase::Began,
                },
                Gesture::Magnify {
                    amount: 0.,
                    phase: GesturePhase::Cancelled,
                },
            ),
            (
                Gesture::Rotate {
                    degrees: 20.,
                    phase: GesturePhase::Began,
                },
                Gesture::Rotate {
                    degrees: 0.,
                    phase: GesturePhase::Cancelled,
                },
            ),
            (
                Gesture::DockSwipe {
                    axis: SwipeAxis::Horizontal,
                    progress: 0.5,
                    velocity: 2.,
                    phase: GesturePhase::Began,
                },
                Gesture::DockSwipe {
                    axis: SwipeAxis::Horizontal,
                    progress: 0.5,
                    velocity: 0.,
                    phase: GesturePhase::Cancelled,
                },
            ),
        ];
        for (began, cancelled) in cases {
            let mut mac = router(MAC);
            mac.set_window_share_source(SESSION.into(), WIN, geometry());
            mac.window_share_input(WindowInput {
                session_id: SESSION.into(),
                sequence: 1,
                origin: boot(WIN),
                geometry_revision: 1,
                event: WindowInputEvent::Gesture {
                    source: SourceKind::Touchpad,
                    gesture: began,
                },
            });
            mac.out.clear();
            mac.window_share_input(WindowInput {
                session_id: SESSION.into(),
                sequence: 2,
                origin: boot(WIN),
                geometry_revision: 1,
                event: WindowInputEvent::Release,
            });
            assert_eq!(mac.out, vec![Output::Inject(InjectEvent::Gesture(cancelled))]);
        }
    }
}
