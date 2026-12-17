//! The invite link that is always at hand: `invite-link.txt` in the data folder holds one
//! unused invite, so an operator without a terminal (a NAS) opens a file instead of running the
//! `invite` command, also when accounts exist already. A used or ageing link is replaced by
//! itself. While the server has no account, the same link also stands in the log.
//!
//! The file holds the invite in the clear, unlike the database, so whoever reads it can create an
//! account within the quota (and read nobody's files). It is readable for the server's user only
//! and belongs in no backup: the server makes a new one (`docs/self-hosting.md`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use hangar_drive_protocol::ids::InviteToken;

use crate::app::{sha256, App};
use crate::db::i64_of;
use crate::service::accounts;

/// Name of the file in the data folder.
pub const FILE: &str = "invite-link.txt";
/// Lifetime of the invite in the file.
pub const DAYS: u32 = 14;
/// A link taken from the file works at least this long.
const MIN_LEFT_MS: u64 = 7 * 86_400_000;
/// Longer than any link the server writes.
const MAX_LEN: u64 = 4096;
/// How often the file is checked: a used link is replaced within this time.
const CHECK_EVERY: Duration = Duration::from_secs(60);
/// Where the hash of an invite that stood in the log is kept, until an account exists.
const LOGGED_KEY: &str = "first_start_invite";

#[derive(Debug, thiserror::Error)]
pub enum InviteFileError {
    #[error("database: {0}")]
    Db(#[from] sqlx::Error),
    #[error("{FILE}: {0}")]
    Io(#[from] std::io::Error),
}

/// The link in the file after a check.
#[derive(Clone, PartialEq, Eq)]
pub struct Current {
    pub link: String,
    pub expires_ms: u64,
    /// Whether the server has no account yet, so the link belongs in the log too.
    pub first: bool,
}

/// Makes sure the file holds a link that works, and returns it. `None` without a public URL.
pub async fn refresh(app: &App, data_dir: &Path) -> Result<Option<Current>, InviteFileError> {
    let Some(public_url) = app.public_url.as_deref() else {
        return Ok(None);
    };
    let first = accounts::count(&app.db).await? == 0;
    if !first {
        // Older logs stay readable, so a link from them must not work once it did its job.
        retire_logged(app, None).await?;
    }
    let path = data_dir.join(FILE);
    let link_of =
        |token: &InviteToken| crate::links::invite_link(public_url, token, &app.server_id, None);
    let kept = match read(path.clone()).await?.as_deref().and_then(token_of) {
        // An ageing link stays valid beside the new one: somebody may just have been sent it.
        Some((token, link)) if link == link_of(&token) => {
            usable_until(app, &token).await?.map(|until| (token, until))
        }
        // The public URL changed, so nobody reaches the server with the stored link any more.
        Some((token, _)) => {
            delete_unused(app, sha256(token.expose()).as_slice()).await?;
            None
        }
        None => None,
    };
    let (token, expires_ms) = match kept {
        Some(kept) => kept,
        None => {
            let made = accounts::create_invite(&app.db, app.now_ms(), DAYS).await?;
            if let Err(error) = write(path, format!("{}\n", link_of(&made.0))).await {
                // Nobody saw it, and the next check makes another one.
                delete_unused(app, sha256(made.0.expose()).as_slice()).await?;
                return Err(error.into());
            }
            made
        }
    };
    if first {
        let hash = sha256(token.expose());
        retire_logged(app, Some(hash.as_slice())).await?;
        sqlx::query("INSERT OR REPLACE INTO server_meta (key, value) VALUES (?, ?)")
            .bind(LOGGED_KEY)
            .bind(hash.as_slice())
            .execute(&app.db)
            .await?;
    }
    Ok(Some(Current {
        link: link_of(&token),
        expires_ms,
        first,
    }))
}

/// Keeps the file current until the server stops. A failure only costs the convenience: the
/// `invite` command works without the file.
pub async fn run_job(app: std::sync::Arc<App>, data_dir: PathBuf) {
    let mut shutdown = app.shutdown.clone();
    let mut ticker = tokio::time::interval(CHECK_EVERY);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut shown: Option<Current> = None;
    let mut failing = false;
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = shutdown.wait_for(|stop| *stop) => return,
        }
        match refresh(&app, &data_dir).await {
            Ok(current) => {
                failing = false;
                if current != shown {
                    if let Some(now) = &current {
                        announce(now, &data_dir, shown.is_none());
                    }
                    shown = current;
                }
            }
            // Once, not every minute.
            Err(error) if !failing => {
                failing = true;
                tracing::warn!(%error, "could not keep the invite link file up to date");
            }
            Err(_) => {}
        }
    }
}

fn announce(current: &Current, data_dir: &Path, at_start: bool) {
    let file = data_dir.join(FILE);
    if current.first {
        tracing::info!(
            link = %current.link,
            file = %file.display(),
            "no account yet: open this invite link on your first device to create the account"
        );
    } else if at_start {
        tracing::info!(
            file = %file.display(),
            "an invite link for another account is always in this file"
        );
    }
}

/// Deletes the invite that stood in the log if it is still unused, unless it is `keep`.
async fn retire_logged(app: &App, keep: Option<&[u8]>) -> Result<(), sqlx::Error> {
    let logged: Option<Vec<u8>> = sqlx::query_scalar("SELECT value FROM server_meta WHERE key = ?")
        .bind(LOGGED_KEY)
        .fetch_optional(&app.db)
        .await?;
    let Some(logged) = logged.filter(|hash| Some(hash.as_slice()) != keep) else {
        return Ok(());
    };
    delete_unused(app, &logged).await?;
    sqlx::query("DELETE FROM server_meta WHERE key = ?")
        .bind(LOGGED_KEY)
        .execute(&app.db)
        .await?;
    Ok(())
}

async fn delete_unused(app: &App, token_hash: &[u8]) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM invites WHERE token_hash = ? AND used_ms IS NULL")
        .bind(token_hash)
        .execute(&app.db)
        .await?;
    Ok(())
}

/// The expiry of an unused invite that lasts long enough to be handed out.
async fn usable_until(app: &App, token: &InviteToken) -> Result<Option<u64>, sqlx::Error> {
    let until: Option<i64> = sqlx::query_scalar(
        "SELECT expires_ms FROM invites \
         WHERE token_hash = ? AND used_ms IS NULL AND expires_ms >= ?",
    )
    .bind(sha256(token.expose()).as_slice())
    .bind(i64_of(app.now_ms().saturating_add(MIN_LEFT_MS)))
    .fetch_optional(&app.db)
    .await?;
    Ok(until.and_then(|ms| u64::try_from(ms).ok()))
}

/// The token in a stored link, with the link itself for the comparison.
fn token_of(text: &str) -> Option<(InviteToken, &str)> {
    let link = text.trim();
    let (_, fragment) = link.split_once("/join#")?;
    let token = InviteToken::from_base64url(fragment.split('.').next()?).ok()?;
    Some((token, link))
}

/// The file's text; `None` when there is none or it is nothing this server wrote.
async fn read(path: PathBuf) -> std::io::Result<Option<String>> {
    match tokio::fs::symlink_metadata(&path).await {
        // A link, a pipe or a large file is not this server's; reading it might never end.
        Ok(meta) if !meta.is_file() || meta.len() > MAX_LEN => Ok(None),
        Ok(_) => Ok(String::from_utf8(tokio::fs::read(&path).await?).ok()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Replaces the file in one step, readable for the server's user only.
async fn write(path: PathBuf, text: String) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let temp = path.with_extension("txt.tmp");
    match tokio::fs::remove_file(&temp).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&temp).await?;
    file.write_all(text.as_bytes()).await?;
    file.sync_all().await?;
    drop(file);
    tokio::fs::rename(&temp, &path).await
}
