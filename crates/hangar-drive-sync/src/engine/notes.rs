//! The engine's part of the notes folder (ADR 0003, sections 4 to 6): the root check with the
//! exception, creating or joining the account's notes folder, and the answers the local server
//! needs. The decision to sync is the app's (consent); the engine applies the root exception only
//! while the person agreed: [`EngineSettings::notes_granted`] at start, set by
//! [`EngineCore::attach_notes_folder`] and taken away again by [`EngineCore::stop_folder`] (which
//! [`EngineCore::detach_notes_folder`] and [`EngineCore::delete_folder_everywhere`] end in).
//!
//! The root opens only at a folder that passed the check, and that check ran on handles that stay
//! open until the root is open; afterwards the directory the root's handle was opened on is
//! compared with the checked one ([`crate::ports::FileSystem::root_identity`],
//! [`crate::roots::notes::NotesFolder::identity`]).

use std::io::Read as _;
use std::path::{Path, PathBuf};

use hangar_drive_protocol::ids::FolderId;
use hangar_drive_protocol::name::RESERVED_ROOT_DIR;
use hangar_drive_protocol::profile::FolderProfile;
use hangar_drive_protocol::version::FIRST_FOLDER_PROFILE_VERSION;

use super::{hex_id, EngineCore};
use crate::error::SyncError;
use crate::folder::MARKER_NAME;
use crate::item_status::{ItemQuery, ItemStatus, ItemStatusError};
use crate::ports::{FileSystem, FsError};
use crate::roots::notes::{check_notes_root_for, Exception, NotesFolder, NotesRefusal, NotesRoot};
use crate::watch::ChangeSource;

/// A sync root and its watcher, as the factory of the ports builds them.
type OpenedRoot = (Box<dyn FileSystem>, Option<Box<dyn ChangeSource>>);

/// The name of the account's notes folder on the server.
pub const NOTES_FOLDER_NAME: &str = "Hangar Note";

/// What the check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotesLookState {
    /// It exists and passed every check.
    Ok,
    /// It does not exist.
    Missing,
    /// It exists and was refused.
    Refused,
}

/// Why it was refused, with the level that caused it where one did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotesRefusalInfo {
    /// The refusal.
    pub reason: NotesRefusal,
    /// The folder on the way that caused it (link, foreign owner, open to others).
    pub level: Option<PathBuf>,
}

/// The notes folder as the check finds it, without a side effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotesLook {
    /// The state.
    pub state: NotesLookState,
    /// The canonical path, with `Ok`.
    pub path: Option<PathBuf>,
    /// The account folder the root marker at the path names, if it has one.
    pub marker: Option<String>,
    /// The refusal, with `Refused`.
    pub refusal: Option<NotesRefusalInfo>,
}

/// The marker of a sync root: the account folder it names, if the file is there. At most 64
/// bytes of a plain file; a link or anything else is no marker.
fn read_marker(root: &Path) -> Option<String> {
    let path = root.join(RESERVED_ROOT_DIR).join(MARKER_NAME);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > 64 {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(&path)
        .ok()?
        .take(64)
        .read_to_string(&mut text)
        .ok()?;
    FolderId::from_hex(&text).ok().map(|id| id.to_hex())
}

impl EngineCore {
    /// The stored roots next to which the notes folder is checked (every one but its own).
    fn other_roots(&self) -> Vec<PathBuf> {
        let own = self.persisted.notes_root;
        self.persisted
            .folders
            .iter()
            .filter(|(id, _)| Some(*id) != own)
            .map(|(_, path)| PathBuf::from(path))
            .collect()
    }

    /// The check of the notes folder (ADR 0003, section 5): at Hangar's place, or at the base
    /// the settings name in a build with debug assertions
    /// ([`crate::roots::notes::NotesBase`]).
    fn notes_check(&self) -> NotesRoot {
        check_notes_root_for(
            self.settings.notes_base.as_ref(),
            &self.other_roots(),
            Exception::Allowed,
        )
    }

    /// Opens the notes root at a folder that passed the check: the sync root is made from the
    /// checked path, then the identity of the directory its handle was opened on is compared
    /// with the checked handle's, so a level (or `notes` itself) swapped between the check and
    /// the open (the root opens by path) is caught here and the root is refused. The path is not
    /// opened a second time for the comparison, so a swap back right after the open passes
    /// nothing. A root that tells no identity is refused as well.
    fn open_notes_root(&self, checked: &NotesFolder) -> Result<OpenedRoot, FsError> {
        let opened = (self.ports.fs)(checked.path())?;
        if opened.0.root_identity() == Some(checked.identity()) {
            Ok(opened)
        } else {
            Err(FsError::Changed)
        }
    }

    /// The notes root as the engine opens it at start: only while the person agreed, only if the
    /// check passes and only at the folder that was checked. Anything else stops the folder as
    /// missing.
    pub(super) fn open_notes_root_checked(&self) -> Result<OpenedRoot, FsError> {
        if !self.notes_granted {
            return Err(FsError::NotFound);
        }
        match self.notes_check() {
            NotesRoot::Ok(checked) => self.open_notes_root(&checked),
            _ => Err(FsError::NotFound),
        }
    }

    /// Looks at the notes folder (check of ADR 0003, section 5) without creating or opening
    /// anything. The exception is applied for the check itself, so the card can tell a usable
    /// folder from a refused one before the person agreed; it opens nothing.
    pub fn notes_look(&self) -> NotesLook {
        match self.notes_check() {
            NotesRoot::Ok(folder) => {
                let path = folder.path().to_path_buf();
                NotesLook {
                    state: NotesLookState::Ok,
                    marker: read_marker(&path),
                    path: Some(path),
                    refusal: None,
                }
            }
            NotesRoot::Missing => NotesLook {
                state: NotesLookState::Missing,
                path: None,
                marker: None,
                refusal: None,
            },
            other => {
                let refusal = other.refusal().map(|(reason, level)| NotesRefusalInfo {
                    reason: reason.clone(),
                    level: level.map(Path::to_path_buf),
                });
                NotesLook {
                    state: NotesLookState::Refused,
                    path: None,
                    marker: None,
                    refusal,
                }
            }
        }
    }

    /// Creates the account's notes folder (profile `hangar-note-1`) or joins the one the account
    /// has (the smallest folder ID, [`EngineCore::notes_folder`]) at the checked notes path, and
    /// returns its folder ID.
    ///
    /// **Creating** needs the server's minimum app version to be at least
    /// [`FIRST_FOLDER_PROFILE_VERSION`]: builds before it stop their whole sync on a folder list
    /// they do not know (owner's decision of 2026-12-06); [`SyncError::ServerMinimumTooLow`]
    /// otherwise, and when the server does not say. Joining an existing folder changes nothing
    /// for old apps and needs no gate, but is refused with
    /// [`SyncError::NotesFolderSyncedElsewhere`] while this device syncs the folder at a place
    /// the person picked.
    pub fn attach_notes_folder(&mut self) -> Result<String, SyncError> {
        let first = match self.notes_check() {
            NotesRoot::Ok(folder) => folder,
            _ => return Err(SyncError::Invalid("the notes folder is not usable")),
        };
        let existing = self.notes_folder();
        if let Some(id) = existing {
            self.refuse_synced_elsewhere(id)?;
        }
        let id = match existing {
            Some(id) => id,
            None => self.create_notes_folder()?,
        };
        // Creating the folder talks to the server, which can take long. The folder is checked
        // again right before it opens and must be the very directory the first check saw. On
        // Windows the open handle of the first check keeps the levels above `notes` in place (a
        // folder with an open handle below it cannot be renamed), but not `notes` itself: it is
        // opened with `FILE_SHARE_DELETE`, so it can be renamed or replaced meanwhile. On Unix
        // nothing holds any level. The comparison of identities finds out either way.
        let second = match self.notes_check() {
            NotesRoot::Ok(folder) => folder,
            _ => return Err(SyncError::Invalid("the notes folder is not usable")),
        };
        if second.identity() != first.identity() {
            return Err(SyncError::Invalid(
                "the notes folder changed while it was attached",
            ));
        }
        drop(first);
        let path = second
            .path()
            .to_str()
            .ok_or(SyncError::Invalid("the notes folder path is not UTF-8"))?
            .to_owned();
        let sync = self.load_folder_sync(id)?;
        let (fs, watcher) = self.open_notes_root(&second)?;
        // Marked as the notes folder before it is stored, so a start never finds it in the list
        // without the exception's checks. Undone when the rest fails.
        let before = (self.persisted.notes_root, self.notes_granted);
        self.persisted.notes_root = Some(id);
        self.notes_granted = true;
        self.insert_folder(id, &path, sync, fs, watcher);
        if let Err(error) = self.finish_attach(id, &path) {
            self.folders.remove(&id);
            (self.persisted.notes_root, self.notes_granted) = before;
            return Err(error);
        }
        Ok(hex_id(&id))
    }

    /// Refuses the account's notes folder while this device syncs it at a place the person
    /// picked (ADR 0003, section 6). Its stored state belongs to that place: taken over at the
    /// notes path, every file only there would look deleted and the deletions would reach every
    /// device. Neither is the state dropped here to join afresh, which would end the sync at the
    /// other place without being asked; the person stops it there first (the folder menu's stop
    /// on this device) and then agrees again. The notes root itself (the folder at the notes
    /// path already) is not refused.
    fn refuse_synced_elsewhere(&self, id: FolderId) -> Result<(), SyncError> {
        if self.listed_here(id) && self.persisted.notes_root != Some(id) {
            return Err(SyncError::NotesFolderSyncedElsewhere);
        }
        Ok(())
    }

    fn create_notes_folder(&mut self) -> Result<FolderId, SyncError> {
        let (Some(account), Some(server)) = (self.account.as_mut(), self.server.as_mut()) else {
            return Err(SyncError::NotSetUp("no account"));
        };
        // A health check that fails is not "too low": the answer is not known, and nothing is
        // created on a guess.
        let minimum = server
            .minimum_client_version()
            .map_err(|_| SyncError::ServerMinimumUnknown)?;
        if !minimum.is_some_and(|m| m >= FIRST_FOLDER_PROFILE_VERSION) {
            return Err(SyncError::ServerMinimumTooLow);
        }
        let mut bytes = [0u8; 16];
        self.ports.entropy.fill(&mut bytes)?;
        let id = FolderId::from_bytes(bytes);
        account.create_folder_with_profile(
            server.as_mut(),
            &mut *self.ports.store,
            id,
            NOTES_FOLDER_NAME,
            FolderProfile::HangarNote1.number(),
            &mut *self.ports.entropy,
        )?;
        Ok(id)
    }

    /// Stops syncing the notes folder on this device; its files stay. [`EngineCore::stop_folder`]
    /// also takes the consent and the notes root away, so this is the same as stopping it there.
    pub fn detach_notes_folder(&mut self) -> Result<(), SyncError> {
        let Some(id) = self.persisted.notes_root else {
            return Ok(());
        };
        self.stop_folder(&hex_id(&id))
    }

    /// The folder ID of the notes folder this device syncs at Hangar's notes path, for the window
    /// to leave out "move folder" for it.
    pub fn notes_root_id(&self) -> Option<String> {
        self.persisted.notes_root.map(|id| hex_id(&id))
    }

    /// The name and last sync (milliseconds since the epoch) of the notes folder this device
    /// syncs.
    pub fn notes_sync_info(&self) -> Option<(String, Option<i64>)> {
        let id = self.persisted.notes_root?;
        let folder = self.folders.get(&id)?;
        let name = folder.sync.meta().name.clone();
        Some((name, self.last_sync))
    }

    /// `items/status` for the notes folder, and for no other: the folder is the one this device
    /// syncs at the notes path, never one a caller names ([`EngineCore::items_status`] answers any
    /// folder).
    pub fn notes_items_status(
        &self,
        items: &[ItemQuery],
    ) -> Result<Vec<ItemStatus>, ItemStatusError> {
        let id = self
            .persisted
            .notes_root
            .ok_or(ItemStatusError::UnknownFolder)?;
        self.items_status(&id, items)
    }
}
