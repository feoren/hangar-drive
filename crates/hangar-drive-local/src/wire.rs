//! What goes over the wire (ADR 0003, sections 2, 3 and 8): the path rule, the error codes, the
//! request bodies (parsed strictly) and the answer bodies (built from the engine's states).
//!
//! Requests: the version is checked before the shape, so a newer message gets
//! `unsupported-version` rather than `bad-request`; an unknown field is `bad-request`; a field
//! that breaks its rule (a path, a hash, a profile, a cursor, a wait) is `invalid`.

use std::borrow::Borrow;
use std::fmt;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize, Serializer};

use crate::http::Status;
use crate::state::{ItemState, OutsideState, StatusView};

/// The message version of every request and answer.
pub const MESSAGE_VERSION: u64 = 1;
/// The longest path, in UTF-8 bytes.
pub const MAX_PATH_BYTES: usize = 1024;
/// The most components of a path.
pub const MAX_COMPONENTS: usize = 16;
/// The most items of one `items/status` request.
pub const MAX_ITEMS: usize = 256;
/// The most other members of a conflict group named in `conflictWith`.
pub const MAX_CONFLICT_WITH: usize = 16;
/// The longest cursor, in ASCII characters.
pub const MAX_CURSOR: usize = 64;
/// The longest wait of an `events` long poll, in milliseconds.
pub const MAX_WAIT_MS: u64 = 25_000;

/// Why a text is not a path of the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    /// The empty path.
    #[error("the path is empty")]
    Empty,
    /// More than [`MAX_PATH_BYTES`] bytes.
    #[error("the path is longer than {MAX_PATH_BYTES} bytes")]
    TooLong,
    /// More than [`MAX_COMPONENTS`] components.
    #[error("the path has more than {MAX_COMPONENTS} components")]
    TooManyComponents,
    /// A leading `/` (a rooted path, or `//server/share`).
    #[error("the path starts with a separator")]
    Rooted,
    /// A `\` (every Windows spelling: `C:\`, `\\server\share`, `\\?\`).
    #[error("the path holds a backslash")]
    Backslash,
    /// NUL or another control character (C0, DEL, C1).
    #[error("the path holds a control character")]
    Control,
    /// An empty component (`a//b`, a trailing `/`).
    #[error("the path has an empty component")]
    EmptyComponent,
    /// A `.` or `..` component.
    #[error("the path has a dot component")]
    DotComponent,
    /// A drive letter at the start (`C:`, `C:name`).
    #[error("the path starts with a drive prefix")]
    DrivePrefix,
}

/// A path relative to the notes folder that follows the contract's rule (ADR 0003, section 3):
/// `/` as separator, UTF-8, at most [`MAX_PATH_BYTES`] bytes and [`MAX_COMPONENTS`] components;
/// no empty component, no `.` or `..`, no `\`, no NUL or other control character, no leading `/`,
/// no drive or UNC prefix. The rule is the one Hangar Note's client applies to every path of an
/// answer (`drive/paths.rs` in that repository), so a valid `RelPath` is never dropped there.
///
/// It says nothing about whether the path exists or is part of the profile; matching it against
/// the folder (exact bytes, else the NFC comparison of ADR 0001) is the engine's work.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelPath(String);

impl RelPath {
    /// The path, if `text` follows the rule.
    pub fn new(text: impl Into<String>) -> Result<Self, PathError> {
        let text = text.into();
        check_path(&text)?;
        Ok(Self(text))
    }

    /// The path as sent and answered.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Its components, first to last; none is empty, `.` or `..`.
    pub fn components(&self) -> impl Iterator<Item = &str> {
        self.0.split('/')
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for RelPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for RelPath {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl TryFrom<&str> for RelPath {
    type Error = PathError;
    fn try_from(text: &str) -> Result<Self, PathError> {
        Self::new(text)
    }
}

impl Serialize for RelPath {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

/// The path rule.
pub fn check_path(path: &str) -> Result<(), PathError> {
    if path.is_empty() {
        return Err(PathError::Empty);
    }
    if path.len() > MAX_PATH_BYTES {
        return Err(PathError::TooLong);
    }
    if path.starts_with('/') {
        return Err(PathError::Rooted);
    }
    if path.contains('\\') {
        return Err(PathError::Backslash);
    }
    if path.chars().any(char::is_control) {
        return Err(PathError::Control);
    }
    for (index, part) in path.split('/').enumerate() {
        if index >= MAX_COMPONENTS {
            return Err(PathError::TooManyComponents);
        }
        if part.is_empty() {
            return Err(PathError::EmptyComponent);
        }
        if part == "." || part == ".." {
            return Err(PathError::DotComponent);
        }
        if index == 0 && has_drive_prefix(part) {
            return Err(PathError::DrivePrefix);
        }
    }
    Ok(())
}

/// `C:` or `C:name`: a drive letter, which would make the path absolute or drive relative on
/// Windows.
fn has_drive_prefix(part: &str) -> bool {
    let bytes = part.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Whether `text` has the form of a cursor: 1 to [`MAX_CURSOR`] visible ASCII characters (the
/// form Hangar Note's client keeps, `is_cursor` in its `drive/client.rs`).
pub fn is_cursor(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_CURSOR && text.bytes().all(|b| (0x21..0x7f).contains(&b))
}

/// The error codes of the contract (ADR 0003, section 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    /// Malformed nonce or JSON, an unknown field, an unusual request head.
    BadRequest,
    /// `version` is not 1.
    UnsupportedVersion,
    /// A field breaks its rule.
    Invalid,
    /// Token missing or wrong.
    Unauthorized,
    /// `Origin`, `Sec-Fetch-*`, a foreign `Host`.
    Forbidden,
    /// No such route.
    UnknownRoute,
    /// Not `POST`.
    MethodNotAllowed,
    /// No `Content-Length`.
    LengthRequired,
    /// A body beyond the route's limit.
    TooLarge,
    /// A request head beyond its limit.
    HeadersTooLarge,
    /// Not `application/json`.
    UnsupportedMediaType,
    /// `items/status` while the notes are not active on this device.
    NotActive,
    /// No slot.
    Busy,
    /// Anything else; never with an OS text or a path.
    Internal,
}

impl ErrorCode {
    /// The code on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BadRequest => "bad-request",
            Self::UnsupportedVersion => "unsupported-version",
            Self::Invalid => "invalid",
            Self::Unauthorized => "unauthorized",
            Self::Forbidden => "forbidden",
            Self::UnknownRoute => "unknown-route",
            Self::MethodNotAllowed => "method-not-allowed",
            Self::LengthRequired => "length-required",
            Self::TooLarge => "too-large",
            Self::HeadersTooLarge => "headers-too-large",
            Self::UnsupportedMediaType => "unsupported-media-type",
            Self::NotActive => "not-active",
            Self::Busy => "busy",
            Self::Internal => "internal",
        }
    }

    pub(crate) fn status(self) -> Status {
        match self {
            Self::BadRequest | Self::UnsupportedVersion | Self::Invalid => Status::BadRequest,
            Self::Unauthorized => Status::Unauthorized,
            Self::Forbidden => Status::Forbidden,
            Self::UnknownRoute => Status::NotFound,
            Self::MethodNotAllowed => Status::MethodNotAllowed,
            Self::LengthRequired => Status::LengthRequired,
            Self::TooLarge => Status::PayloadTooLarge,
            Self::HeadersTooLarge => Status::HeadersTooLarge,
            Self::UnsupportedMediaType => Status::UnsupportedMediaType,
            Self::NotActive => Status::Conflict,
            Self::Busy => Status::Unavailable,
            Self::Internal => Status::Internal,
        }
    }
}

/// `{"version":1,"error":"<code>"}`.
pub(crate) fn error_body(code: ErrorCode) -> (Status, Vec<u8>) {
    (
        code.status(),
        format!(
            r#"{{"version":{MESSAGE_VERSION},"error":"{}"}}"#,
            code.as_str()
        )
        .into_bytes(),
    )
}

/// The hello's body: exactly `{"version":1}`, the body of the pinned proof vector.
pub(crate) const HELLO_BODY: &[u8] = br#"{"version":1}"#;

// ---- Requests ---------------------------------------------------------------------------------

/// Parses a request body: JSON first, then the version, then the shape.
pub(crate) fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, ErrorCode> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| ErrorCode::BadRequest)?;
    match value.get("version").and_then(serde_json::Value::as_u64) {
        Some(MESSAGE_VERSION) => {}
        Some(_) => return Err(ErrorCode::UnsupportedVersion),
        None if value.get("version").is_some() => return Err(ErrorCode::UnsupportedVersion),
        None => return Err(ErrorCode::BadRequest),
    }
    serde_json::from_value(value).map_err(|_| ErrorCode::BadRequest)
}

/// `/v1/status`: `{"version":1}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StatusIn {
    #[allow(dead_code)]
    pub version: u64,
}

/// `/v1/folders/request`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FolderRequestIn {
    #[allow(dead_code)]
    pub version: u64,
    pub profile: String,
}

/// `/v1/items/status`.
// No `Debug`: the items carry the notes' hashes.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ItemsIn {
    #[allow(dead_code)]
    pub version: u64,
    pub items: Vec<ItemIn>,
}

/// One item of `/v1/items/status`.
// No `Debug`: it carries a note's hash.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ItemIn {
    pub path: String,
    pub sha256: String,
}

/// `/v1/events`. A missing `cursor` counts as `null`; `waitMs` is required.
// No `Debug`: the cursor stays out of every print.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct EventsIn {
    #[allow(dead_code)]
    pub version: u64,
    #[serde(default)]
    pub cursor: Option<String>,
    pub wait_ms: u64,
}

// ---- Answers ----------------------------------------------------------------------------------

/// `/v1/status`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StatusOut<'a> {
    version: u64,
    app_version: &'a str,
    account: &'static str,
    connection: &'static str,
    paused: bool,
    notes: NotesOut<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NotesOut<'a> {
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    folder_name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_sync_ms: Option<u64>,
}

impl<'a> NotesOut<'a> {
    fn of(state: &'a OutsideState) -> Self {
        let (folder_name, last_sync_ms) = match state {
            OutsideState::Active {
                folder_name,
                last_sync_ms,
            } => (Some(folder_name.as_str()), *last_sync_ms),
            _ => (None, None),
        };
        Self {
            state: state.as_str(),
            reason: state.reason().map(|reason| reason.as_str()),
            folder_name,
            last_sync_ms,
        }
    }
}

/// The body of `/v1/status`.
pub(crate) fn status_body(view: &StatusView, app_version: &str) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&StatusOut {
        version: MESSAGE_VERSION,
        app_version,
        account: view.account.as_str(),
        connection: view.connection.as_str(),
        paused: view.paused,
        notes: NotesOut::of(&view.notes),
    })
}

/// `/v1/folders/request`: the outside state right after the request, with its reason. The folder
/// name and the last sync are `status`'s business.
#[derive(Serialize)]
struct RequestOut {
    version: u64,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

/// The body of `/v1/folders/request`.
pub(crate) fn request_body(state: &OutsideState) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&RequestOut {
        version: MESSAGE_VERSION,
        state: state.as_str(),
        reason: state.reason().map(|reason| reason.as_str()),
    })
}

#[derive(Serialize)]
struct ItemsOut<'a> {
    version: u64,
    items: Vec<ItemOut<'a>>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ItemOut<'a> {
    path: &'a str,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    direction: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    conflict_with: Option<&'a [crate::wire::RelPath]>,
}

/// The most bytes an `items/status` answer may take before the transport adds nothing more: the
/// contract's 4 MiB (L4) with room for rounding in the estimate below.
pub(crate) const MAX_ITEMS_ANSWER_BYTES: usize = 4 * 1024 * 1024 - 64 * 1024;

/// The longest path of a profile `hangar-note-1` entry: a scope key (32 hex digits), `/.trash/`
/// and a note name of at most [`hangar_drive_protocol::profile::MAX_NOTE_NAME_BYTES`]. Such names
/// hold none of the characters JSON escapes, so this is also their length on the wire.
pub const MAX_PROFILE_PATH_BYTES: usize =
    32 + "/.trash/".len() + hangar_drive_protocol::profile::MAX_NOTE_NAME_BYTES;

/// The length of `text` as a JSON string, quotes included.
fn json_len(text: &str) -> usize {
    serde_json::to_string(text).map_or(usize::MAX / 4, |s| s.len())
}

/// The body of `/v1/items/status`: per requested path, in request order, its state. The path is
/// the one the caller sent, so its client finds its own spelling. Never a hash (L3).
///
/// The answer stays below [`MAX_ITEMS_ANSWER_BYTES`] whatever the paths: everything but
/// `conflictWith` is bounded by the request (256 paths of at most 1024 bytes, about 0.6 MiB even
/// escaped), and what is left is shared evenly among the entries in conflict. Each keeps the
/// members of its group, at most [`MAX_CONFLICT_WITH`], while they fit its share; the rest is cut,
/// as `conflictWith` names only some members anyway. With paths of profile `hangar-note-1` (at
/// most [`MAX_PROFILE_PATH_BYTES`]) nothing is ever cut: 256 entries with 16 members each take
/// about 1.8 MiB.
pub(crate) fn items_body(paths: &[&str], states: &[ItemState]) -> serde_json::Result<Vec<u8>> {
    let mut items: Vec<ItemOut<'_>> = paths
        .iter()
        .zip(states)
        .map(|(path, state)| ItemOut {
            path,
            state: state.as_str(),
            direction: state.direction().map(|direction| direction.as_str()),
            reason: state.reason(),
            conflict_with: state.conflict_with().map(|_| &[][..]),
        })
        .collect();
    let base = serde_json::to_vec(&ItemsOut {
        version: MESSAGE_VERSION,
        items: items.clone(),
    })?
    .len();
    let in_conflict = states
        .iter()
        .filter(|s| s.conflict_with().is_some())
        .count();
    if let Some(share) = MAX_ITEMS_ANSWER_BYTES
        .saturating_sub(base)
        .checked_div(in_conflict)
    {
        for (item, state) in items.iter_mut().zip(states) {
            let Some(with) = state.conflict_with() else {
                continue;
            };
            let mut used = 0usize;
            let mut kept = 0usize;
            for member in with.iter().take(MAX_CONFLICT_WITH) {
                // The member and the comma before it.
                let cost = json_len(member.as_str()).saturating_add(1);
                if used.saturating_add(cost) > share {
                    break;
                }
                used += cost;
                kept += 1;
            }
            item.conflict_with = Some(&with[..kept]);
        }
    }
    serde_json::to_vec(&ItemsOut {
        version: MESSAGE_VERSION,
        items,
    })
}

/// One event of an `events` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Event {
    /// Something in `/v1/status` changed.
    Status,
    /// These paths may have changed.
    Items {
        /// The paths, each once.
        paths: Vec<RelPath>,
    },
    /// The cursor is unknown or too old, or too many paths changed: ask for everything.
    Reset,
}

#[derive(Serialize)]
struct EventsOut<'a> {
    version: u64,
    cursor: &'a str,
    events: &'a [Event],
}

/// The body of `/v1/events`.
pub(crate) fn events_body(cursor: &str, events: &[Event]) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&EventsOut {
        version: MESSAGE_VERSION,
        cursor,
        events,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cases of Hangar Note's `drive/paths.rs` tests, so both sides apply one rule.
    #[test]
    fn ordinary_note_paths_pass() {
        for path in [
            "general/Shopping.md",
            "3f2a9c0e5b7d41e8a6c4f0b2d9e1a7c3/Plan.md",
            "general/.trash/trash.json",
            "general/Café notes.md",
            "a",
            "general/a:b.md",
        ] {
            assert_eq!(check_path(path), Ok(()), "{path}");
        }
    }

    #[test]
    fn the_byte_and_component_limits_are_exact() {
        let at_limit = format!("general/{}", "a".repeat(MAX_PATH_BYTES - "general/".len()));
        assert_eq!(at_limit.len(), MAX_PATH_BYTES);
        assert_eq!(check_path(&at_limit), Ok(()));
        assert_eq!(check_path(&format!("{at_limit}a")), Err(PathError::TooLong));
        // Counted in bytes, not characters: 'ü' is two bytes in UTF-8.
        let wide = format!("general/{}", "ü".repeat((MAX_PATH_BYTES - 8) / 2 + 1));
        assert!(wide.chars().count() <= MAX_PATH_BYTES);
        assert_eq!(check_path(&wide), Err(PathError::TooLong));
        assert_eq!(check_path(&vec!["a"; MAX_COMPONENTS].join("/")), Ok(()));
        assert_eq!(
            check_path(&vec!["a"; MAX_COMPONENTS + 1].join("/")),
            Err(PathError::TooManyComponents)
        );
    }

    #[test]
    fn dots_separators_prefixes_and_control_characters_fail() {
        for (path, error) in [
            ("", PathError::Empty),
            ("..", PathError::DotComponent),
            (".", PathError::DotComponent),
            ("general/../x.md", PathError::DotComponent),
            ("general/./x.md", PathError::DotComponent),
            ("general/..", PathError::DotComponent),
            ("general//x.md", PathError::EmptyComponent),
            ("general/x.md/", PathError::EmptyComponent),
            ("/general/x.md", PathError::Rooted),
            ("//server/share/x.md", PathError::Rooted),
            ("general\\x.md", PathError::Backslash),
            ("\\\\server\\share\\x.md", PathError::Backslash),
            ("\\\\?\\C:\\x.md", PathError::Backslash),
            ("C:/x.md", PathError::DrivePrefix),
            ("C:x.md", PathError::DrivePrefix),
            ("c:", PathError::DrivePrefix),
            ("general/a\0.md", PathError::Control),
            ("general/a\n.md", PathError::Control),
            ("general/a\r.md", PathError::Control),
            ("general/a\t.md", PathError::Control),
            ("general/a\u{7f}.md", PathError::Control),
            ("general/a\u{85}.md", PathError::Control),
            ("general/a\u{1b}[31m.md", PathError::Control),
        ] {
            assert_eq!(check_path(path), Err(error), "{path:?}");
            assert_eq!(RelPath::new(path), Err(error), "{path:?}");
        }
    }

    #[test]
    fn cursors_have_one_form() {
        assert!(is_cursor("c-0123456789abcdef-42"));
        assert!(is_cursor(&"a".repeat(MAX_CURSOR)));
        assert!(!is_cursor(&"a".repeat(MAX_CURSOR + 1)));
        assert!(!is_cursor(""));
        assert!(!is_cursor("a b"));
        assert!(!is_cursor("ä"));
        assert!(!is_cursor("a\u{7f}"));
    }

    #[test]
    fn the_version_is_checked_before_the_shape() {
        assert!(parse::<StatusIn>(br#"{"version":1}"#).is_ok());
        for (body, code) in [
            (&br#"{"version":2}"#[..], ErrorCode::UnsupportedVersion),
            (
                br#"{"version":2,"later":true}"#,
                ErrorCode::UnsupportedVersion,
            ),
            (br#"{"version":"1"}"#, ErrorCode::UnsupportedVersion),
            (br#"{"version":1.5}"#, ErrorCode::UnsupportedVersion),
            (br#"{"version":-1}"#, ErrorCode::UnsupportedVersion),
            (br#"{}"#, ErrorCode::BadRequest),
            (br#"{"version":1,"later":true}"#, ErrorCode::BadRequest),
            (b"not json", ErrorCode::BadRequest),
            (b"", ErrorCode::BadRequest),
            (b"[1]", ErrorCode::BadRequest),
        ] {
            assert_eq!(
                parse::<StatusIn>(body).unwrap_err(),
                code,
                "{}",
                String::from_utf8_lossy(body)
            );
        }
    }

    /// Security review N1: 256 entries, each with 16 conflict members, all paths at the rule's
    /// 1024 bytes (also made of characters JSON escapes) stay a valid answer below 4 MiB.
    #[test]
    fn an_items_answer_of_maximal_paths_stays_below_4_mib() {
        use crate::state::ItemState;
        for fill in ['a', '"'] {
            let long = |i: usize| {
                let head = format!("general/{i:04}-");
                let tail: String = std::iter::repeat_n(fill, MAX_PATH_BYTES - head.len()).collect();
                RelPath::new(format!("{head}{tail}")).unwrap()
            };
            let asked: Vec<RelPath> = (0..MAX_ITEMS).map(long).collect();
            let members: Vec<RelPath> = (1000..1000 + MAX_CONFLICT_WITH).map(long).collect();
            assert_eq!(asked[0].as_str().len(), MAX_PATH_BYTES);
            let states = vec![
                ItemState::Conflict {
                    with: members.clone()
                };
                MAX_ITEMS
            ];
            let paths: Vec<&str> = asked.iter().map(RelPath::as_str).collect();
            let body = items_body(&paths, &states).unwrap();
            assert!(
                body.len() <= MAX_ITEMS_ANSWER_BYTES,
                "{} {}",
                fill,
                body.len()
            );
            assert!(body.len() < 4 * 1024 * 1024);
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let items = value["items"].as_array().unwrap();
            assert_eq!(items.len(), MAX_ITEMS);
            for (item, path) in items.iter().zip(&asked) {
                assert_eq!(item["path"], path.as_str());
                assert_eq!(item["state"], "conflict");
                let with = item["conflictWith"].as_array().unwrap();
                assert!(
                    !with.is_empty() && with.len() < MAX_CONFLICT_WITH,
                    "{}",
                    with.len()
                );
                for (got, want) in with.iter().zip(&members) {
                    assert_eq!(got, want.as_str());
                }
            }
        }
    }

    /// With the profile's own paths nothing is cut: the longest is 295 bytes.
    #[test]
    fn profile_paths_keep_every_conflict_member() {
        use crate::state::ItemState;
        assert_eq!(MAX_PROFILE_PATH_BYTES, 295);
        let long = |i: usize| {
            let head = format!("{}/.trash/{i:04}", "3f2a9c0e5b7d41e8a6c4f0b2d9e1a7c3");
            let name = "n".repeat(MAX_PROFILE_PATH_BYTES - head.len() - 3);
            RelPath::new(format!("{head}{name}.md")).unwrap()
        };
        let asked: Vec<RelPath> = (0..MAX_ITEMS).map(long).collect();
        assert_eq!(asked[0].as_str().len(), MAX_PROFILE_PATH_BYTES);
        let members: Vec<RelPath> = (1000..1000 + MAX_CONFLICT_WITH + 4).map(long).collect();
        let states = vec![
            ItemState::Conflict {
                with: members.clone()
            };
            MAX_ITEMS
        ];
        let paths: Vec<&str> = asked.iter().map(RelPath::as_str).collect();
        let body = items_body(&paths, &states).unwrap();
        assert!(body.len() < 2 * 1024 * 1024, "{}", body.len());
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        for item in value["items"].as_array().unwrap() {
            assert_eq!(
                item["conflictWith"].as_array().unwrap().len(),
                MAX_CONFLICT_WITH
            );
        }
    }

    #[test]
    fn error_bodies_have_the_documented_form() {
        let (status, body) = error_body(ErrorCode::NotActive);
        assert_eq!(status.code(), 409);
        assert_eq!(body, br#"{"version":1,"error":"not-active"}"#);
        for (code, status) in [
            (ErrorCode::BadRequest, 400),
            (ErrorCode::UnsupportedVersion, 400),
            (ErrorCode::Invalid, 400),
            (ErrorCode::Unauthorized, 401),
            (ErrorCode::Forbidden, 403),
            (ErrorCode::UnknownRoute, 404),
            (ErrorCode::MethodNotAllowed, 405),
            (ErrorCode::LengthRequired, 411),
            (ErrorCode::TooLarge, 413),
            (ErrorCode::UnsupportedMediaType, 415),
            (ErrorCode::HeadersTooLarge, 431),
            (ErrorCode::Busy, 503),
            (ErrorCode::Internal, 500),
        ] {
            assert_eq!(code.status().code(), status, "{code:?}");
            assert!(code
                .as_str()
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'-'));
        }
    }
}
