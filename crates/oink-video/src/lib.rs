//! Native window capture and a bounded WebRTC media sender.
//!
//! Pairing, session authorization and signaling belong to the agent. This crate
//! never opens a command listener or sends media before WebRTC negotiation.

#[cfg(target_os = "macos")]
pub mod access;
pub mod capture;
pub mod cursor;
pub mod receiver;
#[cfg(any(target_os = "macos", windows))]
mod route;
pub mod sender;

pub use sender::Sender;
