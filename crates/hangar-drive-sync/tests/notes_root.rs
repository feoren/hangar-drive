//! The root exception for Hangar Note's notes folder (ADR 0003, section 5): the pure rule of
//! `check_key_with` on lists, as `check_key` is tested, and the handle chain on real folders
//! below `tests/.tmp/` through the debug-only base override.

// The override exists only in builds with debug assertions (I6).
#![cfg(debug_assertions)]

use std::path::{Path, PathBuf};

use hangar_drive_sync::roots::notes::{
    check_notes_root_in, exception_key, Exception, NotesRefusal, NotesRoot, APP_DIR, NOTES_DIR,
};
use hangar_drive_sync::roots::{check_key, check_key_with, key, RootError};
use hangar_drive_sync::scratch::ScratchDir;

fn k(s: &str) -> String {
    key(Path::new(s))
}

/// The lists of `check_key` for a user `x` with the notes folder below the local application
/// data, which the system rule forbids with everything below it; a second user's local data as
/// well, so its notes folder is a system folder too.
struct Lists {
    local: String,
    other_local: String,
    home: String,
}

#[cfg(windows)]
fn lists() -> Lists {
    Lists {
        local: k(r"C:\Users\X\AppData\Local"),
        other_local: k(r"C:\Users\Y\AppData\Local"),
        home: k(r"C:\Users\X"),
    }
}

#[cfg(not(windows))]
fn lists() -> Lists {
    Lists {
        local: k("/Users/x/Library/Application Support"),
        other_local: k("/Users/y/Library/Application Support"),
        home: k("/Users/x"),
    }
}

fn join(base: &str, names: &[&str]) -> String {
    let sep = std::path::MAIN_SEPARATOR;
    let mut out = base.to_owned();
    for name in names {
        out.push(sep);
        out.push_str(name);
    }
    key(Path::new(&out))
}

#[test]
fn the_exception_key_is_the_base_with_both_names() {
    let l = lists();
    assert_eq!(
        exception_key(&l.local),
        join(&l.local, &[APP_DIR, NOTES_DIR])
    );
    #[cfg(windows)]
    assert_eq!(
        exception_key(&k(r"\\?\C:\Users\X\AppData\Local")),
        r"c:\users\x\appdata\local\com.feoren.hangar\notes"
    );
    #[cfg(not(windows))]
    assert_eq!(
        exception_key(&k("/home/x/.local/share/")),
        "/home/x/.local/share/com.feoren.hangar/notes"
    );
}

#[test]
fn the_exception_skips_only_the_system_rule_and_only_for_the_folder_itself() {
    let l = lists();
    let system = vec![(l.local.clone(), true), (l.home.clone(), false)];
    let notes = exception_key(&l.local);
    let with = |c: &str| check_key_with(c, &[], None, &system, &[], Some(&notes));
    let without = |c: &str| check_key(c, &[], None, &system, &[]);

    // Without the exception the notes folder is a system folder, as today.
    assert_eq!(without(&notes), Err(RootError::System));
    assert_eq!(
        check_key_with(&notes, &[], None, &system, &[], None),
        Err(RootError::System)
    );
    // With it, exactly that folder passes.
    assert_eq!(with(&notes), Ok(()));
    // Another spelling of it is the same key.
    #[cfg(windows)]
    assert_eq!(
        with(&k(r"\\?\C:\USERS\X\APPDATA\LOCAL\COM.FEOREN.HANGAR\NOTES\")),
        Ok(())
    );
    // Below it, above it, Hangar's own data folder and the base stay system folders.
    assert_eq!(with(&join(&notes, &["general"])), Err(RootError::System));
    assert_eq!(with(&join(&l.local, &[APP_DIR])), Err(RootError::System));
    assert_eq!(with(&l.local), Err(RootError::System));
    assert_eq!(with(&join(&l.local, &["notes"])), Err(RootError::System));
    assert_eq!(
        with(&join(&l.local, &[APP_DIR, "notes2"])),
        Err(RootError::System)
    );
    assert_eq!(with(&l.home), Err(RootError::System));
    // Another user's notes folder is not this exception.
    let mut both = system.clone();
    both.push((l.other_local.clone(), true));
    assert_eq!(
        check_key_with(
            &exception_key(&l.other_local),
            &[],
            None,
            &both,
            &[],
            Some(&notes)
        ),
        Err(RootError::System)
    );
}

#[test]
fn every_other_rule_still_applies_to_the_notes_folder() {
    let l = lists();
    let system = vec![(l.local.clone(), true)];
    let notes = exception_key(&l.local);
    // An existing root above it or below it.
    for existing in [join(&l.local, &[APP_DIR]), join(&notes, &["general"])] {
        assert_eq!(
            check_key_with(&notes, &[existing], None, &system, &[], Some(&notes)),
            Err(RootError::Overlaps)
        );
    }
    // The app's index inside it.
    assert_eq!(
        check_key_with(
            &notes,
            &[],
            Some(&join(&notes, &["index"])),
            &system,
            &[],
            Some(&notes)
        ),
        Err(RootError::HoldsIndex)
    );
    // Another cloud's folder around it.
    assert_eq!(
        check_key_with(
            &notes,
            &[],
            None,
            &system,
            &[("OneDrive", l.local.clone())],
            Some(&notes)
        ),
        Err(RootError::OtherCloud("OneDrive"))
    );
    // A drive root never passes, whatever the exception says.
    let drive = k(if cfg!(windows) { r"C:\" } else { "/" });
    assert_eq!(
        check_key_with(&drive, &[], None, &[], &[], Some(&drive)),
        Err(RootError::DriveRoot)
    );
}

/// The canonical form of a scratch directory, as the check reports its paths.
fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap()
}

/// A base folder for the notes below the scratch directory, owned by this user and writable by
/// nobody else; the scratch directory itself may inherit wider rights (a data drive on Windows
/// grants Authenticated Users modify).
fn private_base(dir: &ScratchDir) -> PathBuf {
    let base = dir.join("base");
    std::fs::create_dir_all(&base).unwrap();
    make_private(&base);
    base
}

#[cfg(windows)]
fn make_private(path: &Path) {
    let user = format!(
        "{}\\{}",
        std::env::var("USERDOMAIN").unwrap(),
        std::env::var("USERNAME").unwrap()
    );
    icacls(
        path,
        &[
            "/inheritance:r",
            "/grant:r",
            &format!("{user}:(OI)(CI)F"),
            "/grant:r",
            "*S-1-5-18:(OI)(CI)F",
        ],
    );
}

#[cfg(windows)]
fn icacls(path: &Path, args: &[&str]) {
    let status = std::process::Command::new("icacls")
        .arg(path)
        .args(args)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "icacls {args:?}");
}

#[cfg(unix)]
fn make_private(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// The check with the scratch directory as the home on Unix (ignored on Windows).
fn check(dir: &ScratchDir, base: &Path) -> NotesRoot {
    check_notes_root_in(base, Some(dir), &[], Exception::Allowed)
}

fn refusal(root: NotesRoot) -> NotesRefusal {
    match root {
        NotesRoot::Refused(reason) | NotesRoot::RefusedAt { reason, .. } => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn a_private_notes_folder_is_accepted_with_its_canonical_key() {
    let dir = ScratchDir::new("notes-root-ok");
    let base = private_base(&dir);
    let notes = base.join(APP_DIR).join(NOTES_DIR);
    std::fs::create_dir_all(&notes).unwrap();
    let NotesRoot::Ok(folder) = check(&dir, &base) else {
        panic!("expected the notes folder");
    };
    assert_eq!(folder.key(), exception_key(&key(&canonical(&base))));
    assert_eq!(folder.key(), key(&canonical(&notes)));
    assert_eq!(key(folder.path()), key(&canonical(&notes)));
    // Without the exception, the rules decide as for any root (the scratch place is no system
    // folder, so it passes there as well).
    assert!(matches!(
        check_notes_root_in(&base, Some(&dir), &[], Exception::NotAllowed),
        NotesRoot::Ok(_)
    ));
    // Every other rule still applies: an existing root around it.
    assert_eq!(
        refusal(check_notes_root_in(
            &base,
            Some(&dir),
            std::slice::from_ref(&base),
            Exception::Allowed
        )),
        NotesRefusal::Rule(RootError::Overlaps)
    );
}

#[test]
fn a_missing_level_is_missing_and_nothing_is_created() {
    let dir = ScratchDir::new("notes-root-missing");
    let base = private_base(&dir);
    assert!(matches!(check(&dir, &base), NotesRoot::Missing));
    assert!(!base.join(APP_DIR).exists(), "nothing created");
    std::fs::create_dir(base.join(APP_DIR)).unwrap();
    assert!(matches!(check(&dir, &base), NotesRoot::Missing));
    assert!(
        !base.join(APP_DIR).join(NOTES_DIR).exists(),
        "nothing created"
    );
    assert!(matches!(
        check(&dir, &dir.join("no-base")),
        NotesRoot::Missing
    ));
}

#[test]
fn a_file_in_place_of_a_level_is_refused() {
    let dir = ScratchDir::new("notes-root-file");
    let base = private_base(&dir);
    std::fs::create_dir(base.join(APP_DIR)).unwrap();
    std::fs::write(base.join(APP_DIR).join(NOTES_DIR), b"x").unwrap();
    assert_eq!(refusal(check(&dir, &base)), NotesRefusal::NotADirectory);
}

#[cfg(windows)]
fn junction(link: &Path, target: &Path) {
    let status = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J");
}

#[cfg(windows)]
#[test]
fn a_junction_at_any_level_is_refused() {
    let dir = ScratchDir::new("notes-root-junction");
    let base = private_base(&dir);
    let elsewhere = base.join("elsewhere");
    std::fs::create_dir_all(elsewhere.join(NOTES_DIR)).unwrap();
    // `notes` is a junction.
    std::fs::create_dir(base.join(APP_DIR)).unwrap();
    junction(
        &base.join(APP_DIR).join(NOTES_DIR),
        &elsewhere.join(NOTES_DIR),
    );
    assert_eq!(refusal(check(&dir, &base)), NotesRefusal::Link);
    // `com.feoren.hangar` is a junction.
    let base2 = dir.join("base2");
    std::fs::create_dir(&base2).unwrap();
    make_private(&base2);
    junction(&base2.join(APP_DIR), &elsewhere);
    assert_eq!(refusal(check(&dir, &base2)), NotesRefusal::Link);
    // The base itself is a junction.
    let base3 = dir.join("base3");
    junction(&base3, &base);
    assert_eq!(refusal(check(&dir, &base3)), NotesRefusal::Link);
}

#[cfg(windows)]
#[test]
fn a_directory_symbolic_link_is_refused() {
    let dir = ScratchDir::new("notes-root-symlink");
    let base = private_base(&dir);
    std::fs::create_dir_all(base.join("elsewhere")).unwrap();
    std::fs::create_dir(base.join(APP_DIR)).unwrap();
    let link = base.join(APP_DIR).join(NOTES_DIR);
    if let Err(e) = std::os::windows::fs::symlink_dir(base.join("elsewhere"), &link) {
        // ERROR_PRIVILEGE_NOT_HELD: symbolic links need developer mode or an administrator;
        // the junction test covers the same refusal of a name surrogate reparse point.
        assert_eq!(e.raw_os_error(), Some(1314), "{e}");
        eprintln!("skipped: symbolic links need developer mode or an administrator");
        return;
    }
    assert_eq!(refusal(check(&dir, &base)), NotesRefusal::Link);
}

#[cfg(windows)]
#[test]
fn a_folder_others_may_write_is_refused() {
    let dir = ScratchDir::new("notes-root-open");
    // The scratch place inherits the drive's rights; on a system drive's profile that is the
    // user alone, on a data drive Authenticated Users may modify. Either way an explicit entry
    // for Everyone with write access is refused.
    let base = private_base(&dir);
    let notes = base.join(APP_DIR).join(NOTES_DIR);
    std::fs::create_dir_all(&notes).unwrap();
    assert!(matches!(check(&dir, &base), NotesRoot::Ok(_)));
    icacls(&notes, &["/grant", "*S-1-1-0:(OI)(CI)M"]);
    assert_eq!(refusal(check(&dir, &base)), NotesRefusal::OpenToOthers);
    // Builtin Users with write access on Hangar's folder alone (no inheritance flags, so the
    // check of that level refuses it, not the one of `notes`).
    let base2 = dir.join("base2");
    std::fs::create_dir_all(base2.join(APP_DIR).join(NOTES_DIR)).unwrap();
    make_private(&base2);
    assert!(matches!(check(&dir, &base2), NotesRoot::Ok(_)));
    icacls(&base2.join(APP_DIR), &["/grant", "*S-1-5-32-545:(W)"]);
    assert_eq!(refusal(check(&dir, &base2)), NotesRefusal::OpenToOthers);
    // Authenticated Users with full control on the base.
    let base3 = dir.join("base3");
    std::fs::create_dir_all(base3.join(APP_DIR).join(NOTES_DIR)).unwrap();
    make_private(&base3);
    icacls(&base3, &["/grant", "*S-1-5-11:F"]);
    assert_eq!(refusal(check(&dir, &base3)), NotesRefusal::OpenToOthers);
}

#[cfg(unix)]
#[test]
fn a_link_at_any_level_is_refused() {
    let dir = ScratchDir::new("notes-root-link");
    let base = private_base(&dir);
    let elsewhere = base.join("elsewhere");
    std::fs::create_dir_all(elsewhere.join(NOTES_DIR)).unwrap();
    std::fs::create_dir(base.join(APP_DIR)).unwrap();
    std::os::unix::fs::symlink(
        elsewhere.join(NOTES_DIR),
        base.join(APP_DIR).join(NOTES_DIR),
    )
    .unwrap();
    assert_eq!(refusal(check(&dir, &base)), NotesRefusal::Link);
    let base2 = dir.join("base2");
    std::fs::create_dir(&base2).unwrap();
    make_private(&base2);
    std::os::unix::fs::symlink(&elsewhere, base2.join(APP_DIR)).unwrap();
    assert_eq!(refusal(check(&dir, &base2)), NotesRefusal::Link);
    let base3 = dir.join("base3");
    std::os::unix::fs::symlink(&base, &base3).unwrap();
    assert_eq!(refusal(check(&dir, &base3)), NotesRefusal::Link);
}

#[cfg(unix)]
#[test]
fn a_folder_others_may_write_is_refused() {
    let dir = ScratchDir::new("notes-root-open");
    let base = private_base(&dir);
    let app = base.join(APP_DIR);
    let notes = app.join(NOTES_DIR);
    std::fs::create_dir_all(&notes).unwrap();
    set_mode(&app, 0o755);
    set_mode(&notes, 0o700);
    assert!(matches!(check(&dir, &base), NotesRoot::Ok(_)));
    set_mode(&notes, 0o777);
    assert_eq!(refusal(check(&dir, &base)), NotesRefusal::OpenToOthers);
    set_mode(&notes, 0o700);
    set_mode(&app, 0o775);
    assert_eq!(refusal(check(&dir, &base)), NotesRefusal::OpenToOthers);
    set_mode(&app, 0o700);
    set_mode(&base, 0o707);
    assert_eq!(refusal(check(&dir, &base)), NotesRefusal::OpenToOthers);
    set_mode(&base, 0o700);
    assert!(matches!(check(&dir, &base), NotesRoot::Ok(_)));
}

#[cfg(unix)]
#[test]
fn a_base_outside_the_home_is_refused() {
    let dir = ScratchDir::new("notes-root-home");
    let base = private_base(&dir);
    std::fs::create_dir_all(base.join(APP_DIR).join(NOTES_DIR)).unwrap();
    let home = dir.join("home");
    std::fs::create_dir(&home).unwrap();
    assert_eq!(
        refusal(check_notes_root_in(
            &base,
            Some(&home),
            &[],
            Exception::Allowed
        )),
        NotesRefusal::OutsideHome
    );
    // A home that only shares the beginning of the name is no parent either.
    let near = dir.join("bas");
    std::fs::create_dir(&near).unwrap();
    assert_eq!(
        refusal(check_notes_root_in(
            &base,
            Some(&near),
            &[],
            Exception::Allowed
        )),
        NotesRefusal::OutsideHome
    );
}

/// A link at `link` to `target`, a junction on Windows (no privilege needed).
fn make_link(link: &Path, target: &Path) {
    #[cfg(windows)]
    junction(link, target);
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn a_refusal_of_a_level_names_that_level() {
    let dir = ScratchDir::new("notes-root-level");
    let base = private_base(&dir);
    let elsewhere = base.join("elsewhere");
    std::fs::create_dir_all(elsewhere.join(NOTES_DIR)).unwrap();
    std::fs::create_dir(base.join(APP_DIR)).unwrap();
    let notes = base.join(APP_DIR).join(NOTES_DIR);
    make_link(&notes, &elsewhere.join(NOTES_DIR));
    let root = check(&dir, &base);
    let (reason, level) = root.refusal().expect("a refusal");
    assert_eq!(*reason, NotesRefusal::Link);
    assert_eq!(level, Some(notes.as_path()));
    // A refusal that no level caused names none.
    let plain = dir.join("plain");
    std::fs::create_dir(&plain).unwrap();
    make_private(&plain);
    std::fs::create_dir(plain.join(APP_DIR)).unwrap();
    std::fs::write(plain.join(APP_DIR).join(NOTES_DIR), b"x").unwrap();
    assert_eq!(check(&dir, &plain).refusal().unwrap().1, None);
}

/// N-2 of the security review: the DACL of a level is an allow list for write rights. Besides
/// the broad groups, a group such as `INTERACTIVE` or another account's SID with a write right
/// makes the level open to others; `Administrators` and `SYSTEM` may hold one.
#[cfg(windows)]
#[test]
fn only_the_named_principals_may_write_a_level_on_windows() {
    let dir = ScratchDir::new("notes-root-allow-list");
    let base = private_base(&dir);
    let app = base.join(APP_DIR);
    std::fs::create_dir_all(app.join(NOTES_DIR)).unwrap();
    assert!(matches!(check(&dir, &base), NotesRoot::Ok(_)));

    // Administrators may hold full control (the usual profile folder has it).
    icacls(&app, &["/grant", "*S-1-5-32-544:(OI)(CI)F"]);
    assert!(matches!(check(&dir, &base), NotesRoot::Ok(_)));
    // Read access for INTERACTIVE stays fine.
    icacls(&app, &["/grant", "*S-1-5-4:(OI)(CI)R"]);
    assert!(matches!(check(&dir, &base), NotesRoot::Ok(_)));

    // INTERACTIVE with modify, and another principal (the built-in Guests group, whose
    // SID is well known) with write access: both open the level to others.
    for who in ["*S-1-5-4", "*S-1-5-32-546"] {
        icacls(&app, &["/grant:r", &format!("{who}:(OI)(CI)M")]);
        let root = check(&dir, &base);
        let (reason, level) = root.refusal().unwrap_or_else(|| panic!("{who}: {root:?}"));
        assert_eq!(*reason, NotesRefusal::OpenToOthers, "{who}");
        assert_eq!(level, Some(app.as_path()), "{who}");
        icacls(&app, &["/remove:g", who]);
        assert!(matches!(check(&dir, &base), NotesRoot::Ok(_)), "{who}");
    }
}

/// A path names the checked directory only while it is that directory: another folder, a link
/// to it and a swapped level do not.
#[test]
fn the_checked_folder_knows_whether_a_path_still_names_it() {
    let dir = ScratchDir::new("notes-root-identity");
    let base = private_base(&dir);
    let notes = base.join(APP_DIR).join(NOTES_DIR);
    std::fs::create_dir_all(&notes).unwrap();
    let elsewhere = base.join("elsewhere");
    std::fs::create_dir_all(elsewhere.join(NOTES_DIR)).unwrap();
    let NotesRoot::Ok(folder) = check(&dir, &base) else {
        panic!("expected the notes folder");
    };
    assert!(folder.is_at(folder.path()));
    assert!(!folder.is_at(&elsewhere.join(NOTES_DIR)), "another folder");
    assert!(!folder.is_at(&dir.join("no-such-folder")), "none at all");
    // A link in the last place has an identity of its own, never the folder's.
    let link = base.join("link-to-notes");
    make_link(&link, &notes);
    assert!(!folder.is_at(&link));
}
