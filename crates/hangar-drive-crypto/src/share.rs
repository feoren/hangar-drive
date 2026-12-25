//! Share links for single files (ADR 0001, amendment 2026-12-25): a copy of one file, encrypted
//! anew under the secret of its link and never under a folder key, for a recipient who opens it
//! in a browser. The wire types are in [`hangar_drive_protocol::share`].
//!
//! # Link
//!
//! ```text
//! link = <public URL of the server, ending in "/"> || "s#" || kind || base64url(S)
//! kind = "1": no password; "2": reserved for links with a password, refused today
//! S    = 32 random bytes, drawn anew for every link; 43 characters, one spelling
//! ```
//!
//! A browser never sends what stands behind the `#`, so the server does not learn `S`.
//! [`ShareSecret::link`] makes links only for `https` (or the local machine): browsers offer
//! WebCrypto nowhere else, and over plain HTTP anyone on the way could change the page.
//!
//! # Keys
//!
//! ```text
//! k(label, n) = HKDF-SHA256(salt none, ikm = S, info = field(label) || field(kind, u8 = 1), n bytes)
//! share_id = k("hangar-drive/v1/share-id", 16)           public, names the share on the server
//! A        = k("hangar-drive/v1/share-access", 32)       access token; the server stores SHA-256(A)
//! K_head   = k("hangar-drive/v1/share-head-key", 32)
//! K_part   = k("hangar-drive/v1/share-part-key", 32)
//! ```
//!
//! The kind is part of every derivation, so a link of one kind never opens as another: a later
//! password link whose first character someone changes to `1` leads nowhere.
//!
//! **Rule for changes:** every change to a derivation, the head or the parts gets a new character
//! for the kind, and with it its own keys. A page or an app then never reads a share by the
//! rules of another format. The version byte in the AADs does not replace this.
//!
//! # Parts and head (format version 1)
//!
//! ```text
//! content = file || zeros, to padme(max(size, 1)) bytes, cut into parts of 4 MiB (the last is shorter)
//! part_i  = nonce (12 random bytes) || AES-256-GCM(K_part, nonce, content_i, aad)      i from 0
//! aad     = field("hangar-drive/v1/share-part") || field(0x01) || field(share_id)
//!           || field(i, u32) || field(part count, u32) || field(SHA-256(head as sealed))
//!
//! head    = nonce (12 random bytes) || AES-256-GCM(K_head, nonce, plain, aad)
//! plain   = exact size (u64) || part count (u32) || name length (u16) || name (UTF-8) || zeros, to 1038 bytes
//! aad     = field("hangar-drive/v1/share-head") || field(0x01) || field(share_id)
//! ```
//!
//! - **AES-256-GCM** and not the XChaCha20-Poly1305 of the rest of this crate, because it is what
//!   browsers bring along. Its 96-bit nonces are random and not the part number: a part that is
//!   sealed twice (an upload that is tried again after the file changed) would otherwise use one
//!   nonce for two contents, which breaks GCM. The keys belong to one link. A share has at most
//!   2^18 parts, but every retry seals again: up to 2^20 seals, four of every part of the largest
//!   share, two nonces meet with a probability below 2^-56.
//! - **Order and end:** a part opens only at its own place, with the part count of the head and
//!   under the very head it was sealed for, so the server cannot swap, repeat or leave out parts,
//!   nor pair parts with another head of the same link. The recipient takes size and part count
//!   from the head only, never from the server's reply. Parts are therefore sealed after the
//!   head, and a head that is sealed again needs all parts anew.
//! - **Strict:** the part count must follow from the size, every part has exactly its length and
//!   the padding is zeros only.
//! - **Name:** always padded to the same length, so the head shows nothing. It is a
//!   valid entry name, not a safe one to print: control and bidirectional characters are left as
//!   they are, and whoever shows the name must deal with them.
//!
//! # Note for the owner
//!
//! ```text
//! K_note = HKDF-SHA256(ikm = FK_f,g, info = field("hangar-drive/v1/share-note-key") || field(f) || field(g, u32))
//! note   = 0x01 || g (u32) || nonce (24 random bytes) || XChaCha20-Poly1305(K_note, nonce, padded, aad)
//! padded = length (u64) || plain || zeros, to the next multiple of 1024 bytes
//! plain  = S (32) || field(name) || count (u16) || count x field(directory name)
//! aad    = field("hangar-drive/v1/share-note") || field(0x01) || field(account) || field(f)
//!          || field(g, u32) || field(share_id)
//! ```
//!
//! With it every device of the account can list its links and show them again. The padding is
//! coarser than Padmé, which keeps lengths below 1 KiB nearly exact and would show the server
//! about how long name and path are. Opening derives `share_id` from `S` again and refuses a
//! note that belongs to another share.
//!
//! # Limits
//!
//! Everything here is symmetric: whoever holds the link can open the file and could also make
//! another file for the same link, which only the server can put in place. Every device that
//! holds the folder key can read `S`, so a removed device may still know the links that existed
//! while it was part of the account; ending such a link is the only way to close it. The page
//! that decrypts comes from the server (ADR 0001).

use std::fmt;

use aes_gcm::aead::AeadInOut;
use aes_gcm::{Aes256Gcm, Nonce, Tag};
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use hangar_drive_protocol::ids::{
    base64url, from_base64url, AccountId, FolderId, Generation, ShareAccessHash, ShareAccessToken,
    ShareId,
};
use hangar_drive_protocol::name::{check_name, NameError, MAX_NAME_LEN};
use hangar_drive_protocol::share::{
    share_part_content_len, share_part_count, MAX_SHARE_NOTE_PADDED, SHARE_HEAD_LEN,
    SHARE_NOTE_BLOCK, SHARE_NOTE_OVERHEAD, SHARE_PART_OVERHEAD,
};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::encoding::{constant_time_eq, hkdf, sha256, Reader, Writer};
use crate::entropy::{Entropy, EntropyError};
use crate::folder_keys::FolderKeyRing;
use crate::object::padme;
use crate::pairing::parse_server_url;
use crate::session::base_url;

const LABEL_ID: &[u8] = b"hangar-drive/v1/share-id";
const LABEL_ACCESS: &[u8] = b"hangar-drive/v1/share-access";
const LABEL_HEAD_KEY: &[u8] = b"hangar-drive/v1/share-head-key";
const LABEL_PART_KEY: &[u8] = b"hangar-drive/v1/share-part-key";
const LABEL_HEAD: &[u8] = b"hangar-drive/v1/share-head";
const LABEL_PART: &[u8] = b"hangar-drive/v1/share-part";
const LABEL_NOTE_KEY: &[u8] = b"hangar-drive/v1/share-note-key";
const LABEL_NOTE: &[u8] = b"hangar-drive/v1/share-note";

const FORMAT_VERSION: u8 = 1;
/// The kind of a link without a password, as key derivations carry it.
const KIND_PLAIN: u8 = 1;
const SECRET_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const NOTE_NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
const HEAD_PLAIN_LEN: usize = 8 + 4 + 2 + MAX_NAME_LEN;

// The lengths the server checks are the ones of these formats.
const _: () = assert!(SHARE_HEAD_LEN == NONCE_LEN + HEAD_PLAIN_LEN + TAG_LEN);
const _: () = assert!(SHARE_PART_OVERHEAD == NONCE_LEN + TAG_LEN);
const _: () = assert!(SHARE_NOTE_OVERHEAD == 1 + 4 + NOTE_NONCE_LEN + TAG_LEN);

/// Why the part of a link behind the `#` was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum LinkError {
    /// Not a link of this format: cut off, extended or misspelled.
    #[error("the share link is incomplete or malformed")]
    Malformed,
    /// A link with a password, which this version cannot open.
    #[error("share links with a password are not supported")]
    Password,
    /// A kind of link this version does not know.
    #[error("the share link is of an unknown kind")]
    Kind,
}

/// Why something of a share was not sealed or did not open.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ShareError {
    /// The server's public address cannot carry a link: not `https` or not an address.
    #[error("the server address cannot be used for share links")]
    Address,
    /// Larger than a share or a note may be.
    #[error("too large for a share")]
    TooLarge,
    /// The file's or a directory's name is no valid entry name.
    #[error(transparent)]
    Name(#[from] NameError),
    /// A part the share does not have.
    #[error("the share has no part {0}")]
    NoSuchPart(u32),
    /// Not the length this part or head has.
    #[error("a part of the share has the wrong length")]
    Length,
    /// The AEAD refused: another link, place, part count, account, folder or share, or changed.
    #[error("the share does not decrypt")]
    Decrypt,
    /// Decrypted, but not of this format: a part count that does not follow from the size, or
    /// padding that is not zeros.
    #[error("the share is malformed")]
    Malformed,
    /// A note format version this crate does not know.
    #[error("share note version {0} is not supported")]
    Version(u8),
    /// The ring has no key of the note's generation.
    #[error("the folder key ring has no generation {0}")]
    UnknownGeneration(u32),
    /// The note holds the secret of another share.
    #[error("the note belongs to another share")]
    OtherShare,
    /// Key derivation or the cipher failed (not expected).
    #[error("share key setup failed")]
    Key,
    /// No randomness.
    #[error(transparent)]
    Entropy(#[from] EntropyError),
}

/// The secret `S` of one link. Wiped on drop, never printed.
#[derive(Clone)]
pub struct ShareSecret(Zeroizing<[u8; SECRET_LEN]>);

impl fmt::Debug for ShareSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ShareSecret(..)")
    }
}

impl ShareSecret {
    /// A secret for a new link.
    pub fn generate(entropy: &mut impl Entropy) -> Result<Self, EntropyError> {
        let mut secret = Zeroizing::new([0u8; SECRET_LEN]);
        entropy.fill(secret.as_mut())?;
        Ok(Self(secret))
    }

    /// The link for a server with this public address. Whoever has the link has the file.
    pub fn link(&self, public_url: &str) -> Result<Zeroizing<String>, ShareError> {
        let url = parse_server_url(public_url).map_err(|_| ShareError::Address)?;
        let base = base_url(&url);
        let secret = Zeroizing::new(base64url(self.0.as_ref()));
        // Room for everything at once: a string that grows leaves copies of the secret behind.
        let mut link = Zeroizing::new(String::with_capacity(base.len() + 3 + secret.len()));
        link.push_str(&base);
        link.push_str("s#1");
        link.push_str(&secret);
        Ok(link)
    }

    /// Reads what stands behind the `#` of a link. Only the exact spelling is accepted.
    pub fn from_fragment(fragment: &str) -> Result<Self, LinkError> {
        let secret = match fragment.as_bytes().first() {
            Some(b'1') => fragment.get(1..).ok_or(LinkError::Malformed)?,
            Some(b'2') => return Err(LinkError::Password),
            Some(_) => return Err(LinkError::Kind),
            None => return Err(LinkError::Malformed),
        };
        let bytes = Zeroizing::new(from_base64url(secret).ok_or(LinkError::Malformed)?);
        Self::from_slice(&bytes).ok_or(LinkError::Malformed)
    }

    fn from_slice(bytes: &[u8]) -> Option<Self> {
        let mut secret = Zeroizing::new([0u8; SECRET_LEN]);
        if bytes.len() != SECRET_LEN {
            return None;
        }
        secret.copy_from_slice(bytes);
        Some(Self(secret))
    }

    /// Everything derived from the secret.
    pub fn keys(&self) -> Result<ShareKeys, ShareError> {
        Ok(ShareKeys {
            id: self.id()?,
            access: self.derive(LABEL_ACCESS)?,
            k_head: self.derive(LABEL_HEAD_KEY)?,
            k_part: self.derive(LABEL_PART_KEY)?,
        })
    }

    fn id(&self) -> Result<ShareId, ShareError> {
        Ok(ShareId::from_bytes(*self.derive::<16>(LABEL_ID)?))
    }

    fn derive<const N: usize>(&self, label: &[u8]) -> Result<Zeroizing<[u8; N]>, ShareError> {
        let mut info = Writer::new();
        info.field(label).field_u8(KIND_PLAIN);
        hkdf::<N>(self.0.as_ref(), &info.into_bytes()).ok_or(ShareError::Key)
    }
}

/// SHA-256 of an access token, the only form the server stores.
pub fn access_hash(token: &ShareAccessToken) -> ShareAccessHash {
    ShareAccessHash::from_bytes(sha256(token.expose()))
}

/// Server side: whether `token` is the one stored as `stored`, in constant time.
pub fn access_matches(token: &ShareAccessToken, stored: &ShareAccessHash) -> bool {
    constant_time_eq(access_hash(token).as_bytes(), stored.as_bytes())
}

/// Server side: whether `bytes` can be the padded length of a share: a Padmé length of at least
/// one byte, within the part limit.
pub fn padded_len_fits(bytes: u64) -> bool {
    share_part_count(bytes).is_some() && padme(bytes) == Some(bytes)
}

/// How a file of one size lies in its share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShareLayout {
    size: u64,
    padded: u64,
    parts: u32,
}

impl ShareLayout {
    /// The layout of a file of `size` bytes.
    pub fn of(size: u64) -> Result<Self, ShareError> {
        let padded = padme(size.max(1)).ok_or(ShareError::TooLarge)?;
        let parts = share_part_count(padded).ok_or(ShareError::TooLarge)?;
        Ok(Self {
            size,
            padded,
            parts,
        })
    }

    /// The file's exact size.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Padded content bytes of all parts, the `bytes` of the request that creates the share.
    pub fn padded(&self) -> u64 {
        self.padded
    }

    /// The number of parts, at least 1.
    pub fn parts(&self) -> u32 {
        self.parts
    }

    /// Bytes of the file in part `part`: less than the part holds where the padding starts, and
    /// 0 in a part of padding only.
    pub fn file_len(&self, part: u32) -> Result<usize, ShareError> {
        let len = self.content_len(part)?;
        let start = u64::from(part).saturating_mul(hangar_drive_protocol::share::SHARE_PART_SIZE);
        Ok(usize::try_from(self.size.saturating_sub(start)).map_or(len, |rest| rest.min(len)))
    }

    /// Bytes of part `part` with its padding, before sealing.
    fn content_len(&self, part: u32) -> Result<usize, ShareError> {
        share_part_content_len(self.padded, part).ok_or(ShareError::NoSuchPart(part))
    }
}

/// What the head of a share says about its file.
#[derive(Clone, PartialEq, Eq)]
pub struct ShareHead {
    name: String,
    layout: ShareLayout,
}

impl fmt::Debug for ShareHead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShareHead")
            .field("layout", &self.layout)
            .finish_non_exhaustive()
    }
}

impl ShareHead {
    /// The head of a file with this name and size.
    pub fn new(name: impl Into<String>, size: u64) -> Result<Self, ShareError> {
        let name = name.into();
        check_name(&name)?;
        Ok(Self {
            name,
            layout: ShareLayout::of(size)?,
        })
    }

    /// The file's name. Not safe to print as it is (module docs).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The file's size and parts.
    pub fn layout(&self) -> ShareLayout {
        self.layout
    }

    fn encode(&self) -> Result<Zeroizing<Vec<u8>>, ShareError> {
        let mut w = Writer::with_capacity(HEAD_PLAIN_LEN);
        w.u64(self.layout.size)
            .u32(self.layout.parts)
            .u16(u16::try_from(self.name.len()).map_err(|_| NameError::TooLong)?)
            .raw(self.name.as_bytes());
        let mut plain = Zeroizing::new(w.into_bytes());
        plain.resize(HEAD_PLAIN_LEN, 0);
        Ok(plain)
    }

    fn decode(plain: &[u8]) -> Result<Self, ShareError> {
        let mut r = Reader::new(plain);
        let size = r.u64().ok_or(ShareError::Malformed)?;
        let parts = r.u32().ok_or(ShareError::Malformed)?;
        let name_len = usize::from(r.u16().ok_or(ShareError::Malformed)?);
        let name = r.raw_slice(name_len).ok_or(ShareError::Malformed)?;
        let padding = r.raw_slice(r.remaining()).ok_or(ShareError::Malformed)?;
        let name = std::str::from_utf8(name).map_err(|_| ShareError::Malformed)?;
        let head = Self::new(name, size)?;
        if head.layout.parts != parts || padding.iter().any(|&b| b != 0) {
            return Err(ShareError::Malformed);
        }
        Ok(head)
    }
}

/// A head as it was sealed: what its parts are sealed and opened with. Only
/// [`ShareKeys::open_head`] makes one, so its bytes and its contents always belong together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedHead {
    head: ShareHead,
    /// SHA-256 of the sealed bytes, which every part names in its AAD.
    sealed_hash: [u8; 32],
}

impl OpenedHead {
    /// What the head says about the file.
    pub fn head(&self) -> &ShareHead {
        &self.head
    }

    /// The file's size and parts.
    pub fn layout(&self) -> ShareLayout {
        self.head.layout
    }
}

/// The keys of one link. Wiped on drop, never printed.
pub struct ShareKeys {
    id: ShareId,
    access: Zeroizing<[u8; 32]>,
    k_head: Zeroizing<[u8; 32]>,
    k_part: Zeroizing<[u8; 32]>,
}

impl fmt::Debug for ShareKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShareKeys")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl ShareKeys {
    /// The share's public ID.
    pub fn id(&self) -> &ShareId {
        &self.id
    }

    /// The token the public calls ask for. The owner's app hands the server only its
    /// [`access_hash`].
    pub fn access_token(&self) -> ShareAccessToken {
        ShareAccessToken::from_bytes(*self.access)
    }

    /// Seals the head.
    pub fn seal_head(
        &self,
        head: &ShareHead,
        entropy: &mut impl Entropy,
    ) -> Result<Vec<u8>, ShareError> {
        seal_gcm(
            &self.k_head,
            &self.head_aad(),
            &head.encode()?,
            HEAD_PLAIN_LEN,
            entropy,
        )
    }

    /// Opens a sealed head: the one the server sent, or the owner's own before its parts are
    /// sealed (also after an interruption, from the bytes that were kept).
    pub fn open_head(&self, sealed: &[u8]) -> Result<OpenedHead, ShareError> {
        let plain = open_gcm(&self.k_head, &self.head_aad(), sealed, HEAD_PLAIN_LEN)?;
        Ok(OpenedHead {
            head: ShareHead::decode(&plain)?,
            sealed_hash: sha256(sealed),
        })
    }

    /// Seals part `part` of the file `head` describes. `file` is the part's piece of the file,
    /// exactly [`ShareLayout::file_len`] bytes; the padding is added here.
    ///
    /// Every part of a share must come from one state of the file: the format proves the place
    /// of a part, not that the file did not change between two of them.
    pub fn seal_part(
        &self,
        head: &OpenedHead,
        part: u32,
        file: &[u8],
        entropy: &mut impl Entropy,
    ) -> Result<Vec<u8>, ShareError> {
        let layout = head.layout();
        let len = layout.content_len(part)?;
        if file.len() != layout.file_len(part)? {
            return Err(ShareError::Length);
        }
        let aad = self.part_aad(head, part);
        seal_gcm(&self.k_part, &aad, file, len, entropy)
    }

    /// Opens part `part` of the share with this head: the part's piece of the file, without
    /// padding.
    pub fn open_part(
        &self,
        head: &OpenedHead,
        part: u32,
        sealed: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, ShareError> {
        let layout = head.layout();
        let len = layout.content_len(part)?;
        let aad = self.part_aad(head, part);
        let mut content = open_gcm(&self.k_part, &aad, sealed, len)?;
        let file_len = layout.file_len(part)?;
        if content.iter().skip(file_len).any(|&b| b != 0) {
            return Err(ShareError::Malformed);
        }
        content.truncate(file_len);
        Ok(content)
    }

    fn head_aad(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.field(LABEL_HEAD)
            .field_u8(FORMAT_VERSION)
            .field(self.id.as_bytes());
        w.into_bytes()
    }

    fn part_aad(&self, head: &OpenedHead, part: u32) -> Vec<u8> {
        let mut w = Writer::new();
        w.field(LABEL_PART)
            .field_u8(FORMAT_VERSION)
            .field(self.id.as_bytes())
            .field_u32(part)
            .field_u32(head.layout().parts)
            .field(&head.sealed_hash);
        w.into_bytes()
    }
}

/// `nonce || ciphertext || tag` of `plain` with zeros up to `len` bytes. Encrypts in the buffer it
/// returns, so no second copy of the plaintext is made.
fn seal_gcm(
    key: &[u8; 32],
    aad: &[u8],
    plain: &[u8],
    len: usize,
    entropy: &mut impl Entropy,
) -> Result<Vec<u8>, ShareError> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| ShareError::Key)?;
    let mut nonce = [0u8; NONCE_LEN];
    entropy.fill(&mut nonce)?;
    let mut out = Vec::with_capacity(NONCE_LEN + len + TAG_LEN);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(plain);
    out.resize(NONCE_LEN + len, 0);
    let tag = cipher
        .encrypt_inout_detached(&Nonce::from(nonce), aad, (&mut out[NONCE_LEN..]).into())
        .map_err(|_| ShareError::Key)?;
    out.extend_from_slice(&tag);
    Ok(out)
}

/// Opens what [`seal_gcm`] made of exactly `len` bytes.
fn open_gcm(
    key: &[u8; 32],
    aad: &[u8],
    sealed: &[u8],
    len: usize,
) -> Result<Zeroizing<Vec<u8>>, ShareError> {
    let mut r = Reader::new(sealed);
    let nonce: [u8; NONCE_LEN] = r.raw().ok_or(ShareError::Length)?;
    let ciphertext = r.raw_slice(len).ok_or(ShareError::Length)?;
    let tag: [u8; TAG_LEN] = r.raw().ok_or(ShareError::Length)?;
    r.finish().ok_or(ShareError::Length)?;
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| ShareError::Key)?;
    let mut plain = Zeroizing::new(ciphertext.to_vec());
    cipher
        .decrypt_inout_detached(
            &Nonce::from(nonce),
            aad,
            plain.as_mut_slice().into(),
            &Tag::from(tag),
        )
        .map_err(|_| ShareError::Decrypt)?;
    Ok(plain)
}

/// What the account's own devices know about a share (module docs, "Note for the owner").
#[derive(Clone)]
pub struct ShareNote {
    secret: ShareSecret,
    name: String,
    dir: Vec<String>,
}

impl fmt::Debug for ShareNote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ShareNote(..)")
    }
}

impl ShareNote {
    /// The note of the link with `secret` for the file `name` in the directory `dir` of its
    /// folder (one entry per level, empty for the folder's root).
    pub fn new(
        secret: ShareSecret,
        name: impl Into<String>,
        dir: Vec<String>,
    ) -> Result<Self, ShareError> {
        let name = name.into();
        for part in dir.iter().chain([&name]) {
            check_name(part)?;
        }
        Ok(Self { secret, name, dir })
    }

    /// The link's secret, to show the link again.
    pub fn secret(&self) -> &ShareSecret {
        &self.secret
    }

    /// The file's name when the link was made.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The file's directory in its folder when the link was made.
    pub fn dir(&self) -> &[String] {
        &self.dir
    }

    /// Seals the note under the key of `generation` of the folder's ring, the one new objects
    /// use ([`crate::folder_keys::writable_generation`]).
    pub fn seal(
        &self,
        account: &AccountId,
        ring: &FolderKeyRing,
        generation: Generation,
        entropy: &mut impl Entropy,
    ) -> Result<Vec<u8>, ShareError> {
        let id = self.secret.id()?;
        seal_note_plain(account, ring, generation, &id, &self.encode()?, entropy)
    }

    /// Opens the note the server lists for `share`.
    pub fn open(
        account: &AccountId,
        ring: &FolderKeyRing,
        share: &ShareId,
        sealed: &[u8],
    ) -> Result<Self, ShareError> {
        let mut r = Reader::new(sealed);
        let version = r.u8().ok_or(ShareError::Length)?;
        if version != FORMAT_VERSION {
            return Err(ShareError::Version(version));
        }
        let generation = Generation(r.u32().ok_or(ShareError::Length)?);
        let nonce: [u8; NOTE_NONCE_LEN] = r.raw().ok_or(ShareError::Length)?;
        let ciphertext = r.raw_slice(r.remaining()).ok_or(ShareError::Length)?;
        if ciphertext.len() > MAX_SHARE_NOTE_PADDED + TAG_LEN {
            return Err(ShareError::Length);
        }
        let padded = Zeroizing::new(
            note_cipher(ring, generation)?
                .decrypt(
                    &XNonce::from(nonce),
                    Payload {
                        msg: ciphertext,
                        aad: &note_aad(account, ring.folder(), generation, share),
                    },
                )
                .map_err(|_| ShareError::Decrypt)?,
        );
        let note = Self::decode(&padded)?;
        if !constant_time_eq(note.secret.id()?.as_bytes(), share.as_bytes()) {
            return Err(ShareError::OtherShare);
        }
        Ok(note)
    }

    /// The padded plaintext. It is sized before it is written, so the secret is never left behind
    /// in a buffer that grew.
    fn encode(&self) -> Result<Zeroizing<Vec<u8>>, ShareError> {
        let len = self
            .dir
            .iter()
            .fold(SECRET_LEN + 4 + self.name.len() + 2, |sum, part| {
                sum.saturating_add(4 + part.len())
            });
        let padded = note_padded_len(len).ok_or(ShareError::TooLarge)?;
        let mut w = Writer::with_capacity(padded);
        w.u64(u64::try_from(len).map_err(|_| ShareError::TooLarge)?)
            .raw(self.secret.0.as_ref())
            .field(self.name.as_bytes())
            .u16(u16::try_from(self.dir.len()).map_err(|_| ShareError::TooLarge)?);
        for part in &self.dir {
            w.field(part.as_bytes());
        }
        let mut plain = Zeroizing::new(w.into_bytes());
        plain.resize(padded, 0);
        Ok(plain)
    }

    fn decode(padded: &[u8]) -> Result<Self, ShareError> {
        let mut r = Reader::new(padded);
        let len = r
            .u64()
            .and_then(|len| usize::try_from(len).ok())
            .ok_or(ShareError::Malformed)?;
        let plain = r.raw_slice(len).ok_or(ShareError::Malformed)?;
        let padding = r.raw_slice(r.remaining()).ok_or(ShareError::Malformed)?;
        if note_padded_len(len) != Some(padded.len()) || padding.iter().any(|&b| b != 0) {
            return Err(ShareError::Malformed);
        }
        let mut r = Reader::new(plain);
        let secret = r
            .raw_slice(SECRET_LEN)
            .and_then(ShareSecret::from_slice)
            .ok_or(ShareError::Malformed)?;
        let text = |r: &mut Reader<'_>| -> Result<String, ShareError> {
            let bytes = r.field().ok_or(ShareError::Malformed)?;
            let text = std::str::from_utf8(bytes).map_err(|_| ShareError::Malformed)?;
            Ok(text.to_owned())
        };
        let name = text(&mut r)?;
        let count = r.u16().ok_or(ShareError::Malformed)?;
        let dir = (0..count)
            .map(|_| text(&mut r))
            .collect::<Result<Vec<_>, _>>()?;
        r.finish().ok_or(ShareError::Malformed)?;
        Self::new(secret, name, dir)
    }
}

/// The padded length of a note's plaintext of `len` bytes; `None` above the limit.
fn note_padded_len(len: usize) -> Option<usize> {
    let padded = len
        .checked_add(8)?
        .checked_next_multiple_of(SHARE_NOTE_BLOCK)?;
    (padded <= MAX_SHARE_NOTE_PADDED).then_some(padded)
}

/// Seals the padded plaintext of a note.
fn seal_note_plain(
    account: &AccountId,
    ring: &FolderKeyRing,
    generation: Generation,
    share: &ShareId,
    padded: &[u8],
    entropy: &mut impl Entropy,
) -> Result<Vec<u8>, ShareError> {
    let mut nonce = [0u8; NOTE_NONCE_LEN];
    entropy.fill(&mut nonce)?;
    let ciphertext = note_cipher(ring, generation)?
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: padded,
                aad: &note_aad(account, ring.folder(), generation, share),
            },
        )
        .map_err(|_| ShareError::Key)?;
    let mut w = Writer::with_capacity(SHARE_NOTE_OVERHEAD + padded.len());
    w.u8(FORMAT_VERSION)
        .u32(generation.0)
        .raw(&nonce)
        .raw(&ciphertext);
    Ok(w.into_bytes())
}

fn note_cipher(
    ring: &FolderKeyRing,
    generation: Generation,
) -> Result<XChaCha20Poly1305, ShareError> {
    let key = ring
        .get(generation)
        .ok_or(ShareError::UnknownGeneration(generation.0))?;
    let mut info = Writer::new();
    info.field(LABEL_NOTE_KEY)
        .field(ring.folder().as_bytes())
        .field_u32(generation.0);
    let key = hkdf::<32>(key.bytes(), &info.into_bytes()).ok_or(ShareError::Key)?;
    XChaCha20Poly1305::new_from_slice(key.as_ref()).map_err(|_| ShareError::Key)
}

fn note_aad(
    account: &AccountId,
    folder: &FolderId,
    generation: Generation,
    share: &ShareId,
) -> Vec<u8> {
    let mut w = Writer::new();
    w.field(LABEL_NOTE)
        .field_u8(FORMAT_VERSION)
        .field(account.as_bytes())
        .field(folder.as_bytes())
        .field_u32(generation.0)
        .field(share.as_bytes());
    w.into_bytes()
}

/// Seals plaintexts without the checks of this module, so the fuzz target reaches the readers
/// behind the ciphers. Only with the feature `fuzzing`, which nothing but the fuzz package sets.
#[cfg(feature = "fuzzing")]
pub mod fuzzing {
    use super::*;

    /// Seals `data`, cut or filled with zeros to the length of a head. Also returns that plaintext.
    pub fn seal_head(
        keys: &ShareKeys,
        data: &[u8],
        entropy: &mut impl Entropy,
    ) -> Result<(Vec<u8>, Vec<u8>), ShareError> {
        let mut plain = data.to_vec();
        plain.resize(HEAD_PLAIN_LEN, 0);
        let aad = keys.head_aad();
        let sealed = seal_gcm(&keys.k_head, &aad, &plain, HEAD_PLAIN_LEN, entropy)?;
        Ok((sealed, plain))
    }

    /// The plaintext a head is written as.
    pub fn head_plain(head: &ShareHead) -> Result<Zeroizing<Vec<u8>>, ShareError> {
        head.encode()
    }

    /// Seals `padded` as the note of `share`.
    pub fn seal_note(
        account: &AccountId,
        ring: &FolderKeyRing,
        share: &ShareId,
        padded: &[u8],
        entropy: &mut impl Entropy,
    ) -> Result<Vec<u8>, ShareError> {
        seal_note_plain(account, ring, Generation(1), share, padded, entropy)
    }

    /// A note's plaintext with the right length, secret and padding and with `rest` where name
    /// and directories stand. `None` if it is too long.
    pub fn note_with(secret: &ShareSecret, rest: &[u8]) -> Option<Vec<u8>> {
        let len = SECRET_LEN.checked_add(rest.len())?;
        let padded = note_padded_len(len)?;
        let mut plain = u64::try_from(len).ok()?.to_be_bytes().to_vec();
        plain.extend_from_slice(secret.0.as_ref());
        plain.extend_from_slice(rest);
        plain.resize(padded, 0);
        Some(plain)
    }

    /// The plaintext a note is written as.
    pub fn note_plain(note: &ShareNote) -> Result<Zeroizing<Vec<u8>>, ShareError> {
        note.encode()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entropy::{FixedEntropy, OsEntropy};
    use hangar_drive_protocol::api::RequestError;
    use hangar_drive_protocol::ids::Blob;
    use hangar_drive_protocol::share::{share_part_len, ShareCreateRequest, SHARE_PART_SIZE};

    const ACCOUNT: AccountId = AccountId::from_bytes([1; 16]);
    const FOLDER: FolderId = FolderId::from_bytes([3; 16]);
    const URL: &str = "https://drive.example";

    fn secret(start: u8) -> ShareSecret {
        ShareSecret::generate(&mut FixedEntropy::counting(start, SECRET_LEN)).unwrap()
    }

    fn keys(start: u8) -> ShareKeys {
        secret(start).keys().unwrap()
    }

    /// The opened head of a file of `size` bytes, sealed anew.
    fn head(keys: &ShareKeys, size: u64) -> OpenedHead {
        let head = ShareHead::new("plan.pdf", size).unwrap();
        keys.open_head(&keys.seal_head(&head, &mut OsEntropy).unwrap())
            .unwrap()
    }

    /// Every part of `file`, sealed.
    fn seal_all(keys: &ShareKeys, head: &OpenedHead, file: &[u8]) -> Vec<Vec<u8>> {
        let layout = head.layout();
        let mut rest = file;
        let parts = (0..layout.parts())
            .map(|i| {
                let (piece, tail) = rest.split_at(layout.file_len(i).unwrap());
                rest = tail;
                keys.seal_part(head, i, piece, &mut OsEntropy).unwrap()
            })
            .collect();
        assert!(rest.is_empty());
        parts
    }

    #[test]
    fn links_have_one_spelling_and_carry_the_secret_behind_the_hash() {
        let secret = secret(7);
        let link = secret.link(URL).unwrap();
        let (address, fragment) = link.split_once('#').unwrap();
        assert_eq!(address, "https://drive.example/s");
        assert_eq!(fragment.len(), 44);
        let back = ShareSecret::from_fragment(fragment).unwrap();
        assert_eq!(*back.0, *secret.0);
        assert!(secret
            .link("https://example.org/drive")
            .unwrap()
            .starts_with("https://example.org/drive/s#1"));
        // Browsers have no WebCrypto on a page that came over plain HTTP.
        for bad in ["http://drive.example", "http://192.168.1.2:8080", "drive"] {
            assert_eq!(secret.link(bad).unwrap_err(), ShareError::Address, "{bad}");
        }
        assert!(secret.link("http://localhost:8080").is_ok());

        let text = &fragment[1..];
        for (bad, error) in [
            (String::new(), LinkError::Malformed),
            ("1".to_owned(), LinkError::Malformed),
            (format!("1{}", &text[..42]), LinkError::Malformed),
            (format!("1{text}A"), LinkError::Malformed),
            (format!("1{text}="), LinkError::Malformed),
            // The last character has two unused bits, which must be zero.
            (format!("1{}B", "A".repeat(42)), LinkError::Malformed),
            (format!("2{text}"), LinkError::Password),
            (format!("3{text}"), LinkError::Kind),
            (text.to_owned(), LinkError::Kind),
            (format!("\u{e9}{text}"), LinkError::Kind),
        ] {
            assert_eq!(ShareSecret::from_fragment(&bad).unwrap_err(), error);
        }
    }

    #[test]
    fn everything_derived_from_a_secret_differs() {
        let k = keys(1);
        assert_ne!(*k.k_head, *k.k_part);
        assert_ne!(*k.access, *k.k_head);
        assert_ne!(*k.access, *k.k_part);
        assert_ne!(k.id.as_bytes()[..], k.access[..16]);
        let other = keys(2);
        assert_ne!(k.id, other.id);
        let stored = access_hash(&k.access_token());
        assert!(access_matches(&k.access_token(), &stored));
        assert!(!access_matches(&other.access_token(), &stored));
        // The stored hash is not the token.
        assert_ne!(stored.as_bytes(), k.access_token().expose());
    }

    #[test]
    fn files_of_every_edge_size_come_back() {
        let part = usize::try_from(SHARE_PART_SIZE).unwrap();
        let k = keys(1);
        for (size, parts) in [(0, 1), (1, 1), (part - 1, 1), (part, 1), (part + 1, 2)] {
            let file: Vec<u8> = (0..size).map(|i| (i % 251) as u8 + 1).collect();
            let opened = head(&k, size as u64);
            let layout = opened.layout();
            assert_eq!(opened.head().name(), "plan.pdf");
            assert_eq!((layout.size(), layout.parts()), (size as u64, parts));
            assert!(padded_len_fits(layout.padded()), "{size}");
            let sealed = seal_all(&k, &opened, &file);
            let mut back = Vec::new();
            for (i, blob) in (0u32..).zip(&sealed) {
                assert_eq!(Some(blob.len()), share_part_len(layout.padded(), i));
                back.extend_from_slice(&k.open_part(&opened, i, blob).unwrap());
            }
            assert!(back == file, "{size}");
        }
    }

    #[test]
    fn layouts_follow_the_size() {
        assert_eq!(ShareLayout::of(0).unwrap().padded(), 1);
        assert_eq!(ShareLayout::of(9).unwrap().padded(), 10);
        // Padding may fill whole parts: 1 GiB and a byte are rounded up by 32 MiB.
        let big = ShareLayout::of((1 << 30) + 1).unwrap();
        assert_eq!(big.parts(), 256 + 8);
        assert_eq!(big.file_len(255), Ok(4 << 20));
        assert_eq!(big.file_len(256), Ok(1));
        assert_eq!(big.file_len(257), Ok(0));
        assert_eq!(big.content_len(257), Ok(4 << 20));
        assert_eq!(big.file_len(264), Err(ShareError::NoSuchPart(264)));
        assert!(ShareLayout::of(1 << 40).is_ok());
        assert_eq!(ShareLayout::of((1 << 40) + 1), Err(ShareError::TooLarge));
        assert_eq!(ShareLayout::of(u64::MAX), Err(ShareError::TooLarge));
        assert!(!padded_len_fits(0));
        assert!(!padded_len_fits(9));
        assert!(padded_len_fits(10));
        // The piece handed in must be the part's own.
        let k = keys(1);
        let layout = head(&k, 5);
        for wrong in [&b"1234"[..], b"123456"] {
            assert_eq!(
                k.seal_part(&layout, 0, wrong, &mut OsEntropy),
                Err(ShareError::Length)
            );
        }
        assert_eq!(
            k.seal_part(&layout, 1, b"", &mut OsEntropy),
            Err(ShareError::NoSuchPart(1))
        );
    }

    #[test]
    fn swapped_cut_and_foreign_parts_are_refused() {
        // Two equally long parts (8 MiB is a Padmé length), so only the format tells them apart.
        let size = 2 * SHARE_PART_SIZE;
        let k = keys(1);
        let layout = head(&k, size);
        let sealed = seal_all(&k, &layout, &vec![7u8; usize::try_from(size).unwrap()]);
        assert_eq!(sealed[0].len(), sealed[1].len());
        assert!(k.open_part(&layout, 1, &sealed[1]).is_ok());
        // Swapped and repeated.
        assert_eq!(
            k.open_part(&layout, 0, &sealed[1]).unwrap_err(),
            ShareError::Decrypt
        );
        assert_eq!(
            k.open_part(&layout, 1, &sealed[0]).unwrap_err(),
            ShareError::Decrypt
        );
        // A head that says one part less or more: the share cut at a part's edge.
        for other in [SHARE_PART_SIZE, 3 * SHARE_PART_SIZE] {
            let other = head(&k, other);
            assert_eq!(
                k.open_part(&other, 0, &sealed[0]).unwrap_err(),
                ShareError::Decrypt
            );
        }
        // Cut or extended inside a part, and empty.
        let mut longer = sealed[0].clone();
        longer.push(0);
        let short = &sealed[0][..sealed[0].len() - 1];
        for bad in [short, &longer[..], &[]] {
            assert_eq!(
                k.open_part(&layout, 0, bad).unwrap_err(),
                ShareError::Length
            );
        }
        // The same place in another share.
        assert_eq!(
            keys(2).open_part(&layout, 0, &sealed[0]).unwrap_err(),
            ShareError::Decrypt
        );
    }

    #[test]
    fn a_part_under_another_head_with_the_same_count_is_refused() {
        let k = keys(1);
        // 9 and 10 bytes are padded alike, so only the head tells the two shares apart.
        let (nine, ten) = (head(&k, 9), head(&k, 10));
        assert_eq!(nine.layout().padded(), ten.layout().padded());
        let sealed = k.seal_part(&nine, 0, b"123456789", &mut OsEntropy).unwrap();
        assert!(k.open_part(&nine, 0, &sealed).is_ok());
        assert_eq!(
            k.open_part(&ten, 0, &sealed).unwrap_err(),
            ShareError::Decrypt
        );
        // Also under a head that says the same and was sealed again.
        assert_eq!(
            k.open_part(&head(&k, 9), 0, &sealed).unwrap_err(),
            ShareError::Decrypt
        );
    }

    #[test]
    fn every_changed_byte_of_a_small_part_and_a_head_is_refused() {
        let k = keys(1);
        let head = ShareHead::new("a", 5).unwrap();
        let sealed = k.seal_head(&head, &mut OsEntropy).unwrap();
        let opened = k.open_head(&sealed).unwrap();
        let part = k.seal_part(&opened, 0, b"hello", &mut OsEntropy).unwrap();
        for at in 0..part.len() {
            let mut bad = part.clone();
            bad[at] ^= 1;
            assert_eq!(
                k.open_part(&opened, 0, &bad).unwrap_err(),
                ShareError::Decrypt
            );
        }
        for at in 0..sealed.len() {
            let mut bad = sealed.clone();
            bad[at] ^= 0x80;
            assert_eq!(k.open_head(&bad), Err(ShareError::Decrypt));
        }
        assert_eq!(k.open_head(&sealed[1..]), Err(ShareError::Length));
        // The head of another share.
        assert_eq!(keys(2).open_head(&sealed), Err(ShareError::Decrypt));
        // A head in the place of a part. No part has a head's length, so `open_part` would refuse
        // it for that alone; the cipher refuses it too.
        assert_eq!(
            open_gcm(&k.k_part, &k.part_aad(&opened, 0), &sealed, HEAD_PLAIN_LEN).unwrap_err(),
            ShareError::Decrypt
        );
    }

    /// Seals `plain` as a head without the checks of [`ShareHead`].
    fn head_of(k: &ShareKeys, plain: &[u8]) -> Result<OpenedHead, ShareError> {
        let aad = k.head_aad();
        let sealed = seal_gcm(&k.k_head, &aad, plain, HEAD_PLAIN_LEN, &mut OsEntropy).unwrap();
        k.open_head(&sealed)
    }

    #[test]
    fn heads_are_read_strictly() {
        let k = keys(1);
        let good = ShareHead::new("plan.pdf", 5 << 20)
            .unwrap()
            .encode()
            .unwrap();
        assert!(head_of(&k, &good).is_ok());
        // One part less than the size needs.
        let mut parts = good.clone();
        parts[11] -= 1;
        assert_eq!(head_of(&k, &parts), Err(ShareError::Malformed));
        // Something in the padding.
        let mut padding = good.clone();
        *padding.last_mut().unwrap() = 1;
        assert_eq!(head_of(&k, &padding), Err(ShareError::Malformed));
        // A name longer than the head, not UTF-8, or with a path in it.
        let mut long = good.clone();
        long[12..14].copy_from_slice(&u16::MAX.to_be_bytes());
        assert_eq!(head_of(&k, &long), Err(ShareError::Malformed));
        let mut text = good.clone();
        text[14] = 0xff;
        assert_eq!(head_of(&k, &text), Err(ShareError::Malformed));
        let mut slash = good.clone();
        slash[14] = b'/';
        assert_eq!(head_of(&k, &slash), Err(ShareError::Name(NameError::Slash)));
        assert!(ShareHead::new("", 1).is_err());
        // The longest name fits, and every head has one length.
        let longest = ShareHead::new("n".repeat(MAX_NAME_LEN), 1).unwrap();
        let sealed = k.seal_head(&longest, &mut OsEntropy).unwrap();
        assert_eq!(sealed.len(), SHARE_HEAD_LEN);
        assert_eq!(k.open_head(&sealed).unwrap().head(), &longest);
        assert!(ShareHead::new("n".repeat(MAX_NAME_LEN + 1), 1).is_err());
    }

    #[test]
    fn padding_that_is_not_zero_is_refused() {
        let k = keys(1);
        let layout = head(&k, 9);
        let aad = k.part_aad(&layout, 0);
        let sealed = seal_gcm(&k.k_part, &aad, b"123456789X", 10, &mut OsEntropy).unwrap();
        assert_eq!(
            k.open_part(&layout, 0, &sealed).unwrap_err(),
            ShareError::Malformed
        );
    }

    #[test]
    fn a_part_sealed_again_uses_a_new_nonce() {
        let k = keys(1);
        let layout = head(&k, 5);
        let seal = || k.seal_part(&layout, 0, b"hello", &mut OsEntropy).unwrap();
        assert_ne!(seal()[..NONCE_LEN], seal()[..NONCE_LEN]);
        // Without randomness nothing is sealed.
        assert_eq!(
            k.seal_part(&layout, 0, b"hello", &mut FixedEntropy::counting(0, 11)),
            Err(ShareError::Entropy(EntropyError))
        );
    }

    fn ring() -> FolderKeyRing {
        let mut ring = FolderKeyRing::new(FOLDER, 1, &mut OsEntropy).unwrap();
        ring.add_generation(2, &mut OsEntropy).unwrap();
        ring
    }

    #[test]
    fn notes_give_the_link_back_on_the_accounts_devices_only() {
        let ring = ring();
        let secret = secret(1);
        let id = *secret.keys().unwrap().id();
        let dir = vec!["Clients".to_owned(), "caf\u{e9}".to_owned()];
        let note = ShareNote::new(secret.clone(), "plan.pdf", dir.clone()).unwrap();
        let sealed = note
            .seal(&ACCOUNT, &ring, Generation(2), &mut OsEntropy)
            .unwrap();
        let open = |account: &AccountId, ring: &FolderKeyRing, id: &ShareId, blob: &[u8]| {
            ShareNote::open(account, ring, id, blob).map(|n| n.name().to_owned())
        };
        let back = ShareNote::open(&ACCOUNT, &ring, &id, &sealed).unwrap();
        assert_eq!((back.name(), back.dir()), ("plan.pdf", &dir[..]));
        assert_eq!(
            *back.secret().link(URL).unwrap(),
            *secret.link(URL).unwrap()
        );

        // Another account, share, folder or key, and another generation in the header.
        let other = AccountId::from_bytes([2; 16]);
        assert_eq!(open(&other, &ring, &id, &sealed), Err(ShareError::Decrypt));
        assert_eq!(
            open(&ACCOUNT, &ring, keys(2).id(), &sealed),
            Err(ShareError::Decrypt)
        );
        assert_eq!(
            open(&ACCOUNT, &self::ring(), &id, &sealed),
            Err(ShareError::Decrypt)
        );
        let mut header = sealed.clone();
        header[4] = 1;
        assert_eq!(
            open(&ACCOUNT, &ring, &id, &header),
            Err(ShareError::Decrypt)
        );
        header[4] = 3;
        assert_eq!(
            open(&ACCOUNT, &ring, &id, &header),
            Err(ShareError::UnknownGeneration(3))
        );
        header[0] = 2;
        assert_eq!(
            open(&ACCOUNT, &ring, &id, &header),
            Err(ShareError::Version(2))
        );
        assert_eq!(open(&ACCOUNT, &ring, &id, &[1]), Err(ShareError::Length));
        assert_eq!(
            open(&ACCOUNT, &ring, &id, &sealed[..sealed.len() - 1]),
            Err(ShareError::Decrypt)
        );
    }

    #[test]
    fn a_note_with_the_secret_of_another_share_is_refused() {
        let ring = ring();
        let note = ShareNote::new(secret(1), "a", Vec::new()).unwrap();
        // Sealed for another share by someone who holds the folder key.
        let id = *keys(2).id();
        let plain = note.encode().unwrap();
        let sealed =
            seal_note_plain(&ACCOUNT, &ring, Generation(1), &id, &plain, &mut OsEntropy).unwrap();
        assert_eq!(
            ShareNote::open(&ACCOUNT, &ring, &id, &sealed).unwrap_err(),
            ShareError::OtherShare
        );
    }

    #[test]
    fn notes_hide_their_length_and_are_read_strictly() {
        let ring = ring();
        let seal = |name: String, dir: Vec<String>| {
            ShareNote::new(secret(1), name, dir)?.seal(
                &ACCOUNT,
                &ring,
                Generation(1),
                &mut OsEntropy,
            )
        };
        let short = seal("a".into(), Vec::new()).unwrap();
        let usual = seal("n".repeat(255), vec!["d".repeat(100); 5]).unwrap();
        assert_eq!(short.len(), SHARE_NOTE_OVERHEAD + SHARE_NOTE_BLOCK);
        assert_eq!(short.len(), usual.len());
        // The longest note passes the server's check; a longer one is not sealed.
        let long = seal("a".into(), vec!["d".repeat(1000); 32]).unwrap();
        assert_eq!(long.len(), SHARE_NOTE_OVERHEAD + MAX_SHARE_NOTE_PADDED);
        assert_eq!(
            seal("a".into(), vec!["d".repeat(1000); 33]),
            Err(ShareError::TooLarge)
        );
        assert!(ShareNote::new(secret(1), "a/b", Vec::new()).is_err());
        assert!(ShareNote::new(secret(1), "a", vec!["..".into()]).is_err());

        let good = ShareNote::new(secret(1), "a", vec!["d".into()])
            .unwrap()
            .encode()
            .unwrap();
        assert!(ShareNote::decode(&good).is_ok());
        let mut padding = good.clone();
        *padding.last_mut().unwrap() = 1;
        let mut length = good.clone();
        length[7] += 1;
        let mut wide = good.clone();
        wide.resize(2 * SHARE_NOTE_BLOCK, 0);
        for bad in [&padding[..], &length, &wide, &good[..7], &[]] {
            assert_eq!(ShareNote::decode(bad).unwrap_err(), ShareError::Malformed);
        }
    }

    #[test]
    fn what_is_sealed_passes_the_servers_checks() {
        let secret = secret(1);
        let k = secret.keys().unwrap();
        let head = ShareHead::new("plan.pdf", 12_345).unwrap();
        let mut request = ShareCreateRequest {
            folder: FOLDER,
            access: access_hash(&k.access_token()),
            bytes: head.layout().padded(),
            days: 7,
            head: Blob(k.seal_head(&head, &mut OsEntropy).unwrap()),
            note: Blob(
                ShareNote::new(secret, "plan.pdf", Vec::new())
                    .unwrap()
                    .seal(&ACCOUNT, &ring(), Generation(1), &mut OsEntropy)
                    .unwrap(),
            ),
        };
        assert_eq!(request.validate(), Ok(()));
        request.head.0.pop();
        assert_eq!(request.validate(), Err(RequestError::Invalid));
    }

    #[test]
    fn debug_shows_no_secret_and_no_name() {
        let secret = secret(1);
        let k = secret.keys().unwrap();
        let head = ShareHead::new("salary.pdf", 9).unwrap();
        let note = ShareNote::new(secret.clone(), "salary.pdf", vec!["private".into()]).unwrap();
        assert_eq!(format!("{secret:?}"), "ShareSecret(..)");
        assert_eq!(format!("{note:?}"), "ShareNote(..)");
        assert_eq!(
            format!("{k:?}"),
            format!("ShareKeys {{ id: {:?}, .. }}", k.id())
        );
        assert_eq!(format!("{:?}", k.access_token()), "ShareAccessToken(..)");
        assert!(!format!("{head:?}").contains("salary"));
    }
}
