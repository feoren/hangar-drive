//! The two versions of a conflict side by side (UX 7.1, "Vergleichen"): which contents the window
//! may show and how much of them.
//!
//! Only two kinds are shown: text that is valid UTF-8, and PNG, JPEG, GIF or WebP images, told
//! apart by their first bytes, never by the name's extension (a renamed file proves nothing). Every
//! other content keeps the list as before. The window never reads a file itself; the engine reads
//! both versions through the folder's [`FileSystem`], with the same checks as every other read
//! of the sync root, and never more than the limits below.
//!
//! Every version handed out carries its [`Stamp`], the SHA-256 of the bytes read. "Keep this one"
//! in the comparison sends the stamps back ([`ShownVersions`]), so the engine only keeps and
//! deletes what the person saw (security review of the comparison, N1).

use sha2::{Digest, Sha256};

use crate::ports::{EntryType, FileSystem, FsError, Stat};

/// The largest text shown, per version. A side by side view of more is no longer readable, and
/// the window holds both texts and their comparison at once; 1 MiB covers notes, source files,
/// configuration and documents written as text.
pub const TEXT_LIMIT: u64 = 1024 * 1024;
/// The largest image shown, per version: room for phone photos and large PNG screenshots. Both
/// versions travel to the window as data URLs, a third larger than the bytes, so two images of
/// this size stay below 60 MB in the window.
pub const IMAGE_LIMIT: u64 = 20 * 1024 * 1024;
/// The most pixels an image may declare, per version. The window decodes both images whole, and
/// a small file can declare a huge canvas (a decompression bomb: a few KiB of PNG for 30,000 by
/// 30,000 pixels), so the limit is on the size its header declares, not only on its bytes. 50
/// million pixels (8,660 by 5,773, for example) decode to 200 MB at four bytes a pixel.
pub const PIXEL_LIMIT: u64 = 50_000_000;
/// The most lines a text may have, per version. The window draws one row per line on each side
/// and compares the lines, so the lines bound its work, while 1 MiB of very short lines would
/// still pass [`TEXT_LIMIT`].
pub const LINE_LIMIT: usize = 10_000;
/// How much of each version the list reads to tell whether a comparison can be offered: enough
/// for every image signature and size field but a JPEG's after long metadata, and for a text
/// check that finds a binary file in its first page.
pub const SNIFF_LEN: usize = 8 * 1024;
/// The size of one read while a version is read whole.
const READ_CHUNK: usize = 1024 * 1024;
/// The longest image signature ([`image_format`]: WebP's `RIFF` size `WEBP`).
const SIGNATURE_LEN: usize = 12;

/// The image formats the window can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    /// PNG.
    Png,
    /// JPEG.
    Jpeg,
    /// GIF (87a and 89a).
    Gif,
    /// WebP.
    Webp,
}

impl ImageFormat {
    /// The media type of a data URL.
    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }
}

/// Which comparison the list offers for a conflict group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CompareKind {
    /// Line by line.
    Text,
    /// The images next to each other.
    Image,
}

/// Why two versions cannot be shown side by side after all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Unavailable {
    /// A version is no longer on the disk (deleted, renamed, or no longer a regular file: a
    /// directory or a link in its place).
    Gone,
    /// A version grew past [`TEXT_LIMIT`], [`IMAGE_LIMIT`] or [`LINE_LIMIT`], or its image
    /// declares more than [`PIXEL_LIMIT`].
    TooLarge,
    /// A version is no longer text or an image (an image header without a readable size
    /// included), or the two are not of the same kind.
    Unsupported,
}

/// The SHA-256 of a version's bytes as they were read: what "Keep this one" checks before it
/// writes or deletes anything.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Stamp([u8; 32]);

impl Stamp {
    /// The stamp of `bytes`.
    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }

    /// Lower-case hex, as the window gets it.
    pub fn to_hex(&self) -> String {
        use std::fmt::Write as _;
        self.0.iter().fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
    }

    /// A stamp in [`Self::to_hex`]'s form; `None` for anything else.
    pub fn parse(hex: &str) -> Option<Self> {
        if hex.len() != 64 || !hex.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        let mut out = [0u8; 32];
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()?;
        }
        Some(Self(out))
    }
}

impl std::fmt::Debug for Stamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Stamp({})", self.to_hex())
    }
}

/// A [`Stamp`] taken while the bytes go by, for a file copied in chunks.
#[derive(Default)]
pub struct Stamper(Sha256);

impl Stamper {
    /// The next bytes.
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    /// The stamp of every byte seen.
    pub fn finish(self) -> Stamp {
        Stamp(self.0.finalize().into())
    }
}

/// The stamps of both versions of a comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamps {
    /// The original's.
    pub original: Stamp,
    /// The copy's.
    pub other: Stamp,
}

/// One image of a comparison.
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    /// Its format, from its first bytes.
    pub format: ImageFormat,
    /// The whole file.
    pub bytes: Vec<u8>,
}

impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Image")
            .field("format", &self.format)
            .field("len", &self.bytes.len())
            .finish()
    }
}

/// The contents of two versions of a conflict: the original and one of its copies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Comparison {
    /// Both are text.
    Text {
        /// The original's text, exactly as on the disk (a byte order mark included).
        original: String,
        /// The copy's text.
        other: String,
        /// What was read.
        stamps: Stamps,
    },
    /// Both are images.
    Image {
        /// The original's image.
        original: Image,
        /// The copy's image.
        other: Image,
        /// What was read.
        stamps: Stamps,
    },
    /// They cannot be shown side by side.
    Unavailable(Unavailable),
}

/// What a whole version is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    /// Valid UTF-8 without a NUL byte, exactly as on the disk.
    Text(String),
    /// An image of a format the window shows, within [`PIXEL_LIMIT`].
    Image(Image),
}

/// A version read whole: what it is, and the stamp of its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// Its content.
    pub content: Content,
    /// The stamp of the bytes read.
    pub stamp: Stamp,
}

/// What the window showed when "Keep this one" was pressed (`keepConflictVersion`'s
/// `expected`): the engine deletes only the copies listed, and from the comparison keeps only
/// the bytes shown, refusing when the disk differs.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShownVersions {
    /// Every copy the window listed in the group; one added since is not deleted.
    pub copies: Vec<String>,
    /// From the comparison only: the stamps it showed.
    #[serde(default)]
    pub compared: Option<Compared>,
}

/// The two versions a comparison showed, by their stamps.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Compared {
    /// The original's stamp, as [`Stamp::to_hex`].
    pub original: String,
    /// The copy shown next to it.
    pub other: ShownCopy,
}

/// The copy a comparison showed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShownCopy {
    /// Its item ID.
    pub id: String,
    /// Its stamp, as [`Stamp::to_hex`].
    pub stamp: String,
}

/// Why "Keep this one" from the comparison changed nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum KeepRefused {
    /// A version the comparison showed is no longer what is on the disk, or no longer part of
    /// the group: nothing was written or deleted, and the window compares again.
    Changed,
}

/// The format of an image by its signature.
pub fn image_format(head: &[u8]) -> Option<ImageFormat> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageFormat::Png)
    } else if head.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(ImageFormat::Jpeg)
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some(ImageFormat::Gif)
    } else if head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WEBP" {
        Some(ImageFormat::Webp)
    } else {
        None
    }
}

/// What an image's bytes say about its size in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pixels {
    /// Width and height; for a GIF the canvas every frame read fits in.
    Known(u64, u64),
    /// The bytes end before the size field: the rest of the file decides. For a GIF, the canvas
    /// of the frames read so far.
    Cut(Option<(u64, u64)>),
    /// No header of its format.
    Broken,
}

fn u16_be(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from(u16::from_be_bytes(
        b.get(at..at + 2)?.try_into().ok()?,
    )))
}

fn u16_le(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from(u16::from_le_bytes(
        b.get(at..at + 2)?.try_into().ok()?,
    )))
}

fn u24_le(b: &[u8], at: usize) -> Option<u64> {
    let b = b.get(at..at + 3)?;
    Some(u64::from(b[0]) | u64::from(b[1]) << 8 | u64::from(b[2]) << 16)
}

fn u32_be(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from(u32::from_be_bytes(
        b.get(at..at + 4)?.try_into().ok()?,
    )))
}

fn u32_le(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from(u32::from_le_bytes(
        b.get(at..at + 4)?.try_into().ok()?,
    )))
}

/// The size an image declares, read from its header the way a decoder reads it.
fn pixels(format: ImageFormat, bytes: &[u8]) -> Pixels {
    match format {
        ImageFormat::Png => png_pixels(bytes),
        ImageFormat::Jpeg => jpeg_pixels(bytes),
        ImageFormat::Gif => gif_pixels(bytes),
        ImageFormat::Webp => webp_pixels(bytes),
    }
}

/// The first chunk is `IHDR` (at 12), its width and height follow as big-endian u32.
fn png_pixels(bytes: &[u8]) -> Pixels {
    match (bytes.get(12..16), u32_be(bytes, 16), u32_be(bytes, 20)) {
        (Some(b"IHDR"), Some(w), Some(h)) => Pixels::Known(w, h),
        (Some(b"IHDR"), _, _) | (None, _, _) => Pixels::Cut(None),
        _ => Pixels::Broken,
    }
}

/// Walks the markers from 2 to the first frame header (SOF0 to SOF15 but DHT `C4`, JPG `C8` and
/// DAC `CC`): its height is at +5, its width at +7. Fill bytes `FF` and the markers without a
/// length (RST0 to RST7, TEM) are stepped over; every other segment is skipped by its length.
fn jpeg_pixels(bytes: &[u8]) -> Pixels {
    let mut at = 2usize;
    loop {
        let (Some(&lead), Some(&marker)) = (bytes.get(at), bytes.get(at + 1)) else {
            return Pixels::Cut(None);
        };
        if lead != 0xff {
            return Pixels::Broken;
        }
        match marker {
            0xff => at += 1,
            0xd0..=0xd7 | 0x01 => at += 2,
            m if is_jpeg_frame(m) => {
                return match (u16_be(bytes, at + 5), u16_be(bytes, at + 7)) {
                    (Some(h), Some(w)) => Pixels::Known(w, h),
                    _ => Pixels::Cut(None),
                };
            }
            // A second start, the end or the scan before any frame header: no image to size.
            0x00 | 0xd8 | 0xd9 | 0xda => return Pixels::Broken,
            _ => {
                let Some(len) = u16_be(bytes, at + 2) else {
                    return Pixels::Cut(None);
                };
                if len < 2 {
                    return Pixels::Broken;
                }
                // `len` is at most 65,535, so this never wraps.
                at += 2 + len as usize;
            }
        }
    }
}

/// Whether a JPEG marker starts a frame header: SOF0 to SOF15 but DHT, JPG and DAC.
fn is_jpeg_frame(marker: u8) -> bool {
    matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc)
}

/// Every frame header anywhere in a JPEG's bytes, not only the first one: a file may carry more
/// images after its first end, such as an MPF second picture or a gain map, and a decoder may
/// read them too (security review of the comparison, R1). In the coded data an `FF` byte is
/// always followed by `00` or a restart marker, so a frame marker found there is a real one or
/// lies in metadata, where refusing a picture is the safe side.
fn jpeg_frames_within(bytes: &[u8]) -> Result<(), Unavailable> {
    for at in 0..bytes.len().saturating_sub(1) {
        if bytes[at] == 0xff && is_jpeg_frame(bytes[at + 1]) {
            if let (Some(h), Some(w)) = (u16_be(bytes, at + 5), u16_be(bytes, at + 7)) {
                if w.saturating_mul(h) > PIXEL_LIMIT {
                    return Err(Unavailable::TooLarge);
                }
            }
        }
    }
    Ok(())
}

/// The size of a GIF color table whose flags are `packed`: 0 without one.
fn gif_table(packed: u8) -> usize {
    if packed & 0x80 == 0 {
        0
    } else {
        3 << ((packed & 0x07) + 1)
    }
}

/// Steps over a chain of data sub-blocks starting at `at`; the position after its terminator.
fn gif_sub_blocks(bytes: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let len = usize::from(*bytes.get(at)?);
        at += 1;
        if len == 0 {
            return Some(at);
        }
        at += len;
    }
}

/// The logical screen (u16 at 6 and 8) and every image descriptor (`2C`) up to the trailer
/// (`3B`): a frame may reach past the screen, and a decoder makes room for it.
fn gif_pixels(bytes: &[u8]) -> Pixels {
    let (Some(mut w), Some(mut h), Some(&packed)) =
        (u16_le(bytes, 6), u16_le(bytes, 8), bytes.get(10))
    else {
        return Pixels::Cut(None);
    };
    let mut at = 13 + gif_table(packed);
    loop {
        let Some(&block) = bytes.get(at) else {
            return Pixels::Cut(Some((w, h)));
        };
        match block {
            0x3b => return Pixels::Known(w, h),
            0x21 => match gif_sub_blocks(bytes, at + 2) {
                Some(next) => at = next,
                None => return Pixels::Cut(Some((w, h))),
            },
            0x2c => {
                let (Some(left), Some(top), Some(fw), Some(fh), Some(&flags)) = (
                    u16_le(bytes, at + 1),
                    u16_le(bytes, at + 3),
                    u16_le(bytes, at + 5),
                    u16_le(bytes, at + 7),
                    bytes.get(at + 9),
                ) else {
                    return Pixels::Cut(Some((w, h)));
                };
                w = w.max(left + fw);
                h = h.max(top + fh);
                // The descriptor, its color table and the LZW code size, then the image data.
                match gif_sub_blocks(bytes, at + 10 + gif_table(flags) + 1) {
                    Some(next) => at = next,
                    None => return Pixels::Cut(Some((w, h))),
                }
            }
            _ => return Pixels::Broken,
        }
    }
}

/// The first chunk (at 12) decides: lossy `VP8 ` (start code `9D 01 2A` at 23, 14-bit sizes at
/// 26 and 28), lossless `VP8L` (signature `2F` at 20, then 14 bits each of width and height
/// minus one) or extended `VP8X` (24-bit canvas width and height minus one at 24 and 27).
fn webp_pixels(bytes: &[u8]) -> Pixels {
    let Some(chunk) = bytes.get(12..16) else {
        return Pixels::Cut(None);
    };
    match chunk {
        b"VP8 " => match (bytes.get(23..26), u16_le(bytes, 26), u16_le(bytes, 28)) {
            (Some([0x9d, 0x01, 0x2a]), Some(w), Some(h)) => Pixels::Known(w & 0x3fff, h & 0x3fff),
            (Some([0x9d, 0x01, 0x2a]), _, _) | (None, _, _) => Pixels::Cut(None),
            _ => Pixels::Broken,
        },
        b"VP8L" => match (bytes.get(20), u32_le(bytes, 21)) {
            (Some(0x2f), Some(bits)) => {
                Pixels::Known((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
            }
            (Some(0x2f), None) | (None, _) => Pixels::Cut(None),
            _ => Pixels::Broken,
        },
        b"VP8X" => match (u24_le(bytes, 24), u24_le(bytes, 27)) {
            (Some(w), Some(h)) => Pixels::Known(w + 1, h + 1),
            _ => Pixels::Cut(None),
        },
        _ => Pixels::Broken,
    }
}

/// Whether an image of `width` by `height` may be shown.
fn within_pixels(width: u64, height: u64) -> Result<(), Unavailable> {
    if width == 0 || height == 0 {
        Err(Unavailable::Unsupported)
    } else if width.saturating_mul(height) > PIXEL_LIMIT {
        Err(Unavailable::TooLarge)
    } else {
        Ok(())
    }
}

/// Whether the image in `bytes` may be shown by the size it declares; `whole` when `bytes` is the
/// whole file. Before the whole file is read, only a size already read can refuse it.
fn check_pixels(format: ImageFormat, bytes: &[u8], whole: bool) -> Result<(), Unavailable> {
    if format == ImageFormat::Jpeg {
        jpeg_frames_within(bytes)?;
    }
    match pixels(format, bytes) {
        Pixels::Known(w, h) => within_pixels(w, h),
        // A GIF cut after its last frame still shows what it holds; nothing else may be cut.
        Pixels::Cut(Some((w, h))) if whole => within_pixels(w, h),
        Pixels::Cut(Some((w, h))) => match within_pixels(w, h) {
            Err(Unavailable::TooLarge) => Err(Unavailable::TooLarge),
            _ => Ok(()),
        },
        Pixels::Cut(None) if whole => Err(Unavailable::Unsupported),
        Pixels::Cut(None) => Ok(()),
        Pixels::Broken => Err(Unavailable::Unsupported),
    }
}

/// Whether the first bytes of a file of `size` bytes can be text: no NUL byte and valid UTF-8,
/// where a character cut by the end of `head` counts as valid when the file goes on.
fn looks_like_text(head: &[u8], size: u64) -> bool {
    if head.contains(&0) {
        return false;
    }
    match std::str::from_utf8(head) {
        Ok(_) => true,
        // `error_len` is `None` only for an incomplete character at the very end.
        Err(e) => e.error_len().is_none() && (head.len() as u64) < size,
    }
}

/// The comparison a version allows by its first bytes (`head`, at most [`SNIFF_LEN`]) and its
/// size, before it is read whole; `None` for every other content, for a version over its limit
/// and for an image whose header declares too many pixels or none it can read. A JPEG whose
/// frame header lies past `head` is offered; reading it whole decides ([`classify`]).
pub fn sniff(head: &[u8], size: u64) -> Option<CompareKind> {
    if let Some(format) = image_format(head) {
        let whole = head.len() as u64 >= size;
        (size <= IMAGE_LIMIT && check_pixels(format, head, whole).is_ok())
            .then_some(CompareKind::Image)
    } else if looks_like_text(head, size) {
        (size <= TEXT_LIMIT).then_some(CompareKind::Text)
    } else {
        None
    }
}

/// What a whole version is, or why it cannot be shown.
pub fn classify(bytes: Vec<u8>) -> Result<Content, Unavailable> {
    if let Some(format) = image_format(&bytes) {
        if bytes.len() as u64 > IMAGE_LIMIT {
            return Err(Unavailable::TooLarge);
        }
        check_pixels(format, &bytes, true)?;
        return Ok(Content::Image(Image { format, bytes }));
    }
    if bytes.len() as u64 > TEXT_LIMIT {
        return Err(Unavailable::TooLarge);
    }
    if bytes.contains(&0) {
        return Err(Unavailable::Unsupported);
    }
    let text = String::from_utf8(bytes).map_err(|_| Unavailable::Unsupported)?;
    if text.lines().count() > LINE_LIMIT {
        return Err(Unavailable::TooLarge);
    }
    Ok(Content::Text(text))
}

/// A version opened once, and its size.
type Opened<'a> = (Box<dyn crate::ports::OpenFile + 'a>, Stat);

/// Opens the file at `path` for reading; `None` when it is not a regular file any more. An open
/// that fails for anything but a missing name looks again: a link or a directory put in the
/// file's place (which the file system refuses to open, N6) is gone too, not a failure.
fn open_file<'a>(fs: &'a dyn FileSystem, path: &[String]) -> Result<Option<Opened<'a>>, FsError> {
    let file = match fs.open_read(path) {
        Ok(file) => file,
        Err(FsError::NotFound) => return Ok(None),
        Err(e) => {
            return match fs.stat(path)? {
                Some(stat) if stat.kind == EntryType::File => Err(e),
                _ => Ok(None),
            };
        }
    };
    let stat = file.stat()?;
    if stat.kind != EntryType::File {
        return Ok(None);
    }
    Ok(Some((file, stat)))
}

/// The first bytes of the file at `path` and its size, for [`sniff`]; `None` when it is not a
/// regular file any more.
pub fn read_head(fs: &dyn FileSystem, path: &[String]) -> Result<Option<(Vec<u8>, u64)>, FsError> {
    let Some((file, Stat { size, .. })) = open_file(fs, path)? else {
        return Ok(None);
    };
    let want = usize::try_from(size).map_or(SNIFF_LEN, |size| size.min(SNIFF_LEN));
    let mut head = vec![0u8; want];
    let mut filled = 0;
    while filled < head.len() {
        let n = file.read_at(filled as u64, &mut head[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    head.truncate(filled);
    Ok(Some((head, size)))
}

/// Reads the version at `path` whole and tells what it is. The file is opened once; its limit
/// follows its first bytes, and a file that grows past it while it is read stops at one byte
/// over, so no read ever holds more than the limit.
pub fn read_version(
    fs: &dyn FileSystem,
    path: &[String],
) -> Result<Result<Version, Unavailable>, FsError> {
    let Some((file, Stat { size, .. })) = open_file(fs, path)? else {
        return Ok(Err(Unavailable::Gone));
    };
    if size > IMAGE_LIMIT {
        return Ok(Err(Unavailable::TooLarge));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
    let mut chunk = vec![0u8; READ_CHUNK];
    // Until its signature is read, a file may still be an image.
    let mut limit = IMAGE_LIMIT;
    loop {
        let n = file.read_at(bytes.len() as u64, &mut chunk)?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..n]);
        if bytes.len() >= SIGNATURE_LEN && image_format(&bytes).is_none() {
            limit = TEXT_LIMIT;
        }
        if bytes.len() as u64 > limit {
            return Ok(Err(Unavailable::TooLarge));
        }
    }
    let stamp = Stamp::of(&bytes);
    Ok(classify(bytes).map(|content| Version { content, stamp }))
}

/// The stamp of the file at `path` as it is now, with the metadata of the same open handle (so a
/// later write can expect exactly the file that was stamped, R2); `None` when it is gone or
/// larger than any version a comparison shows (so it cannot be one that was shown).
pub fn read_stamp(fs: &dyn FileSystem, path: &[String]) -> Result<Option<(Stamp, Stat)>, FsError> {
    let Some((file, stat)) = open_file(fs, path)? else {
        return Ok(None);
    };
    if stat.size > IMAGE_LIMIT {
        return Ok(None);
    }
    let mut stamper = Stamper::default();
    let mut chunk = vec![0u8; READ_CHUNK];
    let mut read = 0u64;
    loop {
        let n = file.read_at(read, &mut chunk)?;
        if n == 0 {
            return Ok(Some((stamper.finish(), stat)));
        }
        stamper.update(&chunk[..n]);
        read += n as u64;
        if read > IMAGE_LIMIT {
            return Ok(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::MemFs;

    /// A PNG signature and the start of an `IHDR` of `w` by `h`: header bytes only, no image.
    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&[8, 6, 0, 0, 0]);
        b
    }

    /// A JPEG start, `filler` bytes of APP1 segments, and a SOF0 of `w` by `h`.
    fn jpeg(w: u16, h: u16, filler: usize) -> Vec<u8> {
        let mut b = vec![0xff, 0xd8];
        let mut left = filler;
        while left > 0 {
            let part = left.min(60_000);
            b.extend_from_slice(&[0xff, 0xe1]);
            b.extend_from_slice(&u16::try_from(part + 2).unwrap().to_be_bytes());
            b.resize(b.len() + part, b'x');
            left -= part;
        }
        // A fill byte before the marker, as encoders may write.
        b.extend_from_slice(&[0xff, 0xff, 0xc0, 0, 17, 8]);
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        b.extend_from_slice(&[0xff, 0xd9]);
        b
    }

    /// A GIF of a `w` by `h` screen with one frame of `fw` by `fh` at `left`, `top`.
    fn gif(w: u16, h: u16, left: u16, top: u16, fw: u16, fh: u16) -> Vec<u8> {
        let mut b = b"GIF89a".to_vec();
        for v in [w, h] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        // A global table of two colors, then a graphic control extension.
        b.extend_from_slice(&[0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
        b.extend_from_slice(&[0x21, 0xf9, 4, 0, 0, 0, 0, 0]);
        b.push(0x2c);
        for v in [left, top, fw, fh] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&[0, 2, 2, 0x4c, 0x01, 0, 0x3b]);
        b
    }

    fn webp(chunk: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut b = b"RIFF\0\0\0\0WEBP".to_vec();
        b.extend_from_slice(chunk);
        b.extend_from_slice(&[0, 0, 0, 0]);
        b.extend_from_slice(body);
        b
    }

    fn vp8(w: u16, h: u16) -> Vec<u8> {
        let mut body = vec![0, 0, 0, 0x9d, 0x01, 0x2a];
        body.extend_from_slice(&w.to_le_bytes());
        body.extend_from_slice(&h.to_le_bytes());
        webp(b"VP8 ", &body)
    }

    fn vp8l(w: u32, h: u32) -> Vec<u8> {
        let bits = (w - 1) | (h - 1) << 14;
        let mut body = vec![0x2f];
        body.extend_from_slice(&bits.to_le_bytes());
        webp(b"VP8L", &body)
    }

    fn vp8x(w: u32, h: u32) -> Vec<u8> {
        let mut body = vec![0, 0, 0, 0];
        body.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
        body.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
        webp(b"VP8X", &body)
    }

    fn p(name: &str) -> Vec<String> {
        vec![name.to_owned()]
    }

    fn whole(bytes: Vec<u8>) -> Result<(), Unavailable> {
        classify(bytes).map(|_| ())
    }

    #[test]
    fn images_are_told_by_their_first_bytes_not_their_name() {
        assert_eq!(image_format(&png(1, 1)), Some(ImageFormat::Png));
        assert_eq!(image_format(&jpeg(1, 1, 0)), Some(ImageFormat::Jpeg));
        assert_eq!(image_format(&gif(1, 1, 0, 0, 1, 1)), Some(ImageFormat::Gif));
        assert_eq!(image_format(b"GIF87a\x01\0"), Some(ImageFormat::Gif));
        assert_eq!(image_format(&vp8(1, 1)), Some(ImageFormat::Webp));
        // A RIFF that is not WebP (a WAV), a truncated signature, SVG and BMP are not shown.
        assert_eq!(image_format(b"RIFF\x24\0\0\0WAVEfmt "), None);
        assert_eq!(image_format(b"\x89PNG"), None);
        assert_eq!(
            image_format(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"),
            None
        );
        assert_eq!(image_format(b"BM\x36\0\0\0"), None);
        assert_eq!(ImageFormat::Webp.mime(), "image/webp");
    }

    // Security review M1: the size an image declares is read from its header, per format, and an
    // image over the pixel limit is "too large" even when its file is small.
    #[test]
    fn an_image_is_shown_only_within_the_pixel_limit() {
        // 7,071 squared is just below 50 million, 7,072 squared just above.
        let (under, over) = (7_071, 7_072);
        assert!(u64::from(under) * u64::from(under) <= PIXEL_LIMIT);
        assert!(u64::from(over) * u64::from(over) > PIXEL_LIMIT);

        let cases: [(&str, Vec<u8>, Vec<u8>); 6] = [
            ("png", png(under, under), png(over, over)),
            (
                "jpeg",
                jpeg(under as u16, under as u16, 0),
                jpeg(over as u16, over as u16, 0),
            ),
            (
                "vp8",
                vp8(under as u16, under as u16),
                vp8(over as u16, over as u16),
            ),
            ("vp8l", vp8l(under, under), vp8l(16_384, 16_384)),
            ("vp8x", vp8x(under, under), vp8x(over, over)),
            (
                "gif",
                gif(under as u16, under as u16, 0, 0, 1, 1),
                gif(over as u16, over as u16, 0, 0, 1, 1),
            ),
        ];
        for (name, small, large) in cases {
            assert_eq!(whole(small.clone()), Ok(()), "{name} within");
            assert_eq!(sniff(&small, small.len() as u64), Some(CompareKind::Image));
            assert_eq!(
                whole(large.clone()),
                Err(Unavailable::TooLarge),
                "{name} over"
            );
            assert_eq!(sniff(&large, large.len() as u64), None, "{name} over");
        }
        // A wide but flat image passes; the product counts, not one side.
        assert_eq!(whole(png(50_000, 1_000)), Ok(()));
        assert_eq!(whole(png(50_001, 1_000)), Err(Unavailable::TooLarge));
        // The 14 bits of a VP8 size: the two scale bits above them do not count.
        assert_eq!(whole(vp8(0xc000 | 100, 0x4000 | 100)), Ok(()));
    }

    // A GIF frame may lie past its logical screen; the decoder makes room for it.
    #[test]
    fn a_gif_counts_its_largest_frame() {
        assert_eq!(whole(gif(10, 10, 0, 0, 10, 10)), Ok(()));
        assert_eq!(
            whole(gif(10, 10, 0, 0, 10_000, 10_000)),
            Err(Unavailable::TooLarge)
        );
        assert_eq!(
            whole(gif(10, 10, 60_000, 60_000, 10, 10)),
            Err(Unavailable::TooLarge),
            "the offset counts too"
        );
        // A screen of 0 by 0 takes its frame's size.
        assert_eq!(whole(gif(0, 0, 0, 0, 10, 10)), Ok(()));
        // A GIF that ends after its frame without the trailer still shows that frame.
        let mut cut = gif(10, 10, 0, 0, 10, 10);
        cut.pop();
        assert_eq!(whole(cut), Ok(()));
    }

    #[test]
    fn an_image_without_a_readable_size_is_not_shown() {
        for (name, broken) in [
            ("no IHDR", {
                let mut b = png(10, 10);
                b[12..16].copy_from_slice(b"IDAT");
                b
            }),
            ("png cut", png(10, 10)[..20].to_vec()),
            ("png 0", png(0, 10)),
            (
                "jpeg without length",
                vec![0xff, 0xd8, 0xff, 0xe1, 0, 1, 0, 0],
            ),
            (
                "jpeg scan first",
                vec![0xff, 0xd8, 0xff, 0xda, 0, 2, 0xff, 0xd9],
            ),
            (
                "jpeg no marker",
                vec![0xff, 0xd8, 0xff, 0xe0, 0, 2, b'x', b'y'],
            ),
            ("jpeg height 0", jpeg(10, 0, 0)),
            ("jpeg cut", jpeg(10, 10, 0)[..8].to_vec()),
            ("vp8 start code", {
                let mut b = vp8(10, 10);
                b[23] = 0;
                b
            }),
            ("vp8l signature", {
                let mut b = vp8l(10, 10);
                b[20] = 0;
                b
            }),
            ("webp chunk", webp(b"ALPH", &[0; 10])),
            ("webp cut", vp8x(10, 10)[..26].to_vec()),
            ("gif block", {
                // The extension's introducer, right after the color table.
                let mut b = gif(10, 10, 0, 0, 10, 10);
                b[19] = 0x99;
                b
            }),
            ("gif cut", b"GIF89a\x0a\0".to_vec()),
            ("gif 0", gif(0, 0, 0, 0, 0, 0)),
        ] {
            assert_eq!(whole(broken), Err(Unavailable::Unsupported), "{name}");
        }
        // The DHT, JPG and DAC markers are no frame headers and are skipped by their length.
        let mut tables = vec![0xff, 0xd8];
        for marker in [0xc4, 0xc8, 0xcc] {
            tables.extend_from_slice(&[0xff, marker, 0, 4, 0xff, 0xff]);
        }
        tables.extend_from_slice(&jpeg(10, 10, 0)[2..]);
        assert_eq!(whole(tables), Ok(()));
        // Restart markers and TEM carry no length.
        let mut bare = vec![0xff, 0xd8, 0xff, 0xd0, 0xff, 0x01];
        bare.extend_from_slice(&jpeg(10, 10, 0)[2..]);
        assert_eq!(whole(bare), Ok(()));
    }

    // A JPEG may carry long metadata before its frame header: past the first 8 KiB the list still
    // offers it, and reading it whole decides.
    #[test]
    fn a_jpeg_frame_header_past_the_head_is_decided_when_read_whole() {
        for (w, ok) in [(100u16, true), (60_000, false)] {
            let file = jpeg(w, w, 40_000);
            let head = &file[..SNIFF_LEN];
            assert_eq!(
                sniff(head, file.len() as u64),
                Some(CompareKind::Image),
                "the head cannot tell yet"
            );
            let expected = if ok {
                Ok(())
            } else {
                Err(Unavailable::TooLarge)
            };
            assert_eq!(whole(file), expected);
        }
        // A head that already shows a size over the limit refuses at once.
        let file = jpeg(60_000, 60_000, 100);
        assert_eq!(sniff(&file, 1_000_000), None);
    }

    // Security review R1: a second picture after the first one's end (an MPF image, a gain map)
    // counts too; every frame header of the file must be within the limit.
    #[test]
    fn every_jpeg_frame_header_counts_not_only_the_first() {
        let mut two = jpeg(100, 100, 0);
        two.extend_from_slice(&jpeg(200, 150, 0));
        assert_eq!(whole(two.clone()), Ok(()));
        assert_eq!(sniff(&two, two.len() as u64), Some(CompareKind::Image));

        let mut bomb = jpeg(100, 100, 0);
        bomb.extend_from_slice(&jpeg(60_000, 60_000, 0));
        assert_eq!(whole(bomb.clone()), Err(Unavailable::TooLarge));
        assert_eq!(sniff(&bomb, bomb.len() as u64), None);
        // Also as a progressive frame (SOF2) behind long metadata of the second picture.
        let mut late = jpeg(100, 100, 0);
        let mut second = jpeg(60_000, 60_000, 20_000);
        let sof = second.len() - 21;
        assert_eq!(second[sof..sof + 2], [0xff, 0xc0]);
        second[sof + 1] = 0xc2;
        late.extend_from_slice(&second);
        assert_eq!(whole(late), Err(Unavailable::TooLarge));
    }

    #[test]
    fn the_list_offers_a_comparison_only_within_the_limits() {
        let image = png(10, 10);
        assert_eq!(sniff(b"plain text\n", 11), Some(CompareKind::Text));
        assert_eq!(
            sniff(b"", 0),
            Some(CompareKind::Text),
            "an empty file is text"
        );
        assert_eq!(sniff(b"x", TEXT_LIMIT), Some(CompareKind::Text));
        assert_eq!(sniff(b"x", TEXT_LIMIT + 1), None);
        assert_eq!(sniff(&image, IMAGE_LIMIT), Some(CompareKind::Image));
        assert_eq!(sniff(&image, IMAGE_LIMIT + 1), None);
        // Binary content: a NUL byte (also UTF-16 text), or bytes that are not UTF-8.
        assert_eq!(sniff(b"PK\x03\x04\0\0", 6), None);
        assert_eq!(sniff(b"a\0b\0", 4), None);
        assert_eq!(sniff(b"caf\xe9", 4), None);
        // A character the head cuts in two is fine while the file goes on, not at its end.
        // "naïve": the head ends after the first of the two bytes of "ï".
        let text = "naïve".as_bytes();
        assert_eq!(text.len(), 6);
        assert_eq!(sniff(&text[..3], 6), Some(CompareKind::Text));
        assert_eq!(sniff(&text[..3], 3), None);
    }

    #[test]
    fn a_whole_version_is_text_or_an_image_or_refused() {
        assert_eq!(
            classify(b"one\ntwo\n".to_vec()),
            Ok(Content::Text("one\ntwo\n".into()))
        );
        assert_eq!(
            classify(b"\xef\xbb\xbfwith mark".to_vec()),
            Ok(Content::Text("\u{feff}with mark".into())),
            "the byte order mark stays: the window tells it apart"
        );
        assert_eq!(
            classify(png(1, 1)),
            Ok(Content::Image(Image {
                format: ImageFormat::Png,
                bytes: png(1, 1)
            }))
        );
        assert_eq!(classify(b"ok\xff".to_vec()), Err(Unavailable::Unsupported));
        assert_eq!(classify(b"nul\0".to_vec()), Err(Unavailable::Unsupported));
        let at_limit = "x\n".repeat(LINE_LIMIT);
        assert!(matches!(
            classify(at_limit.into_bytes()),
            Ok(Content::Text(_))
        ));
        let over = "x\n".repeat(LINE_LIMIT + 1);
        assert_eq!(classify(over.into_bytes()), Err(Unavailable::TooLarge));
        let long = vec![b'a'; usize::try_from(TEXT_LIMIT).unwrap() + 1];
        assert_eq!(classify(long), Err(Unavailable::TooLarge));
        let mut image = png(1, 1);
        image.resize(usize::try_from(IMAGE_LIMIT).unwrap() + 1, 0);
        assert_eq!(classify(image), Err(Unavailable::TooLarge));
    }

    #[test]
    fn stamps_name_the_bytes_and_round_trip_as_hex() {
        let stamp = Stamp::of(b"abc");
        assert_eq!(
            stamp.to_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(Stamp::parse(&stamp.to_hex()), Some(stamp));
        let mut stamper = Stamper::default();
        stamper.update(b"a");
        stamper.update(b"bc");
        assert_eq!(stamper.finish(), stamp);
        for bad in ["", "ab", &"A".repeat(64), &"g".repeat(64), &"0".repeat(65)] {
            assert_eq!(Stamp::parse(bad), None, "{bad}");
        }
    }

    // `keepConflictVersion`'s `expected` as the window sends it; nothing else is taken.
    #[test]
    fn what_was_shown_comes_from_the_window_in_one_shape() {
        let shown: ShownVersions = serde_json::from_value(serde_json::json!({
            "copies": ["01", "02"],
            "compared": { "original": "aa", "other": { "id": "01", "stamp": "bb" } },
        }))
        .unwrap();
        assert_eq!(
            shown,
            ShownVersions {
                copies: vec!["01".into(), "02".into()],
                compared: Some(Compared {
                    original: "aa".into(),
                    other: ShownCopy {
                        id: "01".into(),
                        stamp: "bb".into()
                    },
                }),
            }
        );
        // The list sends the copies it shows, without stamps.
        let listed: ShownVersions =
            serde_json::from_value(serde_json::json!({ "copies": ["01"] })).unwrap();
        assert_eq!(listed.compared, None);
        assert!(serde_json::from_value::<ShownVersions>(serde_json::json!({
            "copies": [],
            "path": "../elsewhere",
        }))
        .is_err());
        assert_eq!(
            serde_json::to_value(KeepRefused::Changed).unwrap(),
            "changed"
        );
    }

    #[test]
    fn versions_are_read_through_the_file_system_within_their_limit() {
        let fs = MemFs::new(true);
        fs.user_write(&p("a.txt"), b"hello\n");
        fs.user_write(&p("a.png"), &png(2, 2));
        let mut big_text = vec![b'a'; usize::try_from(TEXT_LIMIT).unwrap()];
        big_text.push(b'\n');
        fs.user_write(&p("big.txt"), &big_text);
        let mut big_image = png(2, 2);
        big_image.resize(usize::try_from(IMAGE_LIMIT).unwrap() + 1, 0);
        fs.user_write(&p("big.png"), &big_image);
        assert!(fs.user_mkdir(&p("dir")));

        assert_eq!(
            read_version(&fs, &p("a.txt")).unwrap(),
            Ok(Version {
                content: Content::Text("hello\n".into()),
                stamp: Stamp::of(b"hello\n"),
            })
        );
        assert!(matches!(
            read_version(&fs, &p("a.png")).unwrap(),
            Ok(Version {
                content: Content::Image(Image {
                    format: ImageFormat::Png,
                    ..
                }),
                ..
            })
        ));
        for (name, reason) in [
            ("big.txt", Unavailable::TooLarge),
            ("big.png", Unavailable::TooLarge),
            ("gone.txt", Unavailable::Gone),
            ("dir", Unavailable::Gone),
        ] {
            assert_eq!(read_version(&fs, &p(name)).unwrap(), Err(reason), "{name}");
        }

        assert_eq!(
            read_head(&fs, &p("a.txt")).unwrap(),
            Some((b"hello\n".to_vec(), 6))
        );
        let (head, size) = read_head(&fs, &p("big.txt")).unwrap().unwrap();
        assert_eq!((head.len(), size), (SNIFF_LEN, TEXT_LIMIT + 1));
        assert_eq!(read_head(&fs, &p("gone.txt")).unwrap(), None);
        assert_eq!(read_head(&fs, &p("dir")).unwrap(), None);

        // The stamp comes with the metadata of the same handle.
        let (stamp, stat) = read_stamp(&fs, &p("a.txt")).unwrap().unwrap();
        assert_eq!(stamp, Stamp::of(b"hello\n"));
        assert_eq!(Some(stat), fs.stat(&p("a.txt")).unwrap());
        assert_eq!(read_stamp(&fs, &p("big.png")).unwrap(), None);
        assert_eq!(read_stamp(&fs, &p("gone.txt")).unwrap(), None);
        assert_eq!(read_stamp(&fs, &p("dir")).unwrap(), None);
    }

    // The real file system of a sync root, below the repository's `tests/.tmp/`.
    #[test]
    fn a_version_on_the_real_disk_is_read_whole() {
        let dir = crate::scratch::ScratchDir::new("compare");
        std::fs::write(dir.path().join("notes.txt"), "line 1\nline 2\n").unwrap();
        std::fs::write(dir.path().join("photo.jpg"), jpeg(4, 3, 0)).unwrap();
        let fs = crate::localfs::LocalFs::new(dir.path()).unwrap();
        assert_eq!(
            read_version(&fs, &p("notes.txt"))
                .unwrap()
                .map(|v| v.content),
            Ok(Content::Text("line 1\nline 2\n".into()))
        );
        assert!(matches!(
            read_version(&fs, &p("photo.jpg")).unwrap(),
            Ok(Version {
                content: Content::Image(Image {
                    format: ImageFormat::Jpeg,
                    ..
                }),
                ..
            })
        ));
        assert_eq!(
            read_version(&fs, &p("missing.txt")).unwrap(),
            Err(Unavailable::Gone)
        );
    }

    // A link put in a version's place is gone, not a failure: the file system refuses to open it
    // (N6), and the comparison says the version is no longer there.
    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_a_version_is_gone() {
        let dir = crate::scratch::ScratchDir::new("compare-link");
        std::fs::write(dir.path().join("target.txt"), "secret elsewhere\n").unwrap();
        std::os::unix::fs::symlink(dir.path().join("target.txt"), dir.path().join("link.txt"))
            .unwrap();
        let fs = crate::localfs::LocalFs::new(dir.path()).unwrap();
        assert_eq!(
            read_version(&fs, &p("link.txt")).unwrap(),
            Err(Unavailable::Gone)
        );
        assert_eq!(read_head(&fs, &p("link.txt")).unwrap(), None);
        assert_eq!(read_stamp(&fs, &p("link.txt")).unwrap(), None);
    }
}
