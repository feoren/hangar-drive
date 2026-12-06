//! Folder profiles: fixed rule sets that narrow what a folder syncs (ADR 0003, section 6).
//!
//! A profile number is bound to a folder when the folder is created: it is stored in the signed
//! folder key ring record and mirrored in the folder list. Every device decides by the rules of
//! that number, so the rules of a number never change; a changed rule set is a new number.
//!
//! [`FolderProfile::HangarNote1`] is a positive list: only the layout of the notes folder that
//! Hangar and Hangar Note share is part of the folder, everything else stays local in both
//! directions. The name rules mirror Hangar Note's `plain_markdown_name`, so an entry this crate
//! accepts is one both apps adopt as a note, and the limits are theirs.

use std::cmp::Ordering;

use crate::name::{comparison_key, is_reserved_stem};
use crate::object::EntryKind;

/// The longest note file name in UTF-8 bytes, as Hangar Note writes and accepts them.
pub const MAX_NOTE_NAME_BYTES: usize = 255;
/// The largest note (`*.md`) a notes folder syncs.
pub const MAX_NOTE_BYTES: u64 = 1024 * 1024;
/// The largest index file (`folder.json`, `trash.json`) a notes folder syncs.
pub const MAX_INDEX_BYTES: u64 = 4 * 1024 * 1024;
/// The most notes per scope, and the most notes per `.trash`.
pub const MAX_SCOPE_NOTES: usize = 5000;
/// The most scopes (`general` and the project scopes) of a notes folder.
pub const MAX_SCOPES: usize = 1000;

/// The scope of notes that belong to no project.
pub const GENERAL_SCOPE: &str = "general";
/// The index of a scope.
pub const FOLDER_INDEX: &str = "folder.json";
/// The trash directory of a scope.
pub const TRASH_DIR: &str = ".trash";
/// The index of a scope's trash.
pub const TRASH_INDEX: &str = "trash.json";

/// The rule set of a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FolderProfile {
    /// Number 0: every entry the name policy and the ignore list allow.
    #[default]
    Plain,
    /// Number 1, `hangar-note-1`: the notes folder of Hangar and Hangar Note.
    HangarNote1,
}

/// A profile number this build does not know. The folder is kept but never synced: syncing it
/// without its rules could spread what they keep local.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unknown folder profile {0}")]
pub struct UnknownProfile(pub u16);

impl FolderProfile {
    /// The profile of a stored number.
    pub const fn from_number(number: u16) -> Result<Self, UnknownProfile> {
        match number {
            0 => Ok(Self::Plain),
            1 => Ok(Self::HangarNote1),
            other => Err(UnknownProfile(other)),
        }
    }

    /// The number stored for this profile.
    pub const fn number(self) -> u16 {
        match self {
            Self::Plain => 0,
            Self::HangarNote1 => 1,
        }
    }

    /// The name a local caller uses to ask for the profile, if it has one.
    pub const fn name(self) -> Option<&'static str> {
        match self {
            Self::Plain => None,
            Self::HangarNote1 => Some("hangar-note-1"),
        }
    }

    /// The profile a local caller names, if this build knows it.
    pub fn from_name(name: &str) -> Option<Self> {
        (name == "hangar-note-1").then_some(Self::HangarNote1)
    }

    /// Whether an entry at `path` (names from the sync root) of this kind and size is part of
    /// the folder. Count limits are separate ([`FolderProfile::beyond_count_limit`]), since
    /// they depend on the siblings.
    ///
    /// The ignore list and the name policy apply on top of this, as for every folder.
    pub fn verdict(self, path: &[String], kind: EntryKind, size: u64) -> Verdict {
        match self {
            Self::Plain => Verdict::Included,
            Self::HangarNote1 => hangar_note_verdict(path, kind, size),
        }
    }

    /// Whether `path` (names from the sync root) is an index file of the profile
    /// (`<scope>/folder.json`, `<scope>/.trash/trash.json`). A conflict on one makes no copy
    /// (ADR 0003, section 6): the losing version stays in the side commit, and both apps
    /// rebuild the index from the notes, so a copy would only be ignored.
    pub fn is_index_file(self, path: &[String]) -> bool {
        match self {
            Self::Plain => false,
            Self::HangarNote1 => match path {
                [scope, name] => is_scope_key(scope) && name == FOLDER_INDEX,
                [scope, trash, name] => {
                    is_scope_key(scope) && trash == TRASH_DIR && name == TRASH_INDEX
                }
                _ => false,
            },
        }
    }

    /// The most UTF-8 bytes a name the sync core makes up (a conflict copy) may have, where
    /// the profile is stricter than the name policy: a note copy must stay on the list.
    pub const fn max_name_bytes(self) -> Option<usize> {
        match self {
            Self::Plain => None,
            Self::HangarNote1 => Some(MAX_NOTE_NAME_BYTES),
        }
    }

    /// Whether the entries of the directory at `parent` are subject to a count limit, and which.
    fn count_limit(self, parent: &[String]) -> Option<usize> {
        match self {
            Self::Plain => None,
            Self::HangarNote1 => match parent {
                [] => Some(MAX_SCOPES),
                [_] => Some(MAX_SCOPE_NOTES),
                [_, trash] if trash == TRASH_DIR => Some(MAX_SCOPE_NOTES),
                _ => None,
            },
        }
    }

    /// Whether an included entry of the directory at `parent` counts toward its limit: scopes
    /// at the root, notes in a scope and in its trash. The index files and `.trash` do not.
    fn counts(self, parent: &[String], name: &str, kind: EntryKind) -> bool {
        match parent {
            [] => kind == EntryKind::Directory,
            _ => kind == EntryKind::File && name != FOLDER_INDEX && name != TRASH_INDEX,
        }
    }

    /// The names among `entries` (the entries of the directory at `parent`, each with its
    /// [`FolderProfile::verdict`]) that lie beyond the profile's count limit there and are not
    /// part of the folder.
    ///
    /// Only [`Verdict::Included`] entries count: an excluded or too large entry never reaches
    /// another device, so counting it would make this device pick other entries than the rest.
    /// The entries must be those of the tree every device sees (the synced tree merged with the
    /// local changes about to be uploaded), not a raw directory listing.
    ///
    /// Every device picks the same ones whatever order the entries come in: at the root
    /// `general` comes first, as Hangar Note keeps it whatever else the folder holds
    /// (`scope_keys` in its `notes.rs`); then the counted entries follow by their comparison key,
    /// ties by their exact bytes, and those after the limit are refused.
    pub fn beyond_count_limit<'a>(
        self,
        parent: &[String],
        entries: &[(&'a str, EntryKind, Verdict)],
    ) -> Vec<&'a str> {
        let Some(limit) = self.count_limit(parent) else {
            return Vec::new();
        };
        let counts = |(name, kind, verdict): &&(&'a str, EntryKind, Verdict)| {
            *verdict == Verdict::Included && self.counts(parent, name, *kind)
        };
        // The sync core asks for every directory of every tree it filters; the comparison keys
        // are only computed where the limit is passed.
        if entries.iter().filter(counts).count() <= limit {
            return Vec::new();
        }
        let mut counted: Vec<(bool, String, &'a str)> = entries
            .iter()
            .filter(counts)
            .map(|(name, _, _)| {
                let pinned = parent.is_empty() && *name == GENERAL_SCOPE;
                (!pinned, comparison_key(name), *name)
            })
            .collect();
        counted.sort_by(|a, b| match (a.0, &a.1).cmp(&(b.0, &b.1)) {
            Ordering::Equal => a.2.cmp(b.2),
            other => other,
        });
        counted.drain(limit..).map(|(_, _, name)| name).collect()
    }
}

/// Whether an entry is part of a folder by its profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Part of the folder.
    Included,
    /// Off the profile's list: never uploaded, never written by an incoming change.
    Excluded,
    /// On the list, but larger than the profile allows ("too large for notes").
    TooLarge,
}

fn hangar_note_verdict(path: &[String], kind: EntryKind, size: u64) -> Verdict {
    use EntryKind::{Directory, File};
    let file_within = |max: u64| {
        if size > max {
            Verdict::TooLarge
        } else {
            Verdict::Included
        }
    };
    match (path, kind) {
        ([scope], Directory) if is_scope_key(scope) => Verdict::Included,
        ([scope, name], File) if is_scope_key(scope) && is_note_name(name) => {
            file_within(MAX_NOTE_BYTES)
        }
        ([scope, name], File) if is_scope_key(scope) && name == FOLDER_INDEX => {
            file_within(MAX_INDEX_BYTES)
        }
        ([scope, name], Directory) if is_scope_key(scope) && name == TRASH_DIR => Verdict::Included,
        ([scope, trash, name], File)
            if is_scope_key(scope) && trash == TRASH_DIR && is_note_name(name) =>
        {
            file_within(MAX_NOTE_BYTES)
        }
        ([scope, trash, name], File)
            if is_scope_key(scope) && trash == TRASH_DIR && name == TRASH_INDEX =>
        {
            file_within(MAX_INDEX_BYTES)
        }
        _ => Verdict::Excluded,
    }
}

/// A scope directory name: `general`, or the 32 lowercase hex digits Hangar Note derives from a
/// project path.
///
/// Hangar Note's `is_folder_key` also reads 32 upper case hex digits as a scope. Neither app ever
/// writes one (`folder_key` writes lower case), so such a folder can only be made by hand; Drive
/// keeps it local on purpose, as ADR 0003 (section 6) lists `[0-9a-f]{32}` only.
pub fn is_scope_key(name: &str) -> bool {
    name == GENERAL_SCOPE
        || (name.len() == 32 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// A note file name as Hangar Note's `plain_markdown_name` accepts it: one component, no
/// control character, none of `< > : " / \ | ? *`, no leading dot, extension `md` in any ASCII
/// case after a non-empty stem that is no Windows device name, at most
/// [`MAX_NOTE_NAME_BYTES`] bytes. A name ending in `.tmp` has no `md` extension, so temporary
/// files fail as well.
pub fn is_note_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_NOTE_NAME_BYTES || name.starts_with('.') {
        return false;
    }
    if name.chars().any(|c| {
        c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
    }) {
        return false;
    }
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() || !extension.eq_ignore_ascii_case("md") {
        return false;
    }
    let base = stem.split('.').next().unwrap_or(stem).trim_end_matches(' ');
    !is_reserved_stem(base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use EntryKind::{Directory, File};

    const SCOPE: &str = "3f2a9c0e5b7d41e8a6c4f0b2d9e1a7c3";

    fn path(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
    }

    fn note(parts: &[&str], kind: EntryKind, size: u64) -> Verdict {
        FolderProfile::HangarNote1.verdict(&path(parts), kind, size)
    }

    #[test]
    fn numbers_and_names_round_trip_and_unknown_numbers_are_refused() {
        for profile in [FolderProfile::Plain, FolderProfile::HangarNote1] {
            assert_eq!(FolderProfile::from_number(profile.number()), Ok(profile));
        }
        assert_eq!(FolderProfile::Plain.number(), 0);
        assert_eq!(FolderProfile::HangarNote1.number(), 1);
        assert_eq!(FolderProfile::from_number(2), Err(UnknownProfile(2)));
        assert_eq!(
            FolderProfile::from_number(u16::MAX),
            Err(UnknownProfile(u16::MAX))
        );
        assert_eq!(
            FolderProfile::from_name("hangar-note-1"),
            Some(FolderProfile::HangarNote1)
        );
        assert_eq!(FolderProfile::HangarNote1.name(), Some("hangar-note-1"));
        assert_eq!(FolderProfile::Plain.name(), None);
        for name in [
            "",
            "plain",
            "Hangar-Note-1",
            "hangar-note-2",
            "hangar-note-1 ",
        ] {
            assert_eq!(FolderProfile::from_name(name), None, "{name:?}");
        }
    }

    #[test]
    fn the_plain_profile_takes_everything() {
        let plain = FolderProfile::Plain;
        assert_eq!(
            plain.verdict(&path(&[".lock"]), File, u64::MAX),
            Verdict::Included
        );
        assert!(plain
            .beyond_count_limit(&[], &[("a", Directory, Verdict::Included); 2000])
            .is_empty());
    }

    #[test]
    fn the_notes_layout_is_included() {
        for scope in [GENERAL_SCOPE, SCOPE] {
            assert_eq!(note(&[scope], Directory, 0), Verdict::Included);
            assert_eq!(note(&[scope, "Plan.md"], File, 10), Verdict::Included);
            assert_eq!(note(&[scope, FOLDER_INDEX], File, 10), Verdict::Included);
            assert_eq!(note(&[scope, TRASH_DIR], Directory, 0), Verdict::Included);
            assert_eq!(
                note(&[scope, TRASH_DIR, "1-Plan.md"], File, 10),
                Verdict::Included
            );
            assert_eq!(
                note(&[scope, TRASH_DIR, TRASH_INDEX], File, 10),
                Verdict::Included
            );
        }
    }

    #[test]
    fn everything_off_the_layout_is_excluded() {
        let excluded: &[(&[&str], EntryKind)] = &[
            // Locks, as files and as directories, and the writer lock.
            (&[GENERAL_SCOPE, ".lock"], File),
            (&[GENERAL_SCOPE, ".lock"], Directory),
            (&[".writer.lock"], File),
            (&[".writer.lock"], Directory),
            // Temporary files of both apps and of Drive.
            (&[GENERAL_SCOPE, ".Plan.md.4242.0.tmp"], File),
            (&[GENERAL_SCOPE, "Plan.md.tmp"], File),
            (&[GENERAL_SCOPE, TRASH_DIR, ".trash.json.1.2.tmp"], File),
            // Set-aside broken indexes and the old handover file.
            (&[GENERAL_SCOPE, "folder.json.broken-1764240000000"], File),
            (&[GENERAL_SCOPE, TRASH_DIR, "trash.json.broken-1"], File),
            (&[".handover.json"], File),
            (&[GENERAL_SCOPE, ".handover.json"], File),
            // The old General folder and what it holds stay local.
            (&["allgemein"], Directory),
            (&["allgemein", "Plan.md"], File),
            // Drive's own directory and other names at the root.
            (&[".hangar-drive"], Directory),
            (&["meta.json"], File),
            (&["Plan.md"], File),
            (&[GENERAL_SCOPE], File),
            (&["General"], Directory),
            (&["3F2A9C0E5B7D41E8A6C4F0B2D9E1A7C3"], Directory),
            (&["3f2a9c0e5b7d41e8a6c4f0b2d9e1a7c"], Directory),
            (&["3f2a9c0e5b7d41e8a6c4f0b2d9e1a7c3a"], Directory),
            (&["3f2a9c0e5b7d41e8a6c4f0b2d9e1a7cg"], Directory),
            // Wrong kinds and places inside a scope.
            (&[GENERAL_SCOPE, "Plan.md"], Directory),
            (&[GENERAL_SCOPE, "Plan.md", "x.md"], File),
            (&[GENERAL_SCOPE, FOLDER_INDEX], Directory),
            (&[GENERAL_SCOPE, TRASH_DIR], File),
            (&[GENERAL_SCOPE, TRASH_INDEX], File),
            (&[GENERAL_SCOPE, "notes.txt"], File),
            (&[GENERAL_SCOPE, "sub"], Directory),
            (&[GENERAL_SCOPE, TRASH_DIR, FOLDER_INDEX], File),
            (&[GENERAL_SCOPE, TRASH_DIR, TRASH_DIR], Directory),
            (&[GENERAL_SCOPE, TRASH_DIR, "x.md"], Directory),
            (&[GENERAL_SCOPE, TRASH_DIR, "sub", "x.md"], File),
            (&[GENERAL_SCOPE, "Folder.json"], File),
            (&[GENERAL_SCOPE, ".Trash"], Directory),
        ];
        for (parts, kind) in excluded {
            assert_eq!(
                note(parts, *kind, 1),
                Verdict::Excluded,
                "{parts:?} {kind:?}"
            );
        }
        assert_eq!(note(&[], Directory, 0), Verdict::Excluded);
    }

    #[test]
    fn sizes_beyond_the_limits_are_too_large() {
        assert_eq!(
            note(&[GENERAL_SCOPE, "Plan.md"], File, MAX_NOTE_BYTES),
            Verdict::Included
        );
        assert_eq!(
            note(&[GENERAL_SCOPE, "Plan.md"], File, MAX_NOTE_BYTES + 1),
            Verdict::TooLarge
        );
        assert_eq!(
            note(
                &[GENERAL_SCOPE, TRASH_DIR, "Plan.md"],
                File,
                50 * 1024 * 1024
            ),
            Verdict::TooLarge
        );
        for parts in [
            &[GENERAL_SCOPE, FOLDER_INDEX][..],
            &[GENERAL_SCOPE, TRASH_DIR, TRASH_INDEX][..],
        ] {
            assert_eq!(note(parts, File, MAX_INDEX_BYTES), Verdict::Included);
            assert_eq!(note(parts, File, MAX_INDEX_BYTES + 1), Verdict::TooLarge);
        }
        // Off the list stays off the list, whatever the size.
        assert_eq!(
            note(&[GENERAL_SCOPE, ".lock"], File, u64::MAX),
            Verdict::Excluded
        );
    }

    /// The cases of Hangar Note's `plain_markdown_name` tests
    /// (`unsafe_index_entries_are_skipped_and_never_followed`,
    /// `entries_with_forbidden_or_control_characters_are_not_trusted`), so both apps agree on
    /// every name.
    #[test]
    fn note_names_match_hangar_notes_rules() {
        let refused = [
            "../outside.md",
            "..\\outside.md",
            "sub/x.md",
            "/abs.md",
            "\\abs.md",
            "\\\\server\\share\\x.md",
            "C:x.md",
            "C:\\x.md",
            "CON.md",
            "nul.md",
            "COM1.md",
            "lpt9.MD",
            ".hidden.md",
            ".x.md.12.0.tmp",
            "x.md.tmp",
            ".md",
            "",
            "..",
            "a/b.md",
            "a\\b.md",
            "note.md:hidden.md",
            "a:b.md",
            "a<b.md",
            "a>b.md",
            "a\"b.md",
            "a|b.md",
            "a?b.md",
            "a*b.md",
            "a\tb.md",
            "a\nb.md",
            "a\u{7f}b.md",
            "a\u{85}b.md",
            "CON .md",
            "com\u{b9}.md",
            "aux.tar.md",
            "x.md.",
            "md",
            "x.markdown",
        ];
        for name in refused {
            assert!(!is_note_name(name), "{name:?}");
        }
        let accepted = [
            "a b.md",
            "Plan.md",
            "Con tract.md",
            "CONSOLE.md",
            "a.b.md",
            "x.MD",
            "Café äöü (2).md",
            "COM10.md",
        ];
        for name in accepted {
            assert!(is_note_name(name), "{name:?}");
        }
    }

    #[test]
    fn note_names_are_limited_to_255_utf8_bytes() {
        let exact = format!("{}.md", "a".repeat(MAX_NOTE_NAME_BYTES - 3));
        assert_eq!(exact.len(), 255);
        assert!(is_note_name(&exact));
        let longer = format!("{}.md", "a".repeat(MAX_NOTE_NAME_BYTES - 2));
        assert!(!is_note_name(&longer));
        // Bytes, not characters: 127 two-byte letters and ".md" are 257 bytes.
        let wide = format!("{}.md", "ä".repeat(127));
        assert!(!is_note_name(&wide));
        assert!(is_note_name(&format!("{}.md", "ä".repeat(126))));
    }

    #[test]
    fn index_files_and_the_name_limit_belong_to_the_notes_profile_only() {
        let notes = FolderProfile::HangarNote1;
        for scope in [GENERAL_SCOPE, SCOPE] {
            assert!(notes.is_index_file(&path(&[scope, FOLDER_INDEX])));
            assert!(notes.is_index_file(&path(&[scope, TRASH_DIR, TRASH_INDEX])));
            assert!(!notes.is_index_file(&path(&[scope, "Plan.md"])));
            assert!(!notes.is_index_file(&path(&[scope, TRASH_INDEX])));
            assert!(!notes.is_index_file(&path(&[scope, TRASH_DIR, FOLDER_INDEX])));
        }
        assert!(!notes.is_index_file(&path(&["allgemein", FOLDER_INDEX])));
        assert!(!notes.is_index_file(&path(&[FOLDER_INDEX])));
        assert!(!FolderProfile::Plain.is_index_file(&path(&[GENERAL_SCOPE, FOLDER_INDEX])));
        assert_eq!(notes.max_name_bytes(), Some(MAX_NOTE_NAME_BYTES));
        assert_eq!(FolderProfile::Plain.max_name_bytes(), None);
    }

    #[test]
    fn scope_keys_are_general_or_32_lowercase_hex_digits() {
        assert!(is_scope_key(GENERAL_SCOPE));
        assert!(is_scope_key(SCOPE));
        for name in [
            "",
            "allgemein",
            "General",
            "general ",
            "3F2A9C0E5B7D41E8A6C4F0B2D9E1A7C3",
            "3f2a9c0e5b7d41e8a6c4f0b2d9e1a7c",
            "3f2a9c0e5b7d41e8a6c4f0b2d9e1a7c3a",
        ] {
            assert!(!is_scope_key(name), "{name:?}");
        }
    }

    /// The names beyond the limit, checked to be the same for the entries in their order,
    /// reversed and in a fixed shuffled order (stride 7919, a prime), as different devices list
    /// a directory in different orders.
    fn beyond_in_every_order<'a>(
        parent: &[String],
        entries: &[(&'a str, EntryKind, Verdict)],
    ) -> Vec<&'a str> {
        let profile = FolderProfile::HangarNote1;
        let first = profile.beyond_count_limit(parent, entries);
        let reversed: Vec<_> = entries.iter().rev().copied().collect();
        assert_eq!(profile.beyond_count_limit(parent, &reversed), first);
        let n = entries.len();
        assert_ne!(n % 7919, 0, "the stride must not divide the count");
        let shuffled: Vec<_> = (0..n).map(|i| entries[(i * 7919) % n]).collect();
        assert_eq!(profile.beyond_count_limit(parent, &shuffled), first);
        first
    }

    #[test]
    fn general_is_kept_and_the_last_project_scope_goes_as_in_hangar_note() {
        let names: Vec<String> = (0..MAX_SCOPES).map(|n| format!("{n:032x}")).collect();
        let mut entries: Vec<(&str, EntryKind, Verdict)> = names
            .iter()
            .map(|name| (name.as_str(), Directory, Verdict::Included))
            .collect();
        entries.push((GENERAL_SCOPE, Directory, Verdict::Included));
        // Off the list, so never counted.
        entries.push(("meta.json", File, Verdict::Excluded));
        entries.push(("allgemein", Directory, Verdict::Excluded));
        // 1001 scopes: `general` stays first, the last project scope in key order goes.
        assert_eq!(
            beyond_in_every_order(&[], &entries),
            vec![names[MAX_SCOPES - 1].as_str()]
        );
        // Without `general`, exactly the limit: nothing goes.
        entries.retain(|(name, _, _)| *name != GENERAL_SCOPE);
        assert!(beyond_in_every_order(&[], &entries).is_empty());
    }

    #[test]
    fn the_5001st_note_of_a_scope_or_trash_is_refused() {
        let names: Vec<String> = (0..=MAX_SCOPE_NOTES)
            .map(|n| format!("n{n:05}.md"))
            .collect();
        let mut entries: Vec<(&str, EntryKind, Verdict)> = names
            .iter()
            .map(|name| (name.as_str(), File, Verdict::Included))
            .collect();
        // The index and the trash directory never count, nor does a note that is too large.
        entries.push((FOLDER_INDEX, File, Verdict::Included));
        entries.push((TRASH_DIR, Directory, Verdict::Included));
        entries.push((TRASH_INDEX, File, Verdict::Included));
        entries.push(("Riesig.md", File, Verdict::TooLarge));
        for parent in [path(&[GENERAL_SCOPE]), path(&[SCOPE, TRASH_DIR])] {
            let beyond = beyond_in_every_order(&parent, &entries);
            assert_eq!(beyond, vec![names[MAX_SCOPE_NOTES].as_str()], "{parent:?}");
            assert!(beyond_in_every_order(&parent, &entries[1..]).is_empty());
        }
    }

    #[test]
    fn a_too_large_note_does_not_push_an_included_one_out() {
        let names: Vec<String> = (0..MAX_SCOPE_NOTES)
            .map(|n| format!("n{n:05}.md"))
            .collect();
        let mut entries: Vec<(&str, EntryKind, Verdict)> = names
            .iter()
            .map(|name| (name.as_str(), File, Verdict::Included))
            .collect();
        // Sorts first, but other devices never see it.
        entries.push(("a.md", File, Verdict::TooLarge));
        assert!(beyond_in_every_order(&path(&[GENERAL_SCOPE]), &entries).is_empty());
    }

    #[test]
    fn names_that_compare_equal_are_ordered_by_their_bytes() {
        let composed = "\u{e9}.md";
        let decomposed = "e\u{301}.md";
        let filler: Vec<String> = (0..MAX_SCOPE_NOTES - 1)
            .map(|n| format!("a{n:05}.md"))
            .collect();
        let mut entries = vec![
            (decomposed, File, Verdict::Included),
            (composed, File, Verdict::Included),
        ];
        entries.extend(
            filler
                .iter()
                .map(|name| (name.as_str(), File, Verdict::Included)),
        );
        assert_eq!(
            beyond_in_every_order(&path(&[GENERAL_SCOPE]), &entries),
            vec![composed.max(decomposed)]
        );
    }
}
