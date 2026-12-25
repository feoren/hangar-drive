//! Share links for single files (ADR 0001, amendment 2026-12-25): the wire types of their calls
//! and the sizes of what they carry. The operator turns them on; [`crate::ServerInfo::shares`]
//! tells an app whether and within which limits.
//!
//! A share is a copy of one file, encrypted under the secret of its link
//! (`hangar-drive-crypto`, `share`). The secret stands behind the `#` of the link and never
//! reaches the server.
//!
//! | Method and path | Request | Reply |
//! | --- | --- | --- |
//! | `GET /api/v1/account/shares` | | [`ShareList`] |
//! | `PUT /api/v1/account/shares/{share}` | [`ShareCreateRequest`] | [`ShareCreated`] |
//! | `PUT /api/v1/account/shares/{share}/parts/{part}` | part bytes | [`crate::api::UploadResponse`] |
//! | `POST /api/v1/account/shares/{share}/finish` | | [`ShareFinishResponse`] |
//! | `DELETE /api/v1/account/shares/{share}` | | `204` |
//! | `POST /api/v1/shares/{share}/look` | [`ShareLookRequest`] | [`ShareLook`] |
//! | `POST /api/v1/shares/{share}/open` | [`ShareOpenRequest`] | part bytes |
//!
//! The first five need a session of a regular device
//! ([`ApiCall::ManageShares`](crate::api::ApiCall::ManageShares)); a recovery session may make none
//! of them. The last two are public: the page behind the link makes them with the access token
//! derived from the link's secret. The token travels in the body, so it is in no path and no
//! access log.
//!
//! # Rules for the server
//!
//! - With share links turned off, every path here answers
//!   [`ErrorCode::NotFound`](crate::api::ErrorCode::NotFound). Turning them off ends every share
//!   for good (data removed, IDs blocked): turned on again, no old link works.
//! - The public calls answer an unknown, unfinished, expired or ended share and a wrong token
//!   alike, with `NotFound`, so nobody without the link learns whether a share exists. The token
//!   is compared by its SHA-256, in constant time.
//! - Creating again is a repeat only from the same account, with the same request and while the
//!   share has not ended. Everything else for an ID that exists or ever existed is
//!   [`ErrorCode::AlreadyExists`](crate::api::ErrorCode::AlreadyExists): whoever held the link
//!   knows its secret and could otherwise put another file behind it.
//! - The list of ended IDs holds for the whole server and without end. It keeps the ID only and
//!   has no foreign key to an account or folder, so deleting those does not free an ID.
//! - A share ends at its time in every call, not only once a job has removed it, and it ends with
//!   its folder and its account.
//! - The first upload of a part stays; a repeat is answered with `stored: false` and dropped. A
//!   finished share takes no part any more.
//! - The bytes of a share count against the account's quota from its creation on.

use serde::{Deserialize, Serialize};

use crate::api::{RequestError, API_PREFIX};
use crate::ids::{Blob, FolderId, ShareAccessHash, ShareAccessToken, ShareId};

/// `GET`: the account's shares. Every call that manages one is below this path.
pub const SHARES_PATH: &str = "/api/v1/account/shares";

/// Path of one share: `PUT` creates it, `DELETE` ends it.
pub fn share_path(share: &ShareId) -> String {
    format!("{SHARES_PATH}/{share}")
}

/// Path of one part of a share, counted from 0.
pub fn share_part_path(share: &ShareId, part: u32) -> String {
    format!("{SHARES_PATH}/{share}/parts/{part}")
}

/// Path of the call that finishes a share, so its link works.
pub fn share_finish_path(share: &ShareId) -> String {
    format!("{SHARES_PATH}/{share}/finish")
}

/// Path of the public call for a share's head.
pub fn share_look_path(share: &ShareId) -> String {
    format!("{API_PREFIX}/shares/{share}/look")
}

/// Path of the public call for one part of a share.
pub fn share_open_path(share: &ShareId) -> String {
    format!("{API_PREFIX}/shares/{share}/open")
}

/// Days a share may last at most, whatever the operator sets (ADR 0001, amendment 2026-11-29).
pub const MAX_SHARE_DAYS: u16 = 30;
/// Shares one account may have at a time, unfinished ones included, so the list needs no pages.
pub const MAX_SHARES_PER_ACCOUNT: usize = 256;
/// Content bytes of every part but the last.
pub const SHARE_PART_SIZE: u64 = 4 << 20;
/// Bytes sealing adds to a part: the nonce (12) and the tag (16) of AES-256-GCM.
pub const SHARE_PART_OVERHEAD: usize = 12 + 16;
/// Parts one share may have (1 TiB).
pub const MAX_SHARE_PARTS: u32 = 1 << 18;
/// Bytes of a sealed head: it is padded, so every head has this length (checked against the
/// format by `hangar-drive-crypto` at compile time).
pub const SHARE_HEAD_LEN: usize = 12 + (8 + 4 + 2 + 1024) + 16;
/// Bytes a sealed owner's note adds to its padded part: version, generation, nonce and tag.
pub const SHARE_NOTE_OVERHEAD: usize = 1 + 4 + 24 + 16;
/// The padded part of an owner's note is a multiple of this.
pub const SHARE_NOTE_BLOCK: usize = 1024;
/// The padded part of the longest owner's note.
pub const MAX_SHARE_NOTE_PADDED: usize = 32 * SHARE_NOTE_BLOCK;
/// Missing parts one [`ShareFinishResponse`] lists at most.
pub const MAX_SHARE_MISSING: usize = 4096;

/// The parts of a share of `bytes` padded content bytes; `None` for 0 bytes and beyond
/// [`MAX_SHARE_PARTS`].
pub fn share_part_count(bytes: u64) -> Option<u32> {
    let parts = u32::try_from(bytes.div_ceil(SHARE_PART_SIZE)).ok()?;
    (1..=MAX_SHARE_PARTS).contains(&parts).then_some(parts)
}

/// The padded content bytes in part `part` of a share of `bytes`: [`SHARE_PART_SIZE`], and the
/// rest in the last part. `None` for a part the share does not have.
pub fn share_part_content_len(bytes: u64, part: u32) -> Option<usize> {
    if part >= share_part_count(bytes)? {
        return None;
    }
    let rest = bytes.checked_sub(u64::from(part).checked_mul(SHARE_PART_SIZE)?)?;
    usize::try_from(rest.min(SHARE_PART_SIZE)).ok()
}

/// The exact upload and download length of part `part` of a share of `bytes`.
pub fn share_part_len(bytes: u64, part: u32) -> Option<usize> {
    share_part_content_len(bytes, part)?.checked_add(SHARE_PART_OVERHEAD)
}

/// The operator's limits for share links. Fields may be added (with a default) but never removed
/// or renamed: an app that misses one could not read the whole [`crate::ServerInfo`] any more.
/// An app does not trust the values and cuts them itself, to 1 to [`MAX_SHARE_DAYS`] days and to
/// the largest share ([`MAX_SHARE_PARTS`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareLimits {
    /// Days a share may last, 1 to [`MAX_SHARE_DAYS`].
    pub max_days: u16,
    /// The largest [`ShareCreateRequest::bytes`].
    pub max_bytes: u64,
}

/// Creates a share. Its link works once every part is there and the share is finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareCreateRequest {
    /// The folder the file is from. The key of `note` belongs to it; the server checks that the
    /// folder is the account's.
    pub folder: FolderId,
    /// SHA-256 of the link's access token.
    pub access: ShareAccessHash,
    /// Padded content bytes of all parts together, without what sealing adds. The number of
    /// parts and the length of each follow from it ([`share_part_count`], [`share_part_len`]).
    pub bytes: u64,
    /// Days until the server ends the share, from its creation by the server's clock.
    pub days: u16,
    /// The sealed head: the file's name and exact size.
    pub head: Blob,
    /// The sealed note for the account's own devices: the file's name and place, and the link's
    /// secret, so every device can show the link again.
    pub note: Blob,
}

impl ShareCreateRequest {
    /// Lengths and ranges. The operator's [`ShareLimits`] and the padding of `bytes`
    /// (`hangar_drive_crypto::share::padded_len_fits`) are checked by the server as well.
    pub fn validate(&self) -> Result<(), RequestError> {
        let note_padded = self.note.0.len().checked_sub(SHARE_NOTE_OVERHEAD);
        let note_fits = note_padded.is_some_and(|len| {
            (SHARE_NOTE_BLOCK..=MAX_SHARE_NOTE_PADDED).contains(&len)
                && len.is_multiple_of(SHARE_NOTE_BLOCK)
        });
        if !(1..=MAX_SHARE_DAYS).contains(&self.days)
            || share_part_count(self.bytes).is_none()
            || self.head.0.len() != SHARE_HEAD_LEN
            || !note_fits
        {
            return Err(RequestError::Invalid);
        }
        Ok(())
    }
}

/// The created share.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareCreated {
    /// When the server ends the share (Unix milliseconds, server time).
    pub expires_ms: u64,
}

/// The reply to the call that finishes a share. A share with missing parts stays unfinished:
/// its link does not work, and the app uploads the parts and asks again. Finishing a finished
/// share is a repeat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareFinishResponse {
    /// Parts the server lacks, ascending, at most [`MAX_SHARE_MISSING`]. Empty: the share is
    /// finished.
    pub missing: Vec<u32>,
}

/// One share of the account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareEntry {
    /// The share.
    pub share: ShareId,
    /// The folder the file is from.
    pub folder: FolderId,
    /// Padded content bytes of all parts together.
    pub bytes: u64,
    /// When it was created (Unix milliseconds, server time).
    pub created_ms: u64,
    /// When the server ends it.
    pub expires_ms: u64,
    /// Whether every part is there and the link works.
    pub finished: bool,
    /// The sealed owner's note, as it was created.
    pub note: Blob,
}

/// The shares of the session's own account that have not ended, unfinished ones included, in no
/// particular order.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ShareList {
    /// At most [`MAX_SHARES_PER_ACCOUNT`].
    pub shares: Vec<ShareEntry>,
}

/// Asks for the head of a share, to show the file's name and size before the download.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareLookRequest {
    /// The link's access token.
    pub access: ShareAccessToken,
}

/// What the page behind the link shows. How many parts there are stands in the head, which the
/// server cannot change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareLook {
    /// The sealed head.
    pub head: Blob,
    /// When the server ends the share (Unix milliseconds, server time).
    pub expires_ms: u64,
}

/// Asks for one part of a share. The reply is the sealed part.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareOpenRequest {
    /// The link's access token.
    pub access: ShareAccessToken,
    /// The part, counted from 0.
    pub part: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn share() -> ShareId {
        ShareId::from_bytes([0x0a; 16])
    }

    fn request() -> ShareCreateRequest {
        ShareCreateRequest {
            folder: FolderId::from_bytes([3; 16]),
            access: ShareAccessHash::from_bytes([0; 32]),
            bytes: SHARE_PART_SIZE + 1,
            days: 7,
            head: Blob(vec![0; SHARE_HEAD_LEN]),
            note: Blob(vec![0; SHARE_NOTE_OVERHEAD + SHARE_NOTE_BLOCK]),
        }
    }

    #[test]
    fn paths() {
        let id = "0a".repeat(16);
        assert!(SHARES_PATH.starts_with(API_PREFIX));
        assert_eq!(share_path(&share()), format!("/api/v1/account/shares/{id}"));
        assert_eq!(
            share_part_path(&share(), 7),
            format!("/api/v1/account/shares/{id}/parts/7")
        );
        assert_eq!(
            share_finish_path(&share()),
            format!("/api/v1/account/shares/{id}/finish")
        );
        assert_eq!(
            share_look_path(&share()),
            format!("/api/v1/shares/{id}/look")
        );
        assert_eq!(
            share_open_path(&share()),
            format!("/api/v1/shares/{id}/open")
        );
    }

    #[test]
    fn part_counts_and_lengths() {
        let full = SHARE_PART_SIZE as usize;
        for (bytes, parts, last) in [
            (1, 1, 1),
            (SHARE_PART_SIZE - 1, 1, full - 1),
            (SHARE_PART_SIZE, 1, full),
            (SHARE_PART_SIZE + 1, 2, 1),
            (3 * SHARE_PART_SIZE, 3, full),
        ] {
            assert_eq!(share_part_count(bytes), Some(parts), "{bytes}");
            for part in 0..parts - 1 {
                assert_eq!(share_part_content_len(bytes, part), Some(full), "{bytes}");
            }
            assert_eq!(share_part_content_len(bytes, parts - 1), Some(last));
            assert_eq!(
                share_part_len(bytes, parts - 1),
                Some(last + SHARE_PART_OVERHEAD)
            );
            assert_eq!(share_part_len(bytes, parts), None);
        }
        assert_eq!(share_part_count(0), None);
        assert_eq!(share_part_len(0, 0), None);
        let most = u64::from(MAX_SHARE_PARTS) * SHARE_PART_SIZE;
        assert_eq!(share_part_count(most), Some(MAX_SHARE_PARTS));
        assert_eq!(share_part_count(most + 1), None);
        assert_eq!(share_part_count(u64::MAX), None);
    }

    #[test]
    fn create_requests_are_checked() {
        assert_eq!(request().validate(), Ok(()));
        let bad: [fn(&mut ShareCreateRequest); 9] = [
            |r| r.days = 0,
            |r| r.days = MAX_SHARE_DAYS + 1,
            |r| r.bytes = 0,
            |r| r.bytes = u64::MAX,
            |r| r.head.0.push(0),
            |r| r.head.0.clear(),
            |r| r.note.0.push(0),
            |r| r.note.0.truncate(SHARE_NOTE_OVERHEAD),
            |r| {
                r.note.0 = vec![0; SHARE_NOTE_OVERHEAD + MAX_SHARE_NOTE_PADDED + SHARE_NOTE_BLOCK];
            },
        ];
        for (i, change) in bad.iter().enumerate() {
            let mut r = request();
            change(&mut r);
            assert_eq!(r.validate(), Err(RequestError::Invalid), "case {i}");
        }
        let mut value = serde_json::to_value(request()).unwrap();
        assert_eq!(
            serde_json::from_value::<ShareCreateRequest>(value.clone()).unwrap(),
            request()
        );
        value["name"] = json!("plan.pdf");
        assert!(serde_json::from_value::<ShareCreateRequest>(value).is_err());
    }

    #[test]
    fn replies_ignore_unknown_fields() {
        let list = ShareList {
            shares: vec![ShareEntry {
                share: share(),
                folder: FolderId::from_bytes([3; 16]),
                bytes: 5,
                created_ms: 1,
                expires_ms: 2,
                finished: true,
                note: Blob(vec![1, 2]),
            }],
        };
        let mut value = serde_json::to_value(&list).unwrap();
        assert_eq!(value["shares"][0]["share"], "0a".repeat(16));
        assert_eq!(value["shares"][0]["note"], "AQI");
        value["shares"][0]["later"] = json!(1);
        assert_eq!(serde_json::from_value::<ShareList>(value).unwrap(), list);
        let look: ShareLook =
            serde_json::from_value(json!({ "head": "AQI", "expires_ms": 9, "later": 1 })).unwrap();
        assert_eq!(look.head, Blob(vec![1, 2]));
        let finish: ShareFinishResponse =
            serde_json::from_value(json!({ "missing": [0, 4], "later": 1 })).unwrap();
        assert_eq!(finish.missing, [0, 4]);
        let created: ShareCreated =
            serde_json::from_value(json!({ "expires_ms": 9, "later": 1 })).unwrap();
        assert_eq!(created.expires_ms, 9);
    }

    #[test]
    fn public_requests_carry_the_token_and_never_show_it() {
        let token = "A".repeat(43);
        let open: ShareOpenRequest =
            serde_json::from_value(json!({ "access": token, "part": 3 })).unwrap();
        assert_eq!(open.part, 3);
        assert!(!format!("{open:?}").contains("AAAA"));
        let look: ShareLookRequest = serde_json::from_value(json!({ "access": token })).unwrap();
        assert!(!format!("{look:?}").contains("AAAA"));
        assert!(serde_json::from_value::<ShareLookRequest>(json!({ "access": "AAAA" })).is_err());
        assert!(serde_json::from_value::<ShareOpenRequest>(
            json!({ "access": token, "part": 3, "later": 1 })
        )
        .is_err());
        assert!(
            serde_json::from_value::<ShareOpenRequest>(json!({ "access": token, "part": -1 }))
                .is_err()
        );
    }
}
