//! macOS asks the person before a program may reach the local network. The
//! interface that receives the picture is a program of its own, so it is asked
//! the first time this Mac shows another computer's picture. Until the person
//! allows it, every datagram to the source fails with `EHOSTUNREACH`. The
//! receiver's own connection checks run out within two seconds of that, long
//! before anyone has read the alert, and a session has only one answer. The
//! receiver therefore holds its answer back until a datagram to the source
//! leaves.
//!
//! The datagram comes from a socket that is not connected, as the connection's
//! own do. macOS closes a connected one when it refuses it. Its send then fails
//! with `EPIPE`, which this wait would take for access.

use std::fmt;

/// macOS kept this program from reaching the source for as long as a session
/// can wait. Only the person at the Mac can allow it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalNetworkBlocked;

impl fmt::Display for LocalNetworkBlocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("macOS does not let this program reach the local network")
    }
}

impl std::error::Error for LocalNetworkBlocked {}

#[cfg(target_os = "macos")]
pub(super) use access::wait_for_access;

#[cfg(target_os = "macos")]
mod access {
    use super::LocalNetworkBlocked;
    use std::io;
    use std::net::{SocketAddr, UdpSocket};
    use std::time::{Duration, Instant};

    /// A session that is still connecting ends after 30 s. The source spends
    /// some of them opening its display, and the connection needs the rest.
    const PATIENCE: Duration = Duration::from_secs(15);
    const RETRY: Duration = Duration::from_millis(250);
    /// macOS also refuses a new build for a moment without asking anybody. Only
    /// a longer refusal is worth a word to the person.
    const TELL_AFTER: Duration = Duration::from_secs(1);
    /// The discard port. The datagram only has to leave this Mac; nothing on
    /// the source reads it.
    const PROBE_PORT: u16 = 9;

    /// Returns once a datagram from `bind` to the source's host leaves. `tell`
    /// runs once if macOS refuses for longer than a moment.
    pub(in crate::receiver) async fn wait_for_access(
        bind: SocketAddr,
        source: SocketAddr,
        tell: impl FnOnce(),
    ) -> Result<(), LocalNetworkBlocked> {
        wait_until_sent(|| probe(bind, source).map(drop), tell, TELL_AFTER, PATIENCE, RETRY).await
    }

    /// A new socket for each try, in case macOS keeps a refusal with the socket.
    /// Hands it out so that a test can see that it is not connected.
    fn probe(bind: SocketAddr, mut source: SocketAddr) -> io::Result<UdpSocket> {
        source.set_port(PROBE_PORT);
        let socket = UdpSocket::bind(bind)?;
        socket.send_to(&[0], source)?;
        Ok(socket)
    }

    async fn wait_until_sent(
        mut probe: impl FnMut() -> io::Result<()>,
        tell: impl FnOnce(),
        tell_after: Duration,
        patience: Duration,
        retry: Duration,
    ) -> Result<(), LocalNetworkBlocked> {
        let started = Instant::now();
        let mut refused = false;
        let mut tell = Some(tell);
        loop {
            // Only this refusal is the wait's business. With any other result
            // the datagram left, or the connection reports the fault as before.
            if !probe().is_err_and(|error| error.kind() == io::ErrorKind::HostUnreachable) {
                if refused {
                    tracing::info!(
                        waited_ms = started.elapsed().as_millis() as u64,
                        "macOS lets the extended display reach the local network"
                    );
                }
                return Ok(());
            }
            if started.elapsed() >= patience {
                tracing::warn!("macOS still keeps the extended display from the local network");
                return Err(LocalNetworkBlocked);
            }
            if !refused {
                refused = true;
                tracing::info!("the extended display waits for local network access on this Mac");
            }
            if started.elapsed() >= tell_after
                && let Some(tell) = tell.take()
            {
                tell();
            }
            tokio::time::sleep(retry).await;
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::cell::Cell;

        const TELL_AFTER: Duration = Duration::from_millis(20);
        const PATIENCE: Duration = Duration::from_millis(60);
        const RETRY: Duration = Duration::from_millis(5);

        fn refusal() -> io::Error {
            io::Error::from_raw_os_error(65)
        }

        #[tokio::test]
        async fn a_datagram_that_leaves_ends_the_wait_at_once() {
            let tries = Cell::new(0);
            let result = wait_until_sent(
                || {
                    tries.set(tries.get() + 1);
                    Ok(())
                },
                || {},
                TELL_AFTER,
                PATIENCE,
                RETRY,
            )
            .await;
            assert_eq!((result, tries.get()), (Ok(()), 1));
        }

        #[tokio::test]
        async fn refusals_are_retried_until_the_person_allows_access() {
            let tries = Cell::new(0);
            let result = wait_until_sent(
                || {
                    tries.set(tries.get() + 1);
                    if tries.get() < 4 { Err(refusal()) } else { Ok(()) }
                },
                || {},
                TELL_AFTER,
                PATIENCE,
                RETRY,
            )
            .await;
            assert_eq!((result, tries.get()), (Ok(()), 4));
        }

        #[tokio::test]
        async fn a_refusal_that_lasts_ends_the_wait_as_blocked() {
            let started = Instant::now();
            let result = wait_until_sent(|| Err(refusal()), || {}, TELL_AFTER, PATIENCE, RETRY).await;
            assert_eq!(result, Err(LocalNetworkBlocked));
            assert!(started.elapsed() >= PATIENCE);
        }

        #[tokio::test]
        async fn a_longer_refusal_is_told_while_the_wait_goes_on() {
            let started = Instant::now();
            let told = Cell::new(None);
            // The person allows access only once they were told.
            let result = wait_until_sent(
                || told.get().map(drop).ok_or_else(refusal),
                || told.set(Some(started.elapsed())),
                TELL_AFTER,
                Duration::from_secs(10),
                RETRY,
            )
            .await;
            assert_eq!(result, Ok(()));
            assert!(told.get().is_some_and(|after| after >= TELL_AFTER));
        }

        #[tokio::test]
        async fn a_short_refusal_is_not_worth_a_word() {
            let tries = Cell::new(0);
            let told = Cell::new(false);
            let result = wait_until_sent(
                || {
                    tries.set(tries.get() + 1);
                    if tries.get() < 4 { Err(refusal()) } else { Ok(()) }
                },
                || told.set(true),
                Duration::from_secs(10),
                Duration::from_secs(10),
                RETRY,
            )
            .await;
            assert_eq!((result, told.get()), (Ok(()), false));
        }

        #[tokio::test]
        async fn other_failures_are_left_to_the_connection() {
            for kind in [io::ErrorKind::ConnectionRefused, io::ErrorKind::NetworkUnreachable] {
                let tries = Cell::new(0);
                let result = wait_until_sent(
                    || {
                        tries.set(tries.get() + 1);
                        Err(kind.into())
                    },
                    || {},
                    TELL_AFTER,
                    PATIENCE,
                    RETRY,
                )
                .await;
                assert_eq!((result, tries.get()), (Ok(()), 1), "{kind:?}");
            }
        }

        #[test]
        fn the_probe_sends_from_a_socket_that_is_not_connected() {
            let bind = "127.0.0.1:0".parse().unwrap();
            let source = "127.0.0.1:47470".parse().unwrap();
            let socket = probe(bind, source).unwrap();
            assert_eq!(socket.peer_addr().unwrap_err().kind(), io::ErrorKind::NotConnected);
        }

        #[tokio::test]
        async fn this_machine_can_send_to_itself() {
            let bind = "127.0.0.1:0".parse().unwrap();
            let source = "127.0.0.1:47470".parse().unwrap();
            assert_eq!(wait_for_access(bind, source, || {}).await, Ok(()));
        }
    }
}
