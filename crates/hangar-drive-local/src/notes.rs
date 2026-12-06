//! The notes service: consent ([`crate::consent`]) combined with the folder the backend finds
//! and the sync engine's answers, behind [`DriveState`] for the local server and behind the
//! methods the window calls (ADR 0003, sections 3 and 4). No Tauri and no engine type here: the
//! app implements [`NotesBackend`] with the engine and [`ConsentStore`] with its settings file.
//!
//! The service owns the one lock under which consent changes and `items/status` is decided, so
//! no request sees states of a folder that just stopped.

use std::io;
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

use hangar_drive_protocol::profile::FolderProfile;

use crate::consent::{
    bind_to_grant, card_shown, outside_state, transition, Consent, Event, FolderState, Grant,
    Refused,
};
use crate::events::EventSink;
use crate::lock;
use crate::state::{
    AccountState, Connection, DriveState, ItemQuery, ItemState, NotActive, OutsideState, StatusView,
};

/// Which part of a refusal the person can fix, with the folder that caused it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalKind {
    /// Other users may write to a folder on the way.
    OpenToOthers,
    /// A folder on the way belongs to someone else.
    ForeignOwner,
    /// A folder on the way is a link.
    Link,
    /// Any other refusal; the card names no folder.
    Other,
}

/// The refusal behind a folder that is `refused`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// What kind.
    pub kind: RefusalKind,
    /// The folder on the way that caused it, as a path to show (never opened by the card).
    pub level: Option<String>,
}

/// What the check of the notes folder found, without any side effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderLook {
    /// The state before consent is taken into account.
    pub state: FolderState,
    /// The account folder the root marker at the path names, if it has a marker.
    pub marker: Option<String>,
    /// The canonical path of the folder, for the card.
    pub path: Option<String>,
    /// Why it is refused, with `Refused`.
    pub refusal: Option<Refusal>,
}

/// What the folder shows once it syncs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncInfo {
    /// The account folder's name.
    pub name: String,
    /// When it last synced, in milliseconds since the Unix epoch.
    pub last_sync_ms: Option<u64>,
}

/// Why the folder could not be attached on "Synchronisieren".
#[derive(Debug, thiserror::Error)]
pub enum AttachError {
    /// The server's minimum app version does not yet cover the folder profiles: older apps stop
    /// the whole sync on a folder list they do not know (owner's decision, 2026-12-06).
    #[error("the server still admits apps that do not know folder profiles")]
    ServerAdmitsOldApps,
    /// The server's minimum could not be read.
    #[error("the server's minimum app version is unknown")]
    MinimumUnknown,
    /// The folder is not usable any more.
    #[error("the notes folder is not usable")]
    FolderNotUsable,
    /// The account's notes folder already syncs on this device at a place the person picked;
    /// it is stopped there first, or its files only there would look deleted at the notes path.
    #[error("the notes folder already syncs at another place on this device")]
    SyncedElsewhere,
    /// The engine refused or failed; text without a path.
    #[error("{0}")]
    Engine(String),
}

/// What the service needs from the app.
pub trait NotesBackend: Send + Sync + 'static {
    /// Checks the notes folder as section 5 says, without creating or changing anything.
    fn look(&self) -> FolderLook;
    /// The account.
    fn account(&self) -> AccountState;
    /// The server connection.
    fn connection(&self) -> Connection;
    /// Whether the person paused syncing.
    fn paused(&self) -> bool;
    /// Name and last sync of the account's notes folder, if this device has it.
    fn sync_info(&self) -> Option<SyncInfo>;
    /// Whether the account already has a notes folder, so the card says the join.
    fn account_has_notes_folder(&self) -> bool;
    /// Creates the account's notes folder (profile `hangar-note-1`) or joins the existing one,
    /// at the checked path, and returns its folder ID (32 hex digits). Applies the minimum
    /// version gate first.
    fn attach(&self) -> Result<String, AttachError>;
    /// Stops syncing the notes folder on this device (the files stay).
    fn detach(&self) -> Result<(), String>;
    /// The answers of `items/status` for the notes folder, in request order, one per item.
    fn items(&self, items: &[ItemQuery]) -> Result<Vec<ItemState>, NotActive>;
}

/// Where consent is kept.
pub trait ConsentStore: Send + Sync + 'static {
    /// Persists `consent`; the service changes nothing in memory when this fails.
    fn save(&self, consent: &Consent) -> io::Result<()>;
}

/// Why a call of the window did not apply.
#[derive(Debug, thiserror::Error)]
pub enum NotesError {
    /// The transition table refuses the event.
    #[error(transparent)]
    Refused(#[from] Refused),
    /// The settings file could not be written.
    #[error("could not store the decision: {0}")]
    Store(#[source] io::Error),
    /// Creating or joining the folder failed.
    #[error(transparent)]
    Attach(#[from] AttachError),
    /// Stopping the folder failed.
    #[error("{0}")]
    Detach(String),
    /// Another "Synchronisieren" of this device is still attaching the folder (a double click);
    /// this one changes nothing.
    #[error("the folder is being attached already")]
    InProgress,
}

/// The consent as the window knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentView {
    /// Nobody asked.
    None,
    /// Waiting for the person.
    Requested,
    /// Syncing was agreed.
    Granted,
    /// The person said no.
    Declined,
}

/// What the card shows (section 4, "The card").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    /// The folder path as Drive computed it.
    pub path: String,
    /// The account already has the notes folder, so the card says what the join does.
    pub joins_existing: bool,
}

/// What the window renders for the notes folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotesView {
    /// Consent of this device.
    pub consent: ConsentView,
    /// The folder, after consent was taken into account.
    pub folder: FolderState,
    /// The card, only while a request waits and the folder is `ok` and the account is set up.
    pub card: Option<Card>,
    /// The refusal that keeps the folder from being offered, with the folder that caused it.
    pub refusal: Option<Refusal>,
    /// The state Hangar Note sees in `/v1/status` (`notes.state`, ADR 0003, section 3).
    pub outside: OutsideState,
}

/// How long the server's answers reuse one look at the folder: the check opens three folders and
/// reads two security descriptors, which a caller with the token must not be able to make Drive
/// repeat at the rate of the rate limit (security review N-4).
pub const LOOK_CACHE: Duration = Duration::from_secs(1);

struct Inner {
    consent: Consent,
    /// What was last reported through the sink, so a change is reported once.
    reported: Option<(OutsideState, bool)>,
}

/// The service. Cheap to share: every method takes `&self`.
pub struct NotesService {
    backend: Arc<dyn NotesBackend>,
    store: Arc<dyn ConsentStore>,
    clock: fn() -> u64,
    sink: Mutex<Option<Arc<dyn EventSink>>>,
    /// The last look and when it was made, for the routes of the local server.
    looked: Mutex<Option<(Instant, FolderLook)>>,
    look_cache: Duration,
    inner: Mutex<Inner>,
    /// Held for the whole of [`NotesService::grant`]: the attach runs without `inner`, and a
    /// second grant in that time would attach again and then, finding consent already
    /// `granted`, detach the folder the first one attached.
    granting: Mutex<()>,
}

impl std::fmt::Debug for NotesService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotesService").finish_non_exhaustive()
    }
}

impl NotesService {
    /// The service with the consent read from the settings.
    pub fn new(
        backend: Arc<dyn NotesBackend>,
        store: Arc<dyn ConsentStore>,
        consent: Consent,
        clock: fn() -> u64,
    ) -> Self {
        Self {
            backend,
            store,
            clock,
            sink: Mutex::new(None),
            looked: Mutex::new(None),
            look_cache: LOOK_CACHE,
            inner: Mutex::new(Inner {
                consent,
                reported: None,
            }),
            granting: Mutex::new(()),
        }
    }

    /// Reuses a look at the folder for `ttl` in the answers of the local server (default
    /// [`LOOK_CACHE`]); what the person does in the window always looks anew.
    #[must_use]
    pub fn with_look_cache(mut self, ttl: Duration) -> Self {
        self.look_cache = ttl;
        self
    }

    /// Where changes are reported: the running server's event log, or `None` while no server
    /// runs. Each run of the server has a log of its own.
    pub fn set_sink(&self, sink: Option<Arc<dyn EventSink>>) {
        *lock(&self.sink) = sink;
    }

    /// Any `items/status` answer may have changed (a sync round, the connection, the pause).
    pub fn items_changed(&self) {
        if let Some(sink) = lock(&self.sink).as_ref() {
            sink.everything_changed();
        }
    }

    /// The folder as the check finds it and consent binds it.
    fn folder(&self, consent: &Consent) -> (FolderState, FolderLook) {
        let look = self.backend.look();
        *lock(&self.looked) = Some((Instant::now(), look.clone()));
        let state = bind_to_grant(consent, look.state, look.marker.as_deref());
        (state, look)
    }

    /// [`Self::folder`] for the routes of the local server: a look younger than the cache time
    /// is reused. Whatever changes the folder through this service looks anew and renews it.
    fn folder_cached(&self, consent: &Consent) -> FolderState {
        let fresh = lock(&self.looked)
            .as_ref()
            .filter(|(at, _)| at.elapsed() < self.look_cache)
            .map(|(_, look)| look.clone());
        match fresh {
            Some(look) => bind_to_grant(consent, look.state, look.marker.as_deref()),
            None => self.folder(consent).0,
        }
    }

    fn view_of(&self, consent: &Consent) -> NotesView {
        let (folder, look) = self.folder(consent);
        let account = self.backend.account();
        let card = (card_shown(consent, folder) && account == AccountState::Ready).then(|| Card {
            path: look.path.clone().unwrap_or_default(),
            joins_existing: self.backend.account_has_notes_folder(),
        });
        NotesView {
            consent: match consent {
                Consent::None => ConsentView::None,
                Consent::Requested => ConsentView::Requested,
                Consent::Granted(_) => ConsentView::Granted,
                Consent::Declined => ConsentView::Declined,
            },
            folder,
            card,
            refusal: look.refusal.filter(|_| folder == FolderState::Refused),
            outside: self.outside(consent, folder),
        }
    }

    fn outside(&self, consent: &Consent, folder: FolderState) -> OutsideState {
        let info = self.backend.sync_info();
        let (name, last) = info.map_or((String::new(), None), |i| (i.name, i.last_sync_ms));
        outside_state(consent, folder, &name, last)
    }

    /// Reports what changed since the last report: the status for Hangar Note's long poll.
    fn report(&self, inner: &mut Inner) {
        let view = self.view_of(&inner.consent);
        let now = (view.outside.clone(), view.card.is_some());
        if inner.reported.as_ref() == Some(&now) {
            return;
        }
        let first = inner.reported.is_none();
        inner.reported = Some(now);
        if !first {
            if let Some(sink) = lock(&self.sink).as_ref() {
                sink.status_changed();
            }
        }
    }

    /// Whether this device's consent is `granted`, without a look at the folder.
    pub fn is_granted(&self) -> bool {
        lock(&self.inner).consent.is_granted()
    }

    /// The state the window renders now.
    pub fn view(&self) -> NotesView {
        let inner = lock(&self.inner);
        self.view_of(&inner.consent)
    }

    /// Looks at the folder and the engine again and reports a change (`events`); the app calls it
    /// whenever the engine's snapshot changed and on a slow timer, because a folder that appears
    /// or vanishes raises no event of its own.
    pub fn refresh(&self) {
        let mut inner = lock(&self.inner);
        self.report(&mut inner);
    }

    fn apply(&self, inner: &mut Inner, next: Consent) -> Result<(), NotesError> {
        if next != inner.consent {
            self.store.save(&next).map_err(NotesError::Store)?;
            inner.consent = next;
        }
        self.report(inner);
        Ok(())
    }

    /// The switch in Drive's settings was turned on (`none` or `declined` to `requested`).
    pub fn enable(&self) -> Result<NotesView, NotesError> {
        let mut inner = lock(&self.inner);
        let (folder, _) = self.folder(&inner.consent);
        let next = transition(&inner.consent, &Event::Enable, folder)?;
        self.apply(&mut inner, next)?;
        Ok(self.view_of(&inner.consent))
    }

    /// "Nicht jetzt" on the card.
    pub fn decline(&self) -> Result<NotesView, NotesError> {
        let mut inner = lock(&self.inner);
        let (folder, _) = self.folder(&inner.consent);
        let next = transition(&inner.consent, &Event::Decline, folder)?;
        self.apply(&mut inner, next)?;
        Ok(self.view_of(&inner.consent))
    }

    /// "Synchronisieren" on the card: checks again, creates or joins the folder, then records
    /// the consent. The folder is attached without the lock held (it talks to the server); the
    /// consent is taken only if it is still `requested` and the folder still `ok` afterwards.
    pub fn grant(&self) -> Result<NotesView, NotesError> {
        let _granting = match self.granting.try_lock() {
            Ok(guard) => guard,
            // The guard holds no data, so a grant that panicked leaves nothing half done here.
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => return Err(NotesError::InProgress),
        };
        {
            let inner = lock(&self.inner);
            let (folder, _) = self.folder(&inner.consent);
            transition(&inner.consent, &Event::Grant(placeholder_grant()), folder)?;
        }
        let folder_id = self.backend.attach()?;
        let mut inner = lock(&self.inner);
        let (folder, _) = self.folder(&inner.consent);
        let event = Event::Grant(Grant {
            at_ms: (self.clock)(),
            profile: FolderProfile::HangarNote1.number(),
            folder: folder_id,
        });
        let next = match transition(&inner.consent, &event, folder) {
            Ok(next) => next,
            Err(refused) => {
                // The person's yes was given, but the state moved meanwhile: do not leave a
                // folder that syncs without a stored consent.
                let _ = self.backend.detach();
                return Err(refused.into());
            }
        };
        if let Err(error) = self.apply(&mut inner, next) {
            let _ = self.backend.detach();
            return Err(error);
        }
        Ok(self.view_of(&inner.consent))
    }

    /// "Synchronisierung beenden": the folder stops on this device, its files stay.
    pub fn end(&self) -> Result<NotesView, NotesError> {
        let mut inner = lock(&self.inner);
        let (folder, _) = self.folder(&inner.consent);
        let next = transition(&inner.consent, &Event::End, folder)?;
        self.backend.detach().map_err(NotesError::Detach)?;
        self.apply(&mut inner, next)?;
        Ok(self.view_of(&inner.consent))
    }

    /// The folder was retired for all devices, or stopped through the general folder commands:
    /// every device that had it sets `declined`, and the folder stops here if it still runs.
    pub fn retired(&self) -> Result<(), NotesError> {
        let mut inner = lock(&self.inner);
        let (folder, _) = self.folder(&inner.consent);
        let next = transition(&inner.consent, &Event::Retired, folder)?;
        if inner.consent.is_granted() {
            self.backend.detach().map_err(NotesError::Detach)?;
        }
        self.apply(&mut inner, next)
    }
}

/// A grant that only stands for the check of "may a grant happen now"; never stored.
fn placeholder_grant() -> Grant {
    Grant {
        at_ms: 0,
        profile: FolderProfile::HangarNote1.number(),
        folder: String::new(),
    }
}

impl DriveState for NotesService {
    fn status(&self) -> StatusView {
        let inner = lock(&self.inner);
        let folder = self.folder_cached(&inner.consent);
        StatusView {
            account: self.backend.account(),
            connection: self.backend.connection(),
            paused: self.backend.paused(),
            notes: self.outside(&inner.consent, folder),
        }
    }

    fn request_folder(&self, profile: FolderProfile) -> OutsideState {
        let mut inner = lock(&self.inner);
        if profile != FolderProfile::HangarNote1 {
            let folder = self.folder_cached(&inner.consent);
            return self.outside(&inner.consent, folder);
        }
        let folder = self.folder_cached(&inner.consent);
        // A request never refuses: a failing transition or a failing store leaves the state.
        if let Ok(next) = transition(&inner.consent, &Event::Request, folder) {
            // Nothing to store or report when the request changes nothing: the answer then costs
            // no new look at the folder.
            if next != inner.consent {
                let _ = self.apply(&mut inner, next);
            }
        }
        let folder = self.folder_cached(&inner.consent);
        self.outside(&inner.consent, folder)
    }

    fn items_status(&self, items: &[ItemQuery]) -> Result<Vec<ItemState>, NotActive> {
        // Consent, folder and the engine's answer under one lock.
        let inner = lock(&self.inner);
        let folder = self.folder_cached(&inner.consent);
        if !(inner.consent.is_granted() && folder == FolderState::Ok) {
            return Err(NotActive);
        }
        self.backend.items(items)
    }
}

#[cfg(test)]
mod tests;
