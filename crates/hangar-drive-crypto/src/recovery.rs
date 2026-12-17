//! The printable recovery code: 128 random bits that deterministically derive an offline
//! recovery device. No escrow, and no password recovery: a chosen password would let the server
//! attack the wrapped keys offline, while the code is machine drawn and needs no password
//! hashing.
//!
//! Built after the sister project's `hangar-team-crypto` (`src/recovery.rs`, MIT, same owner),
//! with Drive's labels.
//!
//! # Code (version 2, version 1 still read)
//!
//! ```text
//! payload  = version (0x02, or 0x01) || entropy (16 bytes) || checksum (3 bytes)
//! checksum = SHA-256( field("hangar-drive/v1/recovery-code") || field(version) || field(entropy) )[0..3]
//! code     = Crockford base32 of payload (20 bytes, 32 characters), 8 groups of 4 joined by "-"
//! ```
//!
//! Crockford's alphabet (`0123456789ABCDEFGHJKMNPQRSTVWXYZ`) has no `I`, `L`, `O` or `U`; reading
//! accepts lower case, ignores spaces and hyphens, and reads `O` as `0`, `I` and `L` as `1`. The
//! checksum catches typos (a wrong code passes with probability 2^-24).
//!
//! Both versions have the same form and derive the same recovery device from the same entropy.
//! The version says only what the person may rely on when they recover with the server's address
//! and the code, without the sheet (ADR 0001, amendment 2026-12-15): the app that made a version
//! 2 code hands the sheet's version 4 tag to the server, so a recovery without the sheet must
//! find that tag and check it ([`CodeVersion::needs_tag`]). A server that leaves the tag out
//! cannot pass for one of an older code, because the version byte is part of the checksum and on
//! the person's paper, not on the server. Version 1 codes were printed before the tag was handed
//! over; for them a missing tag is reported to the person and not refused.
//!
//! # Identity
//!
//! ```text
//! okm = HKDF-SHA256(salt none, ikm = entropy, info = field("hangar-drive/v1/recovery-identity"), 64 bytes)
//! Ed25519 seed = okm[0..32], X25519 private key = okm[32..64]
//! device ID = HKDF-SHA256(salt none, ikm = entropy, info = field("hangar-drive/v1/recovery-device-id"), 16 bytes)
//! ```
//!
//! The device ID is derived as well, so the recovery sheet needs only the server, the account
//! and the code: the recovering installation signs in as exactly the recovery device that the
//! account's log lists (open point A of the sync engine review).
//!
//! The recovery device sits in the device log with `recovery: true` and receives every epoch
//! wrap. Its only log entry is adding the new installation as a regular device
//! ([`crate::devicelog`]); it signs no commits and no records.
//!
//! # Sheet (version 4, version 3 still read)
//!
//! The public part of the printed recovery sheet, also carried by the link
//! `hangar-drive://recover#<base64url of sheet>`; it never holds the code:
//!
//! ```text
//! sheet = version (0x04, or 0x03) || account ID (16) || server ID (16) || genesis (32)
//!         || tag (16) || pin flag (0x00 or 0x01) || SPKI pin (32, only with flag 0x01)
//!         || server URL (UTF-8)
//! tag, version 4 = HKDF-SHA256(salt none, ikm = entropy,
//!                  info = field("hangar-drive/v1/recovery-sheet-tag") || field(account ID)
//!                         || field(genesis) || field(server ID) || field(origin)
//!                         || field(pin flag) || field(SPKI pin, empty without the flag), 16 bytes)
//! tag, version 3 = HKDF-SHA256(salt none, ikm = entropy,
//!                  info = field("hangar-drive/v1/recovery-anchor") || field(account ID)
//!                         || field(genesis), 16 bytes)
//! origin = the server URL as the sign-in binds it (`session::base_url`: the WHATWG
//!          serialization with a path that ends in `/`)
//! ```
//!
//! `field` is the length-prefixed framing of every label domain in this crate, so no two
//! inputs share their bytes, and the version 4 label is used nowhere else: a version 3 tag never
//! passes as a version 4 tag or back. [`VersionedSheet`] makes version 4 and reads both; its
//! [`VersionedSheet::verify`] checks a tag by the version the sheet carries.
//! [`RecoverySheet`] alone is the version 3 format ([`RecoverySheet::encode`],
//! [`RecoverySheet::decode`], [`RecoverySheet::is_for`]).
//!
//! `genesis` is the hash of the account's first device log entry
//! ([`crate::devicelog::entry_hash`] at index 1). The recovering installation refuses every log
//! that does not start with it, so a server cannot hand it another account's log or a log it
//! made up, and the new device joins exactly the account the sheet was printed for (sync engine
//! review N1, N6).
//!
//! The tag binds the sheet to the code. A sheet arrives as a link, and a link can come from
//! anyone: whoever knows the account's log (the server's operator, a copy of its database) could
//! otherwise build an account of their own with the same account ID and their own genesis
//! entry, list the code's recovery device in it (its public keys and proof of possession are
//! public in the real log), wrap an epoch secret they know to its KEM key and send a link to
//! their server. Without the tag the real code passes every check there and the new device joins
//! an account whose secret the sender knows. The tag is a PRF of the code's entropy, so nobody
//! without the code can make one for other fields; the recovering installation checks it right
//! after the code is typed, before it connects anywhere (security review "recovery link as
//! phishing"). The genesis anchor cannot enter the recovery device's key derivation instead:
//! entry 1 lists the first recovery device, so its hash depends on that device's keys.
//!
//! Version 4 binds the server as well (security review, LOW 1): with a version 3 tag, whoever
//! holds a backup of the server's database can run a mirror with the real log and the real
//! server ID under a domain of their own, with a pin of their own certificate, and send a link
//! with the real tag. The recovery then goes through on the mirror, which needs no secret for
//! it, and the real server never sees the removal of the lost device, which stays active there.
//! The version 4 tag covers origin, server ID and pin (its absence encoded as the flag 0x00 and
//! an empty field), so any of them changed fails as [`WrongSheet`]. A server that moves to
//! another address or certificate therefore needs a new sheet. A version 3 sheet is still
//! accepted as before; [`SheetVersion::needs_reprint`] tells the caller to ask for a new one.
//!
//! The pin is the SHA-256 of the server's SubjectPublicKeyInfo for a self-signed server, so the
//! recovery's first connection is pinned as the pairing's is (ADR 0001, section 6). The URL is
//! stored in the WHATWG serialization; another spelling is refused, so one sheet has one byte
//! form. Versions 1 (without genesis and pin) and 2 (without the anchor tag) were never shipped
//! and are refused.

use std::fmt;

use thiserror::Error;
use url::Url;
use zeroize::Zeroizing;

use crate::encoding::{constant_time_eq, framed, hkdf, sha256_framed};
use crate::entropy::{Entropy, EntropyError};
use crate::identity::{DeviceIdentity, IdentityError};
use crate::pairing::parse_server_url;
use crate::session::base_url;
use hangar_drive_protocol::ids::{AccountId, DeviceId, LogHash, ServerId};

const LABEL_CODE: &[u8] = b"hangar-drive/v1/recovery-code";
const LABEL_IDENTITY: &[u8] = b"hangar-drive/v1/recovery-identity";
const LABEL_DEVICE_ID: &[u8] = b"hangar-drive/v1/recovery-device-id";
const LABEL_ANCHOR: &[u8] = b"hangar-drive/v1/recovery-anchor";
const LABEL_SHEET_TAG: &[u8] = b"hangar-drive/v1/recovery-sheet-tag";
/// The length of a sheet's anchor tag (module docs, "Sheet").
pub const ANCHOR_TAG_LEN: usize = 16;
pub(crate) const ENTROPY_LEN: usize = 16;
const PAYLOAD_LEN: usize = 1 + ENTROPY_LEN + 3;
const CHARS: usize = PAYLOAD_LEN * 8 / 5;
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Why a typed code was not accepted.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CodeError {
    /// Characters outside the alphabet or the wrong number of them.
    #[error("the code has the wrong length or characters")]
    Format,
    /// A code of a version this crate does not know.
    #[error("code version {0} is not supported")]
    Version(u8),
    /// The checksum does not match: a typo.
    #[error("the code contains a typo")]
    Checksum,
}

fn checksum(label: &[u8], version: u8, entropy: &[u8; ENTROPY_LEN]) -> [u8; 3] {
    let digest = sha256_framed(&[label, &[version], entropy]);
    [digest[0], digest[1], digest[2]]
}

fn symbol_value(c: char) -> Option<u8> {
    let c = match c.to_ascii_uppercase() {
        'O' => '0',
        'I' | 'L' => '1',
        other => other,
    };
    let value = ALPHABET.iter().position(|&a| char::from(a) == c)?;
    u8::try_from(value).ok()
}

/// `version || entropy || checksum` in Crockford base32, 8 groups of 4. Shared with the pairing
/// code, which differs only in its checksum label.
pub(crate) fn encode_code(
    label: &[u8],
    version: u8,
    entropy: &[u8; ENTROPY_LEN],
) -> Zeroizing<String> {
    let mut payload = Zeroizing::new([0u8; PAYLOAD_LEN]);
    payload[0] = version;
    payload[1..1 + ENTROPY_LEN].copy_from_slice(entropy);
    payload[1 + ENTROPY_LEN..].copy_from_slice(&checksum(label, version, entropy));
    let mut out = Zeroizing::new(String::with_capacity(CHARS + CHARS / 4));
    let mut acc: u64 = 0;
    let mut bits = 0u32;
    let mut written = 0usize;
    for &byte in payload.iter() {
        acc = (acc << 8) | u64::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let index = usize::try_from((acc >> bits) & 0x1f).unwrap_or(0);
            if written > 0 && written.is_multiple_of(4) {
                out.push('-');
            }
            out.push(char::from(ALPHABET[index]));
            written += 1;
        }
        acc &= (1 << bits) - 1;
    }
    out
}

/// Reads a typed code of `version` (case, spaces, hyphens and look-alike letters forgiven).
pub(crate) fn decode_code(
    text: &str,
    label: &[u8],
    version: u8,
) -> Result<Zeroizing<[u8; ENTROPY_LEN]>, CodeError> {
    let mut payload = Zeroizing::new([0u8; PAYLOAD_LEN]);
    let mut acc: u64 = 0;
    let mut bits = 0u32;
    let mut at = 0usize;
    let mut symbols = 0usize;
    for c in text.chars().filter(|c| !matches!(c, ' ' | '-')) {
        let value = symbol_value(c).ok_or(CodeError::Format)?;
        symbols += 1;
        if symbols > CHARS {
            return Err(CodeError::Format);
        }
        acc = (acc << 5) | u64::from(value);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            payload[at] = u8::try_from((acc >> bits) & 0xff).unwrap_or(0);
            at += 1;
        }
        acc &= (1 << bits) - 1;
    }
    if symbols != CHARS {
        return Err(CodeError::Format);
    }
    if payload[0] != version {
        return Err(CodeError::Version(payload[0]));
    }
    let mut entropy = Zeroizing::new([0u8; ENTROPY_LEN]);
    entropy.copy_from_slice(&payload[1..1 + ENTROPY_LEN]);
    if !constant_time_eq(
        &checksum(label, version, &entropy),
        &payload[1 + ENTROPY_LEN..],
    ) {
        return Err(CodeError::Checksum);
    }
    Ok(entropy)
}

/// The versions of the printed code (module docs, "Code").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodeVersion {
    /// Printed before the app handed the sheet's tag to the server. Still accepted.
    V1,
    /// The app that made it hands the sheet's tag to the server.
    V2,
}

impl CodeVersion {
    /// The version new codes are made in.
    pub const CURRENT: Self = Self::V2;

    /// The version byte at the start of the code's payload.
    pub const fn byte(self) -> u8 {
        match self {
            Self::V1 => 1,
            Self::V2 => 2,
        }
    }

    /// Whether a recovery without the sheet must find and check the sheet's tag on the server.
    pub const fn needs_tag(self) -> bool {
        match self {
            Self::V1 => false,
            Self::V2 => true,
        }
    }
}

/// A recovery code. Wiped on drop; `Debug` hides it, and it has no `Display` so it is not
/// printed by accident: [`RecoveryCode::reveal`] gives the text to show once.
#[derive(Clone)]
pub struct RecoveryCode {
    version: CodeVersion,
    entropy: Zeroizing<[u8; ENTROPY_LEN]>,
}

impl PartialEq for RecoveryCode {
    fn eq(&self, other: &Self) -> bool {
        constant_time_eq(self.entropy.as_ref(), other.entropy.as_ref())
            && self.version == other.version
    }
}

impl Eq for RecoveryCode {}

impl fmt::Debug for RecoveryCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecoveryCode(..)")
    }
}

impl RecoveryCode {
    /// A new random code.
    pub fn generate(entropy: &mut impl Entropy) -> Result<Self, EntropyError> {
        let mut bytes = Zeroizing::new([0u8; ENTROPY_LEN]);
        entropy.fill(bytes.as_mut())?;
        Ok(Self {
            version: CodeVersion::CURRENT,
            entropy: bytes,
        })
    }

    /// The code as text to show once: 8 groups of 4 characters.
    pub fn reveal(&self) -> Zeroizing<String> {
        encode_code(LABEL_CODE, self.version.byte(), &self.entropy)
    }

    /// Reads a typed code of either version. A version this crate does not know is named as
    /// such, with the byte the code carries.
    pub fn parse(text: &str) -> Result<Self, CodeError> {
        let read = |version: CodeVersion| {
            decode_code(text, LABEL_CODE, version.byte()).map(|entropy| Self { version, entropy })
        };
        match read(CodeVersion::V2) {
            Err(CodeError::Version(byte)) if byte == CodeVersion::V1.byte() => {
                read(CodeVersion::V1)
            }
            result => result,
        }
    }

    /// The version the code carries.
    pub fn version(&self) -> CodeVersion {
        self.version
    }

    /// The code of `version` with the same entropy, so for the same recovery device. The app
    /// only makes [`CodeVersion::CURRENT`]; this writes the codes older apps printed, for the
    /// test vectors and the tests that such codes keep working.
    pub fn in_version(&self, version: CodeVersion) -> Self {
        Self {
            version,
            entropy: self.entropy.clone(),
        }
    }

    /// The device ID of the offline recovery device this code stands for (module docs).
    pub fn device_id(&self) -> Result<DeviceId, IdentityError> {
        let okm = hkdf::<16>(self.entropy.as_ref(), &framed(&[LABEL_DEVICE_ID]))
            .ok_or(IdentityError::Key)?;
        Ok(DeviceId::from_bytes(*okm))
    }

    /// The offline recovery device this code stands for.
    pub fn identity(&self) -> Result<DeviceIdentity, IdentityError> {
        let okm = hkdf::<64>(self.entropy.as_ref(), &framed(&[LABEL_IDENTITY]))
            .ok_or(IdentityError::Key)?;
        DeviceIdentity::from_seeds(&okm)
    }

    /// The anchor tag of the sheet for `account` with the genesis anchor `genesis` (module
    /// docs, "Sheet"): only who holds the code can make it.
    pub fn anchor_tag(
        &self,
        account: &AccountId,
        genesis: &LogHash,
    ) -> Result<[u8; ANCHOR_TAG_LEN], IdentityError> {
        let okm = hkdf::<ANCHOR_TAG_LEN>(
            self.entropy.as_ref(),
            &framed(&[LABEL_ANCHOR, account.as_bytes(), genesis.as_bytes()]),
        )
        .ok_or(IdentityError::Key)?;
        Ok(*okm)
    }

    /// The tag of a version 4 sheet (module docs, "Sheet"): over the account, the genesis
    /// anchor, the server ID, the origin (the base URL the sign-in binds,
    /// [`crate::session::base_url`]) and the pin or its absence. Only who holds the code can
    /// make it, so a sheet that names another server than the code's sheet fails.
    pub fn sheet_tag(
        &self,
        account: &AccountId,
        genesis: &LogHash,
        server: &ServerId,
        server_url: &Url,
        pin: Option<&[u8; 32]>,
    ) -> Result<[u8; ANCHOR_TAG_LEN], IdentityError> {
        let origin = base_url(server_url);
        let (flag, pin): (u8, &[u8]) = match pin {
            Some(pin) => (1, pin),
            None => (0, &[]),
        };
        let okm = hkdf::<ANCHOR_TAG_LEN>(
            self.entropy.as_ref(),
            &framed(&[
                LABEL_SHEET_TAG,
                account.as_bytes(),
                genesis.as_bytes(),
                server.as_bytes(),
                origin.as_bytes(),
                &[flag],
                pin,
            ]),
        )
        .ok_or(IdentityError::Key)?;
        Ok(*okm)
    }
}

/// The format version [`RecoverySheet::encode`] writes and [`RecoverySheet::decode`] reads:
/// version 3. [`VersionedSheet`] writes version 4 and reads both.
pub const SHEET_VERSION: u8 = 3;
const SHEET_FIXED_LEN: usize = 1 + 16 + 16 + 32 + ANCHOR_TAG_LEN + 1;
const FLAG_AT: usize = SHEET_FIXED_LEN - 1;

/// The sheet versions [`VersionedSheet`] reads (module docs, "Sheet").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SheetVersion {
    /// Version 3: the tag binds account and genesis anchor only ([`RecoveryCode::anchor_tag`]).
    /// Still accepted, so sheets printed before version 4 keep working; the person should print
    /// a new sheet ([`SheetVersion::needs_reprint`]).
    V3,
    /// Version 4: the tag binds every field of the sheet ([`RecoveryCode::sheet_tag`]).
    V4,
}

impl SheetVersion {
    /// The version new sheets are made in.
    pub const CURRENT: Self = Self::V4;

    /// The version byte at the start of the sheet.
    pub const fn byte(self) -> u8 {
        match self {
            Self::V3 => 3,
            Self::V4 => 4,
        }
    }

    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            3 => Some(Self::V3),
            4 => Some(Self::V4),
            _ => None,
        }
    }

    /// Whether a sheet of this version should be replaced by a new one: its link does not bind
    /// the server address and the pin.
    pub const fn needs_reprint(self) -> bool {
        match self {
            Self::V3 => true,
            Self::V4 => false,
        }
    }
}

/// A sheet whose tag the typed code did not make: it names another account, genesis anchor
/// or, in version 4, another server address, server ID or pin than the code's sheet. The
/// window code is `wrongSheet`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("the recovery sheet does not belong to this code")]
pub struct WrongSheet;

/// Why sheet bytes were refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SheetError {
    /// Too short, a bad pin flag, or a URL that is not UTF-8 or not in its one spelling.
    #[error("the recovery sheet is damaged")]
    Malformed,
    /// A version this crate does not read.
    #[error("recovery sheet version {0} is not supported")]
    Version(u8),
    /// The server address is not allowed (`https`, or `http` to the local host only).
    #[error("the server address is not allowed")]
    Insecure,
}

/// The public part of a recovery sheet (module docs, "Sheet").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoverySheet {
    /// The server's base URL.
    pub server_url: Url,
    /// The server ID.
    pub server: ServerId,
    /// The account ID.
    pub account: AccountId,
    /// The hash of the account's first device log entry.
    pub genesis: LogHash,
    /// The SPKI pin of a self-signed server.
    pub pin: Option<[u8; 32]>,
    /// The code's tag over `account` and `genesis` ([`RecoveryCode::anchor_tag`]).
    pub anchor_tag: [u8; ANCHOR_TAG_LEN],
}

impl RecoverySheet {
    /// The sheet of `code` for `account`, whose first log entry has the hash `genesis`.
    pub fn new(
        server_url: Url,
        server: ServerId,
        account: AccountId,
        genesis: LogHash,
        pin: Option<[u8; 32]>,
        code: &RecoveryCode,
    ) -> Result<Self, IdentityError> {
        Ok(Self {
            anchor_tag: code.anchor_tag(&account, &genesis)?,
            server_url,
            server,
            account,
            genesis,
            pin,
        })
    }

    /// Whether this sheet was made for `code` under version 3: its anchor tag is the code's tag
    /// over the sheet's account and genesis anchor. Server address, server ID and pin are not
    /// bound; [`VersionedSheet::verify`] checks a version 4 sheet. A sheet that fails names an
    /// account the code was not made for, whatever that account's log lists (module docs,
    /// "Sheet").
    pub fn is_for(&self, code: &RecoveryCode) -> bool {
        code.anchor_tag(&self.account, &self.genesis)
            .is_ok_and(|tag| constant_time_eq(&tag, &self.anchor_tag))
    }

    /// The sheet bytes in version 3 (module docs).
    pub fn encode(&self) -> Vec<u8> {
        self.encode_as(SHEET_VERSION)
    }

    fn encode_as(&self, version: u8) -> Vec<u8> {
        let url = self.server_url.as_str().as_bytes();
        let mut out = Vec::with_capacity(SHEET_FIXED_LEN + 32 + url.len());
        out.push(version);
        out.extend_from_slice(self.account.as_bytes());
        out.extend_from_slice(self.server.as_bytes());
        out.extend_from_slice(self.genesis.as_bytes());
        out.extend_from_slice(&self.anchor_tag);
        match &self.pin {
            Some(pin) => {
                out.push(1);
                out.extend_from_slice(pin);
            }
            None => out.push(0),
        }
        out.extend_from_slice(url);
        out
    }

    /// Reads version 3 sheet bytes strictly (module docs); [`VersionedSheet::decode`] reads
    /// version 4 as well.
    pub fn decode(bytes: &[u8]) -> Result<Self, SheetError> {
        let version = *bytes.first().ok_or(SheetError::Malformed)?;
        if version != SHEET_VERSION {
            return Err(SheetError::Version(version));
        }
        Self::decode_body(bytes)
    }

    /// Everything after the version byte, which versions 3 and 4 share.
    fn decode_body(bytes: &[u8]) -> Result<Self, SheetError> {
        if bytes.len() < SHEET_FIXED_LEN + 1 {
            return Err(SheetError::Malformed);
        }
        let account = AccountId::from_slice(&bytes[1..17]).ok_or(SheetError::Malformed)?;
        let server = ServerId::from_slice(&bytes[17..33]).ok_or(SheetError::Malformed)?;
        let genesis = LogHash::from_slice(&bytes[33..65]).ok_or(SheetError::Malformed)?;
        let anchor_tag = <[u8; ANCHOR_TAG_LEN]>::try_from(&bytes[65..FLAG_AT])
            .map_err(|_| SheetError::Malformed)?;
        let (pin, rest) = match bytes[FLAG_AT] {
            0 => (None, &bytes[SHEET_FIXED_LEN..]),
            1 => {
                let pin = bytes
                    .get(SHEET_FIXED_LEN..SHEET_FIXED_LEN + 32)
                    .and_then(|p| <[u8; 32]>::try_from(p).ok())
                    .ok_or(SheetError::Malformed)?;
                (Some(pin), &bytes[SHEET_FIXED_LEN + 32..])
            }
            _ => return Err(SheetError::Malformed),
        };
        let text = std::str::from_utf8(rest).map_err(|_| SheetError::Malformed)?;
        if text.is_empty() {
            return Err(SheetError::Malformed);
        }
        let server_url = parse_server_url(text).map_err(|_| SheetError::Insecure)?;
        if server_url.as_str() != text {
            return Err(SheetError::Malformed);
        }
        Ok(Self {
            server_url,
            server,
            account,
            genesis,
            pin,
            anchor_tag,
        })
    }
}

/// A recovery sheet with the version that decides how its tag is checked (module docs,
/// "Sheet"). New sheets are version 4; version 3 sheets are still read and checked as before.
/// Version and content are only read together, so a tag is never checked under another
/// version than the one the sheet carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionedSheet {
    version: SheetVersion,
    sheet: RecoverySheet,
}

impl VersionedSheet {
    /// The version 4 sheet of `code` for `account`, whose first log entry has the hash
    /// `genesis`, at `server` reached at `server_url` with the optional SPKI `pin`.
    pub fn new(
        server_url: Url,
        server: ServerId,
        account: AccountId,
        genesis: LogHash,
        pin: Option<[u8; 32]>,
        code: &RecoveryCode,
    ) -> Result<Self, IdentityError> {
        let anchor_tag = code.sheet_tag(&account, &genesis, &server, &server_url, pin.as_ref())?;
        Ok(Self {
            version: SheetVersion::V4,
            sheet: RecoverySheet {
                server_url,
                server,
                account,
                genesis,
                pin,
                anchor_tag,
            },
        })
    }

    /// A sheet of `version` with `sheet`'s fields as they are, its tag unchecked: for a
    /// caller that converts a sheet it already holds, and for tests that forge one.
    /// [`VersionedSheet::verify`] still decides.
    pub fn from_parts(version: SheetVersion, sheet: RecoverySheet) -> Self {
        Self { version, sheet }
    }

    /// The sheet's version.
    pub fn version(&self) -> SheetVersion {
        self.version
    }

    /// The sheet's fields. Use them only after [`VersionedSheet::verify`] passed.
    pub fn sheet(&self) -> &RecoverySheet {
        &self.sheet
    }

    /// Whether this sheet was made for `code`, checked by the sheet's own version: in version
    /// 4 the tag must be the code's [`RecoveryCode::sheet_tag`] over every field, in version 3
    /// its [`RecoveryCode::anchor_tag`] over account and genesis anchor
    /// ([`RecoverySheet::is_for`]). The version that passed tells the caller whether to ask for
    /// a new sheet ([`SheetVersion::needs_reprint`]).
    pub fn verify(&self, code: &RecoveryCode) -> Result<SheetVersion, WrongSheet> {
        let made_for_code = match self.version {
            SheetVersion::V3 => self.sheet.is_for(code),
            SheetVersion::V4 => {
                let s = &self.sheet;
                code.sheet_tag(
                    &s.account,
                    &s.genesis,
                    &s.server,
                    &s.server_url,
                    s.pin.as_ref(),
                )
                .is_ok_and(|tag| constant_time_eq(&tag, &s.anchor_tag))
            }
        };
        if made_for_code {
            Ok(self.version)
        } else {
            Err(WrongSheet)
        }
    }

    /// The sheet bytes in the sheet's version (module docs).
    pub fn encode(&self) -> Vec<u8> {
        self.sheet.encode_as(self.version.byte())
    }

    /// Reads sheet bytes of version 3 or 4 strictly (module docs).
    pub fn decode(bytes: &[u8]) -> Result<Self, SheetError> {
        let byte = *bytes.first().ok_or(SheetError::Malformed)?;
        let version = SheetVersion::from_byte(byte).ok_or(SheetError::Version(byte))?;
        Ok(Self {
            version,
            sheet: RecoverySheet::decode_body(bytes)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entropy::{FixedEntropy, OsEntropy};

    fn sheet(pin: Option<[u8; 32]>) -> RecoverySheet {
        RecoverySheet {
            server_url: parse_server_url("https://drive.example/").unwrap(),
            server: ServerId::from_bytes([0x40; 16]),
            account: AccountId::from_bytes([0x10; 16]),
            genesis: LogHash::from_bytes([0x77; 32]),
            pin,
            anchor_tag: [0x5a; ANCHOR_TAG_LEN],
        }
    }

    #[test]
    fn sheets_round_trip_with_and_without_a_pin() {
        for pin in [None, Some([0xf0; 32])] {
            let s = sheet(pin);
            let bytes = s.encode();
            assert_eq!(bytes[0], SHEET_VERSION);
            assert_eq!(RecoverySheet::decode(&bytes).unwrap(), s);
        }
    }

    #[test]
    fn sheets_are_read_strictly() {
        let bytes = sheet(Some([1; 32])).encode();
        // Version 1 had no genesis anchor, version 2 no anchor tag; both are refused.
        for version in [1, 2] {
            let mut old = bytes.clone();
            old[0] = version;
            assert_eq!(
                RecoverySheet::decode(&old),
                Err(SheetError::Version(version))
            );
        }
        assert_eq!(RecoverySheet::decode(&[]), Err(SheetError::Malformed));
        assert_eq!(
            RecoverySheet::decode(&bytes[..SHEET_FIXED_LEN]),
            Err(SheetError::Malformed)
        );
        let mut flag = bytes.clone();
        flag[FLAG_AT] = 2;
        assert_eq!(RecoverySheet::decode(&flag), Err(SheetError::Malformed));
        // A pin flag without the pin.
        let mut short = sheet(None).encode()[..SHEET_FIXED_LEN].to_vec();
        short[FLAG_AT] = 1;
        short.extend_from_slice(&[1; 10]);
        assert_eq!(RecoverySheet::decode(&short), Err(SheetError::Malformed));
        let mut insecure = sheet(None).encode()[..SHEET_FIXED_LEN].to_vec();
        insecure.extend_from_slice(b"http://drive.example/");
        assert_eq!(RecoverySheet::decode(&insecure), Err(SheetError::Insecure));
        let mut spelled = sheet(None).encode()[..SHEET_FIXED_LEN].to_vec();
        spelled.extend_from_slice(b"https://DRIVE.example");
        assert_eq!(RecoverySheet::decode(&spelled), Err(SheetError::Malformed));
    }

    // The phishing link of the security review: a sheet that names another genesis (or another
    // account) than the code was made for fails, and its tag cannot be carried over.
    #[test]
    fn a_sheet_is_only_for_the_code_it_was_made_with() {
        let code = RecoveryCode::generate(&mut FixedEntropy::counting(0xd0, 16)).unwrap();
        let other = RecoveryCode::generate(&mut FixedEntropy::counting(0x30, 16)).unwrap();
        let base = sheet(None);
        let real = RecoverySheet::new(
            base.server_url.clone(),
            base.server,
            base.account,
            base.genesis,
            None,
            &code,
        )
        .unwrap();
        assert!(real.is_for(&code));
        assert!(!real.is_for(&other));
        assert!(RecoverySheet::decode(&real.encode()).unwrap().is_for(&code));
        // Another genesis with the real tag, as a forger would send it.
        let forged = RecoverySheet {
            genesis: LogHash::from_bytes([0x78; 32]),
            ..real.clone()
        };
        assert!(!forged.is_for(&code));
        let moved = RecoverySheet {
            account: AccountId::from_bytes([0x11; 16]),
            ..real.clone()
        };
        assert!(!moved.is_for(&code));
        // Version 3 binds neither server address, server ID nor pin; version 4 does
        // (`a_version_4_sheet_binds_the_server_address_the_server_id_and_the_pin`).
        let elsewhere = RecoverySheet {
            server_url: parse_server_url("https://other.example/").unwrap(),
            server: ServerId::from_bytes([0x41; 16]),
            pin: Some([2; 32]),
            ..real
        };
        assert!(elsewhere.is_for(&code));
    }

    fn bound(code: &RecoveryCode, url: &str, pin: Option<[u8; 32]>) -> VersionedSheet {
        let base = sheet(None);
        VersionedSheet::new(
            parse_server_url(url).unwrap(),
            base.server,
            base.account,
            base.genesis,
            pin,
            code,
        )
        .unwrap()
    }

    fn forged(real: &VersionedSheet, change: impl FnOnce(&mut RecoverySheet)) -> VersionedSheet {
        let mut sheet = real.sheet().clone();
        change(&mut sheet);
        VersionedSheet::from_parts(real.version(), sheet)
    }

    // Security review LOW 1: a mirror of the real server (real log, real server ID, a domain of
    // its own) gets a link with the real tag. In version 4 the tag covers the server address,
    // the server ID and the pin, so every swap of them fails.
    #[test]
    fn a_version_4_sheet_binds_the_server_address_the_server_id_and_the_pin() {
        let code = RecoveryCode::generate(&mut FixedEntropy::counting(0xd0, 16)).unwrap();
        let other = RecoveryCode::generate(&mut FixedEntropy::counting(0x30, 16)).unwrap();
        for pin in [None, Some([0xf0; 32])] {
            let real = bound(&code, "https://drive.example", pin);
            assert_eq!(real.version(), SheetVersion::V4);
            assert_eq!(real.encode()[0], 4);
            assert_eq!(real.verify(&code), Ok(SheetVersion::V4));
            assert_eq!(real.verify(&other), Err(WrongSheet));
            let read = VersionedSheet::decode(&real.encode()).unwrap();
            assert_eq!(read, real);
            assert_eq!(read.verify(&code), Ok(SheetVersion::V4));

            let mirror = forged(&real, |s| {
                s.server_url = parse_server_url("https://drive.example.net").unwrap();
            });
            assert_eq!(mirror.verify(&code), Err(WrongSheet));
            let other_port = forged(&real, |s| {
                s.server_url = parse_server_url("https://drive.example:8443").unwrap();
            });
            assert_eq!(other_port.verify(&code), Err(WrongSheet));
            let other_path = forged(&real, |s| {
                s.server_url = parse_server_url("https://drive.example/other/").unwrap();
            });
            assert_eq!(other_path.verify(&code), Err(WrongSheet));
            let other_server = forged(&real, |s| s.server = ServerId::from_bytes([0x41; 16]));
            assert_eq!(other_server.verify(&code), Err(WrongSheet));
            let other_genesis = forged(&real, |s| s.genesis = LogHash::from_bytes([0x78; 32]));
            assert_eq!(other_genesis.verify(&code), Err(WrongSheet));
            let other_account = forged(&real, |s| s.account = AccountId::from_bytes([0x11; 16]));
            assert_eq!(other_account.verify(&code), Err(WrongSheet));
            // Adding, dropping or swapping the pin: a pin of the mirror's own certificate.
            let swapped_pin = forged(&real, |s| {
                s.pin = match s.pin {
                    None => Some([0xf0; 32]),
                    Some(_) => None,
                };
            });
            assert_eq!(swapped_pin.verify(&code), Err(WrongSheet));
            let foreign_pin = forged(&real, |s| s.pin = Some([0x0f; 32]));
            assert_eq!(foreign_pin.verify(&code), Err(WrongSheet));
        }
    }

    // The origin is the base URL the sign-in binds (`session::base_url`): a base path with or
    // without its last `/` reaches the same endpoints and is the same origin.
    #[test]
    fn the_origin_is_the_base_url_of_the_sign_in() {
        let code = RecoveryCode::generate(&mut FixedEntropy::counting(0xd0, 16)).unwrap();
        let without = bound(&code, "https://drive.example/hd", None);
        let with = bound(&code, "https://drive.example/hd/", None);
        assert_eq!(without.sheet().anchor_tag, with.sheet().anchor_tag);
        assert_ne!(
            without.sheet().anchor_tag,
            bound(&code, "https://drive.example/", None)
                .sheet()
                .anchor_tag
        );
    }

    // A version 4 tag does not pass under version 3 nor a version 3 tag under version 4: the
    // version byte decides how the tag is checked.
    #[test]
    fn a_tag_is_checked_only_under_its_own_version() {
        let code = RecoveryCode::generate(&mut FixedEntropy::counting(0xd0, 16)).unwrap();
        let v4 = bound(&code, "https://drive.example", Some([0xf0; 32]));
        let mut as_v3 = v4.encode();
        as_v3[0] = 3;
        let read = VersionedSheet::decode(&as_v3).unwrap();
        assert_eq!(read.version(), SheetVersion::V3);
        assert_eq!(read.verify(&code), Err(WrongSheet));
        let base = sheet(None);
        let v3 = RecoverySheet::new(
            base.server_url,
            base.server,
            base.account,
            base.genesis,
            Some([0xf0; 32]),
            &code,
        )
        .unwrap();
        let mut as_v4 = v3.encode();
        as_v4[0] = 4;
        assert_eq!(
            VersionedSheet::decode(&as_v4).unwrap().verify(&code),
            Err(WrongSheet)
        );
    }

    // Sheets printed before version 4 keep working exactly as before: their tag binds account
    // and genesis only, and the caller learns from the version that a new sheet is due.
    #[test]
    fn version_3_sheets_stay_readable_and_ask_for_a_reprint() {
        let code = RecoveryCode::generate(&mut FixedEntropy::counting(0xd0, 16)).unwrap();
        let other = RecoveryCode::generate(&mut FixedEntropy::counting(0x30, 16)).unwrap();
        let base = sheet(Some([0xf0; 32]));
        let v3 = RecoverySheet::new(
            base.server_url,
            base.server,
            base.account,
            base.genesis,
            base.pin,
            &code,
        )
        .unwrap();
        let read = VersionedSheet::decode(&v3.encode()).unwrap();
        assert_eq!(read.version(), SheetVersion::V3);
        assert!(read.version().needs_reprint());
        assert!(!SheetVersion::V4.needs_reprint());
        assert_eq!(SheetVersion::CURRENT, SheetVersion::V4);
        assert_eq!(read.sheet(), &v3);
        assert_eq!(read.encode(), v3.encode());
        assert_eq!(read.verify(&code), Ok(SheetVersion::V3));
        assert_eq!(read.verify(&other), Err(WrongSheet));
        assert_eq!(
            forged(&read, |s| s.genesis = LogHash::from_bytes([0x78; 32])).verify(&code),
            Err(WrongSheet)
        );
        // Unbound in version 3, as before.
        let moved = forged(&read, |s| {
            s.server_url = parse_server_url("https://other.example/").unwrap();
            s.pin = None;
        });
        assert_eq!(moved.verify(&code), Ok(SheetVersion::V3));
    }

    #[test]
    fn versioned_sheets_are_read_strictly() {
        let code = RecoveryCode::generate(&mut FixedEntropy::counting(0xd0, 16)).unwrap();
        let bytes = bound(&code, "https://drive.example", Some([1; 32])).encode();
        for version in [0, 1, 2, 5, 0xff] {
            let mut other = bytes.clone();
            other[0] = version;
            assert_eq!(
                VersionedSheet::decode(&other),
                Err(SheetError::Version(version))
            );
        }
        // The version 3 reader stays a version 3 reader.
        assert_eq!(RecoverySheet::decode(&bytes), Err(SheetError::Version(4)));
        assert_eq!(VersionedSheet::decode(&[]), Err(SheetError::Malformed));
        assert_eq!(
            VersionedSheet::decode(&bytes[..SHEET_FIXED_LEN]),
            Err(SheetError::Malformed)
        );
        let mut flag = bytes.clone();
        flag[FLAG_AT] = 2;
        assert_eq!(VersionedSheet::decode(&flag), Err(SheetError::Malformed));
        let mut insecure = bytes[..SHEET_FIXED_LEN].to_vec();
        insecure[FLAG_AT] = 0;
        insecure.extend_from_slice(b"http://drive.example/");
        assert_eq!(VersionedSheet::decode(&insecure), Err(SheetError::Insecure));
        let mut spelled = bytes[..SHEET_FIXED_LEN].to_vec();
        spelled[FLAG_AT] = 0;
        spelled.extend_from_slice(b"https://DRIVE.example");
        assert_eq!(VersionedSheet::decode(&spelled), Err(SheetError::Malformed));
    }

    #[test]
    fn code_round_trips_and_derives_the_same_identity() {
        let code = RecoveryCode::generate(&mut OsEntropy).unwrap();
        let text = code.reveal();
        assert_eq!(text.len(), 32 + 7);
        assert_eq!(text.split('-').count(), 8);
        let parsed = RecoveryCode::parse(&text).unwrap();
        assert_eq!(parsed, code);
        assert_eq!(
            parsed.identity().unwrap().public_keys(),
            code.identity().unwrap().public_keys()
        );
        let other = RecoveryCode::generate(&mut OsEntropy).unwrap();
        assert_ne!(
            other.identity().unwrap().public_keys(),
            code.identity().unwrap().public_keys()
        );
    }

    #[test]
    fn parsing_forgives_case_spaces_and_look_alikes() {
        let code = RecoveryCode::generate(&mut FixedEntropy::counting(0, 16)).unwrap();
        let text = code.reveal().replace('-', " ").to_lowercase();
        assert_eq!(RecoveryCode::parse(&text).unwrap(), code);
        let look_alike = code.reveal().replace('0', "O").replace('1', "l");
        assert_eq!(RecoveryCode::parse(&look_alike).unwrap(), code);
    }

    #[test]
    fn typos_and_bad_codes_are_typed() {
        let code = RecoveryCode::generate(&mut FixedEntropy::counting(0, 16)).unwrap();
        let text = code.reveal().to_string();
        let mut chars: Vec<char> = text.chars().collect();
        chars[10] = if chars[10] == '2' { '3' } else { '2' };
        let typo: String = chars.into_iter().collect();
        assert_eq!(RecoveryCode::parse(&typo), Err(CodeError::Checksum));
        assert_eq!(RecoveryCode::parse(&text[..20]), Err(CodeError::Format));
        assert_eq!(
            RecoveryCode::parse(&format!("{text}0")),
            Err(CodeError::Format)
        );
        assert_eq!(
            RecoveryCode::parse(&text.replacen(&text[..1], "U", 1)),
            Err(CodeError::Format)
        );
        assert!(matches!(
            RecoveryCode::parse(&format!("2{}", &text[1..])),
            Err(CodeError::Version(_))
        ));
    }

    // Codes printed by older apps (version 1) keep working, and both versions stand for the same
    // recovery device; only version 2 insists on the tag when the sheet is missing.
    #[test]
    fn both_code_versions_are_read_and_derive_the_same_device() {
        let new = RecoveryCode::generate(&mut FixedEntropy::counting(0xd0, 16)).unwrap();
        assert_eq!(new.version(), CodeVersion::V2);
        assert!(new.version().needs_tag());
        let old = new.in_version(CodeVersion::V1);
        assert_eq!(old.reveal().len(), new.reveal().len());
        assert_ne!(old.reveal().as_str(), new.reveal().as_str());
        let read = RecoveryCode::parse(&old.reveal()).unwrap();
        assert_eq!(read.version(), CodeVersion::V1);
        assert!(!read.version().needs_tag());
        assert_eq!(read, old);
        assert_ne!(read, new, "the version is part of the code");
        assert_eq!(read.device_id().unwrap(), new.device_id().unwrap());
        assert_eq!(
            read.identity().unwrap().public_keys(),
            new.identity().unwrap().public_keys()
        );
        assert_eq!(RecoveryCode::parse(&new.reveal()).unwrap(), new);
    }

    // The version byte is under the checksum: a version 2 code whose byte was changed to
    // version 1 is a typo, and a later version is named as such.
    #[test]
    fn the_code_version_cannot_be_swapped() {
        let entropy = [7u8; ENTROPY_LEN];
        let mut payload = vec![CodeVersion::V1.byte()];
        payload.extend_from_slice(&entropy);
        payload.extend_from_slice(&checksum(LABEL_CODE, CodeVersion::V2.byte(), &entropy));
        let bits: String = payload.iter().map(|b| format!("{b:08b}")).collect();
        let swapped: String = (0..CHARS)
            .map(|i| usize::from_str_radix(&bits[i * 5..i * 5 + 5], 2).unwrap())
            .map(|v| char::from(ALPHABET[v]))
            .collect();
        assert_eq!(RecoveryCode::parse(&swapped), Err(CodeError::Checksum));
        let later = encode_code(LABEL_CODE, 3, &entropy);
        assert_eq!(RecoveryCode::parse(&later), Err(CodeError::Version(3)));
    }

    #[test]
    fn debug_hides_the_code() {
        let code = RecoveryCode::generate(&mut OsEntropy).unwrap();
        assert_eq!(format!("{code:?}"), "RecoveryCode(..)");
    }
}
