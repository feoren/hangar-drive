//! When a folder tells the server to release this device's uploads that no commit named (ADR 0001,
//! amendment 2026-12-25 "leftover uploads go early"): once it is in sync after uploads, and once
//! per run, for what an earlier run left behind. Without that they take the device's share of the
//! quota for up to a week while it keeps uploading other things.
//!
//! The call only ever frees room earlier. If it fails, the folder stays in sync and it is tried
//! again later; the server's own rules remove the objects in any case.

use hangar_drive_protocol::ids::FolderId;

use crate::ports::{NetError, ServerApi};

/// The least time between two tries, so a folder whose files change all the time asks rarely.
pub(crate) const ASK_PAUSE_MS: i64 = 10 * 60_000;
/// The time until a server without the call is asked again: it may have been updated.
pub(crate) const UNSUPPORTED_PAUSE_MS: i64 = 24 * 3_600_000;

/// A folder's leftover uploads, as far as this run knows. Not stored.
#[derive(Debug)]
pub(crate) struct Leftovers {
    /// Objects may have been uploaded since the last release.
    due: bool,
    /// When it was last tried and how long to wait from then.
    tried: Option<(i64, i64)>,
}

impl Leftovers {
    pub(crate) fn new() -> Self {
        Self {
            due: true,
            tried: None,
        }
    }

    /// An object was uploaded; whether a commit names it shows later.
    pub(crate) fn uploaded(&mut self) {
        self.due = true;
    }

    pub(crate) fn is_due(&self, now_ms: i64) -> bool {
        // A clock that went back does not hold it off for longer than the pause.
        self.due
            && self
                .tried
                .is_none_or(|(at, pause)| now_ms < at || now_ms - at >= pause)
    }

    /// Both steps of the release. The caller has forgotten which objects it takes for stored, so
    /// every object it needs from now on is asked about or sent again, which keeps it.
    /// `sending`: uploads were still on their way, and one may land after the release.
    pub(crate) fn release(
        &mut self,
        server: &mut dyn ServerApi,
        folder: &FolderId,
        now_ms: i64,
        sending: bool,
    ) {
        self.tried = Some((now_ms, ASK_PAUSE_MS));
        match both_steps(server, folder) {
            Ok(true) => self.due = sending,
            Ok(false) => self.tried = Some((now_ms, UNSUPPORTED_PAUSE_MS)),
            // Best effort (module docs): still due, after the pause.
            Err(_) => {}
        }
    }
}

/// False: the server does not know the call.
fn both_steps(server: &mut dyn ServerApi, folder: &FolderId) -> Result<bool, NetError> {
    let Some(open) = server.release_uploads(folder, None)? else {
        return Ok(false);
    };
    if open.objects > 0 {
        server.release_uploads(folder, Some(open.round))?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_is_due_at_the_start_and_after_uploads_but_not_too_often() {
        let mut leftovers = Leftovers::new();
        assert!(leftovers.is_due(1_000));
        leftovers.due = false;
        leftovers.tried = Some((1_000, ASK_PAUSE_MS));
        assert!(!leftovers.is_due(1_000 + ASK_PAUSE_MS));
        leftovers.uploaded();
        assert!(!leftovers.is_due(999 + ASK_PAUSE_MS));
        assert!(leftovers.is_due(1_000 + ASK_PAUSE_MS));
        assert!(leftovers.is_due(0), "a clock that went back");
    }
}
