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
        x: f64,
        y: f64,
        width: u32,
        height: u32,
    },
    Scroll {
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
            let welcome = json!({
                "type": "live", "control": self.source.control(), "key": next,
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
                let live = self.stream(sender, channel);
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
    async fn stream(&self, sender: &Arc<PhoneSender>, channel: &PhoneChannel) -> Result<bool> {
        let source = self.source.clone();
        let capture = sender.clone();
        let cancel = self.cancel.clone();
        let (window, geometry) = tokio::task::spawn_blocking(move || -> Result<_> {
            let (window, geometry) = source.snapshot(1)?.context("window unavailable")?;
            ensure!(!*cancel.borrow() && source.allowed(), "grant revoked");
            match source {
                Source::Desktop { .. } => capture.start(&window, geometry)?,
                #[cfg(all(test, feature = "phone-trial"))]
                Source::Fixture => {}
            }
            Ok((window, geometry))
        })
        .await??;

        #[cfg(all(test, feature = "phone-trial"))]
        let _feed = if matches!(self.source, Source::Fixture) {
            Some(trial::feed(sender, geometry))
        } else {
            None
        };

        lock(&self.status).state = PhoneState::Live;
        let mut view = View {
            window,
            geometry,
            visible: true,
            minimized: false,
            touched: None,
        };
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
                    let revision = view.geometry.revision + 1;
                    let image = tokio::task::spawn_blocking(move || source.snapshot(revision)).await?;
                    let Ok(image) = image else {
                        let _ = channel.send(r#"{"type":"error","reason":"closed"}"#).await;
                        return Ok(true);
                    };
                    let minimized = image.is_none();
                    if let Some((current, geometry)) = image
                        && (view.geometry.rect != geometry.rect || !view.dimensions(geometry.width, geometry.height))
                    {
                        let capture = sender.clone();
                        tokio::task::spawn_blocking(move || capture.resize(geometry)).await??;
                        view.geometry = geometry;
                        view.window = current;
                    }
                    if minimized != view.minimized {
                        view.minimized = minimized;
                        if minimized { self.show(sender, false); }
                        let kind = if minimized { "paused" } else { "resumed" };
                        if channel.send(&json!({"type": kind}).to_string()).await.is_err() { return Ok(false); }
                        if !minimized { self.show(sender, view.visible); }
                    }
                }
                message = channel.recv() => {
                    let Ok(raw) = message else { return Ok(false) };
                    let Ok(message) = serde_json::from_str::<Message>(&raw) else { return Ok(true) };
                    heard = Instant::now();
                    let tap = match message {
                        Message::Stop | Message::Auth { .. } => return Ok(true),
                        Message::Ping => {
                            if channel.send(r#"{"type":"pong"}"#).await.is_err() { return Ok(false); }
                            continue;
                        }
                        Message::Visibility { visible } => {
                            view.visible = visible;
                            self.show(sender, visible && !view.minimized);
                            continue;
                        }
                        Message::Tap {x, y, width, height} => (x, y, width, height, None),
                        Message::Scroll {x, y, width, height, dy} => (x, y, width, height, Some(dy)),
                    };
                    if !view.apply(self, tap).await && channel.send(r#"{"type":"error","reason":"blocked"}"#).await.is_err() {
                        return Ok(false);
                    }
                }
            }
        }
    }

    fn show(&self, sender: &PhoneSender, visible: bool) {
        sender.set_visible(visible);
        lock(&self.status).state = if visible { PhoneState::Live } else { PhoneState::Paused };
    }
}

struct View {
    window: WindowInfo,
    geometry: WindowGeometry,
    visible: bool,
    minimized: bool,
    touched: Option<Instant>,
}

impl View {
    fn dimensions(&self, width: u32, height: u32) -> bool {
        (width, height) == (self.geometry.width, self.geometry.height)
    }

    async fn apply(&mut self, invite: &Invitation, (x, y, w, h, dy): (f64, f64, u32, u32, Option<f64>)) -> bool {
        if !invite.source.control() || !self.visible || self.minimized || !self.dimensions(w, h) {
            return false;
        }
        let now = Instant::now();
        if self
            .touched
            .is_some_and(|last| now.duration_since(last) < Duration::from_millis(30))
        {
            return true;
        }
        self.touched = Some(now);
        let source = invite.source.clone();
        let cancel = invite.cancel.clone();
        let window = self.window.clone();
        let geometry = self.geometry;
        tokio::task::spawn_blocking(move || {
            input::apply(&window, geometry, x, y, dy, || {
                !*cancel.borrow() && now.elapsed() < Duration::from_millis(250) && source.allowed()
            })
        })
        .await
        .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            r#"{"type":"tap","x":0.2,"y":0.4,"width":800,"height":600,"id":3}"#,
            r#"{"type":"windowList"}"#,
        ] {
            assert!(serde_json::from_str::<Message>(invalid).is_err());
        }
    }
}
