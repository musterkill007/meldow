//! Receives extended-display or independent-window video without a jitter buffer: every frame
//! is handed on the moment its last packet arrives. The source's offer and
//! this receiver's answer travel over Oink's authenticated link.

mod assembly;
mod h264;
#[cfg(any(target_os = "macos", windows))]
mod local_network;
#[cfg(any(target_os = "macos", windows))]
mod native;
#[cfg(any(target_os = "macos", windows))]
mod runtime;

// This hint only gates time spent waiting for the receiver's READY message.
// The sender relies on the application's authenticated data-channel exchange.
#[cfg(any(target_os = "macos", windows))]
pub(crate) const CURSOR_SDP_HINT: &str = "a=x-oink-cursor:1";

// A static independent window may have exactly one encoded frame. Wait for
// both peers' media stacks to be ready before putting that frame on the wire.
#[cfg(any(target_os = "macos", windows))]
pub(crate) const WINDOW_READY_LABEL: &str = "meldow.windows.ready/1";
#[cfg(any(target_os = "macos", windows))]
pub(crate) const WINDOW_READY_MESSAGE: &[u8] = b"ready";

pub use assembly::AssemblyCounters;
#[cfg(any(target_os = "macos", windows))]
pub use local_network::LocalNetworkBlocked;
#[cfg(target_os = "macos")]
pub use native::wait_for_local_network;
#[cfg(any(target_os = "macos", windows))]
pub use native::{
    CursorCallback, ErrorCallback, FrameCallback, ReceivedFrame, Receiver, ReceiverCounters, WindowReceiver,
    WindowTrack,
};
