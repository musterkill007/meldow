//! Native window capture and a bounded WebRTC media sender.
//!
//! Pairing, session authorization and signaling belong to the agent. This crate
//! never opens a command listener or sends media before WebRTC negotiation.

pub mod capture;
pub mod sender;

pub use sender::Sender;
