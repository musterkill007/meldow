//! Bind media to the kernel route for the already authenticated Oink peer.
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};

/// UDP connect selects the route without sending a datagram. The temporary
/// socket's port is discarded; WebRTC binds its own socket on the selected IP.
pub(super) fn media_bind_address(peer: SocketAddr) -> io::Result<SocketAddr> {
    media_bind_address_with(peer, |peer| {
        let unspecified = match peer {
            SocketAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            SocketAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        };
        let socket = UdpSocket::bind(SocketAddr::new(unspecified, 0))?;
        socket.connect(peer)?;
        socket.local_addr()
    })
}

fn media_bind_address_with(
    peer: SocketAddr,
    resolve: impl FnOnce(SocketAddr) -> io::Result<SocketAddr>,
) -> io::Result<SocketAddr> {
    if peer.port() == 0 || !concrete_unicast(peer.ip()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "window media requires a concrete unicast peer address and port",
        ));
    }
    let mut local = resolve(peer)?;
    if local.port() == 0
        || !concrete_unicast(local.ip())
        || peer.is_ipv4() != local.is_ipv4()
        || (local.ip().is_loopback() && !peer.ip().is_loopback())
    {
        return Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            "the peer route did not select a usable local media address",
        ));
    }
    // Preserve an IPv6 scope ID supplied by the route lookup.
    local.set_port(0);
    Ok(local)
}

fn concrete_unicast(ip: IpAddr) -> bool {
    !ip.is_unspecified() && !ip.is_multicast() && !matches!(ip, IpAddr::V4(ip) if ip == Ipv4Addr::BROADCAST)
}

#[cfg(test)]
mod tests {
    use super::media_bind_address_with;
    use std::io;
    use std::net::{SocketAddr, SocketAddrV6};

    fn addr(value: &str) -> SocketAddr {
        value.parse().unwrap()
    }

    #[test]
    fn binds_the_kernel_selected_lan_address_for_the_exact_peer() {
        let peer = addr("192.0.2.108:47470");
        let bind = media_bind_address_with(peer, |requested| {
            assert_eq!(requested, peer);
            Ok(addr("192.0.2.49:63430"))
        })
        .unwrap();
        assert_eq!(bind, addr("192.0.2.49:0"));
    }

    #[test]
    fn keeps_a_tunnel_address_when_it_is_the_kernel_route() {
        let bind = media_bind_address_with(addr("198.51.100.12:47470"), |_| Ok(addr("203.0.113.7:45000"))).unwrap();
        assert_eq!(bind, addr("203.0.113.7:0"));
    }

    #[test]
    fn rejects_unusable_peers_before_route_lookup() {
        for peer in [
            "0.0.0.0:47470",
            "224.0.0.251:47470",
            "255.255.255.255:47470",
            "[::]:47470",
            "[ff02::fb]:47470",
            "192.0.2.108:0",
        ] {
            let error =
                media_bind_address_with(addr(peer), |_| panic!("invalid peer reached route lookup")).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{peer}");
        }
    }

    #[test]
    fn rejects_invalid_local_addresses_without_wildcard_fallback() {
        for local in [
            "0.0.0.0:45000",
            "224.0.0.251:45000",
            "255.255.255.255:45000",
            "127.0.0.1:45000",
            "192.0.2.49:0",
            "[2001:db8::49]:45000",
        ] {
            let error = media_bind_address_with(addr("192.0.2.108:47470"), |_| Ok(addr(local))).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::AddrNotAvailable, "{local}");
        }
        let error =
            media_bind_address_with(addr("[2001:db8::108]:47470"), |_| Ok(addr("192.0.2.49:45000"))).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AddrNotAvailable);
    }

    #[test]
    fn permits_loopback_only_for_an_explicit_loopback_peer() {
        let bind = media_bind_address_with(addr("127.0.0.1:47470"), |_| Ok(addr("127.0.0.1:45000"))).unwrap();
        assert_eq!(bind, addr("127.0.0.1:0"));
    }

    #[test]
    fn preserves_ipv6_scope_while_requesting_a_fresh_media_port() {
        let peer = SocketAddr::V6(SocketAddrV6::new("fe80::108".parse().unwrap(), 47470, 0, 4));
        let local = SocketAddr::V6(SocketAddrV6::new("fe80::49".parse().unwrap(), 45000, 0, 4));
        let bind = media_bind_address_with(peer, |_| Ok(local)).unwrap();
        assert_eq!(
            bind,
            SocketAddr::V6(SocketAddrV6::new("fe80::49".parse().unwrap(), 0, 0, 4))
        );
    }

    #[test]
    fn propagates_route_failure_without_trying_another_interface() {
        let error =
            media_bind_address_with(addr("192.0.2.108:47470"), |_| Err(io::Error::from_raw_os_error(65))).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(65));
    }
}
