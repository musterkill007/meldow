//! Receives one extended display's video without a jitter buffer: every frame
//! is handed on the moment its last packet arrives. The source's offer and
//! this receiver's answer travel over Oink's authenticated link.

mod assembly;
mod h264;
#[cfg(any(target_os = "macos", windows))]
mod native;
#[cfg(any(target_os = "macos", windows))]
mod runtime;

// This hint only gates time spent waiting for the receiver's READY message.
// The sender relies on the application's authenticated data-channel exchange.
#[cfg(any(target_os = "macos", windows))]
pub(crate) const CURSOR_SDP_HINT: &str = "a=x-oink-cursor:1";

pub use assembly::AssemblyCounters;
#[cfg(any(target_os = "macos", windows))]
pub use native::{CursorCallback, ErrorCallback, FrameCallback, ReceivedFrame, Receiver, ReceiverCounters};
