//! `hangar-drive://add-folder?path=<percent-encoded absolute path>` (ADR 0004): another program
//! of this user, Hangar first of all, proposes a folder to sync. Any web page can fire such a
//! link, so it is only ever a proposal: this module reads it strictly ([`parse`]), lets at most
//! one proposal be open at a time with a short pause after a refusal ([`Gate`]), and holds the
//! window's notice until the window listens ([`WindowNotices`]). The path never travels through
//! the window; the backend checks the folder like a picked one and asks natively
//! (`commands::hand_over_folder`, `confirm::hand_over_folder`).

use std::path::PathBuf;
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
/// How long further proposals are dropped after one ended without a folder added (a "no", a
/// notice, a dialog that could not be shown): a page that fires the link in a loop gets one
/// question, not a storm of them.
pub const COOLDOWN: Duration = Duration::from_secs(30);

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

/// Characters that change how a path looks without being visible: the bidi controls, the zero
/// width characters, the byte order mark and the line and paragraph separators. The question
/// shows the path, so it must read as what it is.
fn invisible(c: char) -> bool {
    matches!(c,
        '\u{061C}'
        | '\u{200B}'..='\u{200F}'
        | '\u{2028}'..='\u{202E}'
        | '\u{2060}'..='\u{2069}'
        | '\u{FEFF}')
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

/// `CON`, `PRN`, `AUX`, `NUL`, `COM0` to `COM9` and `LPT0` to `LPT9` (with the superscript
/// digits Windows also treats as devices), with or without an extension: Windows opens the
/// device for such a name in any folder.
fn reserved_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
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
/// on a local drive.
pub fn local_form(canonical: &std::path::Path) -> Option<PathBuf> {
    let text = canonical.to_string_lossy();
    let plain = match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.starts_with(r"UNC\") => return None,
        Some(rest) => rest,
        None => &text,
    };
    if plain.starts_with(r"\\") {
        return None;
    }
    Some(PathBuf::from(plain))
}

/// What the window shows instead of a question (ADR 0004); a proposal that leads to a question
/// shows none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Notice {
    /// The device has no account yet: set it up first.
    NotSetUp,
    /// The folder is synced already, or lies in the synced folder `folder`.
    AlreadySynced { folder: String },
    /// The folder may not be synced, for the same reasons as a picked one.
    Refused {
        reason: FolderRefusal,
        folder: Option<String>,
    },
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
    /// Whether the gate pauses after this outcome ([`COOLDOWN`]).
    pub fn cools_down(&self) -> bool {
        !matches!(self, Outcome::Added)
    }
}

/// The state of the one proposal slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Slot {
    /// No proposal is open.
    #[default]
    Idle,
    /// A proposal is being checked or asked about; every other one is dropped.
    Open,
    /// The last one ended without a folder added; others are dropped until `until`.
    CoolingDown { until: Instant },
}

/// At most one open proposal, and a pause after one that ended without a folder added.
#[derive(Debug, Default)]
pub struct Gate(Mutex<Slot>);

impl Gate {
    /// Opens the slot for a proposal at `now`; `false` drops the proposal.
    pub fn try_open(&self, now: Instant) -> bool {
        let mut slot = lock(&self.0);
        let free = match *slot {
            Slot::Idle => true,
            Slot::Open => false,
            Slot::CoolingDown { until } => now >= until,
        };
        if free {
            *slot = Slot::Open;
        }
        free
    }

    /// Ends the open proposal at `now`, with the pause when `cool_down`.
    pub fn close(&self, now: Instant, cool_down: bool) {
        let mut slot = lock(&self.0);
        *slot = if cool_down {
            Slot::CoolingDown {
                until: now + COOLDOWN,
            }
        } else {
            Slot::Idle
        };
    }
}

/// Closes the gate when the proposal ends, also when its thread ends early; with the pause
/// unless [`Ticket::added`] said otherwise.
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
        ] {
            assert_eq!(local_form(std::path::Path::new(network)), None, "{network}");
        }
    }

    // One open proposal at a time; after one that added nothing, a pause.
    #[test]
    fn one_proposal_is_open_at_a_time() {
        let gate = Gate::default();
        let start = Instant::now();
        assert!(gate.try_open(start));
        assert!(!gate.try_open(start), "a second one is dropped");
        assert!(!gate.try_open(start + COOLDOWN * 10), "still open");
        gate.close(start, false);
        assert!(gate.try_open(start), "a yes leaves no pause");
        gate.close(start, true);
        assert!(!gate.try_open(start + COOLDOWN / 2), "paused after a no");
        assert!(gate.try_open(start + COOLDOWN));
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
