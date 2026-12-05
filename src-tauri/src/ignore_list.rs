//! The two ignore lists a person edits: "Edit ignore list" in a folder's menu opens the folder's
//! ignore file ([`hangar_drive_sync::ignore_file`]), "Ignore list for all folders" in the
//! settings opens the app's global list ([`hangar_drive_sync::global_ignore`]), each in the
//! person's text editor.
//!
//! The window names at most the folder; the path is always `<root>/.hangarignore` or the app's
//! own file in its configuration folder, so no text from the window reaches the file system or
//! the shell. The file is opened only when it is a regular file right in its folder (no link, no
//! directory, nothing that resolves elsewhere), and on Linux and macOS only when it is not
//! executable, since a folder's file comes from other devices and an opener may offer to run an
//! executable script. A missing file is made first and never replaces one that is there: a
//! folder's with only a comment, the global list with the defaults, which the app also makes at
//! its start. The same check runs once more right before the editor starts ([`recheck`],
//! security review N3), so a file swapped in between is not opened.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use hangar_drive_sync::global_ignore::{GlobalIgnore, GLOBAL_FILE};
use hangar_drive_sync::ignore_file::{
    folder_default_content, global_content as global_content_of, GlobalComments, IGNORE_FILE,
};

use crate::texts;

/// The ignore file of the folder at `root`, made with a comment when it is missing, checked as
/// the module docs say; its canonical path.
pub fn prepare(root: &Path) -> std::io::Result<PathBuf> {
    prepare_file(root, IGNORE_FILE, &folder_default_content())
}

/// The global list in the configuration folder `dir` (made when missing), made with `content`
/// ([`global_content`]) when it is missing, checked as the module docs say; its canonical path.
/// Also run at the app's start, so the list is there from the first start on; a list that is
/// there is never touched.
pub fn prepare_global(dir: &Path, content: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    prepare_file(dir, GLOBAL_FILE, content)
}

/// The handle the engine reads the global list through, at the app's start. The list is made
/// with the defaults when it is missing (a list that is there is never touched), and a failure
/// to make or check it is only logged: the handle always points at the file, so what the file
/// holds when it can be read holds, and what it cannot tell leaves the rules every folder stored
/// as they were (review M2: a start with a directory, a link or a locked file in its place never
/// switches the list off). Without a configuration folder there is no list.
pub fn open_global(dir: Option<&Path>, language: &str) -> std::sync::Arc<GlobalIgnore> {
    let Some(dir) = dir else {
        return GlobalIgnore::none();
    };
    let path = dir.join(GLOBAL_FILE);
    let existed = std::fs::symlink_metadata(&path).is_ok();
    let content = global_content(language);
    match prepare_global(dir, &content) {
        // A file this start has just made holds at once; one that was there and is brand new
        // (emptied, half written) waits to settle and is unknown until then (review L1).
        Ok(_) if !existed => GlobalIgnore::file_made(path, &content),
        Ok(_) => GlobalIgnore::file(path),
        Err(e) => {
            eprintln!("hangar-drive: the global ignore list could not be made or checked: {e}");
            GlobalIgnore::file(path)
        }
    }
}

/// The content of a new global list in `language`: the comments from the app's texts (the names
/// of the folder menu entry and of the setting from the same keys as the window shows them), the
/// patterns of [`hangar_drive_sync::ignore_file`], which are the same in every language. Comments
/// are no rules, so every language gives the same rules and the same digest.
pub fn global_content(language: &str) -> String {
    let raw = |key: &str| texts::text(language, key).unwrap_or_default().to_owned();
    let (menu, list) = (raw("folder.menu.ignoreFile"), raw("settings.ignoreList"));
    let (auto, app) = (raw("settings.autoExcludeGenerated"), raw("app.name"));
    // Plain replacement: the window's fill would wrap each name in invisible direction marks,
    // which do not belong in a file the person edits.
    let part = |key: &str| {
        raw(&format!("globalIgnore.file.{key}"))
            .replace("{folderMenu}", &menu)
            .replace("{list}", &list)
            .replace("{auto}", &auto)
            .replace("{app}", &app)
    };
    global_content_of(&GlobalComments {
        intro: part("intro"),
        syntax: part("syntax"),
        remove: part("remove"),
        no_link: part("noLink"),
        build: part("build"),
        build_note: part("buildNote"),
        leftovers: part("leftovers"),
        locks: part("locks"),
    })
}

/// `name` in the folder `root`, made with `content` when it is missing.
fn prepare_file(root: &Path, name: &str, content: &str) -> std::io::Result<PathBuf> {
    let root = std::fs::canonicalize(root)?;
    if !root.is_dir() {
        return Err(std::io::Error::other("the folder is not there"));
    }
    let path = root.join(name);
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => {
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    checked(&path, &root)
}

/// The check of [`prepare`] once more for the canonical `path` it returned, right before the
/// editor starts: still a regular file right in its folder, no link, not executable.
pub fn recheck(path: &Path) -> std::io::Result<()> {
    let root = path
        .parent()
        .ok_or_else(|| std::io::Error::other("the ignore file has no folder"))?;
    let canonical = checked(path, root)?;
    if canonical != path {
        return Err(std::io::Error::other("the ignore file moved"));
    }
    Ok(())
}

/// The canonical path of the ignore file at `path` in the canonical folder `root`, when it is a
/// regular file right there (module docs).
fn checked(path: &Path, root: &Path) -> std::io::Result<PathBuf> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(std::io::Error::other("the ignore file is no regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 != 0 {
            return Err(std::io::Error::other("the ignore file is executable"));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(std::io::Error::other("the ignore file is a reparse point"));
        }
    }
    let canonical = std::fs::canonicalize(path)?;
    if canonical.parent() != Some(root) {
        return Err(std::io::Error::other("the ignore file lies elsewhere"));
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_missing_file_is_made_and_one_there_is_kept() {
        let root = dir("ignore-list-make");
        let path = prepare(&root).unwrap();
        assert_eq!(path.file_name().unwrap(), IGNORE_FILE);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            folder_default_content()
        );
        std::fs::write(&path, "own.txt\n").unwrap();
        let again = prepare(&root).unwrap();
        assert_eq!(again, path);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "own.txt\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The global list is made with the defaults, also in a configuration folder that is not
    /// there yet, and a list the person changed is never replaced (not at the next start, nor
    /// by "Ignore list for all folders"); an empty one stays empty too.
    #[test]
    fn the_global_list_is_made_with_the_defaults_and_never_replaced() {
        let root = dir("ignore-list-global");
        let config = root.join("not").join("there").join("yet");
        let defaults = global_content("en");
        let path = prepare_global(&config, &defaults).unwrap();
        assert_eq!(path.file_name().unwrap(), GLOBAL_FILE);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), defaults);
        std::fs::write(&path, "mine/\n").unwrap();
        assert_eq!(prepare_global(&config, &defaults).unwrap(), path);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine/\n");
        std::fs::write(&path, "").unwrap();
        prepare_global(&config, &defaults).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
        // Counter-check: the folder's file is a different one and does not get the defaults.
        let folder = prepare(&config).unwrap();
        assert_ne!(folder, path);
        assert_eq!(
            std::fs::read_to_string(&folder).unwrap(),
            folder_default_content()
        );
        // A directory in its place is refused, and nothing is made instead.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(prepare_global(&config, &defaults).is_err());
        assert!(path.is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The comments come in the device's language, with the names the window shows, and the
    /// rules are the same in every language (comments are no rules): same digest, same patterns.
    /// Counter-check: a list with another pattern has another digest.
    #[test]
    fn the_global_list_speaks_the_devices_language_with_the_same_rules() {
        use hangar_drive_sync::ignore_file::{global_default_content, IgnoreRules};
        let english = global_default_content();
        assert_eq!(
            global_content("en"),
            english,
            "English is the sync crate's own text"
        );
        let digest = IgnoreRules::parse(&english).unwrap().digest();
        let patterns = |text: &str| {
            text.lines()
                .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        for language in texts::LANGUAGES {
            let content = global_content(language);
            let rules = IgnoreRules::parse(&content).unwrap();
            assert_eq!(rules.digest(), digest, "{language}");
            assert_eq!(patterns(&content), patterns(&english), "{language}");
            if language != "en" {
                assert_ne!(content, english, "{language} has its own comments");
            }
            // No placeholder is left, and the names are those of the window's own keys.
            assert!(!content.contains('{'), "{language}: {content}");
            for key in [
                "folder.menu.ignoreFile",
                "settings.ignoreList",
                "settings.autoExcludeGenerated",
            ] {
                let name = texts::text(language, key).unwrap();
                // The comments are wrapped, so a name may sit across two lines.
                let flat = content
                    .lines()
                    .map(|l| l.trim_start_matches('#').trim())
                    .collect::<Vec<_>>()
                    .join(" ");
                let unwrapped = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
                assert!(
                    unwrapped(&flat).contains(&unwrapped(name)),
                    "{language}: {key} = {name}"
                );
            }
            // Comment lines stay short enough to read, and no line is over the rule bound.
            assert!(content.lines().all(|l| l.len() <= 512), "{language}");
            // The first line names the app and is a comment.
            assert!(content.starts_with("# "), "{language}");
        }
        let mut other = english.clone();
        other.push_str("extra/\n");
        assert_ne!(IgnoreRules::parse(&other).unwrap().digest(), digest);
        // An unknown language falls back to English, as the window does.
        assert_eq!(global_content("xx"), english);
    }

    /// The handle always points at the file: a start with a directory, a link or a locked file in
    /// its place is no start without rules, and a missing configuration folder is no list.
    #[test]
    fn the_handle_points_at_the_file_even_when_making_it_failed() {
        use hangar_drive_sync::global_ignore::GlobalText;
        let root = dir("ignore-list-open");
        // Made when missing, then known (a file just made has no earlier text: it holds at once).
        let list = open_global(Some(&root), "en");
        assert!(matches!(list.text(), GlobalText::Known(Some(_))));
        // Counter-check: a file that was there and is brand new (freshly emptied) is no file this
        // start made, so it is unknown until it has settled, and every folder's stored text holds.
        std::fs::write(root.join(GLOBAL_FILE), "").unwrap();
        assert_eq!(open_global(Some(&root), "en").text(), GlobalText::Unknown);
        // A directory in its place: making it fails, the handle still points there and knows
        // nothing, which leaves every folder's stored rules as they were.
        std::fs::remove_file(root.join(GLOBAL_FILE)).unwrap();
        std::fs::create_dir(root.join(GLOBAL_FILE)).unwrap();
        let list = open_global(Some(&root), "en");
        assert_eq!(list.text(), GlobalText::Unknown);
        // No configuration folder: no list at all (known to be empty).
        assert_eq!(open_global(None, "en").text(), GlobalText::Known(None));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_a_regular_file_at_the_root_is_opened() {
        // A directory of that name is refused, and nothing is made in its place.
        let root = dir("ignore-list-dir");
        std::fs::create_dir(root.join(IGNORE_FILE)).unwrap();
        assert!(prepare(&root).is_err());
        assert!(root.join(IGNORE_FILE).is_dir());
        // A folder that is gone is refused.
        assert!(prepare(&root.join("gone")).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A link at the root that points at another file is never opened (creating one needs
    /// rights Windows may not grant the test; then there is nothing to check).
    #[test]
    fn a_link_in_place_of_the_file_is_refused() {
        let root = dir("ignore-list-link");
        let elsewhere = root.join("elsewhere.txt");
        std::fs::write(&elsewhere, "x\n").unwrap();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&elsewhere, root.join(IGNORE_FILE)).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&elsewhere, root.join(IGNORE_FILE)).is_ok();
        if linked {
            assert!(prepare(&root).is_err());
            assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "x\n");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A file swapped after the first check is refused right before the editor starts.
    #[test]
    fn the_check_runs_again_before_the_editor_starts() {
        let root = dir("ignore-list-recheck");
        let path = prepare(&root).unwrap();
        assert!(recheck(&path).is_ok());
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(recheck(&path).is_err());
        std::fs::remove_dir(&path).unwrap();
        assert!(recheck(&path).is_err(), "gone");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn an_executable_file_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let root = dir("ignore-list-exec");
        let path = root.join(IGNORE_FILE);
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let checked = prepare(&root).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(prepare(&root).is_err());
        assert!(recheck(&checked).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
