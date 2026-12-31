//! Cursor state on the unordered, partially reliable channel of one display.

use std::sync::Arc;
use std::time::Duration;

pub const CHANNEL_LABEL: &str = "oink.cursor/1";
pub const MAX_BITMAP_SIDE: u16 = 64;
/// When nothing gets through for so long, the source puts the cursor into the video and the viewer
/// stops drawing its own. Neither could tell the other one.
pub(crate) const BACKLOG_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CursorBitmap {
    pub width: u16,
    pub height: u16,
    pub hot_x: u16,
    pub hot_y: u16,
    /// Top-down, tightly packed premultiplied BGRA pixels.
    pub bgra: Arc<[u8]>,
}

impl CursorBitmap {
    pub(crate) fn valid(&self) -> bool {
        (1..=MAX_BITMAP_SIDE).contains(&self.width)
            && (1..=MAX_BITMAP_SIDE).contains(&self.height)
            && self.hot_x < self.width
            && self.hot_y < self.height
            && self.bgra.len() == usize::from(self.width) * usize::from(self.height) * 4
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CursorSample {
    Hidden,
    Visible { x: u16, y: u16, bitmap: Arc<CursorBitmap> },
}

/// The viewer already draws its native pointer when driving the display.
/// A KVM handoff can also leave a hidden pointer parked on the source.
/// Both the data channel and the video compositor must obey the same owner.
#[cfg(any(target_os = "macos", windows))]
#[derive(Clone)]
pub(crate) struct CursorOwner {
    pub viewer_pointer: Arc<std::sync::atomic::AtomicBool>,
    pub owns_cursor_hide: fn() -> bool,
}

#[cfg(any(target_os = "macos", windows))]
impl CursorOwner {
    pub fn withheld(&self) -> bool {
        self.viewer_pointer.load(std::sync::atomic::Ordering::Acquire) || (self.owns_cursor_hide)()
    }

    #[cfg(any(windows, test))]
    pub fn embedded(&self, enabled: bool, sample: impl FnOnce() -> Option<CursorSample>) -> Option<CursorSample> {
        if !enabled || self.withheld() {
            return None;
        }
        sample().filter(|s| *s != CursorSample::Hidden && !self.withheld())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CursorMessage {
    /// The receiver can draw an independent cursor.
    Ready,
    Image {
        id: u32,
        bitmap: CursorBitmap,
    },
    Position {
        sequence: u32,
        revision: u64,
        /// Image ID and coordinates normalized to the source display rectangle.
        point: Option<(u32, u16, u16)>,
    },
    /// The source is using the cursor embedded in the video again.
    Disabled,
    /// The receiver has the bitmap and can use its ID in subsequent positions.
    ImageAck {
        id: u32,
    },
    /// Viewer to source. Separate sequence space on the unordered channel.
    /// Earlier peers ignore unknown tags and continue handling cursor messages.
    PlaybackPressure {
        sequence: u32,
        overloaded: bool,
    },
}

impl CursorMessage {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Ready => vec![0],
            Self::Image { id, bitmap } => {
                let mut bytes = Vec::with_capacity(13 + bitmap.bgra.len());
                bytes.push(1);
                bytes.extend(id.to_le_bytes());
                for value in [bitmap.width, bitmap.height, bitmap.hot_x, bitmap.hot_y] {
                    bytes.extend(value.to_le_bytes());
                }
                bytes.extend(bitmap.bgra.iter());
                bytes
            }
            Self::Position {
                sequence,
                revision,
                point,
            } => {
                let mut bytes = Vec::with_capacity(if point.is_some() { 21 } else { 13 });
                bytes.push(2);
                bytes.extend(sequence.to_le_bytes());
                bytes.extend(revision.to_le_bytes());
                if let Some((image, x, y)) = point {
                    bytes.extend(image.to_le_bytes());
                    bytes.extend(x.to_le_bytes());
                    bytes.extend(y.to_le_bytes());
                }
                bytes
            }
            Self::Disabled => vec![3],
            Self::ImageAck { id } => {
                let mut bytes = vec![4];
                bytes.extend(id.to_le_bytes());
                bytes
            }
            Self::PlaybackPressure { sequence, overloaded } => {
                let mut bytes = vec![5];
                bytes.extend(sequence.to_le_bytes());
                bytes.push(u8::from(*overloaded));
                bytes
            }
        }
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (&kind, payload) = bytes.split_first()?;
        match kind {
            0 if payload.is_empty() => Some(Self::Ready),
            1 if (12..=12 + usize::from(MAX_BITMAP_SIDE).pow(2) * 4).contains(&payload.len()) => {
                let id = u32::from_le_bytes(payload[..4].try_into().ok()?);
                let width = u16::from_le_bytes(payload[4..6].try_into().ok()?);
                let height = u16::from_le_bytes(payload[6..8].try_into().ok()?);
                let hot_x = u16::from_le_bytes(payload[8..10].try_into().ok()?);
                let hot_y = u16::from_le_bytes(payload[10..12].try_into().ok()?);
                let bitmap = CursorBitmap {
                    width,
                    height,
                    hot_x,
                    hot_y,
                    bgra: Arc::from(&payload[12..]),
                };
                (id != 0 && bitmap.valid()).then_some(Self::Image { id, bitmap })
            }
            2 if matches!(payload.len(), 12 | 20) => {
                let sequence = u32::from_le_bytes(payload[..4].try_into().ok()?);
                let revision = u64::from_le_bytes(payload[4..12].try_into().ok()?);
                let point = if payload.len() == 20 {
                    let id = u32::from_le_bytes(payload[12..16].try_into().ok()?);
                    if id == 0 {
                        return None;
                    }
                    Some((
                        id,
                        u16::from_le_bytes(payload[16..18].try_into().ok()?),
                        u16::from_le_bytes(payload[18..20].try_into().ok()?),
                    ))
                } else {
                    None
                };
                (revision != 0).then_some(Self::Position {
                    sequence,
                    revision,
                    point,
                })
            }
            3 if payload.is_empty() => Some(Self::Disabled),
            4 if payload.len() == 4 => {
                let id = u32::from_le_bytes(payload.try_into().ok()?);
                (id != 0).then_some(Self::ImageAck { id })
            }
            5 if payload.len() == 5 && payload[4] <= 1 => Some(Self::PlaybackPressure {
                sequence: u32::from_le_bytes(payload[..4].try_into().ok()?),
                overloaded: payload[4] == 1,
            }),
            _ => None,
        }
    }
}

#[derive(Debug, Default)]
pub struct CursorInbox {
    image: Option<(u32, Arc<CursorBitmap>)>,
    latest: Option<Position>,
}

#[derive(Debug)]
struct Position {
    sequence: u32,
    revision: u64,
    point: Option<(u32, u16, u16)>,
}

impl CursorInbox {
    /// Keeps only the latest position and image. A position whose image hasn't
    /// arrived yet stays hidden, then becomes visible as soon as it arrives.
    pub fn update(&mut self, message: CursorMessage) -> Option<(u64, CursorSample)> {
        match message {
            CursorMessage::Image { id, bitmap } => {
                if self.image.as_ref().is_some_and(|(last, _)| !newer(id, *last)) {
                    return None;
                }
                self.image = Some((id, Arc::new(bitmap)));
                let current = self.latest.as_ref()?;
                (current.point?.0 == id).then(|| (current.revision, self.sample(current)))
            }
            CursorMessage::Position {
                sequence,
                revision,
                point,
            } => {
                if self.latest.as_ref().is_some_and(|last| !newer(sequence, last.sequence)) {
                    return None;
                }
                let current = Position {
                    sequence,
                    revision,
                    point,
                };
                let sample = self.sample(&current);
                self.latest = Some(current);
                Some((revision, sample))
            }
            CursorMessage::Ready
            | CursorMessage::Disabled
            | CursorMessage::ImageAck { .. }
            | CursorMessage::PlaybackPressure { .. } => None,
        }
    }

    fn sample(&self, position: &Position) -> CursorSample {
        match (position.point, self.image.as_ref()) {
            (Some((id, x, y)), Some((current, bitmap))) if id == *current => CursorSample::Visible {
                x,
                y,
                bitmap: Arc::clone(bitmap),
            },
            _ => CursorSample::Hidden,
        }
    }
}

pub(crate) fn newer(value: u32, previous: u32) -> bool {
    (1..0x8000_0000).contains(&value.wrapping_sub(previous))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bitmap() -> CursorBitmap {
        CursorBitmap {
            width: 1,
            height: 1,
            hot_x: 0,
            hot_y: 0,
            bgra: Arc::from([0, 0, 0, 255]),
        }
    }

    fn position(sequence: u32, point: Option<(u32, u16, u16)>) -> CursorMessage {
        CursorMessage::Position {
            sequence,
            revision: 7,
            point,
        }
    }

    #[test]
    fn packets_round_trip_and_reject_bad_shape_or_trailing_data() {
        for message in [
            CursorMessage::Ready,
            CursorMessage::Image {
                id: 9,
                bitmap: bitmap(),
            },
            position(3, None),
            position(4, Some((9, 42, 64))),
            CursorMessage::Disabled,
            CursorMessage::ImageAck { id: 9 },
            CursorMessage::PlaybackPressure {
                sequence: u32::MAX,
                overloaded: true,
            },
            CursorMessage::PlaybackPressure {
                sequence: 0,
                overloaded: false,
            },
        ] {
            let mut bytes = message.encode();
            assert_eq!(CursorMessage::decode(&bytes), Some(message));
            bytes.push(0);
            assert_eq!(CursorMessage::decode(&bytes), None);
        }
        assert_eq!(CursorMessage::decode(&[5, 1, 0, 0, 0, 2]), None);
        assert_eq!(CursorMessage::decode(&[5, 1, 0, 0, 0]), None);
        let mut oversized = bitmap();
        oversized.width = MAX_BITMAP_SIDE + 1;
        assert!(
            CursorMessage::decode(
                &CursorMessage::Image {
                    id: 1,
                    bitmap: oversized
                }
                .encode()
            )
            .is_none()
        );
    }

    #[test]
    fn shape_arriving_late_releases_only_the_latest_position() {
        let mut inbox = CursorInbox::default();
        assert_eq!(
            inbox.update(position(1, Some((9, 3, 4)))),
            Some((7, CursorSample::Hidden))
        );
        assert_eq!(
            inbox.update(position(3, Some((9, 8, 9)))),
            Some((7, CursorSample::Hidden))
        );
        assert_eq!(inbox.update(position(2, Some((9, 5, 6)))), None);
        assert_eq!(
            inbox.update(CursorMessage::Image {
                id: 9,
                bitmap: bitmap()
            }),
            Some((
                7,
                CursorSample::Visible {
                    x: 8,
                    y: 9,
                    bitmap: Arc::new(bitmap())
                }
            )),
        );
        assert_eq!(inbox.update(position(4, None)), Some((7, CursorSample::Hidden)));
        assert_eq!(inbox.update(position(3, Some((9, 8, 9)))), None);
    }

    #[test]
    fn sequence_wrap_does_not_bring_back_an_old_cursor() {
        let mut inbox = CursorInbox::default();
        assert!(inbox.update(position(u32::MAX, None)).is_some());
        assert!(inbox.update(position(0, None)).is_some());
        assert!(inbox.update(position(u32::MAX, None)).is_none());
    }
}
