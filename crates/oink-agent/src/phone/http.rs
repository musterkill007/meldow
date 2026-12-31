//! Short-lived, IPv4-only bootstrap for one local phone. The HTTP side has
//! no window identifiers, input commands, frame data or full invitation key.
use super::*;
use std::borrow::Cow;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::timeout;

const HEADER: usize = 8192;
const MAX_BODY: usize = 16 * 1024;
const MAX_CLIENTS: usize = 8;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const HTML: &str = include_str!("web/index.html");
const CSS: &str = include_str!("web/phone.css");
const SCRIPT: &str = include_str!("web/phone.js");

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Offer {
    hint: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    id: String,
    sdp: String,
}

pub(super) enum Signal {
    Offer { hint: String },
    Answer { id: String, sdp: String },
}

pub(super) struct Request {
    pub peer: SocketAddr,
    pub signal: Signal,
    pub reply: oneshot::Sender<Result<String, u16>>,
}

impl Request {
    pub fn reject(self, code: u16) {
        let _ = self.reply.send(Err(code));
    }
}

pub(super) async fn serve(
    listener: TcpListener,
    sender: mpsc::Sender<Request>,
    status: Arc<Mutex<PhoneStatus>>,
) -> anyhow::Result<()> {
    let local = listener.local_addr()?;
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            connection = listener.accept(), if clients.len() < MAX_CLIENTS => {
                let (stream, peer) = connection?;
                let sender = sender.clone();
                clients.spawn(exchange(stream, local, peer, sender, status.clone()));
            }
            _ = clients.join_next(), if !clients.is_empty() => {}
        }
    }
}

enum Content {
    Page,
    Head,
    Style,
    Script,
    Signal(String),
}

fn rejection(code: u16) -> &'static str {
    match code {
        403 => "请使用同一可信局域网和有效二维码。\nUse the same trusted network and a valid QR code.",
        404 => "地址无效，请重新扫码。\nInvalid address. Scan the QR code again.",
        408 => "请求超时，请检查网络后重试。\nRequest timed out. Check the network and retry.",
        409 => "有连接正在处理中，请稍后重试。\nConnection busy. Try again shortly.",
        410 => "邀请已失效，请重新生成二维码。\nInvitation expired. Create a new QR code.",
        413 => "请求过大，请重新扫码。\nRequest too large. Scan the QR code again.",
        _ => "请求无效，请用系统浏览器打开原始链接。\nOpen the original link in your browser.",
    }
}

async fn exchange(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    local: SocketAddr,
    peer: SocketAddr,
    sender: mpsc::Sender<Request>,
    status: Arc<Mutex<PhoneStatus>>,
) {
    // An incomplete request must still have time to receive a rejection.
    let response = timeout(REQUEST_TIMEOUT, handle(&mut stream, local, peer, sender))
        .await
        .unwrap_or(Err(408));
    let page = matches!(response, Ok(Content::Page));
    let head = matches!(response, Ok(Content::Head));
    let (code, mime, body) = match response {
        Ok(Content::Page | Content::Head) => (200, "text/html", Cow::Borrowed(HTML)),
        Ok(Content::Style) => (200, "text/css", Cow::Borrowed(CSS)),
        Ok(Content::Script) => (200, "text/javascript", Cow::Borrowed(SCRIPT)),
        Ok(Content::Signal(json)) => (200, "application/json", Cow::Owned(json)),
        Err(code) => (code, "text/plain", Cow::Borrowed(rejection(code))),
    };
    let header = format!(
        "HTTP/1.1 {code} {}\r\nContent-Type: {mime}; charset=utf-8\r\nContent-Length: {}\r\n\
        Connection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
        Referrer-Policy: same-origin\r\nCross-Origin-Resource-Policy: same-origin\r\n\
        Permissions-Policy: camera=(), microphone=(), geolocation=()\r\n\
        Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; \
        connect-src 'self'; media-src 'self' blob:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'\r\n\r\n",
        if code == 200 { "OK" } else { "Rejected" },
        body.len()
    );
    let write = async {
        stream.write_all(header.as_bytes()).await?;
        if !head {
            stream.write_all(body.as_bytes()).await?;
        }
        stream.shutdown().await
    };
    if !matches!(timeout(WRITE_TIMEOUT, write).await, Ok(Ok(()))) {
        return;
    }
    if page {
        lock(&status).page_opened = true;
    } else if code >= 400 {
        // Closing a socket with unread POST data can reset it before the
        // browser reads the rejection. Never parse or dispatch the remainder.
        let mut rest = stream.take(MAX_BODY as u64);
        let mut discard = tokio::io::sink();
        let _ = timeout(Duration::from_millis(150), tokio::io::copy(&mut rest, &mut discard)).await;
    }
}

fn eligible(local: IpAddr, peer: IpAddr) -> bool {
    match (local, peer) {
        (IpAddr::V4(local), IpAddr::V4(peer)) => {
            (local.is_private() && peer.is_private()) || (local.is_loopback() && peer.is_loopback())
        }
        _ => false,
    }
}

struct Route {
    path: String,
    head: bool,
    length: usize,
    offset: usize,
}

// Reject ambiguous framing. Each TCP connection handles exactly one request.
fn parse(raw: &[u8], local: SocketAddr) -> Result<Option<Route>, u16> {
    let mut headers = [httparse::EMPTY_HEADER; 48];
    let mut req = httparse::Request::new(&mut headers);
    let httparse::Status::Complete(offset) = req.parse(raw).map_err(|_| 400u16)? else {
        return Ok(None);
    };
    if offset > HEADER || req.version != Some(1) {
        return Err(400);
    }
    let get = |name: &str| {
        let mut values = req.headers.iter().filter(|h| h.name.eq_ignore_ascii_case(name));
        let value = values.next().map(|h| h.value);
        if values.next().is_some() {
            Err(400u16)
        } else {
            Ok(value)
        }
    };
    if get("host")? != Some(local.to_string().as_bytes()) || get("transfer-encoding")?.is_some() {
        return Err(403);
    }
    let path = req.path.ok_or(400u16)?;
    let length = match (req.method, path) {
        (Some("HEAD"), "/") => 0,
        (Some("GET"), "/" | "/phone.css" | "/phone.js") => 0,
        (Some("POST"), "/offer" | "/answer") => {
            if get("origin")? != Some(format!("http://{local}").as_bytes())
                || get("content-type")? != Some(b"application/json".as_slice())
            {
                return Err(403);
            }
            let bytes = get("content-length")?.ok_or(400u16)?;
            let length = std::str::from_utf8(bytes)
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .ok_or(400u16)?;
            if !(1..=MAX_BODY).contains(&length) {
                return Err(413);
            }
            length
        }
        _ => return Err(404),
    };
    Ok(Some(Route {
        path: path.to_owned(),
        head: req.method == Some("HEAD"),
        length,
        offset,
    }))
}

async fn handle(
    stream: &mut (impl AsyncRead + Unpin),
    local: SocketAddr,
    peer: SocketAddr,
    sender: mpsc::Sender<Request>,
) -> Result<Content, u16> {
    let mut bytes = vec![0; HEADER];
    let mut n = 0;
    let route = loop {
        let got = stream.read(&mut bytes[n..]).await.map_err(|_| 400u16)?;
        if got == 0 {
            return Err(400);
        }
        n += got;
        match parse(&bytes[..n], local) {
            Ok(None) => {}
            // Read the bounded header before refusing the connection. No
            // static asset or signaling request is available outside the LAN.
            _ if !eligible(local.ip(), peer.ip()) => return Err(403),
            Err(code) => return Err(code),
            Ok(Some(route)) => break route,
        }
        if n == HEADER {
            return Err(413);
        }
    };
    match route.path.as_str() {
        "/" if route.head => return Ok(Content::Head),
        "/" => return Ok(Content::Page),
        "/phone.css" => return Ok(Content::Style),
        "/phone.js" => return Ok(Content::Script),
        _ => {}
    }
    let end = route.offset + route.length;
    if n > end {
        return Err(400);
    }
    bytes.resize(end, 0);
    stream.read_exact(&mut bytes[n..]).await.map_err(|_| 400u16)?;
    let body = &bytes[route.offset..];
    let signal = if route.path == "/offer" {
        let Offer { hint } = serde_json::from_slice(body).map_err(|_| 400u16)?;
        Signal::Offer { hint }
    } else {
        let Answer { id, sdp } = serde_json::from_slice(body).map_err(|_| 400u16)?;
        Signal::Answer { id, sdp }
    };
    let (reply, response) = oneshot::channel();
    sender.try_send(Request { peer, signal, reply }).map_err(|_| 409u16)?;
    Ok(Content::Signal(response.await.map_err(|_| 410u16)??))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn request(peer: Ipv4Addr, raw: &str) -> (String, PhoneStatus) {
        let local = SocketAddr::from(([10, 0, 0, 8], 3210));
        let (tx, mut rx) = mpsc::channel(1);
        let status = Arc::new(Mutex::new(PhoneStatus::default()));
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        client.write_all(raw.as_bytes()).await.unwrap();
        exchange(server, local, (peer, 3000).into(), tx, status.clone()).await;
        assert!(rx.try_recv().is_err());
        let mut text = String::new();
        client.read_to_string(&mut text).await.unwrap();
        let result = lock(&status).clone();
        (text, result)
    }

    #[tokio::test(start_paused = true)]
    async fn qr_previews_do_not_mark_the_page_open_or_consume_an_invitation() {
        let peer = Ipv4Addr::new(10, 0, 1, 3);
        let (head, status) = request(peer, "HEAD / HTTP/1.1\r\nHost: 10.0.0.8:3210\r\n\r\n").await;
        assert!(head.starts_with("HTTP/1.1 200") && head.ends_with("\r\n\r\n"));
        assert!(head.contains(&format!("Content-Length: {}\r\n", HTML.len())));
        assert!(!status.page_opened);
        let (page, status) = request(peer, "GET / HTTP/1.1\r\nHost: 10.0.0.8:3210\r\n\r\n").await;
        assert!(page.starts_with("HTTP/1.1 200") && page.ends_with(HTML));
        assert!(status.page_opened);
        assert_eq!(status.state, PhoneState::Off);
    }

    #[tokio::test(start_paused = true)]
    async fn refusals_and_timeouts_respond_without_serving_the_viewer() {
        let lan = Ipv4Addr::new(10, 0, 1, 3);
        let outside = Ipv4Addr::new(192, 0, 2, 10);
        for (peer, raw, code) in [
            (outside, "GET / HTTP/1.1\r\nHost: 10.0.0.8:3210\r\n\r\n", 403),
            (lan, "GET / HTTP/1.1\r\nHost: wrong\r\n\r\n", 403),
            (lan, "GET /windows HTTP/1.1\r\nHost: 10.0.0.8:3210\r\n\r\n", 404),
            (lan, "GET / HTTP/1.1\r\nBad header\r\n\r\n", 400),
            (lan, "GET / HTTP/1.1\r\n", 408),
        ] {
            let (reply, status) = request(peer, raw).await;
            assert!(reply.starts_with(&format!("HTTP/1.1 {code} ")));
            assert_eq!(reply.split_once("\r\n\r\n").unwrap().1, rejection(code));
            assert!(!status.page_opened);
        }
    }

    #[test]
    fn rejects_other_origins_hosts_and_ambiguous_framing() {
        let local = SocketAddr::from(([127, 0, 0, 1], 3210));
        let valid = format!(
            "POST /offer HTTP/1.1\r\nHost: {local}\r\nOrigin: http://{local}\r\nContent-Type: application/json\r\nContent-Length: 20\r\n\r\n"
        );
        assert_eq!(parse(valid.as_bytes(), local).unwrap().unwrap().length, 20);
        for invalid in [
            valid.replace("http://", "http://other."),
            valid.replace("Host: ", "Host: other."),
            valid.replace("Length: 20", "Length: 20000000"),
            valid.replace("Length: 20", "Length: 20\r\nContent-Length: 5"),
            valid.replace("Length: 20", "Length: 20\r\nTransfer-Encoding: chunked"),
            valid.replace("/offer", "/windows"),
            valid.replace("application/json", "text/plain"),
        ] {
            assert!(parse(invalid.as_bytes(), local).is_err());
        }
        assert!(!eligible(local.ip(), IpAddr::V4(Ipv4Addr::new(192, 168, 0, 2))));
    }
}
