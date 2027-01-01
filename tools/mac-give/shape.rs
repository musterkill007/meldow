/// The calls of macOS with the same shape, so that another system can check the rest of the trial.
#[allow(dead_code, non_upper_case_globals)]
mod shape {
    use oink_foundation::window_share::WindowInfo;

    pub struct CGEvent;
    pub struct CGEventSource;
    #[derive(Clone, Copy, PartialEq)]
    pub struct CGEventType(u32);
    impl CGEventType {
        pub const LeftMouseDown: Self = Self(1);
        pub const LeftMouseUp: Self = Self(2);
        pub const MouseMoved: Self = Self(5);
        pub const LeftMouseDragged: Self = Self(6);
    }
    pub struct CGEventField(u32);
    impl CGEventField {
        pub const MouseEventClickState: Self = Self(1);
        pub const MouseEventDeltaX: Self = Self(4);
        pub const MouseEventDeltaY: Self = Self(5);
    }
    pub struct CGEventFlags(pub u64);
    pub struct CGEventSourceStateID(i32);
    impl CGEventSourceStateID {
        pub const CombinedSessionState: Self = Self(0);
        pub const HIDSystemState: Self = Self(1);
    }
    pub struct CGEventTapLocation(u32);
    impl CGEventTapLocation {
        pub const HIDEventTap: Self = Self(0);
    }
    #[derive(Clone, Copy)]
    pub struct CGMouseButton(u32);
    impl CGMouseButton {
        pub const Left: Self = Self(0);
    }
    pub struct NSPoint {
        pub x: f64,
        pub y: f64,
    }
    impl NSPoint {
        pub fn new(x: f64, y: f64) -> Self {
            Self { x, y }
        }
    }
    impl CGEvent {
        pub fn new(_: Option<&CGEventSource>) -> Option<Box<Self>> {
            None
        }
        pub fn location(_: Option<&Self>) -> NSPoint {
            NSPoint::new(0., 0.)
        }
        pub fn new_mouse_event(
            _: Option<&CGEventSource>,
            _: CGEventType,
            _: NSPoint,
            _: CGMouseButton,
        ) -> Option<Box<Self>> {
            None
        }
        pub fn new_keyboard_event(_: Option<&CGEventSource>, _: u16, _: bool) -> Option<Box<Self>> {
            None
        }
        pub fn set_double_value_field(_: Option<&Self>, _: CGEventField, _: f64) {}
        pub fn set_integer_value_field(_: Option<&Self>, _: CGEventField, _: i64) {}
        pub fn set_flags(_: Option<&Self>, _: CGEventFlags) {}
        pub fn post(_: CGEventTapLocation, _: Option<&Self>) {}
    }
    impl CGEventSource {
        pub fn new(_: CGEventSourceStateID) -> Option<Box<Self>> {
            None
        }
        pub fn button_state(_: CGEventSourceStateID, _: CGMouseButton) -> bool {
            false
        }
        pub fn flags_state(_: CGEventSourceStateID) -> CGEventFlags {
            CGEventFlags(0)
        }
    }
    pub fn activate_window(_: &WindowInfo) -> bool {
        false
    }
}
use shape::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGEventType,
    CGMouseButton, NSPoint,
};
