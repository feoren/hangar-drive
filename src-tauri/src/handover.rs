//! `hangar-drive://add-folder?path=<percent-encoded absolute path>` (ADR 0004): another program
//! of this user, Hangar first of all, proposes a folder to sync. Any web page can fire such a
//! link, so it is only ever a proposal: this module reads it strictly ([`parse`]), refuses
//! hidden folders and the main folders of the home folder even where the picker takes them
//! ([`guarded`]), lets at most one proposal be open at a time with a growing pause after each
//! one that added nothing ([`Gate`]), and holds the window's notice until the window listens
//! ([`WindowNotices`]). The path never travels through the window; the backend checks the folder
//! like a picked one and asks natively (`commands::hand_over_folder`,
//! `confirm::hand_over_folder`).

use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use hangar_drive_sync::api::FolderRefusal;
use serde::Serialize;

use crate::state::lock;

/// The scheme and host of the link, compared without regard to case like the other links.
const PREFIX: &str = "hangar-drive://add-folder";
/// The one query parameter.
const PARAMETER: &str = "path=";
/// The longest path taken, in bytes of UTF-8 after decoding. Longer than any path a person
/// works in (Windows' long paths reach 32,767 UTF-16 units, but no project folder does).
pub const MAX_PATH_BYTES: usize = 4096;
/// The longest link taken: every byte of the longest path percent-encoded.
pub const MAX_LINK_LEN: usize = PREFIX.len() + 2 + PARAMETER.len() + 3 * MAX_PATH_BYTES;
/// How long further proposals are dropped after the first, second and third proposal in a row
/// that ended without a folder added (a "no", a notice, a dialog that could not be shown); after
/// the fourth, proposals are dropped until the app starts again. A page that fires the link in a
/// loop gets a few questions, not a storm of them; an added folder starts the count again.
pub const PAUSES: [Duration; 3] = [
    Duration::from_secs(30),
    Duration::from_secs(2 * 60),
    Duration::from_secs(10 * 60),
];

/// Why an add-folder link was not taken. None of these reaches the person: a link that is not
/// well formed is dropped (and logged), since nobody can do anything about it in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("the link is too long")]
    TooLong,
    #[error("the link does not carry exactly one path parameter and nothing else")]
    Shape,
    #[error("the path is not percent-encoded correctly")]
    Encoding,
    #[error("the path is not UTF-8")]
    NotUtf8,
    #[error("the path holds a control or invisible formatting character")]
    ControlCharacter,
    #[error("the path is not an absolute local path of this platform")]
    NotAbsoluteLocal,
    #[error("the path holds an empty, relative or ambiguous part")]
    Relative,
}

/// Whether `text` is an add-folder link at all (well formed or not), so it never reaches the
/// window's link routing.
pub fn is_add_folder(text: &str) -> bool {
    let Some(head) = text.get(..PREFIX.len()) else {
        return false;
    };
    let rest = &text[PREFIX.len()..];
    head.eq_ignore_ascii_case(PREFIX) && (rest.is_empty() || rest.starts_with(['?', '/', '#']))
}

/// The path an add-folder link proposes, checked as far as the text alone allows (module docs,
/// ADR 0004). Existence, the kind of folder and the sync root rules are checked after this, on
/// the canonical path.
pub fn parse(text: &str) -> Result<PathBuf, LinkError> {
    if text.len() > MAX_LINK_LEN {
        return Err(LinkError::TooLong);
    }
    if !is_add_folder(text) {
        return Err(LinkError::Shape);
    }
    let rest = &text[PREFIX.len()..];
    // An empty path before the query, as a URL parser may write it.
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    let query = rest.strip_prefix('?').ok_or(LinkError::Shape)?;
    if query.contains(['#', '&']) {
        return Err(LinkError::Shape);
    }
    let value = query.strip_prefix(PARAMETER).ok_or(LinkError::Shape)?;
    if value.is_empty() {
        return Err(LinkError::Shape);
    }
    let bytes = percent_decode(value)?;
    if bytes.len() > MAX_PATH_BYTES {
        return Err(LinkError::TooLong);
    }
    let path = String::from_utf8(bytes).map_err(|_| LinkError::NotUtf8)?;
    if path.chars().any(|c| c.is_control() || invisible(c)) {
        return Err(LinkError::ControlCharacter);
    }
    if cfg!(windows) {
        check_windows(&path)?;
    } else {
        check_unix(&path)?;
    }
    Ok(PathBuf::from(path))
}

/// The bytes of a percent-encoded value. Only printable ASCII may stand as it is; `%` must start
/// a full escape. A plain `+` is refused, because form encoding reads it as a space and a path
/// must mean one thing only: a sender writes `%2B`.
fn percent_decode(value: &str) -> Result<Vec<u8>, LinkError> {
    let raw = value.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut at = 0;
    while let Some(&byte) = raw.get(at) {
        match byte {
            b'%' => {
                let high = raw.get(at + 1).and_then(|b| hex(*b));
                let low = raw.get(at + 2).and_then(|b| hex(*b));
                let (Some(high), Some(low)) = (high, low) else {
                    return Err(LinkError::Encoding);
                };
                out.push((high << 4) | low);
                at += 3;
            }
            b'+' => return Err(LinkError::Encoding),
            0x21..=0x7e => {
                out.push(byte);
                at += 1;
            }
            _ => return Err(LinkError::Encoding),
        }
    }
    Ok(out)
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Characters that change how a path looks without being seen, or look like a plain space
/// without being one: every format character (Unicode category Cf, among them the bidi controls,
/// the zero width characters, the soft hyphen, the byte order mark and the tag characters),
/// every space separator but the plain space (Zs: the no-break space, the en and em spaces, the
/// ideographic space ...), the line and paragraph separators, the variation selectors and the
/// Hangul fillers. The question shows the path, so it must read as what it is.
pub(crate) fn invisible(c: char) -> bool {
    matches!(c,
        // Cf
        '\u{00AD}'
        | '\u{0600}'..='\u{0605}'
        | '\u{061C}'
        | '\u{06DD}'
        | '\u{070F}'
        | '\u{0890}'..='\u{0891}'
        | '\u{08E2}'
        | '\u{180E}'
        | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{206F}'
        | '\u{FEFF}'
        | '\u{FFF9}'..='\u{FFFB}'
        | '\u{110BD}'
        | '\u{110CD}'
        | '\u{13430}'..='\u{1343F}'
        | '\u{1BCA0}'..='\u{1BCA3}'
        | '\u{1D173}'..='\u{1D17A}'
        | '\u{E0001}'
        | '\u{E0020}'..='\u{E007F}'
        // Zs without U+0020, Zl and Zp
        | '\u{00A0}'
        | '\u{1680}'
        | '\u{2000}'..='\u{200A}'
        | '\u{2028}'..='\u{2029}'
        | '\u{202F}'
        | '\u{205F}'
        | '\u{3000}'
        // Variation selectors, the combining grapheme joiner and the Hangul fillers
        | '\u{034F}'
        | '\u{FE00}'..='\u{FE0F}'
        | '\u{E0100}'..='\u{E01EF}'
        | '\u{115F}'..='\u{1160}'
        | '\u{3164}'
        | '\u{FFA0}')
}

/// A Windows path: a drive letter, a colon and a separator first (so no UNC share `\\server\`,
/// no device or verbatim path `\\.\`, `\\?\`, no path relative to a drive or to the current
/// drive), no colon after it (alternate data streams), none of the characters Windows forbids
/// in names, and no part that Windows would rewrite: `.` and `..`, an empty part, a part that
/// ends in a dot or a space (Windows drops those, so `.. ` would name the parent), and the
/// reserved device names.
fn check_windows(path: &str) -> Result<(), LinkError> {
    let bytes = path.as_bytes();
    let drive = bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(1) == Some(&b':')
        && matches!(bytes.get(2), Some(b'\\' | b'/'));
    if !drive {
        return Err(LinkError::NotAbsoluteLocal);
    }
    let rest = &path[3..];
    if rest.contains([':', '<', '>', '"', '|', '?', '*']) {
        return Err(LinkError::NotAbsoluteLocal);
    }
    for part in parts(rest, &['\\', '/'])? {
        if part.ends_with(['.', ' ']) || reserved_device(part) {
            return Err(LinkError::Relative);
        }
    }
    Ok(())
}

/// A Unix path: one leading `/` (two are implementation defined in POSIX), no `.`, `..` or
/// empty part.
fn check_unix(path: &str) -> Result<(), LinkError> {
    let rest = path.strip_prefix('/').ok_or(LinkError::NotAbsoluteLocal)?;
    if rest.starts_with('/') {
        return Err(LinkError::NotAbsoluteLocal);
    }
    parts(rest, &['/']).map(drop)
}

/// The names of a path after its root, one trailing separator allowed; `.`, `..` and an empty
/// name are refused. The root alone has no names.
fn parts<'a>(rest: &'a str, separators: &[char]) -> Result<Vec<&'a str>, LinkError> {
    if rest.is_empty() {
        return Ok(Vec::new());
    }
    let rest = rest.strip_suffix(separators).unwrap_or(rest);
    let names: Vec<&str> = rest.split(separators).collect();
    if names
        .iter()
        .any(|n| n.is_empty() || *n == "." || *n == "..")
    {
        return Err(LinkError::Relative);
    }
    Ok(names)
}

/// `CON`, `PRN`, `AUX`, `NUL`, `CONIN$`, `CONOUT$`, `COM0` to `COM9` and `LPT0` to `LPT9`
/// (with the superscript digits Windows also treats as devices), with or without an extension:
/// Windows opens the device for such a name in any folder.
pub(crate) fn reserved_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let mut chars = upper.chars();
    let head: String = chars.by_ref().take(3).collect();
    let tail: Vec<char> = chars.collect();
    (head == "COM" || head == "LPT")
        && tail.len() == 1
        && tail
            .first()
            .is_some_and(|c| c.is_ascii_digit() || matches!(*c, '¹' | '²' | '³'))
}

/// The form a canonical path is shown and stored in: without the Windows verbatim prefix of a
/// drive path (`\\?\C:\` becomes `C:\`), as the folder picker gives it. `None` for a network
/// path (`\\?\UNC\`, `\\server\`), which a link may not propose even through a link or junction
/// on a local drive, and for any other verbatim path whose rest is not a drive path `X:\` (a
/// volume GUID path `\\?\Volume{...}\` and the like).
pub fn local_form(canonical: &Path) -> Option<PathBuf> {
    let text = canonical.to_string_lossy();
    let plain = match text.strip_prefix(r"\\?\") {
        Some(rest) if drive_path(rest) => rest,
        Some(_) => return None,
        None => &text,
    };
    if plain.starts_with(r"\\") {
        return None;
    }
    Some(PathBuf::from(plain))
}

/// `X:\` and anything below it.
fn drive_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(1) == Some(&b':')
        && bytes.get(2) == Some(&b'\\')
}

/// Whether a proposed folder is one the link may not offer even though the picker takes it
/// (security review M1): a folder with a name starting with `.` anywhere in its canonical path
/// (`.ssh`, `.aws`, `.gnupg`, `~/.config`, `~/.local`), a direct child of the home folder
/// (`Documents`, `Desktop`, `Downloads`), and a folder that `marked` reports (Windows: hidden or
/// system), the folder itself or any folder above it below the home folder. The person can
/// still add such a folder in Hangar Drive itself.
pub fn guarded(canonical: &Path, home: Option<&Path>, marked: impl Fn(&Path) -> bool) -> bool {
    use hangar_drive_sync::roots::{key, within};
    let dotted = canonical.components().any(|c| match c {
        Component::Normal(name) => name.to_string_lossy().starts_with('.'),
        _ => false,
    });
    if dotted || marked(canonical) {
        return true;
    }
    let Some(home) = home.map(key) else {
        return false;
    };
    if canonical.parent().map(key).as_deref() == Some(home.as_str()) {
        return true;
    }
    canonical.ancestors().skip(1).any(|above| {
        let above_key = key(above);
        above_key != home && within(&above_key, &home) && marked(above)
    })
}

/// Whether Windows marks `path` hidden or as a system folder (`AppData`, folders a program hid).
#[cfg(windows)]
pub fn hidden_or_system(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, INVALID_FILE_ATTRIBUTES,
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call, which only reads
    // it and returns the attributes or INVALID_FILE_ATTRIBUTES.
    let attributes = unsafe { GetFileAttributesW(wide.as_ptr()) };
    // A folder whose attributes cannot be read counts as marked: the proposal fails closed.
    attributes == INVALID_FILE_ATTRIBUTES
        || attributes & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0
}

/// Elsewhere a hidden folder is one whose name starts with `.`, which [`guarded`] refuses anyway.
#[cfg(not(windows))]
pub fn hidden_or_system(_path: &Path) -> bool {
    false
}

/// What the window shows instead of a question (ADR 0004); a proposal that leads to a question
/// shows none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Notice {
    /// The device has no account yet: set it up first.
    NotSetUp,
    /// No folder exists at the path (any more), or the path names a file.
    Missing,
    /// The folder is synced already, or lies in the synced folder `folder`.
    AlreadySynced { folder: String },
    /// The folder may not be synced, for the same reasons as a picked one.
    Refused {
        reason: FolderRefusal,
        folder: Option<String>,
    },
    /// A hidden folder or a main folder of the home folder ([`guarded`]): the person may add it
    /// in the app, but no other program may propose it.
    Guarded,
    /// The person said yes, and adding the folder failed.
    Failed,
}

/// How one proposal ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The person said yes; the folder syncs.
    Added,
    /// The person said no (or the dialog could not be shown); nothing changed.
    Declined,
    /// A notice for the window; nothing was asked.
    Notice(Notice),
}

impl Outcome {
    /// Whether the gate counts this outcome as one that added nothing ([`PAUSES`]).
    pub fn cools_down(&self) -> bool {
        !matches!(self, Outcome::Added)
    }
}

/// The state of the one proposal slot. `misses` counts the proposals in a row that ended
/// without a folder added; an added folder resets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Slot {
    /// No proposal is open, and no pause runs.
    #[default]
    Idle,
    /// A proposal is being checked or asked about; every other one is dropped.
    Open { misses: usize },
    /// The last one ended without a folder added; others are dropped until `until`.
    CoolingDown { until: Instant, misses: usize },
    /// Too many proposals in a row added nothing; every further one is dropped until the app
    /// starts again.
    Shut,
}

/// At most one open proposal, and a growing pause after each one that ended without a folder
/// added ([`PAUSES`]).
#[derive(Debug, Default)]
pub struct Gate(Mutex<Slot>);

impl Gate {
    /// Opens the slot for a proposal at `now`; `false` drops the proposal.
    pub fn try_open(&self, now: Instant) -> bool {
        let mut slot = lock(&self.0);
        let misses = match *slot {
            Slot::Idle => 0,
            Slot::CoolingDown { until, misses } if now >= until => misses,
            Slot::Open { .. } | Slot::CoolingDown { .. } | Slot::Shut => return false,
        };
        *slot = Slot::Open { misses };
        true
    }

    /// Ends the open proposal at `now`: without a pause after an added folder (`missed` false),
    /// else with the next longer one, or shut after the last.
    pub fn close(&self, now: Instant, missed: bool) {
        let mut slot = lock(&self.0);
        let Slot::Open { misses } = *slot else {
            return;
        };
        *slot = if !missed {
            Slot::Idle
        } else {
            match PAUSES.get(misses) {
                Some(pause) => Slot::CoolingDown {
                    until: now + *pause,
                    misses: misses + 1,
                },
                None => Slot::Shut,
            }
        };
    }
}

/// Closes the gate when the proposal ends, also when its thread ends early; counted as a
/// proposal that added nothing unless [`Ticket::ended`] said otherwise.
pub struct Ticket<'a> {
    gate: &'a Gate,
    cool_down: bool,
}

impl<'a> Ticket<'a> {
    /// The ticket for a proposal the gate let in at `now`; `None` drops it.
    pub fn open(gate: &'a Gate, now: Instant) -> Option<Self> {
        gate.try_open(now).then_some(Self {
            gate,
            cool_down: true,
        })
    }

    /// Records how the proposal ended.
    pub fn ended(&mut self, outcome: &Outcome) {
        self.cool_down = outcome.cools_down();
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        self.gate.close(Instant::now(), self.cool_down);
    }
}

/// Whether the window listens for notices yet, and the notice held until it does.
#[derive(Debug)]
enum Delivery {
    /// The window has not asked for its first snapshot; the newest notice waits.
    Waiting(Option<Notice>),
    /// The window listens; notices go out at once.
    Listening,
}

/// Notices for the window. One that comes before the window listens (a start through the link)
/// waits, like a start link, until the window asked for its first snapshot.
#[derive(Debug)]
pub struct WindowNotices(Mutex<Delivery>);

impl Default for WindowNotices {
    fn default() -> Self {
        Self(Mutex::new(Delivery::Waiting(None)))
    }
}

impl WindowNotices {
    /// The notice to send now, or `None` when it waits for the window.
    pub fn deliver(&self, notice: Notice) -> Option<Notice> {
        let mut delivery = lock(&self.0);
        match &mut *delivery {
            Delivery::Listening => Some(notice),
            Delivery::Waiting(held) => {
                *held = Some(notice);
                None
            }
        }
    }

    /// The window listens from now on; the notice that waited for it, if any.
    pub fn window_listens(&self) -> Option<Notice> {
        let mut delivery = lock(&self.0);
        match std::mem::replace(&mut *delivery, Delivery::Listening) {
            Delivery::Waiting(held) => held,
            Delivery::Listening => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(path: &str) -> String {
        format!("hangar-drive://add-folder?path={path}")
    }

    #[test]
    fn add_folder_links_are_told_apart_from_the_others() {
        assert!(is_add_folder("hangar-drive://add-folder?path=x"));
        assert!(is_add_folder("HANGAR-DRIVE://Add-Folder?path=x"));
        assert!(is_add_folder("hangar-drive://add-folder/?path=x"));
        assert!(is_add_folder("hangar-drive://add-folder"));
        assert!(is_add_folder("hangar-drive://add-folder#x"));
        for other in [
            "hangar-drive://add-folders?path=x",
            "hangar-drive://pair#AQID",
            "hangar-drive://join#x",
            "https://drive.example/add-folder?path=x",
            "hangar-drive://add",
            "",
        ] {
            assert!(!is_add_folder(other), "{other:?}");
        }
    }

    #[test]
    fn a_well_formed_link_gives_its_path() {
        if cfg!(windows) {
            assert_eq!(
                parse(&link("C%3A%5CUsers%5Cmarker%5CMy%20Project")).unwrap(),
                PathBuf::from(r"C:\Users\marker\My Project")
            );
            // Raw printable characters are fine as they are, and so is a trailing separator.
            assert_eq!(
                parse(&link("D:/Work/marker/")).unwrap(),
                PathBuf::from("D:/Work/marker/")
            );
            assert_eq!(
                parse("hangar-drive://add-folder/?path=C%3A%5Cmarker").unwrap(),
                PathBuf::from(r"C:\marker")
            );
        } else {
            assert_eq!(
                parse(&link("%2Fhome%2Fmarker%2FMy%20Project")).unwrap(),
                PathBuf::from("/home/marker/My Project")
            );
            assert_eq!(
                parse(&link("/srv/marker/")).unwrap(),
                PathBuf::from("/srv/marker/")
            );
        }
        // Non-ASCII names arrive as UTF-8 escapes.
        let umlaut = if cfg!(windows) {
            "C%3A%5CProjekte%5CB%C3%BCro"
        } else {
            "%2FProjekte%2FB%C3%BCro"
        };
        assert!(parse(&link(umlaut))
            .unwrap()
            .to_string_lossy()
            .ends_with("Büro"));
    }

    #[test]
    fn the_shape_of_the_link_is_strict() {
        let ok = if cfg!(windows) {
            "C%3A%5Cmarker"
        } else {
            "%2Fmarker"
        };
        assert!(parse(&link(ok)).is_ok());
        for bad in [
            "hangar-drive://add-folder".to_owned(),
            "hangar-drive://add-folder?".to_owned(),
            "hangar-drive://add-folder?path=".to_owned(),
            "hangar-drive://add-folder?name=x".to_owned(),
            format!("hangar-drive://add-folder?path={ok}&path={ok}"),
            format!("hangar-drive://add-folder?path={ok}&mode=silent"),
            format!("hangar-drive://add-folder?mode=silent&path={ok}"),
            format!("hangar-drive://add-folder?path={ok}#fragment"),
            format!("hangar-drive://add-folder#path={ok}"),
            format!("hangar-drive://add-folder/x?path={ok}"),
            format!("hangar-drive://add-folder?PATH={ok}"),
            format!("hangar-drive://pair?path={ok}"),
        ] {
            assert_eq!(parse(&bad), Err(LinkError::Shape), "{bad:?}");
        }
    }

    #[test]
    fn length_encoding_and_characters_are_checked() {
        let long = "a".repeat(MAX_LINK_LEN);
        assert_eq!(parse(&link(&long)), Err(LinkError::TooLong));
        // Within the link limit, but more than the path limit once decoded.
        let many = "A".repeat(MAX_PATH_BYTES + 1);
        assert_eq!(parse(&link(&many)), Err(LinkError::TooLong));
        for bad in [
            "%", "%4", "%zz", "%G0", "a%2", "a+b", "a b", "a\tb", "a\u{e9}b",
        ] {
            assert_eq!(parse(&link(bad)), Err(LinkError::Encoding), "{bad:?}");
        }
        // Escapes that are not UTF-8: a lone continuation byte, a cut sequence, an overlong
        // form, an encoded surrogate.
        for bad in ["%80", "%C3", "%C0%AF", "%ED%A0%80"] {
            assert_eq!(parse(&link(bad)), Err(LinkError::NotUtf8), "{bad:?}");
        }
        // NUL, a line break, DEL, a C1 control, the bidi override, a zero width space, the
        // byte order mark, a line separator.
        for bad in [
            "%00",
            "%0A",
            "%0D",
            "%7F",
            "%C2%85",
            "%E2%80%AE",
            "%E2%80%8B",
            "%EF%BB%BF",
            "%E2%80%A8",
            "%E2%81%A6",
            // Security review I1: the soft hyphen, the Mongolian vowel separator, a variation
            // selector, a tag character, the Hangul filler, the no-break space, an en quad, a
            // hair space, the ideographic space, the narrow no-break space.
            "%C2%AD",
            "%E1%A0%8E",
            "%EF%B8%8F",
            "%F3%A0%80%A1",
            "%E3%85%A4",
            "%C2%A0",
            "%E2%80%80",
            "%E2%80%8A",
            "%E3%80%80",
            "%E2%80%AF",
        ] {
            let path = if cfg!(windows) {
                format!("C%3A%5Cmark{bad}er")
            } else {
                format!("%2Fmark{bad}er")
            };
            assert_eq!(
                parse(&link(&path)),
                Err(LinkError::ControlCharacter),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn windows_paths_must_be_plain_drive_paths() {
        for good in [
            r"C:\",
            r"C:\Users\marker",
            r"c:\Users\marker\",
            "D:/marker/sub",
            r"C:\a b\c-d_e.f\(g)",
            r"C:\Users\marker\.hidden",
            r"C:\a\...b",
            r"C:\a\com10",
            r"C:\a\console",
        ] {
            assert_eq!(check_windows(good), Ok(()), "{good:?}");
        }
        for bad in [
            r"\\server\share\marker",
            r"\\?\C:\marker",
            r"\\?\UNC\server\share",
            r"\\.\C:\marker",
            r"\\.\PhysicalDrive0",
            "//server/share",
            r"\marker",
            "marker",
            r"C:marker",
            "C:",
            r"1:\marker",
            r"C:\marker\file.txt:stream",
            r"C:\marker\D:\x",
            r"C:\mark?er",
            r"C:\mark*er",
            r"C:\mark<er",
            r"C:\mark|er",
            "/home/marker",
        ] {
            assert_eq!(
                check_windows(bad),
                Err(LinkError::NotAbsoluteLocal),
                "{bad:?}"
            );
        }
        for bad in [
            r"C:\a\..\b",
            r"C:\a\.\b",
            r"C:\a\..",
            r"C:\a\\b",
            r"C:\\a",
            r"C:\a\.. ",
            r"C:\a\b.",
            r"C:\a\b ",
            r"C:\a\...",
            r"C:\a\CON",
            r"C:\a\nul.txt",
            r"C:\a\Com1",
            r"C:\a\LPT9.log",
            r"C:\a\COM¹",
            r"C:\a\aux \b",
            r"C:\a\CONIN$",
            r"C:\a\conout$.txt",
        ] {
            assert_eq!(check_windows(bad), Err(LinkError::Relative), "{bad:?}");
        }
    }

    #[test]
    fn unix_paths_must_be_plain_absolute_paths() {
        for good in [
            "/",
            "/home/marker",
            "/home/marker/",
            "/srv/a b/.hidden",
            "/a/...b",
        ] {
            assert_eq!(check_unix(good), Ok(()), "{good:?}");
        }
        for bad in [
            "marker",
            "./marker",
            "~/marker",
            "//server/share",
            r"C:\marker",
            "",
        ] {
            assert_eq!(check_unix(bad), Err(LinkError::NotAbsoluteLocal), "{bad:?}");
        }
        for bad in ["/a/../b", "/a/./b", "/a/..", "/a//b", "/a/b//"] {
            assert_eq!(check_unix(bad), Err(LinkError::Relative), "{bad:?}");
        }
    }

    #[test]
    fn the_other_platforms_paths_are_refused() {
        let foreign = if cfg!(windows) {
            "%2Fhome%2Fmarker"
        } else {
            "C%3A%5Cmarker"
        };
        assert_eq!(parse(&link(foreign)), Err(LinkError::NotAbsoluteLocal));
        assert_eq!(
            parse(&link("%5C%5Cserver%5Cshare")),
            Err(LinkError::NotAbsoluteLocal)
        );
        assert_eq!(
            parse(&link("..%2Fmarker")),
            Err(LinkError::NotAbsoluteLocal)
        );
    }

    #[test]
    fn canonical_paths_lose_the_verbatim_prefix_and_network_paths_are_refused() {
        assert_eq!(
            local_form(std::path::Path::new(r"\\?\C:\Users\marker")),
            Some(PathBuf::from(r"C:\Users\marker"))
        );
        assert_eq!(
            local_form(std::path::Path::new("/home/marker")),
            Some(PathBuf::from("/home/marker"))
        );
        for network in [
            r"\\?\UNC\server\share\marker",
            r"\\server\share\marker",
            r"\\?\\\server\share",
            // Security review N4: a verbatim path whose rest is no drive path.
            r"\\?\Volume{0a1b2c3d-0000-0000-0000-000000000000}\marker",
            r"\\?\GLOBALROOT\Device\HarddiskVolume2\marker",
            r"\\?\C:marker",
            r"\\?\marker",
        ] {
            assert_eq!(local_form(std::path::Path::new(network)), None, "{network}");
        }
    }

    // Security review M1: hidden folders and the home folder's main folders are not offered.
    #[test]
    fn hidden_folders_and_main_folders_of_home_are_guarded() {
        let none = |_: &Path| false;
        let (home, other) = if cfg!(windows) {
            (r"C:\Users\marker", r"D:\Work")
        } else {
            ("/home/marker", "/srv/work")
        };
        let home = Path::new(home);
        let at = |rest: &str| home.join(rest);
        for refused in [
            at(".ssh"),
            at(".aws"),
            at(".gnupg"),
            at(".config"),
            at(".local/share/marker"),
            at("Projects/.secret/marker"),
            at("Documents"),
            at("Desktop"),
            at("Downloads"),
            Path::new(other).join(".hidden"),
        ] {
            assert!(guarded(&refused, Some(home), none), "{refused:?}");
        }
        for allowed in [
            at("Documents/Project"),
            at("Projects/marker"),
            Path::new(other).join("marker"),
            Path::new(other).to_path_buf(),
        ] {
            assert!(!guarded(&allowed, Some(home), none), "{allowed:?}");
        }
        // Without a home folder only the names count.
        assert!(!guarded(&at("Documents"), None, none));
        assert!(guarded(&at(".ssh"), None, none));

        // A marked folder (Windows: hidden or system) refuses itself and everything below it,
        // as long as it lies below the home folder; the home folder and what is above it do not
        // count (the drive root carries both attributes).
        let app_data = at("AppData");
        let marked_app_data = |p: &Path| p == app_data;
        assert!(guarded(
            &at("AppData/Local/marker"),
            Some(home),
            marked_app_data
        ));
        let marked_home_and_above = |p: &Path| home.starts_with(p);
        assert!(!guarded(
            &at("Projects/marker"),
            Some(home),
            marked_home_and_above
        ));
        let marked_outside = |p: &Path| p == Path::new(other);
        assert!(!guarded(
            &Path::new(other).join("marker"),
            Some(home),
            marked_outside
        ));
        let marked_self = |p: &Path| p.ends_with("marker");
        assert!(guarded(
            &Path::new(other).join("marker"),
            Some(home),
            marked_self
        ));
    }

    #[cfg(windows)]
    #[test]
    fn windows_reports_a_hidden_folder() {
        use std::os::windows::ffi::OsStrExt as _;
        use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join("handover-hidden");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("plain")).unwrap();
        std::fs::create_dir_all(dir.join("hidden")).unwrap();
        let wide: Vec<u16> = dir
            .join("hidden")
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        // SAFETY: `wide` is a NUL-terminated path that outlives the call.
        assert_ne!(
            unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_HIDDEN) },
            0
        );
        assert!(!hidden_or_system(&dir.join("plain")));
        assert!(hidden_or_system(&dir.join("hidden")));
        assert!(
            hidden_or_system(&dir.join("missing")),
            "unreadable counts as marked"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // One open proposal at a time; after each one that added nothing, a longer pause, and after
    // the fourth none until the app starts again; an added folder starts the count again.
    #[test]
    fn one_proposal_is_open_at_a_time_with_growing_pauses() {
        let gate = Gate::default();
        let start = Instant::now();
        assert!(gate.try_open(start));
        assert!(!gate.try_open(start), "a second one is dropped");
        assert!(!gate.try_open(start + PAUSES[2] * 10), "still open");
        gate.close(start, false);
        assert!(gate.try_open(start), "a yes leaves no pause");

        let mut now = start;
        for pause in PAUSES {
            gate.close(now, true);
            assert!(!gate.try_open(now + pause / 2), "paused for {pause:?}");
            assert!(!gate.try_open(now + pause - Duration::from_millis(1)));
            now += pause;
            assert!(gate.try_open(now), "free after {pause:?}");
        }
        gate.close(now, true);
        for later in [
            Duration::from_secs(60 * 60),
            Duration::from_secs(30 * 24 * 60 * 60),
        ] {
            assert!(!gate.try_open(now + later), "shut until a new start");
        }

        // An added folder resets the count: the next miss pauses for the first pause only.
        let gate = Gate::default();
        assert!(gate.try_open(start));
        gate.close(start, true);
        assert!(gate.try_open(start + PAUSES[0]));
        gate.close(start + PAUSES[0], false);
        assert!(gate.try_open(start + PAUSES[0]));
        gate.close(start + PAUSES[0], true);
        assert!(
            gate.try_open(start + PAUSES[0] * 2),
            "back to the first pause"
        );
    }

    #[test]
    fn a_ticket_closes_the_gate_with_the_pause_unless_a_folder_was_added() {
        let gate = Gate::default();
        let now = Instant::now();
        {
            let _first = Ticket::open(&gate, now).unwrap();
            assert!(Ticket::open(&gate, now).is_none());
        }
        // Dropped without an outcome (an early end): paused.
        assert!(Ticket::open(&gate, Instant::now()).is_none());

        let gate = Gate::default();
        {
            let mut ticket = Ticket::open(&gate, now).unwrap();
            ticket.ended(&Outcome::Added);
        }
        assert!(Ticket::open(&gate, Instant::now()).is_some());

        for outcome in [
            Outcome::Declined,
            Outcome::Notice(Notice::NotSetUp),
            Outcome::Notice(Notice::Failed),
        ] {
            let gate = Gate::default();
            {
                let mut ticket = Ticket::open(&gate, now).unwrap();
                ticket.ended(&outcome);
            }
            assert!(Ticket::open(&gate, Instant::now()).is_none(), "{outcome:?}");
        }
    }

    #[test]
    fn a_notice_waits_until_the_window_listens() {
        let notices = WindowNotices::default();
        assert_eq!(notices.deliver(Notice::Failed), None);
        assert_eq!(notices.deliver(Notice::NotSetUp), None, "the newest waits");
        assert_eq!(notices.window_listens(), Some(Notice::NotSetUp));
        assert_eq!(notices.window_listens(), None);
        assert_eq!(notices.deliver(Notice::NotSetUp), Some(Notice::NotSetUp));
    }

    #[test]
    fn notices_have_the_window_shape() {
        use serde_json::json;
        assert_eq!(
            serde_json::to_value(Notice::NotSetUp).unwrap(),
            json!({ "kind": "notSetUp" })
        );
        assert_eq!(
            serde_json::to_value(Notice::Guarded).unwrap(),
            json!({ "kind": "guarded" })
        );
        assert_eq!(
            serde_json::to_value(Notice::Missing).unwrap(),
            json!({ "kind": "missing" })
        );
        assert_eq!(
            serde_json::to_value(Notice::AlreadySynced {
                folder: "Docs".into()
            })
            .unwrap(),
            json!({ "kind": "alreadySynced", "folder": "Docs" })
        );
        assert_eq!(
            serde_json::to_value(Notice::Refused {
                reason: FolderRefusal::NoAccess,
                folder: None
            })
            .unwrap(),
            json!({ "kind": "refused", "reason": "noAccess", "folder": null })
        );
        assert_eq!(
            serde_json::to_value(Notice::Failed).unwrap(),
            json!({ "kind": "failed" })
        );
    }
}
