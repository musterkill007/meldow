//! Bounded window-share control envelope; media travels separately over WebRTC.
use super::*;
use crate::v1::schema::{no_validation, wire_map};
wire_map!(WindowShareRecord, no_validation, {
    1 => payload: Bytes<15360> = required;
});
