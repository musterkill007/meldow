use super::http::{Request, Signal};
use super::*;
use anyhow::{Context, Result, bail, ensure};
use oink_video::sender::{PhoneChannel, PhoneSender};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;
use tokio::time::timeout;

const HANDSHAKE: Duration = Duration::from_secs(22);
const CHECK: Duration = Duration::from_millis(400);
const INPUT_LIFETIME: Duration = Duration::from_millis(250);

// Both clocks are monotonic. The phone advances the last host timestamp by the time
// since it received it. Network delay can only make the resulting input look older.
fn input_in_time(elapsed: Duration, at: u64) -> bool {
    let at = Duration::from_millis(at);
    at <= elapsed + Duration::from_millis(2) && elapsed.saturating_sub(at) < INPUT_LIFETIME
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum Message {
    Auth {
        key: String,
    },
    Ping,
    Stop,
    Visibility {
        visible: bool,
    },
    Tap {
        at: u64,
        frame: u32,
        x: f64,
        y: f64,
        width: u32,
        height: u32,
    },
    Scroll {
        at: u64,
        frame: u32,
        x: f64,
        y: f64,
        width: u32,
        height: u32,
        dy: f64,
    },
}

// The phone can initiate checks against this computer's single host candidate.
// Only use a candidate supplied by the phone if it matches the signaling peer.
// This avoids probing unrelated hosts, relays or untrusted mDNS names.
fn answer_for_peer(sdp: &str, peer: IpAddr) -> Result<String> {
    ensure!(crate::window_share::wire::valid_sdp(sdp), "invalid session description");
    let mut out = String::new();
    for line in sdp.lines() {
        ensure!(!line.contains('\r'), "invalid line");
        if let Some(candidate) = line.strip_prefix("a=candidate:") {
            let fields: Vec<_> = candidate.split_whitespace().take(8).collect();
            if fields.len() != 8
                || !fields[2].eq_ignore_ascii_case("udp")
                || fields[4].parse::<IpAddr>() != Ok(peer)
                || fields[7] != "host"
            {
                continue;
            }
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    Ok(out)
}

async fn authenticate(
    first: Request,
    rx: &mut mpsc::Receiver<Request>,
    secret: &str,
) -> Result<(Arc<PhoneSender>, PhoneChannel)> {
    let peer = first.peer;
    let id = key()?;
    let (sender, channel) = PhoneSender::new(peer, Arc::new(|_| {})).await?;
    let offer = sender.offer().await?;
    ensure!(
        first.reply.send(Ok(json!({"id":id,"sdp":offer}).to_string())).is_ok(),
        "offer abandoned"
    );
    loop {
        let request = rx.recv().await.context("server closed")?;
        if let Signal::Answer { id: ticket, sdp } = &request.signal
            && request.peer.ip() == peer.ip()
            && *ticket == id
        {
            let answer = answer_for_peer(sdp, peer.ip())?;
            sender.answer(answer).await?;
            let _ = request.reply.send(Ok("{}".into()));
            break;
        }
        request.reject(409);
    }
    let raw = channel.recv().await?;
    if !matches!(serde_json::from_str(&raw), Ok(Message::Auth { key }) if key == secret) {
        let _ = channel.send(r#"{"type":"error","reason":"denied"}"#).await;
        bail!("phone authentication failed");
    }
    Ok((Arc::new(sender), channel))
}

pub(super) struct Live {
    sender: Arc<PhoneSender>,
    channel: PhoneChannel,
}

impl Live {
    pub(super) async fn end(self) {
        self.sender.set_visible(false);
        let _ = timeout(Duration::from_millis(150), self.channel.send(r#"{"type":"ended"}"#)).await;
        self.sender.close().await;
    }
}

impl Invitation {
    pub(super) async fn connections(&mut self, rx: &mut mpsc::Receiver<Request>) -> Result<PhoneState> {
        let mut paired = false;
        loop {
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(PhoneState::Expired);
            }
            let Ok(Some(first)) = timeout(remaining, rx.recv()).await else {
                return Ok(PhoneState::Expired);
            };
            if !matches!(&first.signal, Signal::Offer { hint } if *hint == self.key[..16]) {
                first.reject(403);
                continue;
            }
            lock(&self.status).state = PhoneState::Connecting;
            let handshake = authenticate(first, rx, &self.key);
            let Ok(Ok((sender, channel))) = timeout(remaining.min(HANDSHAKE), handshake).await else {
                lock(&self.status).state = if paired {
                    PhoneState::Paused
                } else {
                    PhoneState::Waiting
                };
                continue;
            };
            // Consume the QR on first successful proof. Reconnection credentials
            // live only in the authenticated viewer and rotate on every join.
            let next = key()?;
            let start = Instant::now();
            let welcome = json!({
                "type": "live", "clock": 0, "control": self.source.control(), "key": next,
                "title": self.source.title().chars().take(128).collect::<String>()
            });
            if channel.send(&welcome.to_string()).await.is_err() {
                sender.close().await;
                continue;
            }
            self.key = next;
            paired = true;
            lock(&self.status).url = None;
            self.live = Some(Live { sender, channel });
            let Live { sender, channel } = self.live.as_ref().unwrap();
            let result = {
                let live = self.stream(sender, channel, start);
                tokio::pin!(live);
                loop {
                    tokio::select! {
                        result = &mut live => break result,
                        request = rx.recv() => {
                            let Some(request) = request else { break Ok(true) };
                            let reconnect = matches!(&request.signal, Signal::Offer { hint } if *hint == self.key[..16]);
                            request.reject(if reconnect { 409 } else { 403 });
                        }
                    }
                }
            };
            if result.is_err() {
                let _ = channel.send(r#"{"type":"error","reason":"capture"}"#).await;
            }
            if result? {
                return Ok(PhoneState::Ended);
            }
            sender.close().await;
            self.live = None;
            lock(&self.status).state = PhoneState::Paused;
            self.deadline = Instant::now() + RECONNECT;
        }
    }

    // true ends the invitation, false gives this browser a short reconnect window.
    async fn stream(&self, sender: &Arc<PhoneSender>, channel: &PhoneChannel, start: Instant) -> Result<bool> {
        let mut view = View {
            start,
            target: None,
            visible: true,
            minimized: false,
            touched: None,
            last_error: None,
        };
        #[cfg(all(test, feature = "phone-trial"))]
        let mut _feed = None;
        let mut check = tokio::time::interval(CHECK);
        check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut heard = Instant::now();
        loop {
            tokio::select! {
                _ = check.tick() => {
                    if heard.elapsed() > if view.visible { Duration::from_secs(16) } else { RECONNECT } {
                        return Ok(false);
                    }
                    let source = self.source.clone();
                    let revision = view.target.as_ref().map_or(1, |(_, g)| g.revision + 1);
                    let image = tokio::task::spawn_blocking(move || source.snapshot(revision)).await?;
                    let Ok(image) = image else {
                        let _ = channel.send(r#"{"type":"error","reason":"closed"}"#).await;
                        return Ok(true);
                    };
                    let Some((current, geometry)) = image else {
                        if !view.minimized {
                            view.minimized = true;
                            view.update_visibility(self, sender);
                            if channel.send(r#"{"type":"paused"}"#).await.is_err() { return Ok(false); }
                        }
                        continue;
                    };
                    let restoring = std::mem::take(&mut view.minimized);
                    if restoring && channel.send(r#"{"type":"resumed"}"#).await.is_err() {
                        return Ok(false);
                    }
                    if let Some((_, old)) = &view.target {
                        if old.rect != geometry.rect || (old.width, old.height) != (geometry.width, geometry.height) {
                            let capture = sender.clone();
                            tokio::task::spawn_blocking(move || capture.resize(geometry)).await??;
                            view.target = Some((current, geometry));
                        }
                        if restoring { view.update_visibility(self, sender); }
                    } else {
                        // A hidden source holds only its selection. Start the one
                        // authorized window on its first usable desktop frame.
                        let capture = sender.clone();
                        let cancel = self.cancel.clone();
                        let source = self.source.clone();
                        #[cfg(all(test, feature = "phone-trial"))]
                        if matches!(source, Source::Fixture(_)) {
                            _feed = Some(trial::feed(sender, geometry));
                        }
                        let window = tokio::task::spawn_blocking(move || -> Result<_> {
                            ensure!(!*cancel.borrow() && source.allowed(), "grant revoked");
                            match source {
                                Source::Desktop { .. } => capture.start(&current, geometry)?,
                                #[cfg(all(test, feature = "phone-trial"))]
                                Source::Fixture(_) => {}
                            }
                            Ok(current)
                        }).await??;
                        view.target = Some((window, geometry));
                        view.update_visibility(self, sender);
                    }
                }
                message = channel.recv() => {
                    let Ok(raw) = message else { return Ok(false) };
                    let Ok(message) = serde_json::from_str::<Message>(&raw) else { return Ok(true) };
                    heard = Instant::now();
                    let (tap, at, frame) = match message {
                        Message::Stop | Message::Auth { .. } => return Ok(true),
                        Message::Ping => {
                            let pong = json!({"type":"pong", "clock":start.elapsed().as_millis()});
                            if channel.send(&pong.to_string()).await.is_err() { return Ok(false); }
                            continue;
                        }
                        Message::Visibility { visible } => {
                            view.visible = visible;
                            view.update_visibility(self, sender);
                            continue;
                        }
                        Message::Tap {x, y, width, height, at, frame} => ((x, y, width, height, None), at, frame),
                        Message::Scroll {x, y, width, height, dy, at, frame} => {
                            ((x, y, width, height, Some(dy)), at, frame)
                        }
                    };
                    if let Err(reason) = view.apply(self, sender, tap, at, frame).await {
                        // Record only coarse reason changes. No titles, addresses,
                        // window identifiers, input values or credentials.
                        let changed = view.last_error != Some(reason);
                        if changed {
                            tracing::info!(reason, "phone input withheld");
                            view.last_error = Some(reason);
                        }
                        if changed || tap.4.is_none() {
                            let message = json!({"type":"error","reason": reason});
                            if channel.send(&message.to_string()).await.is_err() { return Ok(false); }
                        }
                    } else {
                        view.last_error = None;
                    }
                }
            }
        }
    }
}

struct View {
    start: Instant,
    target: Option<(WindowInfo, WindowGeometry)>,
    visible: bool,
    minimized: bool,
    touched: Option<Instant>,
    last_error: Option<&'static str>,
}

impl View {
    fn update_visibility(&self, invite: &Invitation, sender: &PhoneSender) {
        let ready = self.target.is_some() && !self.minimized;
        sender.set_visible(self.visible && ready);
        lock(&invite.status).state = if !ready {
            PhoneState::WaitingWindow
        } else if !self.visible {
            PhoneState::Paused
        } else {
            PhoneState::Live
        };
    }

    async fn apply(
        &mut self,
        invite: &Invitation,
        sender: &Arc<PhoneSender>,
        (x, y, w, h, dy): (f64, f64, u32, u32, Option<f64>),
        at: u64,
        frame: u32,
    ) -> Result<(), &'static str> {
        if !invite.source.control() {
            return Err("readonly");
        }
        let Some((window, geometry)) = &self.target else {
            return Err("stale");
        };
        if !self.visible || self.minimized {
            return Err("stale");
        }
        if (w, h) != (geometry.width, geometry.height) {
            return Err("geometry");
        }
        let start = self.start;
        let revision = geometry.revision;
        let sender = Arc::clone(sender);
        let fresh = move || input_in_time(start.elapsed(), at) && sender.current_picture(frame, revision);
        if !fresh() {
            return Err("stale");
        }
        let now = Instant::now();
        if self
            .touched
            .is_some_and(|last| now.duration_since(last) < Duration::from_millis(30))
        {
            return Err("stale");
        }
        self.touched = Some(now);
        #[cfg(all(test, feature = "phone-trial"))]
        if let Source::Fixture(window) = &invite.source {
            window.deliver(x, dy);
            return Ok(());
        }
        let source = invite.source.clone();
        let cancel = invite.cancel.clone();
        let window = window.clone();
        let geometry = *geometry;
        tokio::task::spawn_blocking(move || {
            let allowed = || source.allowed() && !*cancel.borrow() && fresh();
            input::apply(&window, geometry, x, y, dy, allowed)
        })
        .await
        .unwrap_or(Err("delivery"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_input_budget_includes_network_and_dispatch_time() {
        let at = 12_345;
        let after = |ms| input_in_time(Duration::from_millis(at + ms), at);
        assert!(after(0));
        assert!(after(249));
        assert!(!after(250));
        assert!(!after(3000));
        assert!(!input_in_time(Duration::from_millis(at), u64::MAX));
    }

    #[test]
    fn accepts_only_the_signaling_peers_address() {
        let raw = "v=0\r\na=candidate:1 1 udp 1 192.0.2.1 90 typ host\r\na=candidate:2 1 udp 1 hidden.local 88 typ host\r\na=candidate:3 1 udp 1 192.0.2.2 90 typ host\r\n";
        let answer = answer_for_peer(raw, "192.0.2.2".parse().unwrap()).unwrap();
        assert!(!answer.contains("hidden.local") && !answer.contains("192.0.2.1"));
        assert!(answer.contains("192.0.2.2"));
    }

    #[test]
    fn no_general_desktop_input_or_arbitrary_target_in_channel() {
        for invalid in [
            r#"{"type":"key","code":"KeyA"}"#,
            r#"{"type":"tap","x":0.2,"y":0.4,"width":800,"height":600,"at":1,"frame":2,"id":3}"#,
            r#"{"type":"tap","x":0.2,"y":0.4,"width":800,"height":600}"#,
            r#"{"type":"windowList"}"#,
        ] {
            assert!(serde_json::from_str::<Message>(invalid).is_err());
        }
    }
}
