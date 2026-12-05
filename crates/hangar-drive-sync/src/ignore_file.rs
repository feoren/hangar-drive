//! The ignore file of a synced folder: `.hangarignore` at its root, written like `.gitignore`
//! (ADR 0001, amendment "ignore file per folder").
//!
//! **Synced with the folder.** The file is an ordinary entry of the folder, so a rule written on
//! one device holds on every device. Every device takes it from its own disk: what the file
//! matches is never scanned, uploaded, downloaded, written, renamed or deleted here, exactly like
//! a `.git` or a directory this device excludes ([`crate::ignored`], [`crate::exclusions`]). What
//! the server holds there already stays as it is: it is carried over unchanged, and deleting it
//! here never goes out.
//!
//! **Syntax** ([`ignore::gitignore`]): `#` starts a comment, `*` and `?` match within a name,
//! `**` across directories, a `/` at the end matches directories only, a `/` at the start (or in
//! the middle) anchors the pattern at the folder's root, `!` takes an entry back in. As in Git,
//! nothing below an ignored directory can be taken back. Only the file at the root counts (no
//! nested files in this version), and names compare without regard to case, so a folder decides
//! the same on Windows, macOS and Linux.
//!
//! **What a rule can never reach:** the root itself, the file itself and the reserved directory
//! `.hangar-drive`; a path is always below the root, so no pattern names anything outside it.
//!
//! **The file comes from other devices** and is read with bounds: at most [`MAX_BYTES`] bytes and
//! [`MAX_LINES`] lines are read, a line longer than [`MAX_LINE_BYTES`] is skipped, as is a line
//! that is no pattern. The patterns compile to finite automata (`regex-automata` through
//! `globset`), which match in time linear in the path, never with backtracking.
//!
//! **Which rules hold** ([`next_text`]): the file on this disk. While it is missing here, the
//! rules stay as they were as long as the synced tree still holds it (a delete not gone out yet,
//! an editor that saves by delete and write), the defaults hold while the file is on its way down
//! from the server, and none once it is gone everywhere. A file that cannot be read now keeps the
//! rules as they were. The text in effect is stored with the folder, so the rules are the same
//! after a restart before the disk is read again.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::Path;

use hangar_drive_protocol::name::RESERVED_ROOT_DIR;
use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::tree::{Tree, ROOT};

/// The name of the ignore file at a folder's root.
pub const IGNORE_FILE: &str = ".hangarignore";
/// The most bytes of the file that are read; the rest counts for nothing.
pub const MAX_BYTES: usize = 64 * 1024;
/// The most lines of the file that are read; the rest counts for nothing.
pub const MAX_LINES: usize = 1000;
/// A longer line is skipped: no real pattern is that long, and it bounds what one line compiles
/// to.
pub const MAX_LINE_BYTES: usize = 512;

/// The patterns a new ignore file holds: only names that are generated beyond doubt, never one
/// that people also give their own work (`build`, `dist`, `target`; a Cargo `target` is still
/// found by its `CACHEDIR.TAG`, [`crate::exclusions`]). Office and LibreOffice lock files
/// (`~$*`, `.~lock.*#`) are on the built-in ignore list already
/// ([`hangar_drive_protocol::name::is_ignored`]).
pub const DEFAULT_PATTERNS: &[&str] = &[
    "node_modules/",
    "__pycache__/",
    ".venv/",
    ".pytest_cache/",
    ".mypy_cache/",
    ".ruff_cache/",
    ".tox/",
    ".gradle/",
    ".next/",
    ".nuxt/",
    ".svelte-kit/",
    ".turbo/",
    ".parcel-cache/",
];

/// The comment at the head of a new ignore file.
const HEADER: &str = "\
# Hangar Drive ignore list. Files and folders that match a line below are not
# synced by any of your devices; what is on the server already stays there.
# One pattern per line, as in .gitignore: \"#\" starts a comment, a \"/\" at the
# end matches folders only, a \"/\" at the start matches from the top of this
# folder, \"!\" takes an entry back in.
";

/// The content of a new ignore file: [`HEADER`], then [`DEFAULT_PATTERNS`], one per line.
pub fn default_content() -> String {
    let mut text = String::from(HEADER);
    text.push('\n');
    for pattern in DEFAULT_PATTERNS {
        text.push_str(pattern);
        text.push('\n');
    }
    text
}

/// The compiled rules of one ignore file.
///
/// While no line takes an entry back (`!`), the order of the lines does not matter: an entry is
/// ignored when any pattern matches it or a directory above it. Then a pattern without a `/` (but
/// a trailing one) only ever looks at an entry's name, so it is matched against the name alone,
/// a plain name (`node_modules/`, `Thumbs.db`) even by lookup, and the walk of a tree needs no
/// paths and no order: through the matcher on whole paths every entry cost about 0.7 µs, at
/// 160,000 entries 110 ms per walk, and the planner walks several times a round
/// (`tests/perf_paths.rs`, `measure_ignored_items_with_the_ignore_file`). A file with a `!` line
/// goes to the path matcher as a whole and is walked from the root down.
#[derive(Clone)]
pub struct IgnoreRules {
    /// Plain names for any entry, lowered.
    names: HashSet<String>,
    /// Plain names for directories only, lowered.
    dir_names: HashSet<String>,
    /// The other patterns without a `/`, lowered, matched against a name.
    name_matcher: Gitignore,
    /// The patterns with a `/` (every pattern of a file with a `!` line), lowered, matched
    /// against a path.
    path_matcher: Gitignore,
    /// A hash of the lines read, so caches of what the rules leave out see a change of them
    /// ([`crate::exclusions::Excluded::fingerprint`]).
    digest: u64,
}

impl std::fmt::Debug for IgnoreRules {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IgnoreRules")
            .field("names", &(self.names.len() + self.dir_names.len()))
            .field("name_patterns", &self.name_matcher.len())
            .field("path_patterns", &self.path_matcher.len())
            .finish()
    }
}

/// How one line of a file without `!` lines is matched (see [`IgnoreRules`]).
enum LineKind<'a> {
    /// One plain name; `true` for directories only.
    Name(&'a str, bool),
    /// A pattern against the entry's name.
    NamePattern,
    /// A pattern against the entry's path.
    PathPattern,
}

fn line_kind(line: &str) -> LineKind<'_> {
    let (name, dir_only) = match line.strip_suffix('/') {
        Some(name) => (name, true),
        None => (line, false),
    };
    if name.contains('/') {
        return LineKind::PathPattern;
    }
    let plain = !name.is_empty()
        && !name.starts_with(['#', '!'])
        && name.trim() == name
        && !name.contains(['\\', '*', '?', '[', ']', '{', '}']);
    if plain {
        LineKind::Name(name, dir_only)
    } else {
        LineKind::NamePattern
    }
}

impl IgnoreRules {
    /// The rules of `text` within the bounds of the module docs; `None` when they cannot be
    /// compiled as a whole (the caller keeps the rules it has).
    pub fn parse(text: &str) -> Option<Self> {
        let mut lines = Vec::new();
        for (index, line) in text.lines().take(MAX_LINES).enumerate() {
            let line = if index == 0 {
                line.trim_start_matches('\u{feff}')
            } else {
                line
            };
            if line.len() <= MAX_LINE_BYTES {
                // Names compare without regard to case by lowering the patterns here and the
                // names and paths in `matches_entry`: the matcher's own case-insensitive mode
                // compiles every pattern to a regular expression, six times slower.
                lines.push(line.to_lowercase());
            }
        }
        let ordered = lines.iter().any(|l| l.starts_with('!'));
        let (mut names, mut dir_names) = (HashSet::new(), HashSet::new());
        // The root is matched as "." so the matchers strip nothing from the paths and names
        // they are given, which are always relative to the folder's root.
        let mut by_name = GitignoreBuilder::new(".");
        let mut by_path = GitignoreBuilder::new(".");
        for line in &lines {
            let kind = if ordered {
                LineKind::PathPattern
            } else {
                line_kind(line)
            };
            // A line that is no pattern counts for nothing, as in Git; the others still hold.
            match kind {
                LineKind::Name(name, true) => {
                    dir_names.insert(name.to_owned());
                }
                LineKind::Name(name, false) => {
                    names.insert(name.to_owned());
                }
                LineKind::NamePattern => {
                    let _ = by_name.add_line(None, line);
                }
                LineKind::PathPattern => {
                    let _ = by_path.add_line(None, line);
                }
            }
        }
        let digest = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::hash::DefaultHasher::new();
            lines.hash(&mut hasher);
            hasher.finish()
        };
        Some(Self {
            names,
            dir_names,
            name_matcher: by_name.build().ok()?,
            path_matcher: by_path.build().ok()?,
            digest,
        })
    }

    /// A hash of the lines the rules were read from (lowered, the over-long ones left out).
    pub fn digest(&self) -> u64 {
        self.digest
    }

    /// The rules of a new ignore file ([`default_content`]).
    pub fn defaults() -> Self {
        Self::parse(&default_content()).unwrap_or_else(|| Self {
            names: HashSet::new(),
            dir_names: HashSet::new(),
            name_matcher: Gitignore::empty(),
            path_matcher: Gitignore::empty(),
            digest: 0,
        })
    }

    /// Whether the rules hold no pattern.
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
            && self.dir_names.is_empty()
            && self.name_matcher.is_empty()
            && self.path_matcher.is_empty()
    }

    /// Whether the entry at `path` ("/" separated, below the root) itself matches, its
    /// directories above not looked at: the caller walks from the root down
    /// ([`Self::covers`], [`ignored_tops`]). Never the root, the file itself or the reserved
    /// directory (which the built-in list ignores anyway, also in its other spellings:
    /// [`hangar_drive_protocol::name::is_ignored`]); a path with a backslash in a name (a Linux
    /// name Windows cannot hold) never matches, since Windows would read it as two names and
    /// decide otherwise.
    pub fn matches(&self, path: &str, is_dir: bool) -> bool {
        let first = path.split('/').next().unwrap_or(path);
        if first.eq_ignore_ascii_case(RESERVED_ROOT_DIR) {
            return false;
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        self.matches_entry(name, Some(path), !path.contains('/'), is_dir)
    }

    /// Whether the patterns need the path of an entry, not only its name, and so a walk from
    /// the root down.
    fn needs_paths(&self) -> bool {
        !self.path_matcher.is_empty()
    }

    /// [`Self::matches`] for an entry named `name` at `path` (needed only when
    /// [`Self::needs_paths`]), `at_root` when it lies at the folder's root.
    fn matches_entry(&self, name: &str, path: Option<&str>, at_root: bool, is_dir: bool) -> bool {
        if name.is_empty()
            || (at_root
                && (is_ignore_file_name(name) || name.eq_ignore_ascii_case(RESERVED_ROOT_DIR)))
        {
            return false;
        }
        let name = lowered(name);
        if self.names.contains(name.as_ref()) || (is_dir && self.dir_names.contains(name.as_ref()))
        {
            return true;
        }
        // A backslash is a separator to the matcher on Windows only: such a name (from Linux)
        // goes to no pattern, so every platform decides the same.
        if name.contains('\\') {
            return false;
        }
        if !self.name_matcher.is_empty()
            && self
                .name_matcher
                .matched(Path::new(name.as_ref()), is_dir)
                .is_ignore()
        {
            return true;
        }
        match path {
            Some(path) if self.needs_paths() && !path.contains('\\') => self
                .path_matcher
                .matched(Path::new(lowered(path).as_ref()), is_dir)
                .is_ignore(),
            _ => false,
        }
    }

    /// Whether `path` (names below the root) is ignored: it matches, or a directory above it
    /// does. Checked from the root down, as Git does, so an entry below an ignored directory
    /// stays ignored even where a `!` line names it. `is_dir` tells what the last name is; the
    /// ones above are directories.
    pub fn covers(&self, path: &[String], is_dir: bool) -> bool {
        if path
            .first()
            .is_none_or(|first| first.eq_ignore_ascii_case(RESERVED_ROOT_DIR))
        {
            return false;
        }
        // Rules on names alone: each name on the way by itself, no path is built. The scan asks
        // for every entry it lists.
        if !self.needs_paths() {
            return path.iter().enumerate().any(|(index, name)| {
                let dir = index + 1 < path.len() || is_dir;
                self.matches_entry(name, None, index == 0, dir)
            });
        }
        let mut joined = String::new();
        for (index, name) in path.iter().enumerate() {
            if index > 0 {
                joined.push('/');
            }
            joined.push_str(name);
            let dir = index + 1 < path.len() || is_dir;
            if self.matches(&joined, dir) {
                return true;
            }
        }
        false
    }
}

/// Whether `name` is the ignore file's name (compared without regard to ASCII case, as a
/// Windows or macOS disk would).
pub fn is_ignore_file_name(name: &str) -> bool {
    name.eq_ignore_ascii_case(IGNORE_FILE)
}

/// Whether `path` is the ignore file at the root.
pub fn is_ignore_file(path: &[String]) -> bool {
    matches!(path, [name] if is_ignore_file_name(name))
}

/// Whether `tree` holds an entry named like the ignore file at its root.
pub fn tree_holds(tree: &Tree) -> bool {
    tree.children(&ROOT)
        .any(|c| tree.get(c).is_some_and(|n| is_ignore_file_name(&n.name)))
}

/// The items of `tree` that `rules` match, each with everything below it ignored: the topmost
/// ones, and with rules that only look at names (see [`IgnoreRules`]) also matches below them.
/// A walk from the root down never descends below a match, nor below an entry `skip` names (one
/// ignored already for another reason).
pub fn ignored_tops(
    tree: &Tree,
    rules: &IgnoreRules,
    skip: impl Fn(&crate::tree::Node) -> bool,
) -> Vec<hangar_drive_protocol::ids::ItemId> {
    let mut out = Vec::new();
    if rules.is_empty() {
        return out;
    }
    // Without patterns on paths (and so without `!` lines) every entry is decided by its name,
    // in any order, also below a match or an entry `skip` names: the callers take whole
    // subtrees into sets, so such a match only repeats some of that work, and asking `skip` of
    // every entry would cost as much as the matching.
    if !rules.needs_paths() {
        for (id, node) in tree.iter() {
            if rules.matches_entry(&node.name, None, node.parent == ROOT, node.is_dir()) {
                out.push(*id);
            }
        }
        return out;
    }
    let mut dirs = vec![(ROOT, String::new())];
    while let Some((dir, path)) = dirs.pop() {
        let at_root = dir == ROOT;
        for child in tree.children(&dir) {
            let Some(node) = tree.get(child) else {
                continue;
            };
            if skip(node) {
                continue;
            }
            let joined = if at_root {
                node.name.clone()
            } else {
                format!("{path}/{}", node.name)
            };
            if rules.matches_entry(&node.name, Some(&joined), at_root, node.is_dir()) {
                out.push(*child);
            } else if node.is_dir() {
                dirs.push((*child, joined));
            }
        }
    }
    out
}

/// `text` in lower case, borrowed when it has no upper case letter.
fn lowered(text: &str) -> Cow<'_, str> {
    if text.chars().any(char::is_uppercase) {
        Cow::Owned(text.to_lowercase())
    } else {
        Cow::Borrowed(text)
    }
}

/// What reading the ignore file from the disk gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskRead {
    /// The file's first [`MAX_BYTES`] bytes.
    Found(Vec<u8>),
    /// No regular file of that name at the root.
    Missing,
    /// It is there but could not be read now (locked, no access).
    Failed,
}

/// The text of the rules that hold next, from what the disk gave (`read`), whether the synced
/// and the server's tree hold the file, and the text in effect now (`current`); `None` is no
/// rules (module docs). Text that does not compile keeps `current`.
pub fn next_text(
    read: DiskRead,
    synced_holds: bool,
    remote_holds: bool,
    current: Option<&str>,
) -> Option<String> {
    match read {
        DiskRead::Found(bytes) => {
            let text = text_of(&bytes);
            if IgnoreRules::parse(&text).is_some() {
                Some(text)
            } else {
                current.map(str::to_owned)
            }
        }
        DiskRead::Failed => current.map(str::to_owned),
        DiskRead::Missing if synced_holds => current.map(str::to_owned),
        DiskRead::Missing if remote_holds => Some(default_content()),
        DiskRead::Missing => None,
    }
}

/// Whether `read` decides the rules by itself, given whether the synced tree holds the file: not
/// a failed read, not a file missing for a moment while the synced tree still holds it, not a
/// text that does not compile. Otherwise [`next_text`] keeps the rules in effect only for want
/// of an answer, and nothing that waits may be settled by it (review R6).
pub fn read_decides(read: &DiskRead, synced_holds: bool) -> bool {
    match read {
        DiskRead::Found(bytes) => IgnoreRules::parse(&text_of(bytes)).is_some(),
        DiskRead::Failed => false,
        DiskRead::Missing => !synced_holds,
    }
}

/// The text of the file's bytes: at most [`MAX_BYTES`], a line cut there dropped, bytes that are
/// not UTF-8 replaced (only their lines are affected).
fn text_of(bytes: &[u8]) -> String {
    let mut slice = &bytes[..bytes.len().min(MAX_BYTES)];
    if bytes.len() > MAX_BYTES {
        if let Some(end) = slice.iter().rposition(|b| *b == b'\n') {
            slice = &slice[..end];
        }
    }
    String::from_utf8_lossy(slice).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::tests::{file, id};
    use crate::tree::Node;
    use hangar_drive_protocol::ids::ItemId;

    fn p(path: &str) -> Vec<String> {
        path.split('/').map(str::to_owned).collect()
    }

    fn rules(text: &str) -> IgnoreRules {
        IgnoreRules::parse(text).expect("rules compile")
    }

    #[test]
    fn the_defaults_are_one_list_with_a_header_and_no_user_names() {
        let text = default_content();
        assert!(text.starts_with("# Hangar Drive ignore list."));
        for pattern in DEFAULT_PATTERNS {
            assert!(text.lines().any(|l| l == *pattern), "{pattern}");
            assert!(pattern.ends_with('/'), "only directories: {pattern}");
        }
        // Names people give their own work are never in the defaults.
        for name in ["target/", "build/", "dist/", "out/"] {
            assert!(!DEFAULT_PATTERNS.contains(&name), "{name}");
        }
        // The lock files of Office and LibreOffice are on the built-in list already.
        assert!(hangar_drive_protocol::name::is_ignored(
            "~$Bericht.docx",
            false
        ));
        assert!(hangar_drive_protocol::name::is_ignored(
            ".~lock.Bericht.odt#",
            false
        ));
        let defaults = IgnoreRules::defaults();
        assert!(defaults.covers(&p("web/node_modules/left-pad/index.js"), false));
        assert!(defaults.covers(&p("tool/.venv"), true));
        assert!(defaults.covers(&p("pkg/__pycache__/a.pyc"), false));
        assert!(!defaults.covers(&p("web/src/index.js"), false));
        assert!(!defaults.covers(&p("target/debug/app"), false));
        // A file named like a default directory is not one.
        assert!(!defaults.covers(&p("notes/node_modules"), false));
    }

    #[test]
    fn patterns_follow_the_gitignore_rules() {
        let r =
            rules("# comment\n\n*.log\n/build/\ndocs/**/draft-*\ncache/\n!keep.log\n  \n\\#hash\n");
        // A name pattern matches at every depth.
        assert!(r.covers(&p("a.log"), false));
        assert!(r.covers(&p("x/y/b.log"), false));
        // `!` takes an entry back in.
        assert!(!r.covers(&p("keep.log"), false));
        assert!(!r.covers(&p("x/keep.log"), false));
        // A leading `/` anchors at the root; a trailing `/` matches directories only.
        assert!(r.covers(&p("build/out.bin"), false));
        assert!(!r.covers(&p("src/build/out.bin"), false));
        assert!(!r.covers(&p("build"), false));
        assert!(r.covers(&p("build"), true));
        // `**` spans directories.
        assert!(r.covers(&p("docs/a/b/draft-1.md"), false));
        assert!(!r.covers(&p("docs/a/b/final.md"), false));
        // An escaped `#` is a name, a comment is nothing.
        assert!(r.covers(&p("#hash"), false));
        assert!(!r.covers(&p("comment"), false));
        // Names compare without regard to case.
        assert!(r.covers(&p("X/Y/B.LOG"), false));
        assert!(r.covers(&p("Cache/item"), false));
    }

    #[test]
    fn nothing_below_an_ignored_directory_comes_back() {
        let r = rules("node_modules/\n!node_modules/keep.js\n");
        assert!(r.covers(&p("web/node_modules/keep.js"), false));
        // Taken back as a whole, the directory is synced again.
        let r = rules("node_modules/\n!web/node_modules/\n");
        assert!(!r.covers(&p("web/node_modules/a.js"), false));
        assert!(r.covers(&p("app/node_modules/a.js"), false));
    }

    #[test]
    fn no_rule_reaches_the_root_the_file_or_the_reserved_directory() {
        let r = rules("*\n.hangarignore\n/.hangar-drive/\n**\n../*\n/\n");
        assert!(!r.matches("", true));
        assert!(!r.covers(&[], true));
        assert!(!r.covers(&p(".hangarignore"), false));
        assert!(!r.covers(&p(".HangarIgnore"), false));
        assert!(!r.covers(&p(".hangar-drive/marker"), false));
        assert!(!r.covers(&p(".HANGAR-DRIVE"), true));
        // Everything else may be ignored by the person's own choice.
        assert!(r.covers(&p("a.txt"), false));
        // The file's name below the root is an ordinary name.
        assert!(r.covers(&p("sub/.hangarignore"), false));
        // A pattern that names a place above the root matches nothing of the folder.
        let up = rules("../secret\n/../x\n");
        assert!(!up.covers(&p("secret"), false));
        assert!(!up.covers(&p("x"), false));
        // A backslash name never matches, on any platform.
        let all = rules("*\n");
        assert!(!all.covers(&p("a\\b"), false));
    }

    #[test]
    fn the_file_is_read_with_bounds() {
        // Lines past the limit count for nothing.
        let mut text = String::new();
        for i in 0..MAX_LINES {
            text.push_str(&format!("# line {i}\n"));
        }
        text.push_str("late.txt\n");
        assert!(!rules(&text).covers(&p("late.txt"), false));
        // A line past the length limit is skipped, the others hold.
        let long = format!("{}\nshort.txt\n", "a".repeat(MAX_LINE_BYTES + 1));
        let r = rules(&long);
        assert!(r.covers(&p("short.txt"), false));
        assert!(!r.covers(&p(&"a".repeat(MAX_LINE_BYTES + 1)), false));
        // Bytes past the limit are not read, and a line cut there is dropped.
        let mut big = vec![b'#'; MAX_BYTES - 4];
        big.extend_from_slice(b"\nlong-name.txt\n");
        let text = text_of(&big);
        assert!(text.len() <= MAX_BYTES);
        assert!(!rules(&text).covers(&p("long-name.txt"), false));
        assert!(!rules(&text).covers(&p("lo"), false));
        // Bytes that are not UTF-8 spoil only their own line; a BOM and CRLF are fine.
        let mixed = text_of(b"\xef\xbb\xbfa.tmp\r\n\xff\xfe.bin\r\nb.tmp\r\n");
        let r = rules(&mixed);
        assert!(r.covers(&p("a.tmp"), false));
        assert!(r.covers(&p("b.tmp"), false));
        // A broken pattern is skipped like in Git; the rest holds.
        let r = rules("[z-a]\nc.tmp\n");
        assert!(r.covers(&p("c.tmp"), false));
    }

    /// Patterns that a backtracking matcher takes exponential time for are matched in linear
    /// time here (finite automata), so a hostile file cannot hang the scan.
    #[test]
    fn hostile_patterns_match_in_linear_time() {
        let pattern = format!("{}b\n", "*a".repeat(60));
        let r = rules(&pattern);
        let name = "a".repeat(200);
        let start = std::time::Instant::now();
        for _ in 0..100 {
            assert!(!r.covers(&p(&name), false));
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn the_rules_in_effect_follow_the_disk_the_synced_tree_and_the_server() {
        let found = |t: &str| DiskRead::Found(t.as_bytes().to_vec());
        // The file on the disk holds.
        assert_eq!(
            next_text(found("a\n"), false, false, None).as_deref(),
            Some("a\n")
        );
        // A read that fails keeps what holds.
        assert_eq!(
            next_text(DiskRead::Failed, true, true, Some("old\n")).as_deref(),
            Some("old\n")
        );
        // Missing here while the synced tree has it: the delete has not gone out, keep.
        assert_eq!(
            next_text(DiskRead::Missing, true, true, Some("old\n")).as_deref(),
            Some("old\n")
        );
        // Missing here, on its way down from the server: the defaults hold meanwhile.
        assert_eq!(
            next_text(DiskRead::Missing, false, true, None),
            Some(default_content())
        );
        // Gone everywhere: no rules.
        assert_eq!(
            next_text(DiskRead::Missing, false, false, Some("old\n")),
            None
        );
    }

    #[test]
    fn the_walk_finds_what_matches_and_the_items_below_follow() {
        let mut t = Tree::new();
        t.insert(id(1), Node::dir(ROOT, "web"));
        t.insert(id(2), Node::dir(id(1), "node_modules"));
        t.insert(id(3), Node::file(id(2), "a.log", file(3)));
        t.insert(id(4), Node::file(id(1), "b.log", file(4)));
        t.insert(id(5), Node::file(ROOT, ".hangarignore", file(5)));
        t.insert(id(6), Node::dir(ROOT, "skipped"));
        t.insert(id(7), Node::file(id(6), "c.log", file(7)));
        t.insert(id(8), Node::file(id(1), "keep.log", file(8)));
        let skip = |n: &Node| n.name == "skipped";
        // Rules on names: every match by its name, also below another one or a skipped entry
        // (the callers take subtrees into sets), never the file itself.
        let mut found = ignored_tops(&t, &rules("node_modules/\n*.log\n*ignore\n"), skip);
        found.sort();
        assert_eq!(found, vec![id(2), id(3), id(4), id(7), id(8)]);
        // A `!` line or a pattern on a path: from the root down, the topmost matches only.
        let mut tops = ignored_tops(&t, &rules("node_modules/\n*.log\n!keep.log\n"), skip);
        tops.sort();
        assert_eq!(tops, vec![id(2), id(4)]);
        let mut tops = ignored_tops(&t, &rules("web/node_modules/\nweb/*.log\n"), skip);
        tops.sort();
        assert_eq!(tops, vec![id(2), id(4), id(8)]);
        // Both ways agree on what is ignored once the subtrees are taken.
        let all = |tops: Vec<ItemId>| {
            tops.iter()
                .flat_map(|top| t.subtree(top))
                .collect::<std::collections::BTreeSet<_>>()
        };
        let names = rules("node_modules/\nb.log\n");
        let paths = rules("node_modules/\nb.log\n/nothing/here\n");
        assert_eq!(
            all(ignored_tops(&t, &names, skip)),
            all(ignored_tops(&t, &paths, skip))
        );
        assert!(tree_holds(&t));
        assert!(!tree_holds(&Tree::new()));
        assert!(is_ignore_file(&p(".hangarignore")));
        assert!(!is_ignore_file(&p("sub/.hangarignore")));
    }
}
