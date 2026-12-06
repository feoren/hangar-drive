//! The shell's own settings (ux-concept 11) in `settings.json` next to the sync index in the
//! platform's local config folder (`%LOCALAPPDATA%\Hangar Drive`, `~/Library/Application
//! Support/Hangar Drive`, `~/.config/Hangar Drive`), never in a sync folder. Whether the app
//! starts at sign-in is the OS's own state (the autostart plugin); stored here is only whether
//! the default "on" was applied once, so a person who switched it off keeps it off.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const FILE_NAME: &str = "settings.json";
/// A settings file larger than this is not ours. The folder groups at their limits
/// ([`MAX_GROUPS`], [`MAX_GROUPED_FOLDERS`]) stay well below it.
const MAX_FILE_LEN: u64 = 256 * 1024;

/// At most this many folder groups (ux-concept 6.3).
pub const MAX_GROUPS: usize = 50;
/// A group's name is at most this many characters; a longer one is cut.
pub const MAX_GROUP_NAME_CHARS: usize = 40;
/// At most this many folders in all groups together.
pub const MAX_GROUPED_FOLDERS: usize = 2000;
/// A group or folder id is at most this long (a folder id is 32 hex digits).
const MAX_ID_LEN: usize = 64;

/// A group of folders in the main window's tabs (ux-concept 6.3). Per device: the folders are
/// this device's. A folder belongs to at most one group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderGroup {
    pub id: String,
    pub name: String,
    /// Folder ids, in no particular order.
    pub folders: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Stored {
    /// A language of `texts::LANGUAGES` or `system`.
    pub language: String,
    /// The default "start at sign-in" was applied once.
    pub autostart_applied: bool,
    /// The one-time "keeps running in the notification area" was shown (ux-concept 3).
    pub close_hint_shown: bool,
    /// How the main window lists the folders: `list` or `grid` (ux-concept 6.3).
    pub folder_view: String,
    /// The network tiles in the main window's header (ux-concept 6.3); a file from before this
    /// setting reads as shown.
    pub show_traffic: bool,
    /// The person's own folder groups, the tabs above the folders (ux-concept 6.3). A broken entry
    /// is left out on its own, so it never costs the other settings.
    #[serde(deserialize_with = "lenient_groups")]
    pub folder_groups: Vec<FolderGroup>,
    /// The window looks for a new version on its own (shortly after the start, then every few
    /// hours); a file from before this setting reads as on. Installing always asks first.
    pub auto_update_check: bool,
    /// When the person last answered the reminder of the recovery sheet with "I still have it"
    /// (Unix ms); the engine's rule (`hangar_drive_sync::reminder`) counts from it.
    pub recovery_reminded_ms: Option<i64>,
    /// Where new folders go when the person chose a place (`folder_location`); none means the
    /// default. Only ever set from the native folder dialog; anything but an absolute path reads
    /// as none, so a damaged entry costs only itself.
    #[serde(deserialize_with = "lenient_location")]
    pub folder_location: Option<PathBuf>,
    /// Generated directories (`node_modules`, a Python environment) are excluded on this device
    /// without a question, named in a quiet notice with "sync again"; off asks every time. A
    /// file from before this setting reads as on.
    pub auto_exclude_generated: bool,
    /// What the person agreed to for Hangar's notes folder on this device (ADR 0003, section 4).
    /// An entry that does not read counts as no decision, so it never costs the other settings
    /// and never grants anything.
    #[serde(deserialize_with = "lenient_consent")]
    pub notes: hangar_drive_local::consent::Consent,
}

impl Default for Stored {
    fn default() -> Self {
        Self {
            language: "system".into(),
            autostart_applied: false,
            close_hint_shown: false,
            folder_view: "list".into(),
            show_traffic: true,
            folder_groups: Vec::new(),
            auto_update_check: true,
            recovery_reminded_ms: None,
            folder_location: None,
            auto_exclude_generated: true,
            notes: hangar_drive_local::consent::Consent::None,
        }
    }
}

impl Stored {
    /// Reads the file; a missing, oversized or unreadable file gives the defaults, and an
    /// unknown language becomes `system`.
    pub fn load(path: &Path) -> Self {
        let read = std::fs::metadata(path)
            .ok()
            .filter(|m| m.len() <= MAX_FILE_LEN)
            .and_then(|_| std::fs::read(path).ok());
        let mut stored: Self = read
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if !is_language_choice(&stored.language) {
            stored.language = "system".into();
        }
        if !is_folder_view(&stored.folder_view) {
            stored.folder_view = "list".into();
        }
        stored.folder_groups = sanitize_groups(std::mem::take(&mut stored.folder_groups));
        stored
    }

    /// Writes the file through a temporary file and a rename, so a crash never leaves half a
    /// file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, bytes)?;
        std::fs::rename(&temp, path)
    }
}

/// The stored consent, or none when the entry does not read as one.
fn lenient_consent<'de, D>(
    deserializer: D,
) -> Result<hangar_drive_local::consent::Consent, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// Every entry that reads as a group; anything else in the list, or no list, is left out.
fn lenient_groups<'de, D>(deserializer: D) -> Result<Vec<FolderGroup>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    let serde_json::Value::Array(items) = value else {
        return Ok(Vec::new());
    };
    Ok(items
        .into_iter()
        .filter_map(|item| serde_json::from_value(item).ok())
        .collect())
}

/// An absolute path without NUL; anything else, or nothing, is none.
fn lenient_location<'de, D>(deserializer: D) -> Result<Option<PathBuf>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value
        .as_str()
        .filter(|text| !text.contains('\0'))
        .map(PathBuf::from)
        .filter(|path| path.is_absolute()))
}

/// The groups as the window may show them: ids of the right form and unique, names trimmed, free
/// of control characters, not empty and at most [`MAX_GROUP_NAME_CHARS`], each folder in the
/// first group that names it, and the limits kept. What breaks a rule is dropped, never refused
/// as a whole, so a damaged file keeps everything that is still sound. Folders that no longer
/// exist are the window's to drop: the settings do not know the folders.
pub fn sanitize_groups(groups: Vec<FolderGroup>) -> Vec<FolderGroup> {
    let mut group_ids = std::collections::HashSet::new();
    let mut folder_ids = std::collections::HashSet::new();
    let mut out = Vec::new();
    for group in groups {
        if out.len() >= MAX_GROUPS {
            break;
        }
        let name = group_name(&group.name);
        if !is_id(&group.id) || name.is_empty() || !group_ids.insert(group.id.clone()) {
            continue;
        }
        let mut folders = Vec::new();
        for folder in group.folders {
            if folder_ids.len() >= MAX_GROUPED_FOLDERS {
                break;
            }
            if is_id(&folder) && folder_ids.insert(folder.clone()) {
                folders.push(folder);
            }
        }
        out.push(FolderGroup {
            id: group.id,
            name,
            folders,
        });
    }
    out
}

/// The name trimmed, without control characters and without the characters that change how text
/// looks without being seen (the set of the handover's question, `handover::invisible`: bidi
/// controls, zero width characters, line separators ...), cut to [`MAX_GROUP_NAME_CHARS`]. Two
/// exceptions keep emoji whole: the zero width joiner and the emoji variation selectors stay,
/// and a space that only looks like one (no-break, ideographic ...) becomes a plain space.
/// `cleanGroupName` in src/main/groupRules.ts keeps the same rule.
fn group_name(name: &str) -> String {
    let clean: String = name.chars().filter_map(group_name_char).collect();
    clean
        .trim()
        .chars()
        .take(MAX_GROUP_NAME_CHARS)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// One character of a group name as it is kept, or none.
fn group_name_char(c: char) -> Option<char> {
    match c {
        '\u{200D}' | '\u{FE0E}' | '\u{FE0F}' => Some(c),
        '\u{00A0}'
        | '\u{1680}'
        | '\u{2000}'..='\u{200A}'
        | '\u{202F}'
        | '\u{205F}'
        | '\u{3000}' => Some(' '),
        c if c.is_control() || crate::handover::invisible(c) => None,
        c => Some(c),
    }
}

/// ASCII letters, digits, `-` and `_`, 1 to [`MAX_ID_LEN`] long.
fn is_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ID_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// `list` or `grid`.
pub fn is_folder_view(value: &str) -> bool {
    matches!(value, "list" | "grid")
}

/// `system` or one of the twelve languages.
pub fn is_language_choice(value: &str) -> bool {
    value == "system" || crate::texts::LANGUAGES.contains(&value)
}

/// The sync index: the engine's default (`<local config>/Hangar Drive/index.sqlite3`), and for
/// a development build `dev/index.sqlite3` inside that folder (security review I4), so a build
/// from source never opens the installed app's index. The folder stays the one the root check
/// refuses as a sync root.
pub fn index_path() -> Option<PathBuf> {
    let index = hangar_drive_sync::index::default_index_path()?;
    if cfg!(debug_assertions) {
        let dir = index.parent()?.join("dev");
        Some(dir.join(index.file_name()?))
    } else {
        Some(index)
    }
}

/// The settings file next to the sync index ([`index_path`]).
pub fn default_path() -> Option<PathBuf> {
    index_path().and_then(|index| index.parent().map(|dir| dir.join(FILE_NAME)))
}

/// The folder of the app's own configuration (the settings file, the global ignore list): next
/// to the sync index, never inside a synced folder, and separate for a development build.
pub fn config_dir() -> Option<PathBuf> {
    default_path().and_then(|file| file.parent().map(Path::to_path_buf))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hangar_drive_local::consent::{Consent, Grant};

    fn dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn settings_round_trip_and_bad_files_give_defaults() {
        let dir = dir("settings");
        let path = dir.join(FILE_NAME);
        assert_eq!(Stored::load(&path), Stored::default());
        let stored = Stored {
            language: "fr".into(),
            autostart_applied: true,
            close_hint_shown: true,
            folder_view: "grid".into(),
            show_traffic: false,
            folder_groups: vec![group("g1", "Arbeit", &["f-main"])],
            auto_update_check: false,
            recovery_reminded_ms: Some(1_795_651_200_000),
            folder_location: Some(dir.join("Sync")),
            auto_exclude_generated: false,
            notes: Consent::Granted(Grant {
                at_ms: 1_795_651_200_000,
                profile: 1,
                folder: "00112233445566778899aabbccddeeff".into(),
            }),
        };
        stored.save(&path).unwrap();
        assert_eq!(Stored::load(&path), stored);
        std::fs::write(
            &path,
            b"{\"language\": \"xx\", \"closeHintShown\": true, \"folderView\": \"tiles\"}",
        )
        .unwrap();
        let read = Stored::load(&path);
        assert_eq!(read.language, "system");
        assert!(read.close_hint_shown);
        assert_eq!(read.folder_view, "list");
        // A file from before the notes setting holds no decision, and one that does not read
        // costs only itself.
        assert_eq!(read.notes, Consent::None);
        std::fs::write(
            &path,
            b"{\"closeHintShown\": true, \"notes\": {\"state\": \"maybe\"}}",
        )
        .unwrap();
        let broken = Stored::load(&path);
        assert!(broken.close_hint_shown);
        assert_eq!(broken.notes, Consent::None);
        std::fs::write(
            &path,
            b"{\"language\": \"xx\", \"closeHintShown\": true, \"folderView\": \"tiles\"}",
        )
        .unwrap();
        // A file from before the traffic setting shows the tiles.
        assert!(read.show_traffic);
        std::fs::write(&path, b"{\"showTraffic\": false}").unwrap();
        assert!(!Stored::load(&path).show_traffic);
        // A file from before the update setting looks for updates; one that says no keeps it off.
        assert!(Stored::load(&path).auto_update_check);
        std::fs::write(&path, b"{\"autoUpdateCheck\": false}").unwrap();
        assert!(!Stored::load(&path).auto_update_check);
        // A file from before the setting for generated folders excludes them without a
        // question; one that says no asks every time.
        assert!(Stored::load(&path).auto_exclude_generated);
        std::fs::write(&path, b"{\"autoExcludeGenerated\": false}").unwrap();
        assert!(!Stored::load(&path).auto_exclude_generated);
        // A file from before the reminder of the recovery sheet has never reminded.
        assert_eq!(Stored::load(&path).recovery_reminded_ms, None);
        // A file from before the place for new folders uses the default.
        assert_eq!(Stored::load(&path).folder_location, None);
        std::fs::write(&path, b"not json").unwrap();
        assert_eq!(Stored::load(&path), Stored::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn group(id: &str, name: &str, folders: &[&str]) -> FolderGroup {
        FolderGroup {
            id: id.into(),
            name: name.into(),
            folders: folders.iter().map(|f| (*f).to_owned()).collect(),
        }
    }

    #[test]
    fn folder_groups_keep_what_is_sound_and_drop_the_rest() {
        let long = "x".repeat(MAX_GROUP_NAME_CHARS + 10);
        let groups = sanitize_groups(vec![
            group("g1", "  Arbeit  ", &["a1", "a2", "a1"]),
            // The same id again, an empty name, an id with a slash: dropped.
            group("g1", "Again", &["b1"]),
            group("g2", " \t ", &["c1"]),
            group("g/3", "Bad id", &["d1"]),
            // A folder already in "Arbeit" stays there; a broken folder id is left out.
            group("g4", "Priv\u{7}at", &["a2", "e1", "../x"]),
            group("g5", &long, &[]),
        ]);
        assert_eq!(
            groups,
            vec![
                group("g1", "Arbeit", &["a1", "a2"]),
                group("g4", "Privat", &["e1"]),
                group("g5", &"x".repeat(MAX_GROUP_NAME_CHARS), &[]),
            ]
        );
        let many: Vec<_> = (0..MAX_GROUPS + 5)
            .map(|i| group(&format!("g{i}"), "G", &[]))
            .collect();
        assert_eq!(sanitize_groups(many).len(), MAX_GROUPS);
        let folders: Vec<String> = (0..MAX_GROUPED_FOLDERS + 5)
            .map(|i| format!("f{i}"))
            .collect();
        let crowded = vec![FolderGroup {
            id: "g".into(),
            name: "G".into(),
            folders,
        }];
        assert_eq!(
            sanitize_groups(crowded)[0].folders.len(),
            MAX_GROUPED_FOLDERS
        );
    }

    #[test]
    fn a_group_name_loses_what_changes_its_look_unseen_but_keeps_emoji() {
        // The bidi override would show "Arbeit" reversed, the zero width space and the line
        // separator are unseen, the no-break space turns plain.
        assert_eq!(
            group_name("\u{202E}Arbeit\u{200B} 2026\u{2028}\u{00A0}Privat\u{2066}"),
            "Arbeit 2026 Privat"
        );
        // A family emoji (joined by U+200D) and a red heart (with U+FE0F) stay whole.
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
        assert_eq!(
            group_name(&format!("{family} \u{2764}\u{FE0F}")),
            format!("{family} \u{2764}\u{FE0F}")
        );
        // A name of nothing but unseen characters is empty, so the group is dropped.
        assert!(sanitize_groups(vec![group("g1", "\u{200B}\u{202E}", &[])]).is_empty());
    }

    #[test]
    fn folder_groups_at_their_limits_still_fit_the_file() {
        let dir = dir("settings-groups");
        let path = dir.join(FILE_NAME);
        let per_group = MAX_GROUPED_FOLDERS / MAX_GROUPS;
        let groups = (0..MAX_GROUPS)
            .map(|g| FolderGroup {
                id: format!("{g:0>64}"),
                name: "ü".repeat(MAX_GROUP_NAME_CHARS),
                folders: (0..per_group)
                    .map(|f| format!("{:0>32}", g * per_group + f))
                    .collect(),
            })
            .collect();
        let stored = Stored {
            folder_groups: sanitize_groups(groups),
            ..Stored::default()
        };
        stored.save(&path).unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() <= MAX_FILE_LEN);
        assert_eq!(Stored::load(&path), stored);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_group_entry_costs_only_itself() {
        let dir = dir("settings-broken-group");
        let path = dir.join(FILE_NAME);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            &path,
            br#"{"language": "fr", "folderGroups": [{"id": "g1", "name": "A", "folders": ["f1"]}, {"id": 7}, "x"]}"#,
        )
        .unwrap();
        let read = Stored::load(&path);
        assert_eq!(read.language, "fr");
        assert_eq!(read.folder_groups, vec![group("g1", "A", &["f1"])]);
        std::fs::write(&path, br#"{"language": "fr", "folderGroups": "none"}"#).unwrap();
        let read = Stored::load(&path);
        assert_eq!(read.language, "fr");
        assert!(read.folder_groups.is_empty());
        // A file from before the groups has none.
        std::fs::write(&path, br#"{"language": "fr"}"#).unwrap();
        assert!(Stored::load(&path).folder_groups.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // The place for new folders is only ever an absolute path; a damaged entry costs only itself.
    #[test]
    fn a_damaged_folder_location_reads_as_the_default() {
        let dir = dir("settings-location");
        let path = dir.join(FILE_NAME);
        std::fs::create_dir_all(&dir).unwrap();
        let absolute = serde_json::to_string(&dir.join("Sync")).unwrap();
        std::fs::write(
            &path,
            format!(r#"{{"language": "fr", "folderLocation": {absolute}}}"#),
        )
        .unwrap();
        assert_eq!(Stored::load(&path).folder_location, Some(dir.join("Sync")));
        for bad in [
            r#""relative\\path""#,
            r#""Sync""#,
            r#""""#,
            "7",
            "null",
            "[]",
        ] {
            std::fs::write(
                &path,
                format!(r#"{{"language": "fr", "folderLocation": {bad}}}"#),
            )
            .unwrap();
            let read = Stored::load(&path);
            assert_eq!(read.folder_location, None, "{bad}");
            assert_eq!(read.language, "fr", "{bad}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_file_lives_next_to_the_index_and_never_in_a_sync_folder() {
        if let (Some(settings), Some(index), Some(release)) = (
            default_path(),
            index_path(),
            hangar_drive_sync::index::default_index_path(),
        ) {
            assert_eq!(settings.parent(), index.parent());
            // A development build keeps its own index inside the app's folder.
            if cfg!(debug_assertions) {
                assert_ne!(index, release);
                assert!(index.starts_with(release.parent().unwrap()));
            } else {
                assert_eq!(index, release);
            }
        }
        assert!(is_language_choice("system"));
        assert!(is_language_choice("zh"));
        assert!(!is_language_choice("EN"));
        assert!(is_folder_view("list") && is_folder_view("grid"));
        assert!(!is_folder_view("Grid"));
    }
}
