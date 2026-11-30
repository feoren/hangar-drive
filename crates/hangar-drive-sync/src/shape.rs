//! Whether a changed file looks encrypted (ADR 0001, amendment "suspicious local changes").
//!
//! Ransomware leaves files whose bytes are random from the first one on: no file signature, and
//! a byte entropy near 8 bits. Photos, videos and archives are random as well, but only after
//! their signature; so the check never judges the new bytes alone. It compares the new bytes
//! with what the file's previous name says it was:
//!
//! - a name whose extension has a known signature (`.docx`, `.pdf`, `.jpg`, ...) expects that
//!   signature, and a text extension (`.txt`, `.csv`, `.rs`, ...) expects low entropy;
//! - the new bytes look encrypted only when they are high in entropy, carry none of the known
//!   signatures of any format (a document saved as PDF, or protected by Office, which writes
//!   a compound file, is a format change, not an attack), and break that expectation;
//! - a name without a known expectation is never judged: an unknown format may well be random.
//!
//! The check reads nothing itself. Hashing reads the first chunk of every changed file anyway
//! ([`crate::chunker`]); the [`Sample`] is taken from that buffer: its first
//! [`SAMPLE_LEN`] bytes, one pass and a 256 entry histogram, no extra read and no allocation.
//! Neither content nor names leave this module; the folder keeps only item IDs and times.

/// Bytes of a file's start the sample's entropy is computed over.
pub const SAMPLE_LEN: usize = 4096;
/// Bytes of a file's start kept for the signature check.
pub const HEAD_LEN: usize = 16;
/// The fewest sampled bytes the check judges: the entropy of a few hundred random bytes stays
/// well below 8 bits, and a small file is no loss worth a question.
pub const MIN_SAMPLE: usize = 1024;
/// Entropy in milli-bits per byte from which a sample counts as random. Text, base64 and hex
/// stay below 6.1 bits; 1024 random bytes reach about 7.8, 4096 about 7.95.
pub const RANDOM_MILLIBITS: u16 = 7_500;
/// How many extensions after the name of a deleted file a new name may carry and still count
/// as that file renamed (`report.docx.locked`, `report.docx.id-1.crypt`).
const EXTRA_EXTENSIONS: usize = 3;

/// The start of one version of a file, as far as the check needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    head: [u8; HEAD_LEN],
    /// Bytes sampled, at most [`SAMPLE_LEN`].
    len: u16,
    /// Shannon entropy of the sampled bytes, in milli-bits per byte.
    entropy_milli: u16,
}

impl Sample {
    /// The sample of a file that starts with `bytes` (a longer buffer is cut to
    /// [`SAMPLE_LEN`]).
    pub fn of(bytes: &[u8]) -> Self {
        let sampled = &bytes[..bytes.len().min(SAMPLE_LEN)];
        let mut head = [0u8; HEAD_LEN];
        let n = sampled.len().min(HEAD_LEN);
        head[..n].copy_from_slice(&sampled[..n]);
        Self {
            head,
            len: u16::try_from(sampled.len()).unwrap_or(u16::MAX),
            entropy_milli: entropy_milli(sampled),
        }
    }

    /// High in entropy and long enough to tell.
    fn random(&self) -> bool {
        usize::from(self.len) >= MIN_SAMPLE && self.entropy_milli >= RANDOM_MILLIBITS
    }

    fn head(&self) -> &[u8] {
        &self.head[..usize::from(self.len).min(HEAD_LEN)]
    }
}

/// Shannon entropy in milli-bits per byte (0 to 8000).
fn entropy_milli(bytes: &[u8]) -> u16 {
    if bytes.is_empty() {
        return 0;
    }
    let mut counts = [0u32; 256];
    for b in bytes {
        counts[usize::from(*b)] += 1;
    }
    let total = bytes.len() as f64;
    let bits: f64 = counts
        .iter()
        .filter(|c| **c > 0)
        .map(|c| {
            let p = f64::from(*c) / total;
            -p * p.log2()
        })
        .sum();
    // At most 8000, so the cast cannot truncate.
    (bits * 1000.0).round().clamp(0.0, 8000.0) as u16
}

/// A file signature: bytes at an offset.
#[derive(Debug, Clone, Copy)]
struct Magic {
    at: usize,
    bytes: &'static [u8],
}

const fn m(at: usize, bytes: &'static [u8]) -> Magic {
    Magic { at, bytes }
}

const ZIP: &[Magic] = &[
    m(0, b"PK\x03\x04"),
    m(0, b"PK\x05\x06"),
    m(0, b"PK\x07\x08"),
];
const OLE: &[Magic] = &[m(0, b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1")];
const PDF: &[Magic] = &[m(0, b"%PDF")];
const PNG: &[Magic] = &[m(0, b"\x89PNG")];
const JPEG: &[Magic] = &[m(0, b"\xFF\xD8\xFF")];
const GIF: &[Magic] = &[m(0, b"GIF8")];
const RIFF: &[Magic] = &[m(0, b"RIFF")];
/// `ftyp` first in MP4 and its kin; older QuickTime movies start with another atom.
const ISO_MEDIA: &[Magic] = &[
    m(4, b"ftyp"),
    m(4, b"moov"),
    m(4, b"mdat"),
    m(4, b"wide"),
    m(4, b"free"),
    m(4, b"skip"),
];
const SEVEN_Z: &[Magic] = &[m(0, b"7z\xBC\xAF\x27\x1C")];
const RAR: &[Magic] = &[m(0, b"Rar!")];
const GZIP: &[Magic] = &[m(0, b"\x1F\x8B")];
const SQLITE: &[Magic] = &[m(0, b"SQLite format 3\0")];
const PSD: &[Magic] = &[m(0, b"8BPS")];
const TIFF: &[Magic] = &[m(0, b"II*\0"), m(0, b"MM\0*")];
const BMP: &[Magic] = &[m(0, b"BM")];
const FLAC: &[Magic] = &[m(0, b"fLaC")];
const OGG: &[Magic] = &[m(0, b"OggS")];
const MATROSKA: &[Magic] = &[m(0, b"\x1A\x45\xDF\xA3")];
const MP3: &[Magic] = &[m(0, b"ID3")];
const RTF: &[Magic] = &[m(0, b"{\\rtf")];

/// Signatures that name a format but belong to no extension below; a new version with one of
/// them is a format change, never "encrypted".
const OTHER: &[Magic] = &[
    m(0, b"BZh"),
    m(0, b"\xFD7zXZ\0"),
    m(0, b"\x28\xB5\x2F\xFD"),
    m(0, b"MZ"),
    m(0, b"\x7FELF"),
    m(0, b"\xCA\xFE\xBA\xBE"),
    m(0, b"\xCF\xFA\xED\xFE"),
    m(0, b"wOFF"),
    m(0, b"wOF2"),
    m(0, b"MSCF"),
];

/// Extensions (lower case, without the dot) whose files carry one of the signatures above or
/// are text, so their bytes have an expectation to break; grouped by what they expect.
const EXPECTED: &[&[&str]] = &[
    // ZIP
    &[
        "docx", "docm", "xlsx", "xlsm", "pptx", "pptm", "odt", "ods", "odp", "odg", "zip", "epub",
        "jar", "apk", "vsdx", "pages", "numbers", "key",
    ],
    // Compound file
    &["doc", "xls", "ppt", "msg", "vsd", "pub"],
    &["pdf", "ai"],
    &["png"],
    &["jpg", "jpeg", "jpe", "jfif"],
    &["gif"],
    // RIFF
    &["webp", "wav", "avi"],
    // ISO media (`ftyp`)
    &["mp4", "m4v", "m4a", "mov", "heic", "heif", "avif", "3gp"],
    &["7z"],
    &["rar"],
    &["gz", "tgz"],
    // No database extensions: SQLCipher and other encrypted stores are random from their first
    // byte by design, and `.db` names many formats.
    &["psd"],
    // TIFF and the raw formats built on it
    &["tif", "tiff", "dng", "nef", "cr2", "arw"],
    &["bmp"],
    &["flac"],
    &["ogg", "oga", "opus"],
    &["mkv", "webm"],
    &["mp3"],
    &["rtf"],
    // Text: low entropy
    &[
        "txt", "md", "markdown", "csv", "tsv", "json", "xml", "html", "htm", "css", "js", "ts",
        "tsx", "jsx", "rs", "py", "c", "h", "cpp", "hpp", "cs", "java", "kt", "go", "rb", "php",
        "sh", "ps1", "bat", "cmd", "yaml", "yml", "toml", "ini", "cfg", "conf", "log", "sql",
        "svg", "tex", "bib", "srt", "vtt", "ics", "vcf", "eml",
    ],
];

const ALL_FORMATS: &[&[Magic]] = &[
    ZIP, OLE, PDF, PNG, JPEG, GIF, RIFF, ISO_MEDIA, SEVEN_Z, RAR, GZIP, SQLITE, PSD, TIFF, BMP,
    FLAC, OGG, MATROSKA, MP3, RTF, OTHER,
];

fn matches(head: &[u8], magics: &[Magic]) -> bool {
    magics.iter().any(|g| {
        head.get(g.at..g.at + g.bytes.len())
            .is_some_and(|bytes| bytes == g.bytes)
    })
}

/// An MP3 without a tag starts with a frame sync (11 bits set).
fn mp3_frame(head: &[u8]) -> bool {
    matches!(head, [0xFF, second, ..] if second & 0xE0 == 0xE0)
}

/// Whether `name`'s extension is one of [`EXPECTED`].
fn expects_something(name: &str) -> bool {
    let (_, ext) = crate::names::split_extension(name);
    ext.strip_prefix('.').is_some_and(|ext| {
        let ext = ext.to_ascii_lowercase();
        EXPECTED.iter().any(|group| group.contains(&ext.as_str()))
    })
}

/// Whether the new version `new` of a file that was called `old_name` looks encrypted (module
/// docs): random from its first byte, without any known signature, where the old name expected
/// one or expected text.
pub fn looks_encrypted(old_name: &str, new: &Sample) -> bool {
    let head = new.head();
    expects_something(old_name)
        && new.random()
        && !ALL_FORMATS.iter().any(|f| matches(head, f))
        && !mp3_frame(head)
}

/// The names a new file may have had before ransomware renamed it by adding extensions:
/// `a.docx.locked` gives `a.docx`, then `a`; at most [`EXTRA_EXTENSIONS`].
pub fn earlier_names(name: &str) -> impl Iterator<Item = &str> {
    let mut rest = name;
    std::iter::from_fn(move || {
        let (stem, ext) = crate::names::split_extension(rest);
        if ext.is_empty() || stem.is_empty() {
            return None;
        }
        rest = stem;
        Some(stem)
    })
    .take(EXTRA_EXTENSIONS)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes that look random: a fixed xorshift stream, harmless and reproducible.
    fn noise(len: usize) -> Vec<u8> {
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect()
    }

    fn with_head(head: &[u8], len: usize) -> Vec<u8> {
        let mut bytes = noise(len);
        bytes[..head.len()].copy_from_slice(head);
        bytes
    }

    fn text(len: usize) -> Vec<u8> {
        "Quarterly report, line with words and numbers 12345.\n"
            .bytes()
            .cycle()
            .take(len)
            .collect()
    }

    #[test]
    fn entropy_tells_text_from_noise() {
        assert_eq!(entropy_milli(&[]), 0);
        assert_eq!(entropy_milli(&[7; 4096]), 0);
        let all: Vec<u8> = (0..=255u8).collect();
        assert_eq!(entropy_milli(&all), 8000);
        assert!(entropy_milli(&text(4096)) < 5_000);
        assert!(entropy_milli(&noise(4096)) > 7_900);
        assert!(entropy_milli(&noise(1024)) > RANDOM_MILLIBITS);
    }

    #[test]
    fn noise_where_a_signature_was_looks_encrypted() {
        let encrypted = Sample::of(&noise(64 * 1024));
        for name in [
            "report.docx",
            "scan.PDF",
            "IMG_0001.jpg",
            "clip.mp4",
            "a.b.xlsx",
        ] {
            assert!(looks_encrypted(name, &encrypted), "{name}");
        }
        // Text that turned into noise.
        assert!(looks_encrypted("notes.txt", &encrypted));
        assert!(looks_encrypted("main.rs", &encrypted));
    }

    #[test]
    fn honest_versions_never_look_encrypted() {
        // Photos, videos and archives are random after their signature.
        let cases: [(&str, Vec<u8>); 8] = [
            ("IMG_0001.jpg", with_head(b"\xFF\xD8\xFF\xE1", 8192)),
            ("clip.mp4", with_head(b"\0\0\0\x18ftypmp42", 8192)),
            ("report.docx", with_head(b"PK\x03\x04", 8192)),
            ("archive.7z", with_head(b"7z\xBC\xAF\x27\x1C", 8192)),
            // Protected by Office: a compound file, not a ZIP any more; a format change.
            (
                "report.docx",
                with_head(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1", 8192),
            ),
            // Saved as PDF under the old name.
            ("report.docx", with_head(b"%PDF-1.7", 8192)),
            ("song.mp3", with_head(b"\xFF\xFB\x90\x64", 8192)),
            // An older QuickTime movie: a `wide` atom first, no `ftyp`.
            ("clip.mov", with_head(b"\0\0\0\x08wide", 8192)),
        ];
        for (name, bytes) in cases {
            assert!(!looks_encrypted(name, &Sample::of(&bytes)), "{name}");
        }
        // Text stays text.
        assert!(!looks_encrypted("notes.txt", &Sample::of(&text(8192))));
    }

    #[test]
    fn unknown_names_and_small_files_are_never_judged() {
        let encrypted = Sample::of(&noise(8192));
        for name in [
            "data.bin",
            "blob",
            "model.safetensors",
            ".hidden",
            "x.locked",
            // An encrypted database (SQLCipher) is random from its first byte.
            "app.db",
            "store.sqlite",
        ] {
            assert!(!looks_encrypted(name, &encrypted), "{name}");
        }
        // Too few bytes to tell noise from a short binary file.
        assert!(!looks_encrypted(
            "tiny.docx",
            &Sample::of(&noise(MIN_SAMPLE - 1))
        ));
        assert!(looks_encrypted(
            "small.docx",
            &Sample::of(&noise(MIN_SAMPLE))
        ));
    }

    #[test]
    fn the_sample_keeps_only_the_start() {
        let mut bytes = text(SAMPLE_LEN);
        bytes.extend(noise(1 << 20));
        let s = Sample::of(&bytes);
        assert_eq!(usize::from(s.len), SAMPLE_LEN);
        assert!(!s.random());
        assert_eq!(s.head(), &bytes[..HEAD_LEN]);
        let short = Sample::of(b"abc");
        assert_eq!(short.head(), b"abc");
    }

    #[test]
    fn earlier_names_strip_added_extensions() {
        let names: Vec<&str> = earlier_names("report.docx.id-7.locked").collect();
        assert_eq!(names, ["report.docx.id-7", "report.docx", "report"]);
        assert_eq!(earlier_names("plain").count(), 0);
        assert_eq!(earlier_names(".locked").count(), 0);
    }
}
