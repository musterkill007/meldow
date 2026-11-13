//! Receives one extended display's video without a jitter buffer: every frame
//! is handed on the moment its last packet arrives. The source's offer and
//! this receiver's answer travel over Oink's authenticated link.

mod assembly;
mod h264;
#[cfg(any(target_os = "macos", windows))]
mod native;

pub use assembly::AssemblyCounters;
#[cfg(any(target_os = "macos", windows))]
pub use native::{ErrorCallback, FrameCallback, ReceivedFrame, Receiver, ReceiverCounters};
