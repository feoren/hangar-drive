//! Where new folders go (ux-concept 11, the place for new folders): the first folder of a new
//! account and the account folders this device takes in later are proposed here. Without a
//! choice it is `Hangar Drive` in the home folder ([`crate::platform::default_folder`]); the
//! person may choose another place in the settings, through the native folder dialog only, never
//! as text from the window. Folders that already sync stay where they are: the place decides only
//! where new ones are proposed, nothing is moved.
//!
//! A chosen place passes the checks of a picked folder ([`roots::check_root`]: it resolves to a
//! directory, no drive root, no system folder or application data, not the home folder itself, no
//! other sync client's folder, no Windows shell junction on the way), lies neither inside a synced
//! folder nor inside a folder's reserved `.hangar-drive`, and takes a new folder (write access).
//! Holding synced folders is fine: that is what the place is for. The settings file is not
//! trusted at use either: the kept place passes the same checks, the write probe aside, every
//! time it is used, so a hand-edited file or a folder that syncs since never makes it a root. A
//! chosen place that is gone (a drive that is not attached) or refused now stays chosen; until
//! it is usable again, the proposals use the default, and the settings say so.
//!
//! The default place is itself the first folder of a new account, as it always was. A chosen
//! place is a container: the first folder is a new folder in it, so a place that holds files
//! already is never uploaded as a whole.
//!
//! A proposal ([`Proposal`]) is only a name until the person takes it, and on a computer with
//! several accounts another account with write access to the place could put a folder, a
//! symbolic link or a junction there first, which would lead the new folder into a folder of
//! its own (security review 2026-12-03). So [`create`] makes the folder itself, with one
//! `create_dir` that fails on anything already there, and refuses what is a link or reparse
//! point afterwards. A new folder whose name was taken meanwhile gets the next free number
//! instead, as a fresh proposal would. Only the default place may exist already (after "Reset
//! this device" it still holds the files): it lies in the home folder, where no other account
//! may create anything, and it is taken as it is, if it is a plain folder.

use std::path::{Path, PathBuf};

use hangar_drive_sync::api::FolderRefusalView;
use hangar_drive_sync::roots::{self, RootError};
use serde::Serialize;

/// Where new folders go now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderLocation {
    /// Nothing chosen: the default place.
    Standard(PathBuf),
    /// The chosen place, which is there and passes the checks.
    Chosen(PathBuf),
    /// The chosen place is not there now; new folders go to `standard` until it is back.
    Unreachable { chosen: PathBuf, standard: PathBuf },
    /// The chosen place is there but the checks refuse it now (it lies in a folder that syncs
    /// since, or the settings file was changed by hand); new folders go to `standard`.
    Refused { chosen: PathBuf, standard: PathBuf },
}

impl FolderLocation {
    /// The place of the settings' `chosen` (none: the default `standard`), as it is now, checked
    /// against the synced folders `synced` (name and path). Reads the disk: call it off the
    /// async workers.
    pub fn resolve(chosen: Option<&Path>, standard: PathBuf, synced: &[(String, PathBuf)]) -> Self {
        let Some(chosen) = chosen else {
            return Self::Standard(standard);
        };
        let chosen = chosen.to_path_buf();
        if !chosen.is_dir() {
            return Self::Unreachable { chosen, standard };
        }
        match check_place(&chosen, synced) {
            Ok(_) => Self::Chosen(chosen),
            Err(_) => Self::Refused { chosen, standard },
        }
    }

    /// The place new folders are proposed at.
    pub fn base(&self) -> &Path {
        match self {
            Self::Standard(path) | Self::Chosen(path) => path,
            Self::Unreachable { standard, .. } | Self::Refused { standard, .. } => standard,
        }
    }

    /// The place of the first folder of a new account (module docs): the default place itself,
    /// or a new folder `Hangar Drive` in a chosen place, numbered past the names in use. Reads
    /// the disk: call it off the async workers. `None` only when every numbered name is taken.
    pub fn first_folder(&self) -> Option<Proposal> {
        match self {
            Self::Chosen(place) => {
                let name = crate::platform::APP_FOLDER;
                crate::commands::proposed_place(place, name, occupied).map(|path| Proposal::New {
                    base: place.clone(),
                    name: name.to_owned(),
                    path,
                })
            }
            other => Some(Proposal::Default(other.base().to_path_buf())),
        }
    }
}

/// A place the app proposes for a folder that does not sync yet (module docs), as opposed to a
/// folder the person picked in the folder dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Proposal {
    /// The default place itself, the first folder of a new account without a usable chosen
    /// place. It may exist already and is then taken as it is, if it is a plain folder.
    Default(PathBuf),
    /// A new folder in `base`, named after `name` ([`crate::commands::proposed_place`]); `path`
    /// is the free name when it was proposed.
    New {
        base: PathBuf,
        name: String,
        path: PathBuf,
    },
}

impl Proposal {
    /// The place as proposed and shown.
    pub fn path(&self) -> &Path {
        match self {
            Self::Default(path) | Self::New { path, .. } => path,
        }
    }
}

/// Whether anything at all stands at `path`, a link whose target is gone included
/// ([`Path::exists`] follows links and misses that one).
pub fn occupied(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// A proposed folder [`create`] made ready to sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Created {
    /// The folder to sync: the proposed place, or the next free name if that was taken.
    pub path: PathBuf,
    /// `create` made the folder just now (it is empty); `false` for a default place that was
    /// there already.
    pub fresh: bool,
}

/// Takes a folder [`create`] made just now away again unless [`FreshFolder::keep`] is called:
/// a setup or join that fails or ends on a "no" at any later step (counting, asking, a token
/// used up meanwhile, the engine) leaves no empty folder behind, and the next try finds the
/// proposed name free again (security review 2026-12-03, L3). It works in `Drop`, so every early
/// return is covered, a cancelled command too. `remove_dir` takes only an empty folder, so
/// anything put in it meanwhile stays; a place that was there already is never touched.
#[must_use = "dropping it removes the fresh folder"]
#[derive(Debug)]
pub struct FreshFolder(Option<PathBuf>);

impl FreshFolder {
    pub fn of(created: &Created) -> Self {
        Self(created.fresh.then(|| created.path.clone()))
    }

    /// The folder syncs now: it stays.
    pub fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for FreshFolder {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            // One call on an empty folder; `Drop` cannot wait for a blocking task.
            let _ = std::fs::remove_dir(path);
        }
    }
}

/// Why a proposed folder was not created.
#[derive(Debug, thiserror::Error)]
pub enum NotCreated {
    /// The engine refuses the place as a sync root.
    #[error("the place is refused: {0:?}")]
    Refused(FolderRefusalView),
    /// A symbolic link, a junction or another reparse point, or something other than a folder,
    /// stands at the place.
    #[error("the place is not a plain folder")]
    NotAFolder,
    /// Every numbered name is taken.
    #[error("no free name for the folder")]
    NoFreeName,
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Creates the folder of `proposal` (module docs): checks every place with `refusal` (the
/// engine's root check, [`hangar_drive_sync::engine::EngineCore::check_folder`]) before
/// anything is created there, creates the folder above it as before if it is missing, then the
/// folder itself with `create_dir`, and refuses it unless it is a plain folder. A new folder
/// whose name was taken meanwhile moves on to the next free number; a default place that exists
/// already is taken if it is a plain folder. Reads and writes the disk: call it off the async
/// workers.
pub fn create(
    proposal: &Proposal,
    mut refusal: impl FnMut(&Path) -> Option<FolderRefusalView>,
) -> Result<Created, NotCreated> {
    match proposal {
        Proposal::Default(path) => {
            let fresh = make_dir(path, &mut refusal)?;
            plain_folder(path)?;
            Ok(Created {
                path: path.clone(),
                fresh,
            })
        }
        Proposal::New { base, name, path } => {
            let mut candidate = path.clone();
            for _ in 0..crate::commands::PROPOSAL_TRIES {
                if make_dir(&candidate, &mut refusal)? {
                    plain_folder(&candidate)?;
                    return Ok(Created {
                        path: candidate,
                        fresh: true,
                    });
                }
                candidate = crate::commands::proposed_place(base, name, occupied)
                    .ok_or(NotCreated::NoFreeName)?;
            }
            Err(NotCreated::NoFreeName)
        }
    }
}

/// Checks `path` as a sync root and creates it: `true` when this call made it, `false` when
/// something stood there already.
fn make_dir(
    path: &Path,
    refusal: &mut impl FnMut(&Path) -> Option<FolderRefusalView>,
) -> Result<bool, NotCreated> {
    if let Some(view) = refusal(path) {
        return Err(NotCreated::Refused(view));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::create_dir(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Refuses `path` unless it is a plain folder: no symbolic link, no junction or other reparse
/// point, which the engine would follow to wherever it leads.
fn plain_folder(path: &Path) -> Result<(), NotCreated> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || reparse_point(&meta) || !meta.is_dir() {
        return Err(NotCreated::NotAFolder);
    }
    Ok(())
}

#[cfg(windows)]
fn reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    meta.file_attributes() & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
        != 0
}

#[cfg(not(windows))]
fn reparse_point(_meta: &std::fs::Metadata) -> bool {
    false
}

/// Why a place cannot take new folders; the window words it like a refused picked folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Refusal {
    /// A whole drive.
    Root,
    /// A system folder, application data, the home folder itself, the app's own data or another
    /// sync client's folder.
    System,
    /// Inside a synced folder.
    Nested,
    /// The place cannot be resolved, or nothing can be created in it.
    NoAccess,
}

/// A refused place and, for [`Refusal::Nested`], the name of the synced folder it lies in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub reason: Refusal,
    pub folder: Option<String>,
}

impl From<Refusal> for Refused {
    fn from(reason: Refusal) -> Self {
        Self {
            reason,
            folder: None,
        }
    }
}

/// Checks a place from the folder dialog as the place for new folders (module docs) and answers
/// the form to keep: the resolved path, shown like the dialog shows it (no Windows verbatim
/// prefix); the dialog's own path when the resolved one has no such form (a network path).
/// `synced` holds the name and path of every synced folder. Reads and briefly writes the disk:
/// call it off the async workers.
pub fn check(place: &Path, synced: &[(String, PathBuf)]) -> Result<PathBuf, Refused> {
    let resolved = check_place(place, synced)?;
    if !takes_new_folders(&resolved) {
        return Err(Refusal::NoAccess.into());
    }
    Ok(crate::handover::local_form(&resolved).unwrap_or_else(|| place.to_path_buf()))
}

/// [`check`] without the write probe, for the kept place at every use: answers its resolved form.
/// Reads the disk: call it off the async workers.
pub fn check_place(place: &Path, synced: &[(String, PathBuf)]) -> Result<PathBuf, Refused> {
    // The settings file keeps the place as text; a path that is not valid Unicode could not be
    // kept exactly.
    if place.to_str().is_none() {
        return Err(Refusal::NoAccess.into());
    }
    // No existing roots here: holding synced folders is allowed, lying in one is checked below.
    let resolved = roots::check_root(place, &[]).map_err(|error| match error {
        RootError::Unresolved(_) => Refusal::NoAccess,
        RootError::DriveRoot => Refusal::Root,
        RootError::Overlaps => Refusal::Nested,
        RootError::HoldsIndex
        | RootError::System
        | RootError::OtherCloud(_)
        | RootError::ShellJunction => Refusal::System,
    })?;
    if in_reserved_dir(&resolved) {
        return Err(Refusal::System.into());
    }
    let wanted = roots::key(&resolved);
    for (name, root) in synced {
        let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        if roots::within(&wanted, &roots::key(&root)) {
            return Err(Refused {
                reason: Refusal::Nested,
                folder: Some(name.clone()),
            });
        }
    }
    Ok(resolved)
}

/// Whether a name on the way is a folder's reserved `.hangar-drive`, also one of a folder that
/// no longer syncs. The sync's own rule decides ([`is_reserved_dir`], with the case variants a
/// case-insensitive disk folds onto the name), on every platform: refusing a `.Hangar-Drive` on
/// a case-sensitive disk costs nothing.
///
/// [`is_reserved_dir`]: hangar_drive_protocol::name::is_reserved_dir
fn in_reserved_dir(path: &Path) -> bool {
    path.components().any(|component| match component {
        std::path::Component::Normal(name) => {
            hangar_drive_protocol::name::is_reserved_dir(&name.to_string_lossy())
        }
        _ => false,
    })
}

/// Whether a folder can be created in `dir`: an empty folder with a random name is created and
/// removed again, the very operation a new folder needs (a read-only attribute or an ACL says
/// less than trying).
fn takes_new_folders(dir: &Path) -> bool {
    use hangar_drive_crypto::Entropy as _;
    let mut bytes = [0u8; 8];
    if hangar_drive_crypto::OsEntropy.fill(&mut bytes).is_err() {
        return false;
    }
    let name: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let probe = dir.join(format!(".hangar-drive-check-{name}"));
    match std::fs::create_dir(&probe) {
        Ok(()) => {
            // A probe that stays behind is an empty folder; the answer is still right.
            let _ = std::fs::remove_dir(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Links to folders for the tests, made the way another local account could make them.
#[cfg(test)]
pub mod test_links {
    use std::path::Path;

    /// Puts a link at `link` that leads to the folder `target`: a symbolic link on Unix, a
    /// junction on Windows, which any account may create without a privilege.
    pub fn link_to(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        {
            // `mklink` is a built-in of cmd; the paths go as separate arguments.
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .unwrap();
            assert!(made.status.success(), "{made:?}");
        }
    }

    /// Removes the link itself, never what it leads to.
    pub fn unlink(link: &Path) {
        // A junction is removed as a directory, a symbolic link on Unix as a file.
        if std::fs::remove_dir(link).is_err() {
            std::fs::remove_file(link).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_links::{link_to, unlink};
    use super::*;
    use hangar_drive_sync::api::FolderRefusal;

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
    fn without_a_choice_new_folders_go_to_the_default() {
        let standard = PathBuf::from("standard");
        let location = FolderLocation::resolve(None, standard.clone(), &[]);
        assert_eq!(location, FolderLocation::Standard(standard.clone()));
        assert_eq!(location.base(), standard);
        // The default place is the first folder itself, as it always was.
        assert_eq!(location.first_folder(), Some(Proposal::Default(standard)));
    }

    // Security review 0.2.3: a chosen place is a container. The first folder of a new account
    // is a new folder in it, never the place with what it holds already.
    #[test]
    fn the_first_folder_is_a_new_folder_in_a_chosen_place() {
        let base = dir("location-first");
        let chosen = base.join("Data");
        std::fs::create_dir_all(chosen.join("Hangar Drive")).unwrap();
        std::fs::write(chosen.join("notes.txt"), b"marker").unwrap();
        let standard = base.join("Hangar Drive");
        let location = FolderLocation::resolve(Some(&chosen), standard.clone(), &[]);
        assert_eq!(location, FolderLocation::Chosen(chosen.clone()));
        let first = location.first_folder().unwrap();
        assert_eq!(
            first,
            Proposal::New {
                base: chosen.clone(),
                name: "Hangar Drive".into(),
                path: chosen.join("Hangar Drive (2)")
            }
        );
        assert!(!first.path().exists());
        // A place that is gone gives the default back, like no choice.
        std::fs::remove_dir_all(&chosen).unwrap();
        let location = FolderLocation::resolve(Some(&chosen), standard.clone(), &[]);
        assert_eq!(location.first_folder(), Some(Proposal::Default(standard)));
        let _ = std::fs::remove_dir_all(&base);
    }

    // The kept place passes the checks at every use: a whole drive, a folder's `.hangar-drive`
    // or a place in a folder that syncs since is not used (security review 0.2.3).
    #[test]
    fn a_kept_place_the_checks_refuse_is_not_used() {
        let base = dir("location-kept");
        let synced = base.join("Docs");
        let inside = synced.join("Projects");
        let reserved = base.join("Old").join(".hangar-drive");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&reserved).unwrap();
        let drive = base.ancestors().last().unwrap().to_path_buf();
        let standard = base.join("Hangar Drive");
        let folders = [("Docs".to_owned(), synced.clone())];
        for place in [&drive, &reserved, &inside] {
            let location = FolderLocation::resolve(Some(place), standard.clone(), &folders);
            assert_eq!(
                location,
                FolderLocation::Refused {
                    chosen: place.clone(),
                    standard: standard.clone()
                },
                "{}",
                place.display()
            );
            assert_eq!(location.base(), standard);
            assert_eq!(
                location.first_folder(),
                Some(Proposal::Default(standard.clone()))
            );
        }
        // The same place is fine while its folder does not sync.
        assert_eq!(
            FolderLocation::resolve(Some(&inside), standard, &[]),
            FolderLocation::Chosen(inside)
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_chosen_place_is_used_while_it_is_there_and_kept_while_it_is_not() {
        let base = dir("location-resolve");
        let chosen = base.join("Sync");
        std::fs::create_dir_all(&chosen).unwrap();
        let standard = base.join("Hangar Drive");
        let location = FolderLocation::resolve(Some(&chosen), standard.clone(), &[]);
        assert_eq!(location, FolderLocation::Chosen(chosen.clone()));
        assert_eq!(location.base(), chosen);
        // The drive is gone: the default takes over, the choice is still known.
        std::fs::remove_dir_all(&chosen).unwrap();
        let location = FolderLocation::resolve(Some(&chosen), standard.clone(), &[]);
        assert_eq!(
            location,
            FolderLocation::Unreachable {
                chosen: chosen.clone(),
                standard: standard.clone()
            }
        );
        assert_eq!(location.base(), standard);
        // A file where the folder was is no place either.
        std::fs::write(&chosen, b"marker").unwrap();
        assert_eq!(
            FolderLocation::resolve(Some(&chosen), standard.clone(), &[]).base(),
            standard
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_plain_folder_is_accepted_and_may_hold_synced_folders() {
        let base = dir("location-plain");
        let place = base.join("Sync");
        let synced = place.join("Docs");
        std::fs::create_dir_all(&synced).unwrap();
        // The resolved form is kept, shown as the dialog shows it (no `\\?\` prefix).
        assert_eq!(check(&place, &[]), Ok(place.clone()));
        assert_eq!(
            check(&place, &[("Docs".into(), synced.clone())]),
            Ok(place.clone())
        );
        // The write check leaves nothing behind.
        let names: Vec<_> = std::fs::read_dir(&place)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("Docs")]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_place_in_a_synced_folder_or_its_app_data_is_refused() {
        let base = dir("location-nested");
        let synced = base.join("Docs");
        let inside = synced.join("Projects");
        std::fs::create_dir_all(&inside).unwrap();
        let folders = [("Docs".to_owned(), synced.clone())];
        let nested = Refused {
            reason: Refusal::Nested,
            folder: Some("Docs".into()),
        };
        assert_eq!(check(&inside, &folders), Err(nested.clone()));
        assert_eq!(check(&synced, &folders), Err(nested));
        // A `.hangar-drive` of a folder that no longer syncs is the app's data all the same.
        let reserved = base.join("Old").join(".hangar-drive").join("trash");
        std::fs::create_dir_all(&reserved).unwrap();
        assert_eq!(check(&reserved, &folders), Err(Refusal::System.into()));
        let upper = base.join("Old2").join(".Hangar-Drive");
        std::fs::create_dir_all(&upper).unwrap();
        assert_eq!(check(&upper, &folders), Err(Refusal::System.into()));
        let _ = std::fs::remove_dir_all(&base);
    }

    // The place check and the sync decide alike which name is the reserved directory, the
    // variants beyond ASCII case included (security review 2026-12-03, I3).
    #[test]
    fn the_reserved_directory_is_the_one_the_sync_ignores() {
        for name in [".hangar-drive", ".HANGAR-DRIVE", ".hangar-dr\u{131}ve"] {
            let path = Path::new("Old").join(name).join("trash");
            assert!(in_reserved_dir(&path), "{name:?}");
        }
        for name in [".hangar-drives", "hangar-drive", ".hangar-drive-check-00"] {
            assert!(!in_reserved_dir(&Path::new("Old").join(name)), "{name:?}");
        }
    }

    #[test]
    fn the_rules_of_a_picked_folder_apply() {
        let base = dir("location-rules");
        // A place that is not there, or a file, cannot be resolved as a folder.
        assert_eq!(
            check(&base.join("missing"), &[]),
            Err(Refusal::NoAccess.into())
        );
        std::fs::write(base.join("file.txt"), b"marker").unwrap();
        assert_eq!(
            check(&base.join("file.txt"), &[]),
            Err(Refusal::NoAccess.into())
        );
        // A shell junction name on the way (security review MEDIUM 1).
        let junction = base.join("Photos.{0AFACED1-E828-11D1-9187-B532F1E9575D}");
        std::fs::create_dir_all(&junction).unwrap();
        assert_eq!(check(&junction, &[]), Err(Refusal::System.into()));
        // The home folder itself and a whole drive.
        if let Some(home) = dirs::home_dir() {
            assert_eq!(check(&home, &[]), Err(Refusal::System.into()));
        }
        let root = base
            .ancestors()
            .last()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        assert_eq!(check(&root, &[]), Err(Refusal::Root.into()));
        let _ = std::fs::remove_dir_all(&base);
    }

    fn no_refusal(_: &Path) -> Option<FolderRefusalView> {
        None
    }

    fn entries(dir: &Path) -> Vec<std::ffi::OsString> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        names
    }

    // Security review 2026-12-03: a proposed new folder is made by this call. A folder or a link
    // that another account put under the proposed name meanwhile is never taken: the folder gets
    // the next free number, as a fresh proposal would, and nothing is written where a link leads.
    #[test]
    fn a_proposed_new_folder_is_made_here_and_never_taken_over() {
        let base = dir("create-new");
        let place = base.join("Sync");
        let theirs = base.join("Theirs");
        std::fs::create_dir_all(&place).unwrap();
        std::fs::create_dir_all(&theirs).unwrap();
        let proposal = |name: &str| Proposal::New {
            base: place.clone(),
            name: name.to_owned(),
            path: place.join(name),
        };
        // Nothing there: made just now.
        assert_eq!(
            create(&proposal("Docs"), no_refusal).unwrap(),
            Created {
                path: place.join("Docs"),
                fresh: true
            }
        );
        // A plain folder under the name, with a file in it: the next number, the folder stays.
        std::fs::create_dir(place.join("Notes")).unwrap();
        std::fs::write(place.join("Notes").join("planted.txt"), b"marker").unwrap();
        let made = create(&proposal("Notes"), no_refusal).unwrap();
        assert_eq!(made.path, place.join("Notes (2)"));
        assert!(made.fresh);
        assert_eq!(entries(&place.join("Notes")), ["planted.txt"]);
        // A link to another account's folder: never followed, also once its target is gone.
        link_to(&theirs, &place.join("Photos"));
        let made = create(&proposal("Photos"), no_refusal).unwrap();
        assert_eq!(made.path, place.join("Photos (2)"));
        assert!(
            entries(&theirs).is_empty(),
            "nothing written where the link leads"
        );
        let gone = base.join("Gone");
        std::fs::create_dir(&gone).unwrap();
        link_to(&gone, &place.join("Music"));
        std::fs::remove_dir(&gone).unwrap();
        assert!(!place.join("Music").exists() && occupied(&place.join("Music")));
        let made = create(&proposal("Music"), no_refusal).unwrap();
        assert_eq!(made.path, place.join("Music (2)"));
        for made in ["Docs", "Notes (2)", "Photos (2)", "Music (2)"] {
            let meta = std::fs::symlink_metadata(place.join(made)).unwrap();
            assert!(meta.is_dir() && !meta.file_type().is_symlink(), "{made}");
            assert!(entries(&place.join(made)).is_empty(), "{made}");
        }
        unlink(&place.join("Photos"));
        unlink(&place.join("Music"));
        let _ = std::fs::remove_dir_all(&base);
    }

    // The default place may exist already (after "Reset this device" it holds the files) and is
    // then taken as it is; a link or a file in its place is refused, and nothing is created.
    #[test]
    fn the_default_place_is_made_or_taken_only_as_a_plain_folder() {
        let base = dir("create-default");
        let default = base.join("Default");
        let proposal = Proposal::Default(default.clone());
        assert_eq!(
            create(&proposal, no_refusal).unwrap(),
            Created {
                path: default.clone(),
                fresh: true
            }
        );
        std::fs::write(default.join("notes.txt"), b"marker").unwrap();
        assert_eq!(
            create(&proposal, no_refusal).unwrap(),
            Created {
                path: default.clone(),
                fresh: false
            }
        );
        std::fs::remove_dir_all(&default).unwrap();
        let theirs = base.join("Theirs");
        std::fs::create_dir(&theirs).unwrap();
        link_to(&theirs, &default);
        assert!(matches!(
            create(&proposal, no_refusal),
            Err(NotCreated::NotAFolder)
        ));
        assert!(entries(&theirs).is_empty());
        unlink(&default);
        std::fs::write(&default, b"marker").unwrap();
        assert!(matches!(
            create(&proposal, no_refusal),
            Err(NotCreated::NotAFolder)
        ));
        let _ = std::fs::remove_dir_all(&base);
    }

    // Security review L4 still holds: every place is checked before anything is created there,
    // the next free number of a taken name too.
    #[test]
    fn a_refused_place_is_never_created() {
        let base = dir("create-refused");
        let view = FolderRefusalView {
            reason: FolderRefusal::System,
            folder: None,
        };
        let missing = base.join("Missing");
        for proposal in [
            Proposal::Default(missing.join("A")),
            Proposal::New {
                base: missing.clone(),
                name: "B".into(),
                path: missing.join("B"),
            },
        ] {
            let result = create(&proposal, |_| Some(view.clone()));
            assert!(
                matches!(&result, Err(NotCreated::Refused(v)) if *v == view),
                "{result:?}"
            );
            assert!(
                !missing.exists(),
                "nothing created, not even the folder above"
            );
        }
        std::fs::create_dir(base.join("C")).unwrap();
        let mut checked = Vec::new();
        let proposal = Proposal::New {
            base: base.clone(),
            name: "C".into(),
            path: base.join("C"),
        };
        create(&proposal, |p| {
            checked.push(p.to_path_buf());
            None
        })
        .unwrap();
        assert_eq!(checked, [base.join("C"), base.join("C (2)")]);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A step after `create` the way the setup and the join go: kept only when nothing failed.
    fn later_steps(created: &Created, fails: bool) -> Result<(), &'static str> {
        let fresh = FreshFolder::of(created);
        if fails {
            Err("asking failed")?;
        }
        fresh.keep();
        Ok(())
    }

    // Security review 2026-12-03, L3: a folder made just now is taken away again on every way
    // out but success, and nothing else ever is.
    #[test]
    fn a_fresh_folder_goes_again_unless_it_is_kept() {
        let base = dir("create-fresh");
        let new = |name: &str| Proposal::New {
            base: base.clone(),
            name: name.into(),
            path: base.join(name),
        };
        let failed = create(&new("Failed"), no_refusal).unwrap();
        assert!(failed.fresh);
        assert!(later_steps(&failed, true).is_err());
        assert!(!failed.path.exists(), "an error leaves no empty folder");
        drop(FreshFolder::of(
            &create(&new("Dropped"), no_refusal).unwrap(),
        ));
        assert!(
            !base.join("Dropped").exists(),
            "neither does a cancelled step"
        );

        let kept = create(&new("Kept"), no_refusal).unwrap();
        later_steps(&kept, false).unwrap();
        assert!(kept.path.is_dir(), "a folder that syncs stays");
        // Something put in the new folder meanwhile stays with it.
        let filled = create(&new("Filled"), no_refusal).unwrap();
        std::fs::write(filled.path.join("note.txt"), b"marker").unwrap();
        assert!(later_steps(&filled, true).is_err());
        assert!(filled.path.join("note.txt").exists());
        // A default place that was there already is never taken away.
        let existing = base.join("Existing");
        std::fs::create_dir(&existing).unwrap();
        let taken = create(&Proposal::Default(existing.clone()), no_refusal).unwrap();
        assert!(!taken.fresh);
        assert!(later_steps(&taken, true).is_err());
        assert!(existing.is_dir());
        let _ = std::fs::remove_dir_all(&base);
    }

    // Nothing can be created in a read-only folder; on Unix a mode without write access, which
    // root ignores, so the test steps back when it runs as root.
    #[cfg(unix)]
    #[test]
    fn a_place_without_write_access_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let base = dir("location-readonly");
        let place = base.join("Locked");
        std::fs::create_dir_all(&place).unwrap();
        std::fs::set_permissions(&place, std::fs::Permissions::from_mode(0o555)).unwrap();
        let writable_anyway = std::fs::create_dir(place.join("probe")).is_ok();
        let result = check(&place, &[]);
        std::fs::set_permissions(&place, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !writable_anyway {
            assert_eq!(result, Err(Refusal::NoAccess.into()));
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}
