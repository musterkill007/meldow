//! Short-lived, IPv4-only bootstrap for one local phone. The HTTP side has
//! no window identifiers, input commands, frame data or full invitation key.
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

const HEADER: usize = 8192;
const MAX_BODY: usize = 16 * 1024;
const MAX_CLIENTS: usize = 8;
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

pub(super) async fn serve(listener: TcpListener, sender: mpsc::Sender<Request>) -> anyhow::Result<()> {
    let local = listener.local_addr()?;
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            connection = listener.accept(), if clients.len() < MAX_CLIENTS => {
                let (mut stream, peer) = connection?;
                if !eligible(local.ip(), peer.ip()) {
                    continue;
                }
                let sender = sender.clone();
                clients.spawn(async move {
                    let _ = tokio::time::timeout(Duration::from_secs(14), async {
                        let response = handle(&mut stream, local, peer, sender).await;
                        let (code, mime, body) = match response {
                            Ok((mime, body)) => (200, mime, body),
                            Err(code) => (code, "text/plain", String::new()),
                        };
                        let header = format!(
                            "HTTP/1.1 {code} {}\r\nContent-Type: {mime}; charset=utf-8\r\nContent-Length: {}\r\n\
                            Connection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
                            Referrer-Policy: same-origin\r\nCross-Origin-Resource-Policy: same-origin\r\n\
                            Permissions-Policy: camera=(), microphone=(), geolocation=()\r\n\
                            Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; \
                            connect-src 'self'; media-src 'self' blob:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'\r\n\r\n",
                            if code == 200 { "OK" } else { "Rejected" }, body.len()
                        );
                        stream.write_all(header.as_bytes()).await?;
                        stream.write_all(body.as_bytes()).await?;
                        stream.shutdown().await
                    }).await;
                });
            }
            _ = clients.join_next(), if !clients.is_empty() => {}
        }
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
        length,
        offset,
    }))
}

async fn handle(
    stream: &mut TcpStream,
    local: SocketAddr,
    peer: SocketAddr,
    sender: mpsc::Sender<Request>,
) -> Result<(&'static str, String), u16> {
    let mut bytes = vec![0; HEADER];
    let mut n = 0;
    let route = loop {
        let got = stream.read(&mut bytes[n..]).await.map_err(|_| 400u16)?;
        if got == 0 {
            return Err(400);
        }
        n += got;
        if let Some(route) = parse(&bytes[..n], local)? {
            break route;
        }
        if n == HEADER {
            return Err(413);
        }
    };
    match route.path.as_str() {
        "/" => return Ok(("text/html", HTML.into())),
        "/phone.css" => return Ok(("text/css", CSS.into())),
        "/phone.js" => return Ok(("text/javascript", SCRIPT.into())),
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
    Ok(("application/json", response.await.map_err(|_| 410u16)??))
}

#[cfg(test)]
mod tests {
    use super::*;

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
