//! Share links: the fragment reader and the openers of head, part and note never panic, nothing
//! forged opens, and what the readers behind the ciphers accept has exactly one spelling.
#![no_main]

#[path = "common/mod.rs"]
mod common;

use hangar_drive_crypto::folder_keys::FolderKeyRing;
use hangar_drive_crypto::share::{fuzzing, ShareHead, ShareKeys, ShareNote, ShareSecret};
use hangar_drive_crypto::OsEntropy;
use libfuzzer_sys::fuzz_target;

/// Seals the bytes with the right keys, so they reach the readers of head and note.
fn sealed_by_the_owner(data: &[u8], secret: &ShareSecret, keys: &ShareKeys, ring: &FolderKeyRing) {
    let (sealed, plain) = fuzzing::seal_head(keys, data, &mut OsEntropy).expect("a sealed head");
    if let Ok(opened) = keys.open_head(&sealed) {
        let again = fuzzing::head_plain(opened.head()).expect("a plaintext");
        assert_eq!(again.as_slice(), plain);
    }
    // Once as they are, once behind a right length and secret.
    let whole = Some(data.to_vec());
    for padded in [whole, fuzzing::note_with(secret, data)]
        .into_iter()
        .flatten()
    {
        let sealed = fuzzing::seal_note(&common::ACCOUNT, ring, keys.id(), &padded, &mut OsEntropy)
            .expect("a sealed note");
        if let Ok(note) = ShareNote::open(&common::ACCOUNT, ring, keys.id(), &sealed) {
            let again = fuzzing::note_plain(&note).expect("a plaintext");
            assert_eq!(again.as_slice(), padded);
        }
    }
}

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = ShareSecret::from_fragment(text);
    }
    let secret = ShareSecret::generate(&mut OsEntropy).expect("a secret");
    let keys = secret.keys().expect("keys");
    assert!(keys.open_head(data).is_err());
    let size = u64::try_from(data.len().saturating_sub(28)).expect("a length");
    let head = ShareHead::new("a", size).expect("a head");
    let sealed = keys
        .seal_head(&head, &mut OsEntropy)
        .expect("a sealed head");
    let head = keys.open_head(&sealed).expect("the head");
    assert!(keys.open_part(&head, 0, data).is_err());
    let ring = FolderKeyRing::new(common::FOLDER, 1, &mut OsEntropy).expect("a ring");
    assert!(ShareNote::open(&common::ACCOUNT, &ring, keys.id(), data).is_err());
    sealed_by_the_owner(data, &secret, &keys, &ring);
});
