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

use std::path::{Path, PathBuf};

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
    pub fn first_folder(&self) -> Option<PathBuf> {
        match self {
            Self::Chosen(place) => {
                crate::commands::proposed_place(place, crate::platform::APP_FOLDER, Path::exists)
            }
            other => Some(other.base().to_path_buf()),
        }
    }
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
/// no longer syncs. Compared without regard to ASCII case on every platform: refusing a
/// `.Hangar-Drive` on a case-sensitive disk costs nothing.
fn in_reserved_dir(path: &Path) -> bool {
    path.components().any(|component| match component {
        std::path::Component::Normal(name) => name
            .to_string_lossy()
            .eq_ignore_ascii_case(hangar_drive_protocol::name::RESERVED_ROOT_DIR),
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
    fn without_a_choice_new_folders_go_to_the_default() {
        let standard = PathBuf::from("standard");
        let location = FolderLocation::resolve(None, standard.clone(), &[]);
        assert_eq!(location, FolderLocation::Standard(standard.clone()));
        assert_eq!(location.base(), standard);
        // The default place is the first folder itself, as it always was.
        assert_eq!(location.first_folder(), Some(standard));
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
        assert_eq!(first, chosen.join("Hangar Drive (2)"));
        assert!(!first.exists());
        // A place that is gone gives the default back, like no choice.
        std::fs::remove_dir_all(&chosen).unwrap();
        let location = FolderLocation::resolve(Some(&chosen), standard.clone(), &[]);
        assert_eq!(location.first_folder(), Some(standard));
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
            assert_eq!(location.first_folder(), Some(standard.clone()));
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
