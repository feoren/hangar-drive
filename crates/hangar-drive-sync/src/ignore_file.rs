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
//! **The global list** ([`global_default_content`], [`crate::global_ignore`]): a file of the app
//! in its configuration folder, never in a synced folder, that holds for every folder of this
//! device. It is a layer of its own ([`IgnoreRules::parse_layers`]): an entry is ignored when the
//! global list or the folder's own file ignores it, and a `!` line only works within its own
//! file. The folder's file comes from other devices, so it can never take back what the person
//! put on the global list (review M1: a foreign `!.env` must not upload a file the list keeps
//! home). Each layer is read with the bounds below by itself, so a long global list never
//! pushes the folder's own lines out. Comments and blank lines are no rules and are left out of
//! the digest, so a list whose comments are in another language has the same rules.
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
//! an editor that saves by delete and write), and none of the folder's own hold once it is gone
//! everywhere or while it is still on its way down from the server (the global list holds
//! meanwhile). A file that cannot be read now keeps the rules as they were. The text in effect is
//! stored with the folder, so the rules are the same after a restart before the disk is read
//! again.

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

/// Names that are generated or left behind in nearly every folder, and that no person gives
/// their own work (the lines of the global list the app makes). Only patterns without a `/`, so
/// the walk of a tree stays on names (see [`IgnoreRules`]).
pub const GLOBAL_BUILD_PATTERNS: &[&str] = &[
    "node_modules/",
    ".venv/",
    "__pycache__/",
    "*.pyc",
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

/// Folder names people often give their own work. The global list shows them as commented
/// examples only: a folder with real work in it would silently not be backed up. Real build
/// folders are found by their markers (`CACHEDIR.TAG`, [`crate::exclusions`]) and excluded by
/// "Exclude generated folders automatically".
pub const GLOBAL_BUILD_EXAMPLES: &[&str] = &["target/", "dist/", "build/"];

/// Leftovers of editors and the system.
pub const GLOBAL_LEFTOVER_PATTERNS: &[&str] = &[
    ".DS_Store",
    "Thumbs.db",
    "desktop.ini",
    "*.tmp",
    "*.swp",
    "*.swo",
];

/// Lock files of Office and LibreOffice.
pub const GLOBAL_LOCK_PATTERNS: &[&str] = &["~$*", ".~lock.*#"];

/// The comments of the global list in one language, as paragraphs (wrapped when written). The app
/// takes them from its texts (`globalIgnore.file.*`, in the language of the device, the names of
/// the menu and the settings from the keys of the window); the patterns are the same in every
/// language, and comments are no rules, so every language gives the same digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalComments {
    /// What the list is and what a match means.
    pub intro: String,
    /// The syntax, and how a folder's own file relates to the list.
    pub syntax: String,
    /// How to take a line out, switch the list off or get it back.
    pub remove: String,
    /// Not to link the file into a synced folder (the file would then reach other devices).
    pub no_link: String,
    /// The heading of the build output group.
    pub build: String,
    /// Why `target/`, `dist/` and `build/` are only examples.
    pub build_note: String,
    /// The heading of the leftovers group, with its note.
    pub leftovers: String,
    /// The heading of the lock files group, with its note.
    pub locks: String,
}

impl GlobalComments {
    /// The English comments, the ones of [`global_default_content`].
    pub fn english() -> Self {
        let own = |text: &str| text.to_owned();
        Self {
            intro: own("Hangar Drive ignore list for all your folders on this device. Files and folders that match a line below are not synced from here, and nothing asks you; what is on the server already stays there. Changes apply as soon as you save this file."),
            syntax: own("One pattern per line, as in .gitignore: # starts a comment, a / at the end matches folders only, * stands for any characters. A folder can add its own rules in a .hangarignore file at its top (\u{201c}Edit ignore list\u{201d} in the folder menu), but it cannot take back what this list ignores."),
            remove: own("Delete a line to sync that name again. Empty this file to switch the list off. Delete it and restart the app to get this list back. You open it again under \u{201c}Ignore list for all folders\u{201d} in the settings."),
            no_link: own("Do not link this file into a synced folder."),
            build: own("Build output and dependencies"),
            build_note: own("Folders named target, dist or build are often your own work, so they are not ignored here. Hangar Drive recognizes real build folders by their markers (\u{201c}Exclude generated folders automatically\u{201d} in the settings). Remove the # in front of a name to ignore it anyway."),
            leftovers: own("Leftovers of editors and the system. (.DS_Store, Thumbs.db and desktop.ini are always ignored, whatever this list says.)"),
            locks: own("Lock files of Office and LibreOffice. (They are always ignored, whatever this list says.)"),
        }
    }
}

/// `text` as comment lines (`# `), wrapped at 78 characters; a word longer than a line is cut.
fn comment(text: &str, out: &mut String) {
    const WIDTH: usize = 76;
    let mut line = String::new();
    let flush = |line: &mut String, out: &mut String| {
        if !line.is_empty() {
            out.push_str("# ");
            out.push_str(line);
            out.push('\n');
            line.clear();
        }
    };
    for word in text.split_whitespace() {
        let mut word = word;
        loop {
            let used = line.chars().count();
            let need = word.chars().count() + usize::from(used > 0);
            if used + need <= WIDTH {
                if used > 0 {
                    line.push(' ');
                }
                line.push_str(word);
                break;
            }
            if used > 0 {
                flush(&mut line, out);
                continue;
            }
            // A word longer than a line, or a language without spaces: cut it.
            let cut = word
                .char_indices()
                .nth(WIDTH)
                .map_or(word.len(), |(at, _)| at);
            line.push_str(&word[..cut]);
            flush(&mut line, out);
            word = &word[cut..];
            if word.is_empty() {
                break;
            }
        }
    }
    flush(&mut line, out);
}

/// The global list the app makes: the comments `c`, then the patterns of [`GLOBAL_BUILD_PATTERNS`],
/// [`GLOBAL_LEFTOVER_PATTERNS`] and [`GLOBAL_LOCK_PATTERNS`], with [`GLOBAL_BUILD_EXAMPLES`] as
/// commented examples.
pub fn global_content(c: &GlobalComments) -> String {
    let mut text = String::new();
    comment(&c.intro, &mut text);
    text.push_str("#\n");
    comment(&c.syntax, &mut text);
    text.push_str("#\n");
    comment(&c.remove, &mut text);
    text.push_str("#\n");
    comment(&c.no_link, &mut text);
    text.push('\n');
    comment(&c.build, &mut text);
    comment(&c.build_note, &mut text);
    for example in GLOBAL_BUILD_EXAMPLES {
        text.push_str("# ");
        text.push_str(example);
        text.push('\n');
    }
    for pattern in GLOBAL_BUILD_PATTERNS {
        text.push_str(pattern);
        text.push('\n');
    }
    text.push('\n');
    comment(&c.leftovers, &mut text);
    for pattern in GLOBAL_LEFTOVER_PATTERNS {
        text.push_str(pattern);
        text.push('\n');
    }
    text.push('\n');
    comment(&c.locks, &mut text);
    for pattern in GLOBAL_LOCK_PATTERNS {
        text.push_str(pattern);
        text.push('\n');
    }
    text
}

/// The English content of the global list ([`global_content`] with [`GlobalComments::english`]).
pub fn global_default_content() -> String {
    global_content(&GlobalComments::english())
}

/// What a folder's own ignore file starts with when the person opens it from the folder's menu
/// and there is none yet: no pattern, since the global list holds the common ones. It cannot
/// take back what the global list ignores.
const FOLDER_HEADER: &str = "\
# Hangar Drive ignore list for this folder. It is synced like any file here, so
# its rules hold on all your devices. The global list (Settings, \"Ignore list for
# all folders\") applies to every folder on this device as well, and nothing in
# this file takes back what it ignores.
# One pattern per line, as in .gitignore: \"#\" starts a comment, a \"/\" at the
# end matches folders only, a \"/\" at the start matches from the top of this
# folder, \"!\" takes back an entry of this file.
";

/// The content of a new ignore file of a folder ([`FOLDER_HEADER`]).
pub fn folder_default_content() -> String {
    FOLDER_HEADER.to_owned()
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
    /// A hash of the lines read (comments and blank lines left out), so caches of what the rules
    /// leave out see a change of them ([`crate::exclusions::Excluded::fingerprint`]); with the
    /// global layer's digest.
    digest: u64,
    /// The rules of the global list, a layer of its own: what it matches is ignored whatever the
    /// lines above say, so a `!` line of a folder's file (which comes from other devices) never
    /// takes back what the person put on the global list (ADR 0001, amendment "global ignore
    /// file", review M1).
    global: Option<Box<IgnoreRules>>,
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
        Self::parse_layers(None, Some(text))
    }

    /// The rules of the global list (`global`) and the folder's own file (`own`), each within the
    /// bounds of the module docs by itself and each a layer of its own: an entry is ignored when
    /// either layer ignores it, and a `!` line only works within its own layer. `None` when they
    /// cannot be compiled as a whole.
    pub fn parse_layers(global: Option<&str>, own: Option<&str>) -> Option<Self> {
        let mut rules = Self::parse_one(own.unwrap_or(""))?;
        if let Some(layer) = global.map(Self::parse_one) {
            let layer = layer?;
            if !layer.is_empty() {
                use std::hash::{Hash, Hasher};
                let mut hasher = std::hash::DefaultHasher::new();
                (layer.digest, rules.digest).hash(&mut hasher);
                rules.digest = hasher.finish();
                rules.global = Some(Box::new(layer));
            }
        }
        Some(rules)
    }

    /// The rules of one text, without a layer below.
    fn parse_one(text: &str) -> Option<Self> {
        let mut lines = Vec::new();
        for (index, line) in text.lines().take(MAX_LINES).enumerate() {
            let line = if index == 0 {
                line.trim_start_matches('\u{feff}')
            } else {
                line
            };
            // Comments and blank lines are no rules: leaving them out keeps the digest the same
            // for a list whose comments are in another language.
            if line.len() <= MAX_LINE_BYTES && !line.starts_with('#') && !line.trim().is_empty() {
                // Names compare without regard to case by lowering the patterns here and the
                // names and paths in `matches_entry`: the matcher's own case-insensitive
                // mode compiles every pattern to a regular expression, six times slower.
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
            global: None,
        })
    }

    /// A hash of the lines the rules were read from (lowered, the over-long ones left out).
    pub fn digest(&self) -> u64 {
        self.digest
    }

    /// The rules of a new global list ([`global_default_content`]).
    pub fn global_defaults() -> Self {
        Self::parse(&global_default_content()).unwrap_or_else(|| Self {
            names: HashSet::new(),
            dir_names: HashSet::new(),
            name_matcher: Gitignore::empty(),
            path_matcher: Gitignore::empty(),
            digest: 0,
            global: None,
        })
    }

    /// Whether the rules hold no pattern.
    pub fn is_empty(&self) -> bool {
        self.is_own_empty() && self.global.is_none()
    }

    /// Whether this layer holds no pattern (the global layer below not looked at).
    fn is_own_empty(&self) -> bool {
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
        self.global
            .as_deref()
            .is_some_and(|global| global.matches(path, is_dir))
            || self.matches_own(path, is_dir)
    }

    /// [`Self::matches`] for this layer alone.
    fn matches_own(&self, path: &str, is_dir: bool) -> bool {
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
        self.global
            .as_deref()
            .is_some_and(|global| global.covers(path, is_dir))
            || self.covers_own(path, is_dir)
    }

    /// [`Self::covers`] for this layer alone.
    fn covers_own(&self, path: &[String], is_dir: bool) -> bool {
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
            if self.matches_own(&joined, dir) {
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
    tops(tree, rules, &skip)
}

/// [`ignored_tops`] for both layers: the global one first, then this one.
fn tops(
    tree: &Tree,
    rules: &IgnoreRules,
    skip: &dyn Fn(&crate::tree::Node) -> bool,
) -> Vec<hangar_drive_protocol::ids::ItemId> {
    let mut out = match rules.global.as_deref() {
        Some(global) => tops(tree, global, skip),
        None => Vec::new(),
    };
    if rules.is_own_empty() {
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
/// tree holds the file, and the text in effect now (`current`); `None` is no rules (module
/// docs). Text that does not compile keeps `current`.
pub fn next_text(read: DiskRead, synced_holds: bool, current: Option<&str>) -> Option<String> {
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
        // Gone everywhere, or on its way down from the server: no rules of the folder's own
        // meanwhile, the global list holds for it already.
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
pub fn text_of(bytes: &[u8]) -> String {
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
    fn the_global_defaults_are_commented_and_stay_on_names() {
        let text = global_default_content();
        assert!(text.starts_with("# Hangar Drive ignore list"));
        assert!(text.lines().filter(|l| l.starts_with('#')).count() > 8);
        // Every pattern is a name, so the walk of a tree needs no paths (see `IgnoreRules`).
        for line in text
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
        {
            assert!(
                !line.trim_end_matches('/').contains('/') && !line.starts_with('!'),
                "{line}"
            );
        }
        let defaults = IgnoreRules::global_defaults();
        assert!(!defaults.needs_paths());
        // Build output and dependencies, as folders and below them.
        for path in [
            "web/node_modules/left-pad/index.js",
            "tool/.venv/bin/python",
            "pkg/__pycache__/a.pyc",
            ".gradle/caches/x",
        ] {
            assert!(defaults.covers(&p(path), false), "{path}");
        }
        // Names people give their own work are only commented examples, never rules (a folder
        // with real work in it would silently not be backed up).
        for path in [
            "crate/target/debug/app",
            "site/dist/index.html",
            "app/build/out.bin",
        ] {
            assert!(!defaults.covers(&p(path), false), "{path}");
        }
        for example in GLOBAL_BUILD_EXAMPLES {
            assert!(
                text.lines().any(|l| l == format!("# {example}")),
                "{example}"
            );
            assert!(!text.lines().any(|l| l == *example), "{example}");
        }
        // Leftovers and lock files, as files.
        for path in [
            "a/.DS_Store",
            "Thumbs.db",
            "x/desktop.ini",
            "b.tmp",
            "c/d.swp",
            "~$Bericht.docx",
            ".~lock.Bericht.odt#",
            "old.pyc",
        ] {
            assert!(defaults.covers(&p(path), false), "{path}");
        }
        // The common names of work stay out, and a file named like a directory entry is not one.
        for path in [
            "web/src/index.js",
            "notes/node_modules",
            "report.docx",
            "builder/a.txt",
            "targets.txt",
        ] {
            assert!(!defaults.covers(&p(path), false), "{path}");
        }
        // Names that are on the built-in list anyway.
        assert!(hangar_drive_protocol::name::is_ignored(
            "~$Bericht.docx",
            false
        ));
        assert!(hangar_drive_protocol::name::is_ignored(
            ".~lock.Bericht.odt#",
            false
        ));
        // A folder's new file holds no pattern: the global list does the work.
        let own = folder_default_content();
        assert!(own.lines().all(|l| l.starts_with('#')));
        assert!(IgnoreRules::parse(&own).expect("rules").is_empty());
    }

    #[test]
    fn the_folders_own_lines_are_a_layer_of_their_own_and_never_take_the_global_ones_back() {
        let global = "node_modules/\n*.log\n";
        // Both layers hold; the folder's own file adds to the list.
        let both = IgnoreRules::parse_layers(Some(global), Some("secret/\n")).expect("rules");
        assert!(both.covers(&p("web/node_modules/a.js"), false));
        assert!(both.covers(&p("x.log"), false));
        assert!(both.covers(&p("secret/a"), false));
        // The global list alone, and the folder's own file alone.
        let only_global = IgnoreRules::parse_layers(Some(global), None).expect("rules");
        assert!(only_global.covers(&p("x.log"), false));
        assert!(!only_global.covers(&p("secret/a"), false));
        let only_own = IgnoreRules::parse_layers(None, Some("secret/\n")).expect("rules");
        assert!(!only_own.covers(&p("x.log"), false));
        // `!` in the folder's file works within that file only (review M1): it never takes back
        // what the global list ignores, however it is spelled, but it still works on its own lines.
        let back =
            IgnoreRules::parse_layers(Some(global), Some("!keep.log\n!*.log\n!node_modules/\n"))
                .expect("rules");
        assert!(back.covers(&p("x.log"), false));
        assert!(back.covers(&p("keep.log"), false));
        assert!(back.covers(&p("web/node_modules/a.js"), false));
        let own =
            IgnoreRules::parse_layers(Some(global), Some("*.bak\n!keep.bak\n")).expect("rules");
        assert!(own.covers(&p("a.bak"), false));
        assert!(!own.covers(&p("keep.bak"), false));
        assert!(own.covers(&p("x.log"), false));
        // Each layer has its own bounds: a long global list does not push the folder's lines out.
        let mut long = String::new();
        for i in 0..MAX_LINES {
            long.push_str(&format!("# {i}\n"));
        }
        let bounded = IgnoreRules::parse_layers(Some(&long), Some("late.txt\n")).expect("rules");
        assert!(bounded.covers(&p("late.txt"), false));
        // The digest sees a change of either layer, and the same lines give the same digest.
        let digest = |g: Option<&str>, o: Option<&str>| {
            IgnoreRules::parse_layers(g, o).expect("rules").digest()
        };
        assert_ne!(digest(Some("a\n"), None), digest(Some("b\n"), None));
        assert_ne!(digest(None, Some("a\n")), digest(Some("a\n"), Some("b\n")));
        // Comments and blank lines are no rules: the same rules in other words, the same digest.
        assert_eq!(
            digest(Some("a\n# one\n"), Some("b\n")),
            digest(Some("# eins\n\na\n"), Some("b\n\n# zwei\n"))
        );
        assert_ne!(
            digest(Some("a\n"), Some("b\n")),
            digest(Some("b\n"), Some("a\n"))
        );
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
    fn the_rules_in_effect_follow_the_disk_and_the_synced_tree() {
        let found = |t: &str| DiskRead::Found(t.as_bytes().to_vec());
        // The file on the disk holds.
        assert_eq!(next_text(found("a\n"), false, None).as_deref(), Some("a\n"));
        // A read that fails keeps what holds.
        assert_eq!(
            next_text(DiskRead::Failed, true, Some("old\n")).as_deref(),
            Some("old\n")
        );
        // Missing here while the synced tree has it: the delete has not gone out, keep.
        assert_eq!(
            next_text(DiskRead::Missing, true, Some("old\n")).as_deref(),
            Some("old\n")
        );
        // Gone everywhere, or on its way down: none of the folder's own (the global list holds).
        assert_eq!(next_text(DiskRead::Missing, false, Some("old\n")), None);
        assert_eq!(next_text(DiskRead::Missing, false, None), None);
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
