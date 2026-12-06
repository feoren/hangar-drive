//! The token and the server's proof that it knows it (ADR 0003, section 2).
//!
//! - The token is 32 random bytes from the operating system, written as 64 lowercase hex digits
//!   into `endpoint.json`, new on every start, held in `Zeroizing` and never shown by `Debug`.
//! - The proof key is `SHA-256("hangar-drive-local-server" || token)`, the token entering as its
//!   64 ASCII hex digits. The label differs from Hangar Note's own `hangar-channel-server`, so a
//!   proof of one contract never verifies under the other.
//! - Every answer to a request with a well-formed nonce carries [`PROOF_HEADER`]:
//!   `hex(HMAC-SHA256(key, nonce || path || status || body))`, `nonce` as its 64 ASCII hex
//!   digits, `path` as sent (without a query), `status` as 3 ASCII digits, `body` the exact bytes
//!   of the answer. This is the construction of Hangar Note's `channel::proof`, which its client
//!   checks (`crates/hangar-note-core/src/channel/proof.rs` in that repository).

use std::io;

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

/// The label of this contract's proof key.
pub const KEY_LABEL: &[u8] = b"hangar-drive-local-server";
/// The header with the client's nonce.
pub const NONCE_HEADER: &str = "X-Channel-Nonce";
/// The header with the server's proof.
pub const PROOF_HEADER: &str = "X-Channel-Proof";
/// Hex digits of a token, a nonce, a proof and a note's SHA-256.
pub const HEX_LEN: usize = 64;
/// Random bytes of a token.
pub const TOKEN_BYTES: usize = 32;

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// The bearer token of one run: 64 lowercase hex digits, wiped when dropped. No `PartialEq` and no
/// `Debug` output, so it is never compared by `==` or printed.
#[derive(Clone)]
pub struct Token(Zeroizing<String>);

impl Token {
    /// 32 fresh random bytes from the operating system.
    pub fn generate() -> io::Result<Self> {
        let mut bytes = Zeroizing::new([0u8; TOKEN_BYTES]);
        getrandom::fill(&mut bytes[..]).map_err(|error| io::Error::other(error.to_string()))?;
        let mut text = Zeroizing::new(String::with_capacity(2 * TOKEN_BYTES));
        for byte in bytes.iter() {
            text.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
            text.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
        }
        Ok(Self(text))
    }

    /// A token from its text, if it has the one form a token takes.
    pub fn from_hex(text: &str) -> Option<Self> {
        is_hex64(text).then(|| Self(Zeroizing::new(text.to_owned())))
    }

    /// The 64 hex digits.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `presented` is this token, compared in constant time.
    pub fn matches(&self, presented: &str) -> bool {
        constant_time_eq(self.0.as_bytes(), presented.as_bytes())
    }

    /// The proof key of this token.
    pub fn proof_key(&self) -> Zeroizing<[u8; 32]> {
        key(self.as_str())
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

/// Equality of two byte strings in time that depends on their lengths only.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

/// The proof key of `token`: `SHA-256(KEY_LABEL || token)`.
pub fn key(token: &str) -> Zeroizing<[u8; 32]> {
    let mut hasher = Sha256::new();
    hasher.update(KEY_LABEL);
    hasher.update(token.as_bytes());
    let mut key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&hasher.finalize());
    key
}

/// The proof of an answer with `status` and `body` to the request on `path` that carried `nonce`.
pub fn proof(key: &[u8; 32], nonce: &str, path: &str, status: u16, body: &[u8]) -> String {
    // HMAC takes a key of any length, so this never fails; should it, the empty proof verifies
    // nowhere and the client counts the answer as unproven.
    let Ok(mut mac) = <Hmac<Sha256> as KeyInit>::new_from_slice(key) else {
        return String::new();
    };
    mac.update(nonce.as_bytes());
    mac.update(path.as_bytes());
    mac.update(format!("{status:03}").as_bytes());
    mac.update(body);
    hex(&mac.finalize().into_bytes())
}

/// Whether `claimed` proves this answer, compared in constant time.
pub fn verify(
    key: &[u8; 32],
    nonce: &str,
    path: &str,
    status: u16,
    body: &[u8],
    claimed: &str,
) -> bool {
    is_hex64(claimed)
        && constant_time_eq(
            proof(key, nonce, path, status, body).as_bytes(),
            claimed.as_bytes(),
        )
}

/// Lowercase hex of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(2 * bytes.len());
    for byte in bytes {
        out.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

/// 64 lowercase hex digits: the only form a token, a nonce, a proof or a SHA-256 takes, so two
/// spellings of one value never exist.
pub fn is_hex64(text: &str) -> bool {
    text.len() == HEX_LEN && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The 32 bytes of 64 lowercase hex digits.
pub fn parse_hex32(text: &str) -> Option<[u8; 32]> {
    if !is_hex64(text) {
        return None;
    }
    let digit = |b: u8| match b {
        b'0'..=b'9' => b - b'0',
        _ => b - b'a' + 10,
    };
    let mut out = [0u8; 32];
    for (byte, [high, low]) in out.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
        *byte = (digit(*high) << 4) | digit(*low);
    }
    Some(out)
}

/// 8 random bytes as 16 hex digits, for the epoch of the event cursor.
pub(crate) fn random_hex8() -> io::Result<String> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(hex(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const NONCE: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    /// The known answers Hangar Note pins in its client (`drive/client.rs`,
    /// `the_drive_proof_matches_pinned_vectors`), computed independently with Python's `hashlib`
    /// and `hmac`.
    #[test]
    fn the_proof_matches_the_vectors_pinned_in_hangar_note() {
        assert_eq!(TOKEN, "0123456789abcdef".repeat(4));
        assert_eq!(NONCE, "fedcba9876543210".repeat(4));
        let key = key(TOKEN);
        assert_eq!(
            hex(&key[..]),
            "e3afae7af3b9bc2f02809a0e76cb7b7de442ce3af940f3cdbee0215e8d9465d5"
        );
        let hello = "53801ead49349d55ba6171b890c26b1031d72efd32a740940904161b902b0432";
        assert_eq!(
            proof(&key, NONCE, "/v1/hello", 200, br#"{"version":1}"#),
            hello
        );
        assert!(verify(
            &key,
            NONCE,
            "/v1/hello",
            200,
            br#"{"version":1}"#,
            hello
        ));
        assert_eq!(
            proof(
                &key,
                NONCE,
                "/v1/items/status",
                409,
                br#"{"version":1,"error":"not-active"}"#
            ),
            "c01676a5a5f08cd589a43007c846e88817649c0657a96bb16dc3aebd7e917a20"
        );
        let token = Token::from_hex(TOKEN).unwrap();
        assert_eq!(&token.proof_key()[..], &key[..]);
    }

    #[test]
    fn any_other_path_status_body_nonce_or_spelling_fails() {
        let key = key(TOKEN);
        let body = br#"{"version":1}"#;
        let good = proof(&key, NONCE, "/v1/hello", 200, body);
        assert!(!verify(&key, NONCE, "/v1/status", 200, body, &good));
        assert!(!verify(&key, NONCE, "/v1/hello", 201, body, &good));
        assert!(!verify(
            &key,
            NONCE,
            "/v1/hello",
            200,
            br#"{"version":2}"#,
            &good
        ));
        assert!(!verify(
            &key,
            &"0".repeat(64),
            "/v1/hello",
            200,
            body,
            &good
        ));
        assert!(!verify(
            &key,
            NONCE,
            "/v1/hello",
            200,
            body,
            &good.to_uppercase()
        ));
        assert!(!verify(&key, NONCE, "/v1/hello", 200, body, &good[1..]));
        // Hangar Note's own channel key (label `hangar-channel-server`) never proves it.
        let mut other = Sha256::new();
        other.update(b"hangar-channel-server");
        other.update(TOKEN.as_bytes());
        let other: [u8; 32] = other.finalize().into();
        assert!(!verify(&other, NONCE, "/v1/hello", 200, body, &good));
    }

    #[test]
    fn tokens_are_fresh_lowercase_hex_and_never_shown() {
        let a = Token::generate().unwrap();
        let b = Token::generate().unwrap();
        assert!(is_hex64(a.as_str()));
        assert!(!a.matches(b.as_str()));
        assert!(a.matches(&String::from(a.as_str())));
        assert!(!a.matches(&a.as_str()[1..]));
        assert!(!format!("{a:?}").contains(a.as_str()));
        assert!(Token::from_hex(&TOKEN.to_uppercase()).is_none());
        assert!(Token::from_hex(&TOKEN[1..]).is_none());
    }

    #[test]
    fn hex_round_trips_and_refuses_other_spellings() {
        let bytes = parse_hex32(TOKEN).unwrap();
        assert_eq!(hex(&bytes), TOKEN);
        assert!(parse_hex32(&TOKEN.to_uppercase()).is_none());
        assert!(parse_hex32(&"g".repeat(64)).is_none());
        assert!(parse_hex32(&TOKEN[2..]).is_none());
        assert_eq!(random_hex8().unwrap().len(), 16);
    }
}
