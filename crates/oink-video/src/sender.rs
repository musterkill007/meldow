//! WebRTC video for extended displays, independent windows and the phone viewer.
//! Desktop signaling uses the paired link. A phone starts with a silent track.

#[cfg(any(target_os = "macos", windows))]
mod native;
#[cfg(any(target_os = "macos", windows))]
pub use native::{PhoneChannel, PhoneSender, Sender, VideoCounters, WindowSender};

#[cfg(all(any(target_os = "macos", windows), feature = "test-support"))]
pub use native::EncodedInput;

#[cfg(not(any(target_os = "macos", windows)))]
mod unavailable {
    use anyhow::{Result, bail};
    use oink_foundation::window_share::WindowGeometry;
    use std::sync::Arc;

    /// This platform can receive extended-display video in its WebView, but cannot
    /// capture an extended display.
    #[derive(Debug)]
    pub struct Sender;

    impl Sender {
        pub async fn start(
            _display: u32,
            _geometry: WindowGeometry,
            _peer_address: std::net::SocketAddr,
            _owns_cursor_hide: fn() -> bool,
            _viewer_pointer: Arc<std::sync::atomic::AtomicBool>,
            _on_geometry: Arc<dyn Fn(WindowGeometry) + Send + Sync>,
            _on_error: Arc<dyn Fn(String) + Send + Sync>,
        ) -> Result<Self> {
            bail!("window video capture is supported only on macOS and Windows")
        }

        pub async fn offer(&self) -> Result<String> {
            bail!("window video capture is supported only on macOS and Windows")
        }

        pub async fn answer(&self, _sdp: String) -> Result<()> {
            bail!("window video capture is supported only on macOS and Windows")
        }

        pub fn display_bounds(&self) -> Option<oink_foundation::window_share::WindowRect> {
            None
        }

        pub fn resize(&self, _geometry: WindowGeometry) -> Result<()> {
            bail!("window video capture is supported only on macOS and Windows")
        }

        pub fn set_frame_rate(&self, _fps: u32) -> Result<()> {
            bail!("window video capture is supported only on macOS and Windows")
        }

        pub async fn close(&self) {}
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
pub use unavailable::Sender;
