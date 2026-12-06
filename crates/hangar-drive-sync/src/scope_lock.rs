//! The scope lock and the apply order of a notes folder (ADR 0003, section 7).
//!
//! Hangar Note and Hangar write a scope (`<root>/<scope>/` with its `.trash/`) under the scope
//! lock `<scope>/.lock`, an exclusive OS lock on that file (Hangar Note repository, ADR 0005, "The
//! scope lock"). Drive is the third writer: before every rename that creates, replaces, moves or
//! deletes an entry in a scope it holds the scope's lock, checks the target against the expected
//! local state once more under it (the replace check of every [`crate::ports::FileSystem`] call),
//! renames, and releases. Reads for an upload take no lock: every writer writes atomically.
//!
//! - **Taking it** is the root's work ([`crate::ports::FileSystem::lock_scope`]; on disk
//!   [`crate::localfs::LocalFs`]): opened without following a link, a plain file with one name,
//!   `try_lock` every [`LOCK_RETRY`] for at most [`LOCK_WAIT`], checked by identity afterwards.
//!   `.writer.lock` is never taken.
//! - **One hold** ([`ScopeLocks`]) covers at most [`HOLD_RENAMES`] renames or [`HOLD_MS`], then the
//!   lock is released and taken again, so the other apps never wait long for it. Only one scope
//!   lock is held at a time, and it is released before anything is waited for (a download), so
//!   Drive never waits for anything while holding one: no deadlock with the other apps, which
//!   hold one at a time as well.
//! - **The order** ([`order`]): new and changed notes and the files in `.trash/` first, then
//!   `trash.json`, then `folder.json`, then deletes and moves away. Hangar Note drops an entry
//!   whose file is missing; with this order it never sees an index naming a file that has not
//!   arrived. A move between two scopes is a move away from one and an arrival in the other, so
//!   it goes through Drive's park directory, each half under its own scope's lock
//!   ([`crate::apply::DiskActions::splits_move`]).
//! - **A lock not taken** (another program held it for the whole wait, or something else than a
//!   plain file is at its name) makes the scope count as a locked file: its operations fail as
//!   [`crate::apply::ActionError::Locked`] and are retried with the backoff of a locked file. After
//!   [`PAUSED_AFTER_MS`] of failing without a break the scope counts as paused for the reason
//!   `locked` ([`LockedScopes`]); it resumes by itself once the lock is taken again.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use hangar_drive_protocol::profile::{
    is_scope_key, FolderProfile, FOLDER_INDEX, TRASH_DIR, TRASH_INDEX,
};

use crate::apply::ActionError;
use crate::ports::{Clock, FileSystem, ScopeHold, ScopeLockError};

/// The lock file of a scope, as Hangar Note names it (`SCOPE_LOCK_FILE` there).
pub const LOCK_FILE: &str = ".lock";
/// How long taking a scope lock waits for another program at most.
pub const LOCK_WAIT: Duration = Duration::from_secs(2);
/// How often taking a scope lock tries while it waits.
pub const LOCK_RETRY: Duration = Duration::from_millis(10);
/// Renames under one hold at most.
pub const HOLD_RENAMES: u32 = 64;
/// Milliseconds one hold lasts at most before the lock is released and taken again.
pub const HOLD_MS: i64 = 250;
/// The longest wait before an operation that failed on a scope lock not taken is tried again.
/// A locked file waits up to about 17 minutes ([`crate::folder`]'s backoff), which suits a
/// file a program keeps open; a scope lock is held only for the few renames of one write, so
/// the scope must resume within a minute once it is free (ADR 0003, section 7: "resumes by
/// itself"), and the warning of a paused scope must go as soon. One try a minute costs at
/// most [`LOCK_WAIT`] per scope.
pub const SCOPE_LOCK_RETRY_MAX_MS: i64 = 60_000;
/// The longest an item that keeps failing holds back the higher places of its scope
/// ([`OrderGate`]). A failure that passes with time (the content not fetched, a locked file)
/// can also last: an object the server never delivers or delivers broken, a note another
/// program keeps locked. The server is not trusted, so a hold without an end would let it
/// freeze a scope's index and deletes for good. After 10 minutes the index, `trash.json` and
/// the deletes land in the order of [`order`] without the note, which is tried on; Hangar Note
/// then drops the entry of the missing note, as it would after any lost file.
pub const ORDER_HOLD_MAX_MS: i64 = 10 * 60 * 1000;
/// After this long of failing without a break, a scope whose lock is never free counts as paused
/// for the reason `locked`.
pub const PAUSED_AFTER_MS: i64 = 10 * 60 * 1000;

/// The scope `path` lies in, when the folder is of the notes profile and the path is an entry
/// inside a scope directory (`<scope>/...`). The scope directories themselves are entries of the
/// root and take no lock.
pub fn scope_of(profile: FolderProfile, path: &[String]) -> Option<&str> {
    if profile != FolderProfile::HangarNote1 {
        return None;
    }
    match path {
        [scope, _, ..] if is_scope_key(scope) => Some(scope.as_str()),
        _ => None,
    }
}

/// The place of an operation in the apply order of the notes profile (lower first): `target` is
/// the item's path in the target tree, `None` when it leaves the tree. 0 for everything else
/// (and for every item of a folder without a profile, which keeps the executor's order).
pub fn order(profile: FolderProfile, target: Option<&[String]>) -> u8 {
    if profile != FolderProfile::HangarNote1 {
        return 0;
    }
    match target {
        None => 3,
        Some(path) if profile.is_index_file(path) => match path {
            [_, name] if name == FOLDER_INDEX => 2,
            [_, trash, name] if trash == TRASH_DIR && name == TRASH_INDEX => 1,
            _ => 0,
        },
        Some(_) => 0,
    }
}

/// The order of a scope kept when an operation fails ([`order`]): Hangar Note never sees an
/// index naming a file that has not arrived (ADR 0003, section 7). An operation that fails for
/// a while (the content not fetched, a locked file, a full disk, the scope lock not taken), or
/// that waits in its backoff, holds back the operations of a higher place in its scope until a
/// later round; those fail as [`ActionError::Blocked`] and are tried again then. A lasting
/// failure (a name the disk refuses, an entry this device cannot hold) holds back nothing,
/// or the scope's index would never land again, and neither does an item failing for
/// [`ORDER_HOLD_MAX_MS`] or longer ([`Self::outlasted`]). Operations outside every scope are
/// never held back, so a folder without a profile keeps its order.
#[derive(Debug, Default)]
pub struct OrderGate {
    /// Per scope, the lowest place whose operation failed for a while.
    lowest: BTreeMap<String, u8>,
    /// The paths of items failing for [`ORDER_HOLD_MAX_MS`] or longer: their failures hold back
    /// nothing.
    outlasted: BTreeSet<Vec<String>>,
}

impl OrderGate {
    /// Whether `error` passes with time, and holds back the higher places of its scope.
    pub fn passing(error: &ActionError) -> bool {
        matches!(
            error,
            ActionError::Unavailable | ActionError::Locked | ActionError::DiskFull
        )
    }

    /// Holds back the places above `place` in `scope`.
    pub fn hold_back(&mut self, scope: &str, place: u8) {
        let lowest = self.lowest.entry(scope.to_owned()).or_insert(place);
        *lowest = (*lowest).min(place);
    }

    /// Whether an operation of `place` in `scope` (`None`: outside every scope) may run.
    /// Operations of the same place as a failed one run: two notes do not wait for each other.
    pub fn allows(&self, scope: Option<&str>, place: u8) -> bool {
        scope
            .and_then(|s| self.lowest.get(s))
            .is_none_or(|lowest| place <= *lowest)
    }

    /// Lets a failure of the operation at `path` hold back nothing: its item has failed for
    /// [`ORDER_HOLD_MAX_MS`] or longer.
    pub fn outlasted(&mut self, path: Vec<String>) {
        self.outlasted.insert(path);
    }

    /// Takes in the failure of an operation of `place` at `at` in `scope`.
    pub fn failed(&mut self, scope: Option<&str>, place: u8, at: &[String], error: &ActionError) {
        if let (Some(scope), true) = (scope, Self::passing(error)) {
            if !self.outlasted.contains(at) {
                self.hold_back(scope, place);
            }
        }
    }
}

/// The lock held now, with when it was taken and how many renames it covered.
struct Held {
    scope: String,
    _hold: ScopeHold,
    since_ms: i64,
    renames: u32,
}

/// The scope locks of one apply run (module docs): at most one held at a time, kept for up to
/// [`HOLD_RENAMES`] renames or [`HOLD_MS`]; a scope whose lock was not taken is not tried again
/// within the run, so its other operations fail at once instead of each waiting [`LOCK_WAIT`].
pub struct ScopeLocks<'a> {
    fs: &'a dyn FileSystem,
    clock: &'a dyn Clock,
    profile: FolderProfile,
    held: Option<Held>,
    taken: BTreeSet<String>,
    failed: BTreeMap<String, ScopeLockError>,
}

impl<'a> ScopeLocks<'a> {
    /// The locks of a run on `fs` for a folder of `profile`; a folder without a profile takes
    /// none.
    pub fn new(fs: &'a dyn FileSystem, clock: &'a dyn Clock, profile: FolderProfile) -> Self {
        Self {
            fs,
            clock,
            profile,
            held: None,
            taken: BTreeSet::new(),
            failed: BTreeMap::new(),
        }
    }

    /// The folder's profile.
    pub fn profile(&self) -> FolderProfile {
        self.profile
    }

    /// The scope of `path` in this folder ([`scope_of`]).
    pub fn scope_of<'p>(&self, path: &'p [String]) -> Option<&'p str> {
        scope_of(self.profile, path)
    }

    /// Before one rename that changes `path`: holds the lock of its scope, the one held already
    /// while it has room, else a new one, after the held one was released. Nothing for a path
    /// outside every scope.
    pub fn enter(&mut self, path: &[String]) -> Result<(), ScopeLockError> {
        let Some(scope) = scope_of(self.profile, path) else {
            return Ok(());
        };
        let now = self.clock.now_ms();
        if let Some(held) = &mut self.held {
            let fresh = now.saturating_sub(held.since_ms) < HOLD_MS && now >= held.since_ms;
            if held.scope == scope && held.renames < HOLD_RENAMES && fresh {
                held.renames += 1;
                return Ok(());
            }
        }
        // Released before another is taken: one scope lock at a time.
        self.held = None;
        if let Some(error) = self.failed.get(scope) {
            return Err(error.clone());
        }
        match self.fs.lock_scope(&[scope.to_owned()]) {
            Ok(hold) => {
                self.taken.insert(scope.to_owned());
                self.held = Some(Held {
                    scope: scope.to_owned(),
                    _hold: hold,
                    since_ms: self.clock.now_ms(),
                    renames: 1,
                });
                Ok(())
            }
            Err(error) => {
                self.failed.insert(scope.to_owned(), error.clone());
                Err(error)
            }
        }
    }

    /// Releases the lock held, if any: before anything that may wait.
    pub fn release(&mut self) {
        self.held = None;
    }

    /// The scopes whose lock was taken in this run.
    pub fn taken(&self) -> &BTreeSet<String> {
        &self.taken
    }

    /// The scopes whose lock was not taken in this run, with why.
    pub fn failed(&self) -> &BTreeMap<String, ScopeLockError> {
        &self.failed
    }
}

/// The scopes of a folder whose lock failed without a break since a point in time (module docs,
/// "A lock not taken"). Kept in memory: after a restart the count of 10 minutes starts again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockedScopes(BTreeMap<String, i64>);

impl LockedScopes {
    /// Takes in what a run found at `now_ms`: a scope whose lock was taken is free again, one
    /// whose lock failed has failed since its first failure, and a scope no operation waits for
    /// any more (`waiting` does not name it) is forgotten.
    pub fn note(
        &mut self,
        now_ms: i64,
        taken: &BTreeSet<String>,
        failed: &BTreeMap<String, ScopeLockError>,
        waiting: &BTreeSet<String>,
    ) {
        for scope in failed.keys() {
            let since = self.0.entry(scope.clone()).or_insert(now_ms);
            // A first failure noted before the clock went back counts from now.
            if *since > now_ms {
                *since = now_ms;
            }
        }
        self.0.retain(|scope, _| {
            failed.contains_key(scope) || (!taken.contains(scope) && waiting.contains(scope))
        });
    }

    /// The scopes paused at `now_ms`: failing for [`PAUSED_AFTER_MS`] or longer.
    pub fn paused(&self, now_ms: i64) -> Vec<String> {
        self.0
            .iter()
            .filter(|(_, since)| now_ms.saturating_sub(**since) >= PAUSED_AFTER_MS)
            .map(|(scope, _)| scope.clone())
            .collect()
    }

    /// The scopes failing now, paused or not yet.
    pub fn failing(&self) -> impl Iterator<Item = &String> {
        self.0.keys()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    const SCOPE: &str = "0123456789abcdef0123456789abcdef";

    fn p(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn only_entries_inside_a_scope_of_a_notes_folder_have_a_scope() {
        let notes = FolderProfile::HangarNote1;
        assert_eq!(scope_of(notes, &p(&["general", "a.md"])), Some("general"));
        assert_eq!(
            scope_of(notes, &p(&[SCOPE, ".trash", "1-a.md"])),
            Some(SCOPE)
        );
        assert_eq!(scope_of(notes, &p(&["general"])), None, "a scope itself");
        assert_eq!(scope_of(notes, &p(&["allgemein", "a.md"])), None);
        assert_eq!(scope_of(notes, &p(&[".hangar-drive", "x"])), None);
        assert_eq!(
            scope_of(FolderProfile::Plain, &p(&["general", "a.md"])),
            None
        );
    }

    #[test]
    fn notes_come_first_then_the_trash_index_then_the_index_then_deletes() {
        let notes = FolderProfile::HangarNote1;
        let note = p(&["general", "a.md"]);
        let trashed = p(&["general", ".trash", "1-a.md"]);
        let trash_index = p(&["general", ".trash", "trash.json"]);
        let index = p(&["general", "folder.json"]);
        assert_eq!(order(notes, Some(&note)), 0);
        assert_eq!(order(notes, Some(&trashed)), 0);
        assert_eq!(order(notes, Some(&p(&["general", ".trash"]))), 0);
        assert_eq!(order(notes, Some(&trash_index)), 1);
        assert_eq!(order(notes, Some(&index)), 2);
        assert_eq!(order(notes, None), 3);
        // A folder without a profile keeps the executor's order.
        for path in [&note, &trash_index, &index] {
            assert_eq!(order(FolderProfile::Plain, Some(path)), 0);
        }
        assert_eq!(order(FolderProfile::Plain, None), 0);
        // `folder.json` below the trash is no index.
        assert_eq!(
            order(notes, Some(&p(&["general", ".trash", "folder.json"]))),
            0
        );
    }

    /// A root that counts the locks it hands out and refuses the scopes in `busy`.
    #[derive(Default)]
    struct Counting {
        taken: Mutex<Vec<String>>,
        held: Arc<Mutex<BTreeSet<String>>>,
        busy: BTreeSet<String>,
    }

    struct Release(Arc<Mutex<BTreeSet<String>>>, String);

    impl Drop for Release {
        fn drop(&mut self) {
            self.0.lock().unwrap().remove(&self.1);
        }
    }

    impl Counting {
        fn taken(&self) -> usize {
            self.taken.lock().unwrap().len()
        }
    }

    impl FileSystem for Counting {
        fn stat(&self, _: &[String]) -> Result<Option<crate::ports::Stat>, crate::ports::FsError> {
            Ok(None)
        }
        fn list(
            &self,
            _: &[String],
        ) -> Result<Vec<crate::ports::ListEntry>, crate::ports::FsError> {
            Ok(Vec::new())
        }
        fn read_at(
            &self,
            _: &[String],
            _: u64,
            _: &mut [u8],
        ) -> Result<usize, crate::ports::FsError> {
            Ok(0)
        }
        fn create_dir(&self, _: &[String]) -> Result<(), crate::ports::FsError> {
            Ok(())
        }
        fn write_atomic(
            &self,
            _: &[String],
            _: &mut dyn FnMut(&mut dyn std::io::Write) -> Result<(), crate::ports::FsError>,
            _: i64,
            _: bool,
            _: Option<crate::ports::Expect>,
        ) -> Result<crate::ports::Stat, crate::ports::FsError> {
            Err(crate::ports::FsError::NotFound)
        }
        fn rename(&self, _: &[String], _: &[String]) -> Result<(), crate::ports::FsError> {
            Ok(())
        }
        fn remove_file(
            &self,
            _: &[String],
            _: crate::ports::Expect,
        ) -> Result<(), crate::ports::FsError> {
            Ok(())
        }
        fn remove_dir(&self, _: &[String]) -> Result<(), crate::ports::FsError> {
            Ok(())
        }
        fn set_meta(
            &self,
            _: &[String],
            _: i64,
            _: bool,
            _: crate::ports::Expect,
        ) -> Result<(), crate::ports::FsError> {
            Ok(())
        }
        fn lock_scope(&self, scope: &[String]) -> Result<ScopeHold, ScopeLockError> {
            let name = scope.join("/");
            if self.busy.contains(&name) {
                return Err(ScopeLockError::Busy);
            }
            assert!(
                self.held.lock().unwrap().is_empty(),
                "two scope locks at once"
            );
            self.held.lock().unwrap().insert(name.clone());
            self.taken.lock().unwrap().push(name.clone());
            Ok(ScopeHold::new(Release(Arc::clone(&self.held), name)))
        }
    }

    #[test]
    fn one_hold_covers_at_most_64_renames_and_one_lock_is_held_at_a_time() {
        let fs = Counting::default();
        let clock = crate::memory::ManualClock::at(1_000);
        let mut locks = ScopeLocks::new(&fs, &clock, FolderProfile::HangarNote1);
        for n in 0..130 {
            locks.enter(&p(&["general", &format!("{n}.md")])).unwrap();
        }
        assert_eq!(fs.taken(), 3, "64 + 64 + 2");
        // Another scope releases the first before it is taken (the root asserts it).
        locks.enter(&p(&[SCOPE, "a.md"])).unwrap();
        locks.enter(&p(&["general", "b.md"])).unwrap();
        assert_eq!(fs.taken(), 5);
        // Outside every scope nothing is taken, and the held lock stays.
        locks.enter(&p(&["general"])).unwrap();
        assert_eq!(fs.taken(), 5);
        locks.release();
        assert!(fs.held.lock().unwrap().is_empty());
        assert_eq!(
            locks.taken().iter().cloned().collect::<Vec<_>>(),
            [SCOPE, "general"]
        );
    }

    #[test]
    fn one_hold_lasts_at_most_250_ms() {
        let fs = Counting::default();
        let clock = crate::memory::ManualClock::at(1_000);
        let mut locks = ScopeLocks::new(&fs, &clock, FolderProfile::HangarNote1);
        locks.enter(&p(&["general", "a.md"])).unwrap();
        clock.advance(HOLD_MS - 1);
        locks.enter(&p(&["general", "b.md"])).unwrap();
        assert_eq!(fs.taken(), 1);
        clock.advance(1);
        locks.enter(&p(&["general", "c.md"])).unwrap();
        assert_eq!(fs.taken(), 2);
        // A clock that went back ends the hold as well.
        clock.advance(-10_000);
        locks.enter(&p(&["general", "d.md"])).unwrap();
        assert_eq!(fs.taken(), 3);
    }

    #[test]
    fn a_busy_scope_is_tried_once_per_run_and_the_others_go_on() {
        let fs = Counting {
            busy: [SCOPE.to_owned()].into(),
            ..Counting::default()
        };
        let clock = crate::memory::ManualClock::at(1_000);
        let mut locks = ScopeLocks::new(&fs, &clock, FolderProfile::HangarNote1);
        assert_eq!(locks.enter(&p(&[SCOPE, "a.md"])), Err(ScopeLockError::Busy));
        assert_eq!(locks.enter(&p(&[SCOPE, "b.md"])), Err(ScopeLockError::Busy));
        locks.enter(&p(&["general", "a.md"])).unwrap();
        assert_eq!(locks.failed().keys().cloned().collect::<Vec<_>>(), [SCOPE]);
        // A plain folder takes no lock at all.
        let mut plain = ScopeLocks::new(&fs, &clock, FolderProfile::Plain);
        plain.enter(&p(&[SCOPE, "a.md"])).unwrap();
    }

    #[test]
    fn a_passing_failure_holds_back_the_higher_places_of_its_scope_only() {
        let mut gate = OrderGate::default();
        assert!(gate.allows(Some("general"), 3));
        gate.failed(Some("general"), 0, &[], &ActionError::Unavailable);
        assert!(gate.allows(Some("general"), 0), "another note still lands");
        for place in 1..=3 {
            assert!(!gate.allows(Some("general"), place), "place {place}");
        }
        assert!(gate.allows(Some(SCOPE), 2), "another scope goes on");
        assert!(gate.allows(None, 3), "outside every scope");
        // `trash.json` failing holds back `folder.json` and the deletes, not the notes.
        let mut gate = OrderGate::default();
        gate.failed(Some(SCOPE), 1, &[], &ActionError::Locked);
        assert!(gate.allows(Some(SCOPE), 0) && gate.allows(Some(SCOPE), 1));
        assert!(!gate.allows(Some(SCOPE), 2) && !gate.allows(Some(SCOPE), 3));
        // A lower failure later lowers the bound; a higher one does not raise it.
        gate.failed(Some(SCOPE), 0, &[], &ActionError::DiskFull);
        gate.failed(Some(SCOPE), 2, &[], &ActionError::Locked);
        assert!(!gate.allows(Some(SCOPE), 1));
    }

    #[test]
    fn a_lasting_failure_holds_back_nothing() {
        let mut gate = OrderGate::default();
        for error in [
            ActionError::Exists,
            ActionError::CannotSync("marker".into()),
            ActionError::Changed,
            ActionError::Io("marker".into()),
            ActionError::Blocked,
        ] {
            gate.failed(Some("general"), 0, &[], &error);
        }
        assert!(gate.allows(Some("general"), 2));
        assert!(gate.allows(Some("general"), 3));
        // An item failing for 10 minutes or longer holds back nothing either.
        let note = vec!["general".to_owned(), "a.md".to_owned()];
        gate.outlasted(note.clone());
        gate.failed(Some("general"), 0, &note, &ActionError::Unavailable);
        assert!(gate.allows(Some("general"), 3));
        gate.failed(Some("general"), 0, &[], &ActionError::Unavailable);
        assert!(
            !gate.allows(Some("general"), 3),
            "another note still holds back"
        );
    }

    #[test]
    fn a_scope_failing_for_10_minutes_is_paused_until_its_lock_is_taken() {
        let mut locked = LockedScopes::default();
        let failed: BTreeMap<String, ScopeLockError> =
            [(SCOPE.to_owned(), ScopeLockError::Busy)].into();
        let waiting: BTreeSet<String> = [SCOPE.to_owned()].into();
        let none = BTreeSet::new();
        let start = 1_000_000;
        locked.note(start, &none, &failed, &waiting);
        assert!(locked.paused(start + PAUSED_AFTER_MS - 1).is_empty());
        // Rounds in between that only wait (backoff) keep the first failure.
        locked.note(start + 60_000, &none, &BTreeMap::new(), &waiting);
        locked.note(start + 300_000, &none, &failed, &waiting);
        assert_eq!(locked.paused(start + PAUSED_AFTER_MS), [SCOPE]);
        // The lock is taken again: free at once.
        let taken: BTreeSet<String> = [SCOPE.to_owned()].into();
        locked.note(
            start + PAUSED_AFTER_MS + 1,
            &taken,
            &BTreeMap::new(),
            &waiting,
        );
        assert!(locked.paused(start + 2 * PAUSED_AFTER_MS).is_empty());
        // Nothing waits for the scope any more: forgotten.
        locked.note(start, &none, &failed, &waiting);
        locked.note(start + 1, &none, &BTreeMap::new(), &none);
        assert_eq!(locked.failing().count(), 0);
    }
}
