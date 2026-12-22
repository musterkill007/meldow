//! HTTPS transfers of the update service: the signed manifest and the package.
#[cfg(any(test, feature = "http"))]
use crate::Error;

/// An HTTP proxy that carries the update's HTTPS requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proxy(url::Url);

impl Proxy {
    /// The proxy Windows uses for an HTTPS address, from the `ProxyServer`
    /// value of a user's Internet settings. The value is one `host:port` for
    /// every protocol, or a list such as `http=host:port;https=host:port`.
    /// A list without an `https` entry sends HTTPS directly. SOCKS entries,
    /// proxies reached over TLS and addresses with a user name yield none.
    pub fn for_https(server: &str) -> Option<Self> {
        let address = server
            .split(';')
            .map(str::trim)
            .find_map(|entry| match entry.split_once('=') {
                None => (!entry.is_empty()).then_some(entry),
                Some((protocol, address)) => protocol.trim().eq_ignore_ascii_case("https").then_some(address.trim()),
            })?;
        let url: url::Url = if address.contains("://") {
            address.parse().ok()?
        } else {
            format!("http://{address}").parse().ok()?
        };
        (url.scheme() == "http"
            && url.host_str().is_some_and(|host| !host.is_empty())
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none())
        .then_some(Self(url))
    }
}

/// What a transfer received, and whether the proxy carried it.
#[derive(Debug, PartialEq, Eq)]
pub struct Transfer {
    pub bytes: Vec<u8>,
    pub proxied: bool,
}

/// GET with no redirects for the manifest; a package may follow HTTPS redirects
/// to its CDN. `progress` receives (received, expected) as bytes arrive.
///
/// The request goes through `proxy` when there is one. A proxy that is set but
/// does not carry the request, because it is not running or cannot reach the
/// host, must not take updates away from a computer that reaches the host by
/// itself, so the request then goes out directly.
#[cfg(any(test, feature = "http"))]
pub fn get(
    url: &str,
    limit: u64,
    package: bool,
    proxy: Option<&Proxy>,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Transfer, Error> {
    use std::io::Read;
    let through_proxy = proxy.and_then(|proxy| client(package, Some(proxy)).ok()?.get(url).send().ok());
    let proxied = through_proxy.is_some();
    let response = match through_proxy {
        Some(response) => response,
        None => client(package, None)?.get(url).send().map_err(|_| Error::Network)?,
    };
    if response.status() != reqwest::StatusCode::OK || response.content_length().is_some_and(|n| n > limit) {
        return Err(Error::Network);
    }
    let expected = response.content_length().unwrap_or(limit);
    let mut body = response.take(limit + 1);
    let mut bytes = Vec::with_capacity(expected.min(limit) as usize);
    let mut chunk = vec![0; 256 * 1024];
    loop {
        let read = body.read(&mut chunk).map_err(|_| Error::Network)?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
        if bytes.len() as u64 > limit {
            return Err(Error::Limit);
        }
        progress(bytes.len() as u64, expected);
    }
    Ok(Transfer { bytes, proxied })
}

#[cfg(any(test, feature = "http"))]
fn client(package: bool, proxy: Option<&Proxy>) -> Result<reqwest::blocking::Client, Error> {
    use std::time::Duration;
    let policy = if package {
        reqwest::redirect::Policy::custom(|attempt| {
            if crate::feed::validate_redirect(attempt.url().as_str(), attempt.previous().len()).is_ok() {
                attempt.follow()
            } else {
                attempt.stop()
            }
        })
    } else {
        reqwest::redirect::Policy::none()
    };
    // The client timeout bounds connecting and each read, not the whole body,
    // so a slow but live download is never cut off.
    let mut builder = reqwest::blocking::Client::builder()
        .https_only(!cfg!(any(test, feature = "test-feed")))
        .redirect(policy)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .user_agent("Meldow-updater/1");
    if let Some(Proxy(address)) = proxy {
        builder = builder.proxy(reqwest::Proxy::all(address.as_str()).map_err(|_| Error::Network)?);
    } else if cfg!(test) {
        // A proxy variable in the environment of whoever runs the tests must
        // not carry the requests that the tests send to the loopback address.
        builder = builder.no_proxy();
    }
    builder.build().map_err(|_| Error::Network)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::{SocketAddr, TcpListener},
        thread::JoinHandle,
        time::Duration,
    };

    #[test]
    fn the_proxy_for_https_comes_from_the_windows_setting() {
        let proxy = |address: &str| Some(Proxy(address.parse().unwrap()));
        // One address serves every protocol.
        assert_eq!(Proxy::for_https("127.0.0.1:7890"), proxy("http://127.0.0.1:7890"));
        assert_eq!(
            Proxy::for_https(" proxy.example:8080 "),
            proxy("http://proxy.example:8080")
        );
        assert_eq!(
            Proxy::for_https("http://127.0.0.1:7890"),
            proxy("http://127.0.0.1:7890")
        );
        assert_eq!(Proxy::for_https("[::1]:7890"), proxy("http://[::1]:7890"));
        // A list names the proxy of each protocol; only its https entry counts.
        assert_eq!(
            Proxy::for_https("http=127.0.0.1:1;https=127.0.0.1:2;socks=127.0.0.1:3"),
            proxy("http://127.0.0.1:2")
        );
        assert_eq!(Proxy::for_https("HTTPS = 127.0.0.1:2"), proxy("http://127.0.0.1:2"));
        assert_eq!(Proxy::for_https("http=127.0.0.1:1"), None);
        assert_eq!(Proxy::for_https("socks=127.0.0.1:1080"), None);
        // Nothing usable.
        for server in [
            "",
            " ; ",
            "=127.0.0.1:1",
            "https=",
            "https://127.0.0.1:443",
            "socks5://127.0.0.1:1080",
            "user:secret@127.0.0.1:7890",
            "127.0.0.1:7890/path",
            "127.0.0.1:port",
        ] {
            assert_eq!(Proxy::for_https(server), None, "{server:?}");
        }
    }

    /// Answers one request with `body` and returns the request line it received.
    fn serve(body: &'static [u8]) -> (SocketAddr, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut request = [0u8; 4096];
            let received = stream.read(&mut request).unwrap();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(body).unwrap();
            String::from_utf8_lossy(&request[..received])
                .lines()
                .next()
                .unwrap_or_default()
                .to_owned()
        });
        (address, server)
    }
    fn proxy_at(address: SocketAddr) -> Proxy {
        Proxy::for_https(&address.to_string()).unwrap()
    }
    /// An address nothing listens on: the listener that reserved it is closed.
    fn closed() -> SocketAddr {
        TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap()
    }

    #[test]
    fn a_transfer_without_a_proxy_goes_to_the_host_and_reports_its_progress() {
        let (host, server) = serve(b"manifest");
        let mut reported = Vec::new();
        let transfer = get(
            &format!("http://{host}/manifest.json"),
            64,
            false,
            None,
            &mut |received, expected| reported.push((received, expected)),
        )
        .unwrap();
        assert_eq!(
            transfer,
            Transfer {
                bytes: b"manifest".to_vec(),
                proxied: false
            }
        );
        assert_eq!(server.join().unwrap(), "GET /manifest.json HTTP/1.1");
        assert!(reported.is_sorted());
        assert_eq!(reported.last(), Some(&(8, 8)));
    }

    #[test]
    fn a_transfer_goes_through_the_proxy_when_one_is_set() {
        // The host is never contacted: the proxy receives the request for it.
        let host = closed();
        let (proxy, server) = serve(b"through the proxy");
        let transfer = get(
            &format!("http://{host}/package.msi"),
            64,
            true,
            Some(&proxy_at(proxy)),
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(
            transfer,
            Transfer {
                bytes: b"through the proxy".to_vec(),
                proxied: true
            }
        );
        assert_eq!(
            server.join().unwrap(),
            format!("GET http://{host}/package.msi HTTP/1.1")
        );
    }

    #[test]
    fn a_proxy_that_does_not_answer_gives_way_to_a_direct_transfer() {
        let (host, server) = serve(b"direct");
        let transfer = get(
            &format!("http://{host}/package.msi"),
            64,
            true,
            Some(&proxy_at(closed())),
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(
            transfer,
            Transfer {
                bytes: b"direct".to_vec(),
                proxied: false
            }
        );
        assert_eq!(server.join().unwrap(), "GET /package.msi HTTP/1.1");
    }

    #[test]
    fn a_transfer_fails_when_neither_the_proxy_nor_the_host_answers() {
        let host = closed();
        assert_eq!(
            get(
                &format!("http://{host}/package.msi"),
                64,
                true,
                Some(&proxy_at(closed())),
                &mut |_, _| {}
            ),
            Err(Error::Network)
        );
        assert_eq!(
            get(&format!("http://{host}/package.msi"), 64, true, None, &mut |_, _| {}),
            Err(Error::Network)
        );
    }

    #[test]
    fn a_body_longer_than_the_limit_is_refused() {
        let (host, server) = serve(b"more than four bytes");
        assert_eq!(
            get(&format!("http://{host}/package.msi"), 4, true, None, &mut |_, _| {}),
            Err(Error::Network)
        );
        server.join().unwrap();
    }
}
