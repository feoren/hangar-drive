//! Device sign-in (ADR 0001, section 6): a challenge, the device's Ed25519 proof checked with
//! `verify_session` against the verified log, and a short-lived bearer token that the server
//! stores only as SHA-256. The session's scope comes from the log (recovery device or not) and
//! is kept with the token hash.
//!
//! **Stateless challenges** (finding M1): asking for a challenge writes nothing. The 32 bytes
//! of the protocol's challenge are `expiry (u64, ms) || nonce (8) || tag (16)`, where the tag is
//! the first 16 bytes of `HMAC-SHA-256(server secret, label || server || account || device ||
//! expiry || nonce)`. The server checks the tag and the expiry at the proof. Only a challenge
//! whose proof verified is written, to `used_challenges` until it expires, so it is accepted
//! once. A flood of challenge requests therefore costs no database write and cannot fill a
//! table, and a flood of bad proofs never reaches the database at all. The device signs the 32
//! bytes as before; the wire format is unchanged.
//!
//! Failed proofs count against [`Scope::ProofFailures`], keyed by account and device and only
//! for devices the account's log lists, so the table holds only real devices. They count only
//! after the check failed, and the counter never refuses a valid proof (overall review M1):
//! anyone can send a bad proof in a device's name, so a limit that refused the device's own
//! valid proof would let a third party lock it out. Over the limit, a failing proof is answered
//! `rate_limited` instead of `proof_invalid`.
//!
//! **Removed devices** (finding E2E-3): a proof that verifies with the key the log last listed
//! for a device the log removed is answered with [`ErrorCode::DeviceRemoved`] instead of
//! [`ErrorCode::ProofInvalid`], so the removed device learns it; it could no longer read the
//! log that says so through a session. Only a holder of that key can make such a proof,
//! so nobody else can ask whether a device was removed. The challenge is used up as for a
//! session, and the answer does not count as a failed proof. With the answer goes the device
//! log from the head the device names (`ProofRequest::log_length`) up to its removal
//! (`ErrorBody::removal_log`), so the device can check the removal itself and does not depend
//! on the server's word (security review H2).
//!
//! **Bounded tokens** (token review): a token carries its expiry under its tag ([`new_token`]),
//! so an expired token is told from a live one without a lookup, and a device keeps at most
//! [`MAX_SESSIONS_PER_DEVICE`] sessions. A token whose lookup failed although its tag is live
//! (revoked, removed device, ended by a newer session) is remembered by the authorization layer
//! and from then on counts against the address limits like a made-up one.

use hangar_drive_crypto::session::{verify_session, SessionError};
use hangar_drive_crypto::{Entropy, OsEntropy};
use hangar_drive_protocol::api::{
    ChallengeRequest, ChallengeResponse, ErrorCode, LogPage, ProofRequest, SessionResponse,
    SessionScope, MAX_LOG_PAGE,
};
use hangar_drive_protocol::ids::{AccountId, Blob, Challenge, DeviceId, SessionToken};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::app::{account_by_id, sha256, App};
use crate::db::{begin_write, i64_of, u64_of};
use crate::error::{ApiError, ApiResult};
use crate::http::ratelimit::Scope;

/// Seconds a challenge is valid.
pub const CHALLENGE_SECS: u32 = 60;
/// Seconds a session token is valid (ADR 0001: about an hour, renewed by a new proof).
pub const SESSION_SECS: u32 = 3600;
/// Sessions one device of an account keeps at once; a new proof beyond them ends the oldest.
pub const MAX_SESSIONS_PER_DEVICE: usize = 4;
const CHALLENGE_LABEL: &[u8] = b"hangar-drive/v1/server-challenge";
/// Bytes of the truncated tag in a challenge.
const TAG_LEN: usize = 16;
const TOKEN_LABEL: &[u8] = b"hangar-drive/v1/session-token";

type HmacSha256 = Hmac<Sha256>;

/// An authenticated session.
#[derive(Debug, Clone)]
pub struct Session {
    pub account_pk: i64,
    pub account: AccountId,
    pub device: DeviceId,
    pub scope: SessionScope,
    pub token_hash: [u8; 32],
    pub expires_ms: u64,
    /// The device's stored last seen hour when the session was checked (`service::devices`),
    /// read in the same query, so the check needs no second one to decide whether to write.
    pub last_seen_ms: Option<u64>,
}

/// The challenge MAC: HMAC-SHA-256 (RFC 2104, the `hmac` crate the crypto crate uses) under the
/// server secret, over length-prefixed parts, so no two different part lists give the same
/// message. `None` only if the key were refused, which HMAC never does (any key length works).
fn mac_over(key: &[u8; 32], parts: &[&[u8]]) -> Option<HmacSha256> {
    let mut mac = <HmacSha256 as KeyInit>::new_from_slice(key).ok()?;
    for part in parts {
        mac.update(&(part.len() as u64).to_be_bytes());
        mac.update(part);
    }
    Some(mac)
}

/// The MAC of a challenge: bound to this server, the account, the device, the expiry and the
/// nonce, under a label of its own.
fn challenge_mac(
    app: &App,
    account: &AccountId,
    device: &DeviceId,
    expiry: &[u8],
    nonce: &[u8],
) -> Option<HmacSha256> {
    mac_over(
        app.server_secret.expose(),
        &[
            CHALLENGE_LABEL,
            app.server_id.as_bytes(),
            account.as_bytes(),
            device.as_bytes(),
            expiry,
            nonce,
        ],
    )
}

/// `POST /session/challenge`. Answers the same for unknown accounts and devices, so the
/// endpoint tells nobody which accounts exist; the proof fails for them. Writes nothing.
pub fn challenge(app: &App, request: &ChallengeRequest) -> ApiResult<ChallengeResponse> {
    let expires = app.now_ms() + u64::from(CHALLENGE_SECS) * 1000;
    let mut nonce = [0u8; 8];
    OsEntropy
        .fill(&mut nonce)
        .map_err(|_| ApiError::internal(&"no randomness for a challenge"))?;
    let expiry = expires.to_be_bytes();
    let mac = challenge_mac(app, &request.account, &request.device, &expiry, &nonce)
        .ok_or_else(|| ApiError::internal(&"challenge key refused"))?
        .finalize()
        .into_bytes();
    // The tag is the left 16 bytes of the MAC (128 bits, RFC 2104, section 5): a forgery
    // succeeds with probability 2^-128 per try, and a challenge lives a minute.
    let mut bytes = [0u8; 32];
    bytes[..8].copy_from_slice(&expiry);
    bytes[8..16].copy_from_slice(&nonce);
    bytes[16..].copy_from_slice(&mac[..TAG_LEN]);
    Ok(ChallengeResponse {
        server: app.server_id,
        challenge: Challenge::from_bytes(bytes),
        expires_in_secs: CHALLENGE_SECS,
    })
}

/// Whether `challenge` is one this server made for the account and device and has not expired.
/// Returns its expiry. The tag is compared in constant time (`verify_truncated_left`, which
/// uses `subtle`), before the expiry is even read.
fn check_challenge(app: &App, request: &ProofRequest) -> Option<u64> {
    let bytes = request.challenge.as_bytes();
    let (expiry, rest) = bytes.split_at(8);
    let (nonce, tag) = rest.split_at(8);
    challenge_mac(app, &request.account, &request.device, expiry, nonce)?
        .verify_truncated_left(tag)
        .ok()?;
    let expires = u64::from_be_bytes(expiry.try_into().ok()?);
    let now = app.now_ms();
    (expires > now && expires <= now + u64::from(CHALLENGE_SECS) * 1000).then_some(expires)
}

/// A new session token for a session that ends at `expires` (ms): `expiry (u64, ms) || random
/// (8) || tag (16)`, the tag being the left 16 bytes of the HMAC over expiry and random bytes
/// under the server secret (server security review, follow-up M2; token review). The tag lets the
/// authorization layer tell a live token this server issued from a made-up or expired one
/// without a database read ([`issued_here`]), so a flood of such tokens from an address uses up
/// only that address's limits, never the calls of the sessions behind it. Whether the session
/// still exists is decided by [`authenticate`] alone. The token is a bearer secret only through
/// its 64 random bits together with the tag: guessing one means forging a 128 bit tag.
fn new_token(app: &App, expires: u64) -> ApiResult<SessionToken> {
    let mut bytes = [0u8; 32];
    bytes[..8].copy_from_slice(&expires.to_be_bytes());
    OsEntropy
        .fill(&mut bytes[8..16])
        .map_err(|_| ApiError::internal(&"no randomness for a token"))?;
    let mac = mac_over(
        app.server_secret.expose(),
        &[TOKEN_LABEL, &bytes[..8], &bytes[8..16]],
    )
    .ok_or_else(|| ApiError::internal(&"token MAC"))?
    .finalize()
    .into_bytes();
    bytes[16..].copy_from_slice(&mac[..TAG_LEN]);
    Ok(SessionToken::from_bytes(bytes))
}

/// Whether `token` carries the tag of [`new_token`] under this server's secret (compared in
/// constant time, before the expiry is read) and its expiry has not passed. It says nothing about
/// whether the session exists: a revoked or removed device's token passes until it expires, and
/// only [`authenticate`] admits a call. A token that does not pass (made up, expired, from before
/// this format or from before a new `server.secret`) is refused by the authorization layer
/// without a lookup and counts against the address limits; the client then signs in again.
pub fn issued_here(app: &App, token: &SessionToken) -> bool {
    let bytes = token.expose();
    let (expiry, rest) = bytes.split_at(8);
    let (random, tag) = rest.split_at(8);
    let tagged = mac_over(app.server_secret.expose(), &[TOKEN_LABEL, expiry, random])
        .is_some_and(|mac| mac.verify_truncated_left(tag).is_ok());
    if !tagged {
        return false;
    }
    let Ok(expiry) = <[u8; 8]>::try_from(expiry) else {
        return false;
    };
    let expires = u64::from_be_bytes(expiry);
    let now = app.now_ms();
    expires > now && expires <= now.saturating_add(u64::from(SESSION_SECS) * 1000)
}

fn failure_key(account: &AccountId, device: &DeviceId) -> Vec<u8> {
    [account.as_bytes().as_slice(), device.as_bytes().as_slice()].concat()
}

/// `POST /session/proof`.
pub async fn proof(app: &App, request: &ProofRequest) -> ApiResult<SessionResponse> {
    let now = app.now_ms();
    let expires_challenge = check_challenge(app, request).ok_or(ErrorCode::ChallengeInvalid)?;
    let key = failure_key(&request.account, &request.device);
    let mut conn = app.db.acquire().await?;
    let Some(account) = account_by_id(&mut conn, &request.account).await? else {
        return Err(ErrorCode::ProofInvalid.into());
    };
    let state = app
        .states
        .get(&mut conn, account.pk, account.id, account.log_length)
        .await?;
    drop(conn);
    // The proof must name this server's own address (relay protection, see `App::public_url`).
    // A server without it serves nothing (`build` refuses), so a missing address refuses.
    let Some(server_url) = app.public_url.as_deref() else {
        return Err(ApiError::internal(&"sign-in without a public URL"));
    };
    // A proof that fails, for another address or with a bad signature, counts against the
    // device only after the check and only for a device the log lists (finding M1). The
    // counter only slows failing proofs: a valid proof always goes through, so a third party
    // who sends bad proofs in a device's name cannot lock that device out.
    let failed = || {
        if state.device(&request.device).is_none() {
            return ApiError::from(ErrorCode::ProofInvalid);
        }
        if let Err(denied) = app.limiter.blocked(Scope::ProofFailures, &key, now / 1000) {
            return denied.into();
        }
        app.limiter.hit(Scope::ProofFailures, &key, now / 1000);
        ErrorCode::ProofInvalid.into()
    };
    if server_url != request.server_url {
        return Err(failed());
    }
    let record = match verify_session(
        &state,
        &app.server_id,
        server_url,
        &request.device,
        &request.challenge,
        &request.signature,
    ) {
        Ok(record) => *record,
        Err(SessionError::Removed) => {
            // Used up like a sign-in's challenge, so a replay of this proof learns nothing new.
            use_challenge(app, request, now, expires_challenge).await?;
            let removed_at = state
                .device(&request.device)
                .and_then(|record| record.removed_at);
            let removal_log = match (request.log_length, removed_at) {
                (Some(after), Some(removed_at)) => {
                    removal_log(app, account.pk, after, removed_at, account.log_length).await?
                }
                _ => None,
            };
            return Err(ApiError::device_removed(removal_log));
        }
        Err(_) => return Err(failed()),
    };
    let expires = now + u64::from(SESSION_SECS) * 1000;
    let token = new_token(app, expires)?;
    let mut tx = begin_write(&app.db).await?;
    sqlx::query("DELETE FROM used_challenges WHERE expires_ms <= ?")
        .bind(i64_of(now))
        .execute(&mut *tx)
        .await?;
    let fresh =
        sqlx::query("INSERT OR IGNORE INTO used_challenges (challenge, expires_ms) VALUES (?, ?)")
            .bind(request.challenge.as_bytes().as_slice())
            .bind(i64_of(expires_challenge))
            .execute(&mut *tx)
            .await?;
    if fresh.rows_affected() != 1 {
        // The same signed challenge again: a replay.
        return Err(ErrorCode::ChallengeInvalid.into());
    }
    sqlx::query(
        "INSERT INTO sessions (token_hash, account_pk, device, recovery, expires_ms) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(sha256(token.expose()).as_slice())
    .bind(account.pk)
    .bind(request.device.as_bytes().as_slice())
    .bind(i64::from(record.recovery))
    .bind(i64_of(expires))
    .execute(&mut *tx)
    .await?;
    // Only the newest sessions of the device stay (token review): a device that signs in again
    // and again cannot pile up sessions whose tokens each have a call limit of their own. An
    // honest client holds one session per account connection and signs in again on a 401. The
    // `sessions_device` index serves both the inner and the outer lookup.
    sqlx::query(
        "DELETE FROM sessions WHERE account_pk = ? AND device = ? AND token_hash NOT IN \
         (SELECT token_hash FROM sessions WHERE account_pk = ? AND device = ? \
          ORDER BY expires_ms DESC, token_hash DESC LIMIT ?)",
    )
    .bind(account.pk)
    .bind(request.device.as_bytes().as_slice())
    .bind(account.pk)
    .bind(request.device.as_bytes().as_slice())
    .bind(MAX_SESSIONS_PER_DEVICE as i64)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(SessionResponse {
        token,
        expires_in_secs: SESSION_SECS,
    })
}

/// The device log entries after `after` up to and including `removed_at`, the entry that
/// removed the device, at most [`MAX_LOG_PAGE`] of them (security review H2): the removed device
/// checks them from its own verified head and forgets the account only on a valid removal of
/// itself. `None` when the device already holds the removal or names a head beyond the log; a
/// longer gap is cut at the page size and then holds no removal, so the device keeps waiting for
/// the person instead of forgetting.
async fn removal_log(
    app: &App,
    account_pk: i64,
    after: u64,
    removed_at: u64,
    length: u64,
) -> ApiResult<Option<LogPage>> {
    if after >= removed_at || after > length {
        return Ok(None);
    }
    let count = (removed_at - after).min(MAX_LOG_PAGE as u64);
    let mut conn = app.db.acquire().await?;
    let entries: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT entry FROM log_entries WHERE account_pk = ? AND idx > ? ORDER BY idx LIMIT ?",
    )
    .bind(account_pk)
    .bind(i64_of(after))
    .bind(i64_of(count))
    .fetch_all(&mut *conn)
    .await?;
    Ok(Some(LogPage {
        first_index: after + 1,
        entries: entries.into_iter().map(Blob).collect(),
        length,
    }))
}

/// Marks the challenge of a proof that verified as used (a removed device's proof); a second
/// use is a replay.
async fn use_challenge(
    app: &App,
    request: &ProofRequest,
    now: u64,
    expires_challenge: u64,
) -> ApiResult<()> {
    let mut tx = begin_write(&app.db).await?;
    sqlx::query("DELETE FROM used_challenges WHERE expires_ms <= ?")
        .bind(i64_of(now))
        .execute(&mut *tx)
        .await?;
    let fresh =
        sqlx::query("INSERT OR IGNORE INTO used_challenges (challenge, expires_ms) VALUES (?, ?)")
            .bind(request.challenge.as_bytes().as_slice())
            .bind(i64_of(expires_challenge))
            .execute(&mut *tx)
            .await?;
    if fresh.rows_affected() != 1 {
        return Err(ErrorCode::ChallengeInvalid.into());
    }
    tx.commit().await?;
    Ok(())
}

/// The session of a bearer token, or `unauthorized`. A device the verified log no longer lists
/// as current loses its session here even if the removal's own revocation was missed.
pub async fn authenticate(app: &App, token: &SessionToken) -> ApiResult<Session> {
    let hash = sha256(token.expose());
    let mut conn = app.db.acquire().await?;
    type Row = (i64, Vec<u8>, i64, i64, i64, Vec<u8>, i64, Option<i64>);
    // The last seen hour comes along by the primary key of `device_seen` (service::devices).
    let row: Option<Row> = sqlx::query_as(
        "SELECT s.account_pk, s.device, s.recovery, s.appended, s.expires_ms, a.id, \
         a.log_length, d.seen_ms \
         FROM sessions s JOIN accounts a ON a.pk = s.account_pk \
         LEFT JOIN device_seen d ON d.account_pk = s.account_pk AND d.device = s.device \
         WHERE s.token_hash = ?",
    )
    .bind(hash.as_slice())
    .fetch_optional(&mut *conn)
    .await?;
    let Some((account_pk, device, recovery, appended, expires, account, log_length, seen)) = row
    else {
        return Err(ErrorCode::Unauthorized.into());
    };
    let expires_ms = u64_of(expires);
    if expires_ms <= app.now_ms() {
        return Err(ErrorCode::Unauthorized.into());
    }
    let (Some(device), Some(account)) = (
        DeviceId::from_slice(&device),
        AccountId::from_slice(&account),
    ) else {
        return Err(ApiError::internal(&"stored session with a malformed ID"));
    };
    let state = app
        .states
        .get(&mut conn, account_pk, account, u64_of(log_length))
        .await?;
    if !state.device(&device).is_some_and(|d| d.is_current()) {
        return Err(ErrorCode::Unauthorized.into());
    }
    let scope = if recovery != 0 {
        SessionScope::Recovery {
            appended: appended != 0,
        }
    } else {
        SessionScope::Device
    };
    Ok(Session {
        account_pk,
        account,
        device,
        scope,
        token_hash: hash,
        expires_ms,
        last_seen_ms: seen.map(u64_of),
    })
}

/// Whether the session still exists and has not expired (long-lived streams check it).
pub async fn still_valid(app: &App, token_hash: &[u8; 32]) -> ApiResult<bool> {
    let expires: Option<i64> =
        sqlx::query_scalar("SELECT expires_ms FROM sessions WHERE token_hash = ?")
            .bind(token_hash.as_slice())
            .fetch_optional(&app.db)
            .await?;
    Ok(expires.is_some_and(|e| u64_of(e) > app.now_ms()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn mac(key: &[u8; 32], parts: &[&[u8]]) -> HmacSha256 {
        mac_over(key, parts).unwrap()
    }

    #[test]
    fn the_mac_is_hmac_sha256_over_length_prefixed_parts() {
        // RFC 4231, test case 2, through the same crate: key "Jefe".
        let mut plain = <HmacSha256 as KeyInit>::new_from_slice(b"Jefe").unwrap();
        plain.update(b"what do ya want for nothing?");
        assert_eq!(
            hex(&plain.finalize().into_bytes()),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // Each part carries its length as a big-endian u64 in front.
        let key = [0x0bu8; 32];
        let mut framed = <HmacSha256 as KeyInit>::new_from_slice(&key).unwrap();
        framed.update(&2u64.to_be_bytes());
        framed.update(b"ab");
        framed.update(&1u64.to_be_bytes());
        framed.update(b"c");
        let expected = framed.finalize().into_bytes();
        assert_eq!(mac(&key, &[b"ab", b"c"]).finalize().into_bytes(), expected);
        // Moving a byte between parts or changing the key changes the MAC.
        assert_ne!(mac(&key, &[b"a", b"bc"]).finalize().into_bytes(), expected);
        assert_ne!(
            mac(&[0x0c; 32], &[b"ab", b"c"]).finalize().into_bytes(),
            expected
        );
    }

    #[test]
    fn the_truncated_tag_is_the_left_half_and_checked_whole() {
        let key = [7u8; 32];
        let full = mac(&key, &[b"m"]).finalize().into_bytes();
        let tag = &full[..TAG_LEN];
        assert!(mac(&key, &[b"m"]).verify_truncated_left(tag).is_ok());
        for i in 0..TAG_LEN {
            let mut bad = tag.to_vec();
            bad[i] ^= 1;
            assert!(mac(&key, &[b"m"]).verify_truncated_left(&bad).is_err());
        }
        // The right half, an empty tag or one of another key never pass.
        assert!(mac(&key, &[b"m"])
            .verify_truncated_left(&full[TAG_LEN..])
            .is_err());
        assert!(mac(&key, &[b"m"]).verify_truncated_left(&[]).is_err());
        assert!(mac(&[8u8; 32], &[b"m"]).verify_truncated_left(tag).is_err());
    }
}
