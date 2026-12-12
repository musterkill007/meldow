//! Keep a burst of desktop RTP packets in the kernel while the receiver is
//! descheduled. This adds no playout delay: the reader still drains immediately.
use socket2::SockRef;
use std::{
    future::Future,
    io,
    net::{SocketAddr, TcpListener, UdpSocket},
    pin::Pin,
    sync::Arc,
    time::Duration,
};
use webrtc::runtime::{
    AsyncInterval, AsyncTcpListener, AsyncTcpStream, AsyncUdpSocket, JoinHandle, Runtime, TokioRuntime,
};

// At 45 Mbit/s this holds a keyframe or a short burst of several display updates.
const RECEIVE_BYTES: usize = 512 * 1024;

#[derive(Debug)]
pub(super) struct ViewerRuntime;

fn size_receive_buffer(socket: &UdpSocket) -> io::Result<usize> {
    let socket = SockRef::from(socket);
    let current = socket.recv_buffer_size()?;
    if current >= RECEIVE_BYTES {
        return Ok(current);
    }
    socket.set_recv_buffer_size(RECEIVE_BYTES)?;
    socket.recv_buffer_size()
}

// The WebRTC builder creates its own sockets. The runtime is the supported
// point to tune them on initial bind and again after ICE restarts.
impl Runtime for ViewerRuntime {
    fn wrap_udp_socket(&self, socket: UdpSocket) -> io::Result<Arc<dyn AsyncUdpSocket>> {
        match size_receive_buffer(&socket) {
            Ok(bytes) => tracing::info!(bytes, "viewer UDP receive buffer"),
            Err(error) => tracing::warn!(%error, "keeping default viewer UDP receive buffer"),
        }
        TokioRuntime.wrap_udp_socket(socket)
    }

    fn spawn(&self, task: Pin<Box<dyn Future<Output = ()> + Send>>) -> Box<dyn JoinHandle> {
        TokioRuntime.spawn(task)
    }

    fn spawn_reactor(&self, size: usize, task: Pin<Box<dyn Future<Output = ()> + Send>>) -> Box<dyn JoinHandle> {
        TokioRuntime.spawn_reactor(size, task)
    }

    fn wrap_tcp_listener(&self, listener: TcpListener) -> io::Result<Arc<dyn AsyncTcpListener>> {
        TokioRuntime.wrap_tcp_listener(listener)
    }

    fn connect_tcp(
        &self,
        addr: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = io::Result<Arc<dyn AsyncTcpStream>>> + Send + '_>> {
        TokioRuntime.connect_tcp(addr)
    }

    fn resolve_host<'a>(
        &'a self,
        host: &'a str,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        TokioRuntime.resolve_host(host)
    }

    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        TokioRuntime.sleep(duration)
    }

    fn interval(&self, period: Duration) -> Box<dyn AsyncInterval> {
        TokioRuntime.interval(period)
    }

    fn block_on(&self, task: Pin<Box<dyn Future<Output = ()> + '_>>) {
        TokioRuntime.block_on(task)
    }

    fn yield_now(&self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        TokioRuntime.yield_now()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_second_bind_never_shrinks_an_existing_buffer() -> io::Result<()> {
        let socket = UdpSocket::bind("127.0.0.1:0")?;
        let initial = SockRef::from(&socket).recv_buffer_size()?;
        let first = size_receive_buffer(&socket)?;
        assert!(first >= initial);
        assert!(size_receive_buffer(&socket)? >= first);
        Ok(())
    }
}
