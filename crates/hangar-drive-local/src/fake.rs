//! A [`DriveState`] built from the contract's tables, for tests (feature `test-support`): consent
//! and folder state as two values combined by the table of ADR 0003, section 4, the requests of
//! section 3, and per path an answer that holds only for one hash (else `pending`), as section 8
//! says for a hash that does not match yet. It knows nothing of a real folder.

use std::collections::HashMap;
use std::sync::Mutex;

use hangar_drive_protocol::profile::FolderProfile;

use crate::lock;
use crate::state::{
    AccountState, Connection, DriveState, FolderReason, ItemQuery, ItemState, NotActive,
    NotSyncedReason, OutsideState, StatusView,
};

/// The consent of this device (section 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Consent {
    /// Nobody asked yet.
    None,
    /// Hangar Note asked; the person has not decided.
    Requested,
    /// The person agreed.
    Granted,
    /// The person said no, or ended the sync.
    Declined,
}

/// The folder check (section 5): `Ok(())` or why not.
pub type FolderCheck = Result<(), FolderReason>;

/// The outside state of consent and folder (section 4, table).
pub fn outside_state(
    consent: Consent,
    folder: FolderCheck,
    folder_name: &str,
    last_sync_ms: Option<u64>,
) -> OutsideState {
    match (consent, folder) {
        (Consent::None, _) => OutsideState::None,
        (Consent::Requested, Err(reason)) => OutsideState::WaitingForFolder(reason),
        (Consent::Requested, Ok(())) => OutsideState::Requested,
        (Consent::Granted, Ok(())) => OutsideState::Active {
            folder_name: folder_name.to_owned(),
            last_sync_ms,
        },
        (Consent::Granted, Err(reason)) => OutsideState::Unavailable(reason),
        (Consent::Declined, _) => OutsideState::Declined,
    }
}

#[derive(Debug)]
struct Inner {
    account: AccountState,
    connection: Connection,
    paused: bool,
    consent: Consent,
    folder: FolderCheck,
    folder_name: String,
    last_sync_ms: Option<u64>,
    items: HashMap<String, ([u8; 32], ItemState)>,
    requests: Vec<FolderProfile>,
    item_calls: usize,
}

/// The fake engine.
#[derive(Debug)]
pub struct FakeDrive {
    inner: Mutex<Inner>,
}

impl Default for FakeDrive {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeDrive {
    /// A ready account, online, not paused, no consent yet, the folder `ok`.
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                account: AccountState::Ready,
                connection: Connection::Online,
                paused: false,
                consent: Consent::None,
                folder: Ok(()),
                folder_name: "Hangar Note".to_owned(),
                last_sync_ms: None,
                items: HashMap::new(),
                requests: Vec::new(),
                item_calls: 0,
            }),
        }
    }

    /// Sets the account state.
    pub fn set_account(&self, account: AccountState) {
        lock(&self.inner).account = account;
    }

    /// Sets the connection and the pause.
    pub fn set_connection(&self, connection: Connection, paused: bool) {
        let mut inner = lock(&self.inner);
        inner.connection = connection;
        inner.paused = paused;
    }

    /// Sets the consent, as the card or the settings would.
    pub fn set_consent(&self, consent: Consent) {
        lock(&self.inner).consent = consent;
    }

    /// Sets the folder check.
    pub fn set_folder(&self, folder: FolderCheck) {
        lock(&self.inner).folder = folder;
    }

    /// Sets the last sync time shown while active.
    pub fn set_last_sync(&self, last_sync_ms: Option<u64>) {
        lock(&self.inner).last_sync_ms = last_sync_ms;
    }

    /// The answer for `path` while the caller's hash is `sha256`.
    pub fn set_item(&self, path: &str, sha256: [u8; 32], state: ItemState) {
        lock(&self.inner)
            .items
            .insert(path.to_owned(), (sha256, state));
    }

    /// The profiles asked for so far.
    pub fn requests(&self) -> Vec<FolderProfile> {
        lock(&self.inner).requests.clone()
    }

    /// How often `items_status` was called, also when it answered [`NotActive`].
    pub fn item_calls(&self) -> usize {
        lock(&self.inner).item_calls
    }

    fn outside(inner: &Inner) -> OutsideState {
        outside_state(
            inner.consent,
            inner.folder,
            &inner.folder_name,
            inner.last_sync_ms,
        )
    }
}

impl DriveState for FakeDrive {
    fn status(&self) -> StatusView {
        let inner = lock(&self.inner);
        StatusView {
            account: inner.account,
            connection: inner.connection,
            paused: inner.paused,
            notes: Self::outside(&inner),
        }
    }

    /// Section 3: only `none` changes (to `requested`); every other consent stays.
    fn request_folder(&self, profile: FolderProfile) -> OutsideState {
        let mut inner = lock(&self.inner);
        inner.requests.push(profile);
        if inner.consent == Consent::None {
            inner.consent = Consent::Requested;
        }
        Self::outside(&inner)
    }

    fn items_status(&self, items: &[ItemQuery]) -> Result<Vec<ItemState>, NotActive> {
        let mut inner = lock(&self.inner);
        inner.item_calls += 1;
        if !Self::outside(&inner).is_active() {
            return Err(NotActive);
        }
        Ok(items
            .iter()
            .map(|item| match inner.items.get(item.path.as_str()) {
                Some((sha256, state)) if *sha256 == item.sha256 => state.clone(),
                Some(_) => ItemState::Pending { direction: None },
                None => ItemState::NotSynced(NotSyncedReason::Unknown),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Section 4, the table of outside states, row by row.
    #[test]
    fn the_outside_state_follows_the_table() {
        use FolderReason::*;
        let active = OutsideState::Active {
            folder_name: "N".into(),
            last_sync_ms: Some(5),
        };
        for (consent, folder, expected) in [
            (Consent::None, Ok(()), OutsideState::None),
            (Consent::None, Err(Missing), OutsideState::None),
            (
                Consent::Requested,
                Err(Missing),
                OutsideState::WaitingForFolder(Missing),
            ),
            (
                Consent::Requested,
                Err(Refused),
                OutsideState::WaitingForFolder(Refused),
            ),
            (Consent::Requested, Ok(()), OutsideState::Requested),
            (Consent::Granted, Ok(()), active.clone()),
            (
                Consent::Granted,
                Err(Missing),
                OutsideState::Unavailable(Missing),
            ),
            (
                Consent::Granted,
                Err(HangarTooOld),
                OutsideState::Unavailable(HangarTooOld),
            ),
            (Consent::Declined, Ok(()), OutsideState::Declined),
            (Consent::Declined, Err(Refused), OutsideState::Declined),
        ] {
            assert_eq!(
                outside_state(consent, folder, "N", Some(5)),
                expected,
                "{consent:?} {folder:?}"
            );
        }
    }

    /// Section 3, the table of `folders/request`.
    #[test]
    fn a_request_moves_only_none_to_requested() {
        let drive = FakeDrive::new();
        assert_eq!(
            drive.request_folder(FolderProfile::HangarNote1),
            OutsideState::Requested
        );
        drive.set_consent(Consent::None);
        drive.set_folder(Err(FolderReason::Missing));
        assert_eq!(
            drive.request_folder(FolderProfile::HangarNote1),
            OutsideState::WaitingForFolder(FolderReason::Missing)
        );
        drive.set_consent(Consent::Declined);
        assert_eq!(
            drive.request_folder(FolderProfile::HangarNote1),
            OutsideState::Declined
        );
        drive.set_consent(Consent::Granted);
        assert_eq!(
            drive.request_folder(FolderProfile::HangarNote1),
            OutsideState::Unavailable(FolderReason::Missing)
        );
        assert_eq!(drive.requests().len(), 4);
    }
}
