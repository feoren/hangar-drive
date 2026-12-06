//! The content MACs of the notes profile (ADR 0003, section 8): per synced content of a folder
//! of profile `hangar-note-1`, the local index keeps `HMAC-SHA256(k_local, sha256)`, where
//! `sha256` is the SHA-256 of the file's plaintext and `k_local` 32 random bytes of this device.
//!
//! - `k_local` lives only in the OS keychain ([`KEY_LOCAL_MAC`], through the [`Keychain`]
//!   port), is never synced, never logged and never written to a file. [`MacKey`] keeps it in
//!   wiped memory and prints as `MacKey(..)`.
//! - The index holds no plain hash a reader could test guesses against, and the item status
//!   never answers with a hash ([`crate::item_status`]): a caller only learns whether the hash
//!   it already has matches.
//! - The index remembers a check value of the key it holds MACs for ([`MacKey::bind`]): after
//!   the key changed (a reset device, a keychain restored without it), every stored MAC is
//!   dropped and computed again, instead of every note staying `pending` for good.
//!
//! A MAC is computed only where the plaintext is in hand anyway: the scan's read that chunks a
//! changed file for its upload, the download that writes the plaintext into the temporary file,
//! the join's chunking (which is the scan's), and the throttled background pass that fills the
//! rows older index entries lack ([`crate::folder::FolderSync::fill_content_macs`]).

use hangar_drive_crypto::{Entropy, EntropyError};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::ports::{Keychain, KeychainError, Store, StoreError};

/// The keychain name of `k_local`.
pub const KEY_LOCAL_MAC: &str = "local-mac-key";
/// The length of `k_local` in bytes.
pub const KEY_LEN: usize = 32;
/// The account value of the index that holds the check value of the key its MACs belong to.
pub const CHECK_VALUE_KEY: &str = "content-mac-key-check";
/// The message of the check value: a fixed label, which no SHA-256 of a plaintext equals in
/// length, so a check value is never a content MAC.
const CHECK_LABEL: &[u8] = b"hangar-drive/v1/content-mac-key-check";

type HmacSha256 = Hmac<Sha256>;

/// Why `k_local` could not be had.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MacKeyError {
    /// The keychain failed.
    #[error(transparent)]
    Keychain(#[from] KeychainError),
    /// The keychain holds a value of another length under [`KEY_LOCAL_MAC`]: not this app's key.
    #[error("the local MAC key in the keychain has {0} bytes, not {KEY_LEN}")]
    Malformed(usize),
    /// No randomness for a new key.
    #[error("no randomness for the local MAC key: {0}")]
    Entropy(String),
    /// The index failed.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<EntropyError> for MacKeyError {
    fn from(e: EntropyError) -> Self {
        Self::Entropy(e.to_string())
    }
}

/// `k_local` in wiped memory (module docs). The bytes live on the heap, so moving a key moves
/// a pointer and leaves no copy of them behind on the stack (security review I1).
#[derive(Clone)]
pub struct MacKey(Box<Zeroizing<[u8; KEY_LEN]>>);

impl std::fmt::Debug for MacKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MacKey(..)")
    }
}

impl MacKey {
    /// A key of these bytes (tests, and the keychain's value), copied straight into its wiped
    /// place: the caller keeps and wipes its own buffer.
    pub fn from_bytes(bytes: &[u8; KEY_LEN]) -> Self {
        let mut key = Box::new(Zeroizing::new([0u8; KEY_LEN]));
        key.copy_from_slice(bytes);
        Self(key)
    }

    /// The key in the keychain, if there is one. Never makes one: a caller that only reads
    /// (the item status) has nothing to compare with before a key exists.
    pub fn load(keychain: &dyn Keychain) -> Result<Option<Self>, MacKeyError> {
        let Some(value) = keychain.load(KEY_LOCAL_MAC)? else {
            return Ok(None);
        };
        // A reference into the keychain's wiped buffer, never an array copied out of it.
        let bytes: &[u8; KEY_LEN] = value
            .as_slice()
            .try_into()
            .map_err(|_| MacKeyError::Malformed(value.len()))?;
        Ok(Some(Self::from_bytes(bytes)))
    }

    /// The key in the keychain, made from 32 random bytes and stored there first if there is
    /// none. A value of another length is refused, not replaced: it may be another program's.
    pub fn load_or_create(
        keychain: &mut dyn Keychain,
        entropy: &mut dyn Entropy,
    ) -> Result<Self, MacKeyError> {
        if let Some(key) = Self::load(keychain)? {
            return Ok(key);
        }
        let mut bytes = Zeroizing::new([0u8; KEY_LEN]);
        entropy.fill(bytes.as_mut_slice())?;
        keychain.store(KEY_LOCAL_MAC, bytes.as_slice())?;
        // Read back, so the key in use is the one the keychain holds.
        Self::load(keychain)?.ok_or_else(|| {
            MacKeyError::Keychain(KeychainError::Unavailable(
                "the local MAC key was not kept".into(),
            ))
        })
    }

    /// `HMAC-SHA256(k_local, message)`. HMAC takes a key of any length, so the `None` of the
    /// key setup never happens; a caller treats it as "no MAC" (nothing stored, nothing matches).
    fn hmac(&self, message: &[u8]) -> Option<[u8; 32]> {
        let mut mac = <HmacSha256 as KeyInit>::new_from_slice(self.0.as_slice()).ok()?;
        mac.update(message);
        Some(mac.finalize().into_bytes().into())
    }

    /// The MAC of a plaintext's SHA-256: `HMAC-SHA256(k_local, sha256)`.
    pub fn mac(&self, sha256: &[u8; 32]) -> Option<[u8; 32]> {
        self.hmac(sha256)
    }

    /// Whether `sha256` is the hash a stored MAC was made from, compared in constant time.
    pub fn matches(&self, sha256: &[u8; 32], stored: &[u8; 32]) -> bool {
        self.mac(sha256)
            .is_some_and(|mac| bool::from(mac.ct_eq(stored)))
    }

    /// The check value of this key ([`CHECK_VALUE_KEY`]): a MAC of a fixed label, which tells
    /// nothing about the key and no MAC of a content.
    fn check_value(&self) -> Option<[u8; 32]> {
        self.hmac(CHECK_LABEL)
    }

    /// Whether the index's MACs belong to this key ([`Self::bind`] ran with it).
    pub fn is_bound(&self, store: &dyn Store) -> Result<bool, StoreError> {
        let (Some(stored), Some(check)) =
            (store.account_value(CHECK_VALUE_KEY)?, self.check_value())
        else {
            return Ok(false);
        };
        Ok(bool::from(stored.as_slice().ct_eq(check.as_slice())))
    }

    /// Makes the index's MACs this key's: when it held MACs of another key (or none was noted),
    /// every stored MAC goes first, then the check value is written.
    pub fn bind(&self, store: &mut dyn Store) -> Result<(), StoreError> {
        if self.is_bound(store)? {
            return Ok(());
        }
        store.clear_content_macs()?;
        match self.check_value() {
            Some(check) => store.put_account_value(CHECK_VALUE_KEY, &check),
            None => store.delete_account_value(CHECK_VALUE_KEY),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{MemKeychain, MemStore, SeededRandom};
    use crate::tree::ContentKey;
    use hangar_drive_protocol::ids::FolderId;
    use sha2::Digest;

    /// RFC 4231 has no case with a 32-byte key and message; the value is checked against the
    /// definition instead: HMAC(K, m) = H((K ^ opad) || H((K ^ ipad) || m)).
    #[test]
    fn the_mac_is_hmac_sha256_of_the_hash_under_the_key() {
        let key = [7u8; 32];
        let sha: [u8; 32] = Sha256::digest(b"note").into();
        let mut ipad = [0x36u8; 64];
        let mut opad = [0x5cu8; 64];
        for (i, k) in key.iter().enumerate() {
            ipad[i] ^= k;
            opad[i] ^= k;
        }
        let inner = Sha256::new()
            .chain_update(ipad)
            .chain_update(sha)
            .finalize();
        let outer: [u8; 32] = Sha256::new()
            .chain_update(opad)
            .chain_update(inner)
            .finalize()
            .into();
        let mac_key = MacKey::from_bytes(&key);
        assert_eq!(mac_key.mac(&sha), Some(outer));
        assert!(mac_key.matches(&sha, &outer));
        let other: [u8; 32] = Sha256::digest(b"other").into();
        assert!(!mac_key.matches(&other, &outer));
        assert!(!MacKey::from_bytes(&[8; 32]).matches(&sha, &outer));
        assert_eq!(format!("{mac_key:?}"), "MacKey(..)");
    }

    #[test]
    fn the_key_is_made_once_kept_in_the_keychain_and_never_replaced() {
        let mut keychain = MemKeychain::default();
        let mut rng = SeededRandom::new(1);
        assert!(MacKey::load(&keychain).unwrap().is_none());
        let made = MacKey::load_or_create(&mut keychain, &mut rng).unwrap();
        let again = MacKey::load_or_create(&mut keychain, &mut rng).unwrap();
        let sha = [3u8; 32];
        assert_eq!(made.mac(&sha), again.mac(&sha));
        assert!(made.mac(&sha).is_some());
        assert_eq!(keychain.keys(), vec![KEY_LOCAL_MAC.to_owned()]);
        keychain.store(KEY_LOCAL_MAC, &[1; 16]).unwrap();
        assert_eq!(
            MacKey::load_or_create(&mut keychain, &mut rng).unwrap_err(),
            MacKeyError::Malformed(16)
        );
    }

    #[test]
    fn a_new_key_drops_the_macs_of_the_old_one() {
        let mut store = MemStore::new();
        let folder = FolderId::from_bytes([1; 16]);
        let content = ContentKey([2; 32]);
        let old = MacKey::from_bytes(&[1; 32]);
        old.bind(&mut store).unwrap();
        store
            .put_content_macs(&folder, &[(content, old.mac(&[5; 32]).unwrap())])
            .unwrap();
        // Binding the same key again keeps them.
        old.bind(&mut store).unwrap();
        assert!(store.content_mac(&folder, &content).unwrap().is_some());
        let new = MacKey::from_bytes(&[2; 32]);
        assert!(!new.is_bound(&store).unwrap());
        new.bind(&mut store).unwrap();
        assert!(new.is_bound(&store).unwrap());
        assert!(!old.is_bound(&store).unwrap());
        assert!(store.content_mac(&folder, &content).unwrap().is_none());
    }

    /// Security review I1: the key's bytes are not part of the value, so moving a key (out of
    /// `load`, into a folder) copies a pointer, never the key, to a stack slot nobody wipes.
    #[test]
    fn a_key_moves_without_its_bytes() {
        assert_eq!(std::mem::size_of::<MacKey>(), std::mem::size_of::<usize>());
        let key = MacKey::from_bytes(&[4; 32]);
        let moved = Some(key);
        assert!(moved.is_some_and(|k| k.mac(&[0; 32]).is_some()));
    }
}
