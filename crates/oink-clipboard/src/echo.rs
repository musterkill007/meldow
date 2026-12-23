//! Content keys: recognising a copy that another program brings back.
//!
//! Two computers that share their clipboard through Meldow may share it through
//! a second program as well: the cross-device copy and paste of an input
//! method, a vendor "phone link". That program carries every copy to the other
//! computer on its own. There it is a local clipboard change. Announced as a
//! new copy it replaces the original on the first computer, the second program
//! carries it over again, and the same content circles between the two. A turn
//! that is still on its way when the user copies something new lands afterwards
//! and replaces the new copy.
//!
//! Every announced copy therefore carries a content key: a digest of its text,
//! else of its picture, else of the single picture file it consists of. A
//! computer remembers the keys of the copies other computers announced
//! ([`Memory`]). A local change with the key of the newest such copy, or of one
//! that was replaced a moment ago, is that copy coming back. It is not
//! announced.
//!
//! The key is computed where the content is local, at capture, and reads one
//! representation: the plain text, or one bitmap when there is no text, or one
//! picture file when there is neither. Content without a key is announced as
//! before.
//!
//! Text is compared after newline normalization and pictures by their decoded
//! pixels, as in upstream's clipboard deduplication. A picture and a PNG file
//! of the same pixels have the same key: a program that receives a copied
//! picture often hands it on as a file.
use crate::ClipData;
use crate::content::Provider;
use crate::model::{
    ClipId, ContentItem, ContentSize, Inventory, NativeFormat, NodeKind, Representation, RepresentationData,
    StandardFormat,
};
use oink_foundation::DeviceId;
use std::collections::VecDeque;
use std::io::Read;
use std::time::{Duration, Instant};

/// Text read for a key. Longer text has no key.
pub const TEXT_BYTES: usize = 16 * 1024 * 1024;
/// Encoded picture bytes read for a key, from the clipboard or from a file.
pub const PICTURE_BYTES: usize = 64 * 1024 * 1024;
/// Pictures with more pixels have no key.
pub const PICTURE_PIXELS: u64 = 64 * 1024 * 1024;
/// How long a replaced copy is still recognised when it comes back. Another
/// program was seen to take about three seconds from one computer to the other.
pub const LATE: Duration = Duration::from_secs(10);
const REMEMBERED: usize = 8;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
/// macOS marks content that Universal Clipboard brought from another Apple
/// device with this type. Its data is fetched from that device when somebody
/// reads it, so it is not read for a key.
const UNIVERSAL_CLIPBOARD: &str = "com.apple.is-remote-clipboard";
/// A single file of one of these types is read for a key.
const PICTURE_FILES: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "heic", "heif", "tif", "tiff",
];

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ContentKey(pub [u8; 32]);
// The key is derived from content. Diagnostics show that there is one.
impl std::fmt::Debug for ContentKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ContentKey")
    }
}

fn hasher(class: &str) -> blake3::Hasher {
    blake3::Hasher::new_derive_key(&format!("meldow clipboard content key 1 {class}"))
}
fn finish(hash: blake3::Hasher) -> ContentKey {
    ContentKey(*hash.finalize().as_bytes())
}

/// CRLF and CR become LF. Trailing newlines and NULs (Windows terminators) are
/// removed. Nothing else is changed.
pub fn normalize_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    let trimmed = out.trim_end_matches(['\n', '\0']).len();
    out.truncate(trimmed);
    out
}

/// Key of the given texts, one per clipboard item. None when all are empty.
pub fn text_key<'a>(texts: impl IntoIterator<Item = &'a str>) -> Option<ContentKey> {
    let mut hash = hasher("text");
    let mut any = false;
    for text in texts {
        let text = normalize_text(text);
        if text.is_empty() {
            continue;
        }
        hash.update(&(text.len() as u64).to_le_bytes());
        hash.update(text.as_bytes());
        any = true;
    }
    any.then(|| finish(hash))
}

/// Key of the given PNG pictures, one per clipboard item. None when one of
/// them cannot be decoded within the limits.
pub fn picture_key<'a>(pictures: impl IntoIterator<Item = &'a [u8]>) -> Option<ContentKey> {
    let mut hash = hasher("picture");
    let mut any = false;
    for png in pictures {
        pixels(&mut hash, png)?;
        any = true;
    }
    any.then(|| finish(hash))
}

/// Feed the dimensions and the straight-alpha RGBA8 pixels of a PNG. Fully
/// transparent pixels count as transparent black: encoders disagree on their
/// colour. Interlaced pictures do not decode row by row and have no key.
fn pixels(hash: &mut blake3::Hasher, png: &[u8]) -> Option<()> {
    let mut decoder = png::Decoder::new_with_limits(std::io::Cursor::new(png), png::Limits { bytes: PICTURE_BYTES });
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let (width, height, interlaced) = {
        let info = reader.info();
        (info.width, info.height, info.interlaced)
    };
    if interlaced || u64::from(width) * u64::from(height) > PICTURE_PIXELS {
        return None;
    }
    let (color, depth) = reader.output_color_type();
    if depth != png::BitDepth::Eight {
        return None;
    }
    hash.update(&width.to_le_bytes());
    hash.update(&height.to_le_bytes());
    let mut rgba = Vec::with_capacity(width as usize * 4);
    while let Some(row) = reader.next_row().ok()? {
        let data = row.data();
        rgba.clear();
        match color {
            png::ColorType::Rgba => rgba.extend_from_slice(data),
            png::ColorType::Rgb => data
                .as_chunks::<3>()
                .0
                .iter()
                .for_each(|p| rgba.extend_from_slice(&[p[0], p[1], p[2], 255])),
            png::ColorType::Grayscale => data.iter().for_each(|g| rgba.extend_from_slice(&[*g, *g, *g, 255])),
            png::ColorType::GrayscaleAlpha => data
                .as_chunks::<2>()
                .0
                .iter()
                .for_each(|p| rgba.extend_from_slice(&[p[0], p[0], p[0], p[1]])),
            png::ColorType::Indexed => return None,
        }
        for pixel in rgba.as_chunks_mut::<4>().0 {
            if pixel[3] == 0 {
                *pixel = [0; 4];
            }
        }
        hash.update(&rgba);
    }
    Some(())
}

/// Key of one file's bytes. A PNG has the key of its picture.
pub fn file_key(bytes: &[u8]) -> ContentKey {
    if bytes.starts_with(PNG_SIGNATURE)
        && let Some(key) = picture_key([bytes])
    {
        return key;
    }
    let mut hash = hasher("file");
    hash.update(bytes);
    finish(hash)
}

fn readable(rep: &Representation, standard: StandardFormat) -> bool {
    rep.standard == Some(standard)
        && !matches!(
            rep.data,
            RepresentationData::File(_) | RepresentationData::Unavailable(_) | RepresentationData::Promise(..)
        )
}
/// The named native format when the item has it, else its first one of the
/// standard format.
fn preferred<'a>(item: &'a ContentItem, standard: StandardFormat, names: &[&str]) -> Option<&'a Representation> {
    let mut candidates = item.representations.iter().filter(|rep| readable(rep, standard));
    let first = candidates.next()?;
    let named = |rep: &&Representation| match &rep.format {
        NativeFormat::Mac(name) | NativeFormat::WindowsRegistered(name) => {
            names.iter().any(|wanted| wanted.eq_ignore_ascii_case(name))
        }
        // CF_UNICODETEXT
        NativeFormat::WindowsPredefined(13) => standard == StandardFormat::Text,
        _ => false,
    };
    std::iter::once(first).chain(candidates).find(named).or(Some(first))
}
/// One representation of the standard format for each item that has one.
fn representations<'a>(inventory: &'a Inventory, standard: StandardFormat, names: &[&str]) -> Vec<&'a Representation> {
    inventory
        .items
        .iter()
        .filter(|item| item.file.is_none())
        .filter_map(|item| preferred(item, standard, names))
        .collect()
}
fn read(provider: &dyn Provider, rep: &Representation, limit: usize) -> Option<Vec<u8>> {
    let mut reader = provider.open(rep.id).ok()?;
    let mut bytes = Vec::new();
    (&mut reader).take(limit as u64 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= limit).then_some(bytes)
}
fn standard(provider: &dyn Provider, rep: &Representation, bytes: &[u8]) -> Vec<ClipData> {
    provider
        .translator()
        .standard_with_source(rep, bytes, provider)
        .unwrap_or_default()
}

/// The content key of a captured clipboard. None when the content has no text,
/// picture or single picture file, or when that could not be read within the
/// limits.
///
/// Text decides when there is any: a selection in a document or a table offers
/// a rendering of itself as a picture too, and rendering it only for a key is
/// costly. File items are left to the file rule: their other representations
/// are the icon and the name.
pub fn key(provider: &dyn Provider) -> Option<ContentKey> {
    let inventory = provider.inventory();
    if inventory
        .items
        .iter()
        .flat_map(|item| &item.representations)
        .any(|rep| matches!(&rep.format, NativeFormat::Mac(name) if name == UNIVERSAL_CLIPBOARD))
    {
        return None;
    }
    let reps = |standard, names: &[&str]| representations(&inventory, standard, names);
    let texts = reps(StandardFormat::Text, &["public.utf8-plain-text"]);
    if !texts.is_empty() {
        let mut budget = TEXT_BYTES;
        let mut found = Vec::new();
        for rep in texts {
            let bytes = read(provider, rep, budget)?;
            budget -= bytes.len();
            found.push(
                standard(provider, rep, &bytes)
                    .into_iter()
                    .find_map(|data| match data {
                        ClipData::Text(text) => Some(text),
                        _ => None,
                    })?,
            );
        }
        return text_key(found.iter().map(String::as_str));
    }
    let pictures = reps(StandardFormat::Png, &["public.png", "PNG"]);
    if !pictures.is_empty() {
        let mut budget = PICTURE_BYTES;
        let mut found = Vec::new();
        for rep in pictures {
            let bytes = read(provider, rep, budget)?;
            budget -= bytes.len();
            found.push(
                standard(provider, rep, &bytes)
                    .into_iter()
                    .find_map(|data| match data {
                        ClipData::Png(png) => Some(png),
                        _ => None,
                    })?,
            );
        }
        return picture_key(found.iter().map(Vec::as_slice));
    }
    picture_file(provider, &inventory)
}

fn picture_file(provider: &dyn Provider, inventory: &Inventory) -> Option<ContentKey> {
    let [root] = inventory.roots.as_slice() else {
        return None;
    };
    let extension = root.name.rsplit_once('.')?.1;
    if root.parent.is_some()
        || root.kind != NodeKind::File
        || !PICTURE_FILES.iter().any(|known| known.eq_ignore_ascii_case(extension))
    {
        return None;
    }
    let ContentSize::Known(size) = root.size else {
        return None;
    };
    if size == 0 || size > PICTURE_BYTES as u64 {
        return None;
    }
    // Only files that exist on this computer. A promised file is written by
    // its application when somebody asks for it.
    let files = provider.namespace().filter(|files| files.real_clipboard_files())?;
    let node = files.select(root.id).ok()?;
    let mut reader = files.open(node.id, node.version, 0).ok()?;
    let mut bytes = Vec::new();
    (&mut reader)
        .take(PICTURE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= PICTURE_BYTES).then(|| file_key(&bytes))
}

/// The copies of other computers this computer knows, by content key.
///
/// Only they are compared. A change with the key of this computer's own copy
/// is announced: the user may have copied the same thing again, and nothing
/// can tell that from a program writing it back.
#[derive(Debug, Default)]
pub struct Memory {
    newest: Option<Known>,
    /// Replaced copies, oldest first, with the time they were replaced.
    replaced: VecDeque<(Known, Instant)>,
}
#[derive(Clone, Copy, Debug)]
struct Known {
    clip: ClipId,
    key: Option<ContentKey>,
}
impl Memory {
    /// A copy became the newest one of the group: announced here or accepted
    /// from another computer.
    pub fn learn(&mut self, clip: ClipId, key: Option<ContentKey>, now: Instant) {
        if self.newest.is_some_and(|known| known.clip == clip) {
            return;
        }
        if let Some(previous) = self.newest.replace(Known { clip, key }) {
            if self.replaced.len() == REMEMBERED {
                self.replaced.pop_front();
            }
            self.replaced.push_back((previous, now));
        }
    }
    /// The copy of another computer that a local change with this key brings
    /// back: the newest copy, or one replaced less than [`LATE`] ago.
    ///
    /// None while the newest copy is this computer's own. The local change
    /// then replaced what the user copied here, and announcing it keeps every
    /// computer on the content this one really holds.
    pub fn returned(&mut self, key: ContentKey, me: DeviceId, now: Instant) -> Option<ClipId> {
        let newest = self.newest.filter(|known| known.clip.origin != me)?;
        if newest.key == Some(key) {
            return Some(newest.clip);
        }
        self.replaced
            .retain(|(_, at)| now.saturating_duration_since(*at) < LATE);
        self.replaced
            .iter()
            .rev()
            .map(|(known, _)| known)
            .find(|known| known.clip.origin != me && known.key == Some(key))
            .map(|known| known.clip)
    }
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use crate::content::{Translator, namespace, tests::fixture};
    use crate::model::*;
    use std::{collections::HashMap, io, sync::Arc};

    const ME: DeviceId = DeviceId([1; 32]);
    const OTHER: DeviceId = DeviceId([2; 32]);

    fn encode(width: u32, height: u32, color: png::ColorType, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().unwrap().write_image_data(data).unwrap();
        out
    }
    fn rgba() -> Vec<u8> {
        (0..4 * 3 * 2).map(|n| (n * 11) as u8 | 1).collect()
    }

    /// A clipboard of one item. Text is UTF-8 and pictures are PNG.
    struct Board {
        inventory: Inventory,
        bytes: HashMap<RepresentationId, Vec<u8>>,
        files: Option<Arc<dyn namespace::Namespace>>,
        reads: std::sync::Mutex<Vec<RepresentationId>>,
    }
    struct Plain;
    impl Translator for Plain {
        fn standard(&self, rep: &Representation, bytes: &[u8]) -> io::Result<Vec<ClipData>> {
            Ok(match rep.standard {
                Some(StandardFormat::Text) => vec![ClipData::Text(String::from_utf8(bytes.to_vec()).unwrap())],
                Some(StandardFormat::Png) => vec![ClipData::Png(bytes.to_vec())],
                _ => vec![],
            })
        }
    }
    impl Provider for Board {
        fn inventory(&self) -> Inventory {
            self.inventory.clone()
        }
        fn open(&self, id: RepresentationId) -> io::Result<crate::FileReader> {
            self.reads.lock().unwrap().push(id);
            Ok(Box::new(io::Cursor::new(self.bytes[&id].clone())))
        }
        fn translator(&self) -> Arc<dyn Translator> {
            Arc::new(Plain)
        }
        fn namespace(&self) -> Option<Arc<dyn namespace::Namespace>> {
            self.files.clone()
        }
    }
    fn board(reps: Vec<(&str, Option<StandardFormat>, Vec<u8>)>) -> Board {
        let mut inventory = fixture().inventory();
        inventory.roots.clear();
        let mut bytes = HashMap::new();
        inventory.items = vec![ContentItem {
            id: ItemId(0),
            file: None,
            virtual_files: false,
            representations: reps
                .into_iter()
                .enumerate()
                .map(|(index, (name, standard, data))| {
                    let id = RepresentationId(index as u32 + 1);
                    bytes.insert(id, data);
                    Representation {
                        id,
                        format: NativeFormat::Mac(name.into()),
                        medium: Medium::Bytes,
                        aspect: 1,
                        index: -1,
                        standard,
                        data: RepresentationData::Reader {
                            size: ContentSize::Unknown,
                        },
                    }
                })
                .collect(),
        }];
        Board {
            inventory,
            bytes,
            files: None,
            reads: Default::default(),
        }
    }
    /// A clipboard holding one real file, as a file manager or another
    /// synchronizer leaves it.
    fn file_board(directory: &std::path::Path, name: &str, contents: &[u8]) -> Board {
        let path = directory.join(name);
        std::fs::write(&path, contents).unwrap();
        let files = namespace::local::Local::clipboard(vec![(NodeId(1), path)]).unwrap();
        let mut board = board(vec![("public.file-url", None, b"file:///ignored".to_vec())]);
        board.inventory.items[0].file = Some(NodeId(1));
        board.inventory.items[0].representations[0].data = RepresentationData::File(NodeId(1));
        board.inventory.roots = namespace::Namespace::roots(files.as_ref());
        board.files = Some(files);
        board
    }

    #[test]
    fn text_is_compared_after_newline_normalization() {
        let mac = board(vec![(
            "public.utf8-plain-text",
            Some(StandardFormat::Text),
            b"one\ntwo".to_vec(),
        )]);
        let windows = board(vec![(
            "public.utf8-plain-text",
            Some(StandardFormat::Text),
            b"one\r\ntwo\r\n\0".to_vec(),
        )]);
        let other = board(vec![(
            "public.utf8-plain-text",
            Some(StandardFormat::Text),
            b"one\ntwo ".to_vec(),
        )]);
        assert!(key(&mac).is_some());
        assert_eq!(key(&mac), key(&windows));
        assert_ne!(key(&mac), key(&other), "a trailing space is different text");
        let empty = board(vec![(
            "public.utf8-plain-text",
            Some(StandardFormat::Text),
            b"\r\n".to_vec(),
        )]);
        assert_eq!(key(&empty), None, "empty text names no content");
    }

    #[test]
    fn text_decides_and_the_picture_beside_it_is_not_rendered() {
        let rich = board(vec![
            (
                "public.png",
                Some(StandardFormat::Png),
                encode(3, 2, png::ColorType::Rgba, &rgba()),
            ),
            ("public.html", Some(StandardFormat::Html), b"<b>cell</b>".to_vec()),
            ("public.utf8-plain-text", Some(StandardFormat::Text), b"cell".to_vec()),
        ]);
        let plain = board(vec![(
            "public.utf8-plain-text",
            Some(StandardFormat::Text),
            b"cell".to_vec(),
        )]);
        assert_eq!(key(&rich), key(&plain));
        assert_eq!(*rich.reads.lock().unwrap(), [RepresentationId(3)]);
    }

    #[test]
    fn content_from_another_apple_device_is_not_read() {
        let handed_over = board(vec![
            (
                "public.utf8-plain-text",
                Some(StandardFormat::Text),
                b"from the phone".to_vec(),
            ),
            (UNIVERSAL_CLIPBOARD, None, vec![]),
        ]);
        assert_eq!(key(&handed_over), None);
        assert!(handed_over.reads.lock().unwrap().is_empty());
    }

    #[test]
    fn a_picture_has_the_key_of_its_pixels_whatever_its_encoding() {
        let pixels = rgba();
        let rgb: Vec<u8> = pixels.chunks(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        let opaque: Vec<u8> = pixels.chunks(4).flat_map(|p| [p[0], p[1], p[2], 255]).collect();
        let picture = |png: Vec<u8>| key(&board(vec![("public.png", Some(StandardFormat::Png), png)])).unwrap();
        assert_eq!(
            picture(encode(3, 2, png::ColorType::Rgb, &rgb)),
            picture(encode(3, 2, png::ColorType::Rgba, &opaque))
        );
        assert_ne!(
            picture(encode(3, 2, png::ColorType::Rgba, &opaque)),
            picture(encode(2, 3, png::ColorType::Rgba, &opaque)),
            "the same bytes in another shape are another picture"
        );
        let mut changed = opaque.clone();
        changed[5] ^= 0x40;
        assert_ne!(
            picture(encode(3, 2, png::ColorType::Rgba, &opaque)),
            picture(encode(3, 2, png::ColorType::Rgba, &changed))
        );
        // Encoders disagree on the colour of a fully transparent pixel.
        let mut clear_a = opaque.clone();
        let mut clear_b = opaque.clone();
        clear_a[..4].copy_from_slice(&[9, 9, 9, 0]);
        clear_b[..4].copy_from_slice(&[200, 1, 1, 0]);
        assert_eq!(
            picture(encode(3, 2, png::ColorType::Rgba, &clear_a)),
            picture(encode(3, 2, png::ColorType::Rgba, &clear_b))
        );
        let broken = board(vec![("public.png", Some(StandardFormat::Png), b"not a png".to_vec())]);
        assert_eq!(key(&broken), None);
    }

    #[test]
    fn a_png_file_has_the_key_of_the_picture_it_holds() {
        let directory = tempfile::tempdir().unwrap();
        let png = encode(3, 2, png::ColorType::Rgba, &rgba());
        let copied = board(vec![("public.png", Some(StandardFormat::Png), png.clone())]);
        // The other synchronizer delivers the picture as a file with a new name.
        let relayed = file_board(directory.path(), "relayed-1.png", &png);
        let again = file_board(directory.path(), "relayed-2.PNG", &png);
        assert!(key(&copied).is_some());
        assert_eq!(key(&copied), key(&relayed));
        assert_eq!(key(&relayed), key(&again));
        assert!(
            relayed.reads.lock().unwrap().is_empty(),
            "the file item's own formats are not read"
        );
    }

    #[test]
    fn other_picture_files_are_compared_by_their_bytes_and_other_files_not_at_all() {
        let directory = tempfile::tempdir().unwrap();
        let first = file_board(directory.path(), "a.jpg", b"\xff\xd8 not decoded");
        let renamed = file_board(directory.path(), "b.jpeg", b"\xff\xd8 not decoded");
        let different = file_board(directory.path(), "c.jpg", b"\xff\xd8 not decoded!");
        assert!(key(&first).is_some());
        assert_eq!(key(&first), key(&renamed));
        assert_ne!(key(&first), key(&different));
        assert_eq!(key(&file_board(directory.path(), "notes.txt", b"text")), None);
        assert_eq!(key(&file_board(directory.path(), "archive", b"data")), None);
        assert_eq!(key(&file_board(directory.path(), "empty.png", b"")), None);
        let mut two = file_board(directory.path(), "d.jpg", b"\xff\xd8 one");
        two.inventory.roots.push(two.inventory.roots[0].clone());
        assert_eq!(key(&two), None, "a selection of several files has no key");
    }

    fn clip(origin: DeviceId, seq: u64) -> ClipId {
        ClipId { origin, seq }
    }
    fn k(n: u8) -> ContentKey {
        ContentKey([n; 32])
    }

    #[test]
    fn the_newest_copy_of_another_computer_is_recognised_for_as_long_as_it_is_the_newest() {
        let start = Instant::now();
        let mut memory = Memory::default();
        assert_eq!(memory.returned(k(1), ME, start), None, "nothing is known yet");
        memory.learn(clip(OTHER, 5), Some(k(1)), start);
        let much_later = start + Duration::from_secs(3600);
        assert_eq!(memory.returned(k(1), ME, much_later), Some(clip(OTHER, 5)));
        assert_eq!(
            memory.returned(k(2), ME, much_later),
            None,
            "other content is a new copy"
        );
        // Suppressing a change does not forget the copy: the other program may deliver twice.
        assert_eq!(memory.returned(k(1), ME, much_later), Some(clip(OTHER, 5)));
    }

    #[test]
    fn a_replaced_copy_is_recognised_only_for_a_moment() {
        let start = Instant::now();
        let mut memory = Memory::default();
        memory.learn(clip(OTHER, 5), Some(k(1)), start);
        // The user copies something new on the other computer one second later.
        let replaced = start + Duration::from_secs(1);
        memory.learn(clip(OTHER, 6), Some(k(2)), replaced);
        // The other program now delivers the first copy, and then the second.
        assert_eq!(
            memory.returned(k(1), ME, replaced + Duration::from_secs(2)),
            Some(clip(OTHER, 5))
        );
        assert_eq!(
            memory.returned(k(2), ME, replaced + Duration::from_secs(3)),
            Some(clip(OTHER, 6))
        );
        // Later the same content is the user copying it again on this computer.
        assert_eq!(memory.returned(k(1), ME, replaced + LATE), None);
        assert_eq!(memory.returned(k(2), ME, replaced + LATE), Some(clip(OTHER, 6)));
    }

    #[test]
    fn nothing_is_recognised_while_the_newest_copy_is_this_computers_own() {
        let start = Instant::now();
        let mut memory = Memory::default();
        memory.learn(clip(OTHER, 5), Some(k(1)), start);
        memory.learn(clip(ME, 6), Some(k(2)), start + Duration::from_secs(1));
        let now = start + Duration::from_secs(2);
        assert_eq!(
            memory.returned(k(2), ME, now),
            None,
            "copying the same thing twice announces twice"
        );
        assert_eq!(
            memory.returned(k(1), ME, now),
            None,
            "the change replaced what the user copied here, so it is announced"
        );
        // The other computer copies again: its copies are compared once more,
        // this computer's own replaced copy is not.
        memory.learn(clip(OTHER, 7), Some(k(3)), now);
        assert_eq!(memory.returned(k(3), ME, now), Some(clip(OTHER, 7)));
        assert_eq!(memory.returned(k(1), ME, now), Some(clip(OTHER, 5)));
        assert_eq!(memory.returned(k(2), ME, now), None);
    }

    #[test]
    fn a_copy_without_a_key_is_never_recognised_and_old_ones_are_dropped() {
        let start = Instant::now();
        let mut memory = Memory::default();
        memory.learn(clip(OTHER, 1), None, start);
        assert_eq!(memory.returned(k(1), ME, start), None);
        // Learning the newest copy again changes nothing.
        memory.learn(clip(OTHER, 2), Some(k(2)), start);
        memory.learn(clip(OTHER, 2), Some(k(2)), start);
        assert_eq!(memory.replaced.len(), 1);
        for seq in 3..40 {
            memory.learn(clip(OTHER, seq), Some(k(seq as u8)), start);
        }
        assert_eq!(memory.replaced.len(), REMEMBERED);
        assert_eq!(memory.returned(k(2), ME, start), None, "only the last few are kept");
        assert_eq!(memory.returned(k(38), ME, start), Some(clip(OTHER, 38)));
        memory.clear();
        assert_eq!(memory.returned(k(39), ME, start), None);
    }
}
