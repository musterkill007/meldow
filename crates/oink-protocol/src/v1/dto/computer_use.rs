//! One action on another computer's screen and the picture taken after it.
use super::*;
use crate::v1::schema::{no_validation, wire_map};
wire_map!(ComputerUseRequest, no_validation, {
    1 => action: Bytes<65536> = required;
});
wire_map!(ComputerUseReply, no_validation, {
    1 => image: Option<Bytes<8388608>> = optional;
    2 => error: Option<Text<1024>> = optional;
});
