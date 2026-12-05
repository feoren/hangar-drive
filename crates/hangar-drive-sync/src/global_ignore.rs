//! The global ignore list: one file of the app in its configuration folder, written like a
//! `.gitignore`, that holds for every folder of this device (ADR 0001, amendment "global ignore
//! file"). The text is a layer of every folder's rules
//! ([`crate::ignore_file::IgnoreRules::parse_layers`]), so what it matches is treated exactly like
//! what a folder's own `.hangarignore` matches: never scanned, uploaded, downloaded, written,
//! renamed or deleted here, no question, nothing that leaves this device, and what the server
//! holds there stays as it is.
//!
//! The file belongs to this device alone. It is never inside a synced folder, so no other device
//! writes it, and a change of it needs no hold or notice the way a change of a folder's file
//! from another device does ([`crate::folder`]). The app makes it with the defaults when it is
//! missing and never replaces one that is there (`src-tauri/src/ignore_list.rs`).
//!
//! [`GlobalIgnore`] is the handle every folder round asks. It answers with a text it *knows* or
//! says it does not ([`GlobalText::Unknown`]), and an unknown answer changes nothing: the folder
//! keeps the text it stored, also after a restart. A file that is gone, is a directory, cannot be
//! read now (an editor holds it, no access) or holds text that does not compile is unknown, so a
//! start with a bad file in its place never switches the list off. A link to a regular file is
//! read like the file (the link check guards the editor start only).
//!
//! **A change waits for the file to settle** ([`SETTLE`]), so a program that truncates the file
//! and writes it again, or a person half way through typing, never switches the list off for a
//! moment (it would free every ignored entry and send it up):
//!
//! - The file is read at every look and its *stamp* is size, modification time and a hash of its
//!   content, so a change of the same size within the same clock tick is seen as well.
//! - A text that differs from the one that holds waits: it holds once the same stamp is still
//!   there after [`SETTLE`] has passed on a monotonic clock since it was first seen. The time of
//!   the file is only part of the stamp, never compared with the clock, so a file dated far in
//!   the future settles like any other.
//! - **Only rules added** (every rule line of the holding text is still there and the new lines
//!   are no `!` lines) holds at once: nothing is freed by it, so nothing needs to wait.
//! - **The first text of a new handle** (a start) holds at once only when the file is older than
//!   [`SETTLE`] or the app made it in this very start ([`GlobalIgnore::file_made`]); a file
//!   freshly emptied or written by something else is unknown until it has settled, and the text
//!   stored with each folder holds meanwhile (review L1).

use std::fmt;
use std::hash::{Hash, Hasher};
use std::io::Read as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::ignore_file::{text_of, IgnoreRules, MAX_BYTES};

/// The name of the global list in the app's configuration folder.
pub const GLOBAL_FILE: &str = "global-ignore.txt";

/// How long a changed state must stay the same (module docs).
pub const SETTLE: Duration = Duration::from_secs(2);

/// What the handle knows of the list now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlobalText {
    /// The text that holds; `None` is no global rules (a list that was never set).
    Known(Option<Arc<str>>),
    /// The file cannot tell now (see the module docs): nothing changes.
    Unknown,
}

/// Where the global list comes from: a file the app watches, or a text set directly (tests,
/// callers without a file).
pub struct GlobalIgnore {
    path: Option<PathBuf>,
    settle: Duration,
    /// The monotonic clock the settle time is measured on; tests move it by hand, so no test
    /// depends on how fast the machine runs.
    clock: Clock,
    seen: Mutex<Seen>,
}

type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

fn system_clock() -> Clock {
    Arc::new(Instant::now)
}

/// Size, modification time and a hash of the content.
type Stamp = (u64, SystemTime, u64);

#[derive(Default)]
struct Seen {
    /// A text has been taken in (`text` is it, also when it is empty).
    have: bool,
    text: Option<Arc<str>>,
    /// A different state seen with this stamp, and when it was first seen.
    pending: Option<(Stamp, Instant)>,
}

impl fmt::Debug for GlobalIgnore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GlobalIgnore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Default for GlobalIgnore {
    fn default() -> Self {
        Self {
            path: None,
            settle: SETTLE,
            clock: system_clock(),
            seen: Mutex::default(),
        }
    }
}

impl GlobalIgnore {
    /// No global rules, and none to read.
    pub fn none() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The list in the file at `path`, read at every look.
    pub fn file(path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            path: Some(path),
            settle: SETTLE,
            clock: system_clock(),
            seen: Mutex::default(),
        })
    }

    /// [`Self::file`] with another settle time and a clock the test moves.
    #[cfg(test)]
    fn file_clocked(path: PathBuf, settle: Duration, clock: Clock) -> Arc<Self> {
        Arc::new(Self {
            path: Some(path),
            settle,
            clock,
            seen: Mutex::default(),
        })
    }

    /// The list in the file at `path`, which this start of the app has just made with `text`:
    /// that text holds at once, however new the file is.
    pub fn file_made(path: PathBuf, text: &str) -> Arc<Self> {
        Arc::new(Self {
            path: Some(path),
            settle: SETTLE,
            clock: system_clock(),
            seen: Mutex::new(Seen {
                have: true,
                text: Some(Arc::from(text)),
                pending: None,
            }),
        })
    }

    /// The list as `text`, until [`Self::set`] changes it.
    pub fn fixed(text: Option<&str>) -> Arc<Self> {
        let list = Self::default();
        list.set(text);
        Arc::new(list)
    }

    /// Replaces the text of a list that has no file; with a file, the file decides.
    pub fn set(&self, text: Option<&str>) {
        if self.path.is_none() {
            self.seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .text = text.map(Arc::from);
        }
    }

    /// The text of the list now (module docs).
    pub fn text(&self) -> GlobalText {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(path) = &self.path else {
            return GlobalText::Known(seen.text.clone());
        };
        // `metadata` follows a link: a link to a regular file is read like the file.
        let meta = match std::fs::metadata(path) {
            Ok(meta) if meta.is_file() => meta,
            _ => return GlobalText::Unknown,
        };
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let mut bytes = Vec::new();
        let read = std::fs::File::open(path)
            .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes));
        if read.is_err() {
            return GlobalText::Unknown;
        }
        let text = text_of(&bytes);
        // Text that does not compile is no answer, as in a folder's file.
        if IgnoreRules::parse(&text).is_none() {
            return GlobalText::Unknown;
        }
        let stamp = (meta.len(), modified, {
            let mut hasher = std::hash::DefaultHasher::new();
            bytes.hash(&mut hasher);
            hasher.finish()
        });
        let next: Option<Arc<str>> = Some(Arc::from(text));
        if seen.have {
            if next == seen.text {
                seen.pending = None;
                return GlobalText::Known(seen.text.clone());
            }
            let additive = only_rules_added(
                seen.text.as_deref().unwrap_or_default(),
                next.as_deref().unwrap_or_default(),
            );
            if additive || self.waited(&mut seen, stamp) {
                seen.text = next;
                seen.pending = None;
            }
            return GlobalText::Known(seen.text.clone());
        }
        // No text known yet: a file the app has not just made and that is younger than the settle
        // time may be half written (review L1), so it is unknown until it has settled.
        let young = SystemTime::now()
            .duration_since(modified)
            .is_ok_and(|age| age < self.settle);
        if young && !self.waited(&mut seen, stamp) {
            return GlobalText::Unknown;
        }
        seen.have = true;
        seen.text = next;
        seen.pending = None;
        GlobalText::Known(seen.text.clone())
    }

    /// Whether `stamp` has been there for the settle time, measured on the monotonic clock from
    /// the first look at it; a look at another stamp starts again.
    fn waited(&self, seen: &mut Seen, stamp: Stamp) -> bool {
        match seen.pending {
            Some((pending, since)) if pending == stamp => {
                (self.clock)().saturating_duration_since(since) >= self.settle
            }
            _ => {
                seen.pending = Some((stamp, (self.clock)()));
                false
            }
        }
    }
}

/// The rule lines of `text`: no comments, no blank lines, trailing white space left out.
fn rule_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
}

/// Whether `new` only adds rules to `old`: the rule lines of `old` are still in `new`, in the
/// same order, and no line that is new is a `!` line (that would take an entry back, which frees
/// it). The order counts because the last matching line decides: `*.log` moved below
/// `!keep.log` frees `keep.log` without a line gone. A line without `!` added anywhere only
/// ignores more.
fn only_rules_added(old: &str, new: &str) -> bool {
    let mut new_lines = rule_lines(new);
    let mut added_negation = false;
    for line in rule_lines(old) {
        loop {
            match new_lines.next() {
                Some(l) if l == line => break,
                Some(l) => added_negation |= l.starts_with('!'),
                None => return false,
            }
        }
    }
    !added_negation && new_lines.all(|l| !l.starts_with('!'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::ScratchDir as Scratch;

    /// A settle time no slow machine reaches between two looks of a test: the waits are made
    /// on the test's own clock ([`Clock`]), never by sleeping.
    const SHORT: Duration = Duration::from_secs(60);
    /// Ages of files that are old for [`SHORT`].
    const OLD: u64 = 3600;

    /// A monotonic clock the test moves by hand.
    #[derive(Clone)]
    struct TestClock(Arc<Mutex<Instant>>);

    impl TestClock {
        fn new() -> Self {
            Self(Arc::new(Mutex::new(Instant::now())))
        }
        fn advance(&self, by: Duration) {
            *self.0.lock().unwrap() += by;
        }
        fn clock(&self) -> Clock {
            let at = Arc::clone(&self.0);
            Arc::new(move || *at.lock().unwrap())
        }
    }

    fn known(text: &str) -> GlobalText {
        GlobalText::Known(Some(Arc::from(text)))
    }

    fn set_time(path: &std::path::Path, at: SystemTime) {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(at).unwrap();
    }

    /// Writes `text` and gives the file a modification time `age` seconds in the past.
    fn write_aged(path: &std::path::Path, text: &str, age: u64) {
        std::fs::write(path, text).unwrap();
        set_time(path, SystemTime::now() - Duration::from_secs(age));
    }

    fn handle(path: &std::path::Path, clock: &TestClock) -> Arc<GlobalIgnore> {
        GlobalIgnore::file_clocked(path.to_path_buf(), SHORT, clock.clock())
    }

    #[test]
    fn a_fixed_list_is_replaced_and_a_file_list_ignores_set() {
        let list = GlobalIgnore::fixed(Some("a\n"));
        assert_eq!(list.text(), known("a\n"));
        list.set(Some("b\n"));
        assert_eq!(list.text(), known("b\n"));
        list.set(None);
        assert_eq!(list.text(), GlobalText::Known(None));
        assert_eq!(GlobalIgnore::none().text(), GlobalText::Known(None));
        let scratch = Scratch::new("global-ignore-set");
        let path = scratch.path().join(GLOBAL_FILE);
        write_aged(&path, "from-file\n", OLD);
        let file = GlobalIgnore::file(path);
        file.set(Some("other\n"));
        assert_eq!(file.text(), known("from-file\n"));
    }

    #[test]
    fn a_file_that_tells_nothing_is_unknown_and_never_no_rules() {
        let scratch = Scratch::new("global-ignore-unknown");
        let path = scratch.path().join(GLOBAL_FILE);
        let list = GlobalIgnore::file(path.clone());
        assert_eq!(list.text(), GlobalText::Unknown, "missing");
        // A directory in its place.
        std::fs::create_dir(&path).unwrap();
        assert_eq!(list.text(), GlobalText::Unknown, "directory");
        std::fs::remove_dir(&path).unwrap();
        // A link to a regular file is read like the file; a link to a directory is not.
        let target = scratch.path().join("target.txt");
        write_aged(&target, "linked\n", OLD);
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&target, &path).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&target, &path).is_ok();
        if linked {
            assert_eq!(list.text(), known("linked\n"), "link to a file");
            // Gone again: unknown, and the next handle (a restart) learns nothing from it.
            std::fs::remove_file(&path).unwrap();
            assert_eq!(list.text(), GlobalText::Unknown);
            assert_eq!(GlobalIgnore::file(path.clone()).text(), GlobalText::Unknown);
        }
        // Counter-check: a plain regular file in the same place is known at once.
        write_aged(&path, "plain\n", OLD);
        assert_eq!(GlobalIgnore::file(path).text(), known("plain\n"));
    }

    #[test]
    fn a_file_nobody_may_read_is_unknown() {
        let scratch = Scratch::new("global-ignore-locked");
        let path = scratch.path().join(GLOBAL_FILE);
        write_aged(&path, "secret\n", OLD);
        #[cfg(windows)]
        let _held = {
            use std::os::windows::fs::OpenOptionsExt as _;
            // No sharing: a read by anyone else fails with a sharing violation.
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&path)
                .unwrap()
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
            // A test running as root reads it anyway: nothing to check then.
            if std::fs::File::open(&path).is_ok() {
                return;
            }
        }
        assert_eq!(GlobalIgnore::file(path).text(), GlobalText::Unknown);
    }

    /// A removal waits for the file to settle; the clock is the monotonic one, so the time of the
    /// file does not matter.
    #[test]
    fn a_removal_holds_only_once_the_same_state_has_settled() {
        let scratch = Scratch::new("global-ignore-settle");
        let path = scratch.path().join(GLOBAL_FILE);
        write_aged(&path, "one\ntwo\n", OLD);
        let clock = TestClock::new();
        let list = handle(&path, &clock);
        assert_eq!(
            list.text(),
            known("one\ntwo\n"),
            "an old file holds at once"
        );
        // Truncated to nothing: the old text holds, at every look until it has settled.
        std::fs::write(&path, "").unwrap();
        assert_eq!(list.text(), known("one\ntwo\n"), "first look");
        clock.advance(SHORT - Duration::from_millis(1));
        assert_eq!(
            list.text(),
            known("one\ntwo\n"),
            "just before the settle time"
        );
        // Counter-check: the same state, still there once the settle time is over, holds.
        clock.advance(Duration::from_millis(1));
        assert_eq!(list.text(), known(""), "settled");
        // From no rules, a text only adds: at once.
        write_aged(&path, "three\n", OLD);
        assert_eq!(list.text(), known("three\n"));
        write_aged(&path, "four\n", OLD);
        assert_eq!(list.text(), known("three\n"), "a rule gone waits");
        // Another change in the middle of waiting starts the wait again.
        clock.advance(SHORT / 2);
        write_aged(&path, "five\n", OLD + 1);
        assert_eq!(list.text(), known("three\n"), "another stamp starts again");
        clock.advance(SHORT / 2 + Duration::from_millis(1));
        assert_eq!(
            list.text(),
            known("three\n"),
            "not long enough since the new stamp"
        );
        clock.advance(SHORT / 2);
        assert_eq!(list.text(), known("five\n"));
    }

    /// A file dated an hour ahead settles like any other (review L2): its time is only a stamp.
    #[test]
    fn a_file_dated_in_the_future_still_settles() {
        let scratch = Scratch::new("global-ignore-future");
        let path = scratch.path().join(GLOBAL_FILE);
        write_aged(&path, "one\ntwo\n", OLD);
        let clock = TestClock::new();
        let list = handle(&path, &clock);
        assert_eq!(list.text(), known("one\ntwo\n"));
        std::fs::write(&path, "one\n").unwrap();
        set_time(&path, SystemTime::now() + Duration::from_secs(3600));
        assert_eq!(list.text(), known("one\ntwo\n"));
        clock.advance(SHORT);
        assert_eq!(list.text(), known("one\n"), "the new rule holds after all");
    }

    /// A change of the same size inside one clock tick is seen through the hash (review H1).
    #[test]
    fn a_change_of_the_same_size_and_time_is_seen() {
        let scratch = Scratch::new("global-ignore-hash");
        let path = scratch.path().join(GLOBAL_FILE);
        let at = SystemTime::now() - Duration::from_secs(OLD);
        std::fs::write(&path, "aaaa\n").unwrap();
        set_time(&path, at);
        let clock = TestClock::new();
        let list = handle(&path, &clock);
        assert_eq!(list.text(), known("aaaa\n"));
        std::fs::write(&path, "bbbb\n").unwrap();
        set_time(&path, at);
        assert_eq!(list.text(), known("aaaa\n"), "seen, and waiting");
        clock.advance(SHORT);
        assert_eq!(list.text(), known("bbbb\n"));
    }

    /// Only rules added hold at once, a removal, a new `!` line and a reordering wait (review
    /// H3).
    #[test]
    fn only_added_rules_hold_at_once() {
        let scratch = Scratch::new("global-ignore-additive");
        let path = scratch.path().join(GLOBAL_FILE);
        write_aged(&path, "# list\na/\nb/\n", OLD);
        let clock = TestClock::new();
        let list = handle(&path, &clock);
        assert_eq!(list.text(), known("# list\na/\nb/\n"));
        // A rule and a comment added: at once.
        std::fs::write(&path, "# list, edited\na/\nb/\nc/\n").unwrap();
        assert_eq!(list.text(), known("# list, edited\na/\nb/\nc/\n"));
        // A rule gone: waits.
        std::fs::write(&path, "a/\nc/\n").unwrap();
        assert_eq!(list.text(), known("# list, edited\na/\nb/\nc/\n"));
        // A rule added together with another one gone: waits too.
        std::fs::write(&path, "a/\nc/\nd/\n").unwrap();
        assert_eq!(list.text(), known("# list, edited\na/\nb/\nc/\n"));
        // A `!` line is a rule added that frees an entry: waits.
        std::fs::write(&path, "# list, edited\na/\nb/\nc/\n!a/keep\n").unwrap();
        assert_eq!(list.text(), known("# list, edited\na/\nb/\nc/\n"));
        clock.advance(SHORT);
        assert_eq!(list.text(), known("# list, edited\na/\nb/\nc/\n!a/keep\n"));
        // The same lines in another order free `keep.log` (the last match decides): waits.
        write_aged(&path, "*.log\n!keep.log\n", OLD);
        clock.advance(SHORT);
        list.text();
        clock.advance(SHORT);
        assert_eq!(list.text(), known("*.log\n!keep.log\n"));
        std::fs::write(&path, "!keep.log\n*.log\n").unwrap();
        assert_eq!(list.text(), known("*.log\n!keep.log\n"), "reordered waits");
        // Counter-check: a line added between them only ignores more: at once.
        std::fs::write(&path, "*.log\nnew/\n!keep.log\n").unwrap();
        assert_eq!(list.text(), known("*.log\nnew/\n!keep.log\n"));
    }

    #[test]
    fn the_order_of_the_kept_rules_counts() {
        assert!(only_rules_added("a\nb\n", "a\nx\nb\ny\n"));
        assert!(only_rules_added("", "a\n"));
        assert!(!only_rules_added("a\nb\n", "b\na\n"));
        assert!(!only_rules_added("a\n", "!x\na\n"));
        assert!(!only_rules_added("a\n", "a\n!x\n"));
        assert!(!only_rules_added("a\nb\n", "a\n"));
        // Comments and trailing white space are no rules.
        assert!(only_rules_added("# c\na\n", "a  \n# other\n"));
    }

    /// The first text of a new handle holds at once only for an old file or one the app made in
    /// this start; a file freshly emptied or written by something else is unknown (review L1).
    #[test]
    fn a_half_written_file_at_the_start_is_unknown_until_it_settled() {
        let scratch = Scratch::new("global-ignore-start");
        let path = scratch.path().join(GLOBAL_FILE);
        // Freshly emptied, as an editor or a crash leaves it.
        std::fs::write(&path, "").unwrap();
        let clock = TestClock::new();
        let list = handle(&path, &clock);
        assert_eq!(list.text(), GlobalText::Unknown);
        assert_eq!(list.text(), GlobalText::Unknown, "still new");
        clock.advance(SHORT);
        assert_eq!(
            list.text(),
            known(""),
            "settled, so it is what the person left"
        );
        // The file the app has just made holds at once.
        let made = scratch.path().join("made.txt");
        std::fs::write(&made, "made/\n").unwrap();
        assert_eq!(
            GlobalIgnore::file_made(made.clone(), "made/\n").text(),
            known("made/\n")
        );
        // Counter-checks: the same fresh file under a plain handle is unknown, an old one is not.
        assert_eq!(handle(&made, &TestClock::new()).text(), GlobalText::Unknown);
        write_aged(&made, "made/\n", OLD);
        assert_eq!(handle(&made, &TestClock::new()).text(), known("made/\n"));
    }

    #[test]
    fn the_file_is_read_within_the_bounds_of_a_folders_file() {
        let scratch = Scratch::new("global-ignore-bounds");
        let path = scratch.path().join(GLOBAL_FILE);
        let mut big = vec![b'#'; MAX_BYTES - 4];
        big.extend_from_slice(b"\nlate-name.txt\n");
        std::fs::write(&path, &big).unwrap();
        set_time(&path, SystemTime::now() - Duration::from_secs(OLD));
        let GlobalText::Known(Some(text)) = GlobalIgnore::file(path).text() else {
            panic!("a text");
        };
        assert!(text.len() <= MAX_BYTES);
        assert!(!text.contains("late-name"));
    }
}
