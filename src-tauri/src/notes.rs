//! Hangar's notes folder in the app (ADR 0003): the engine behind the notes service, the
//! settings file behind consent, the local server for Hangar Note, and the commands of the card
//! and the switch. The rules (consent, folder states, the table) live in `hangar_drive_local`;
//! this module only connects them to the engine, the settings and the process.
//!
//! The local server starts only where it serves a purpose (section 1): Hangar Note's
//! `install.json` names a program that exists, the process is not elevated (the server refuses
//! that itself) and the account exists. A development build serves the contract too (owner's
//! decision of 2026-12-06), with files of its own: `install.json` and `endpoint.json` lie in the
//! folder `drive-local` inside the build's data folder, never in the installed app's folder, and
//! its token and port are those of the run.
//!
//! **How Hangar Note finds the development server** (a description for Hangar Note's side; nothing
//! in its repository is changed from here): Hangar Note reads Drive's files from
//! `dirs::data_local_dir()/com.feoren.hangar-drive/`. A development build of Drive writes them to
//! `<local config>/Hangar Drive/dev/drive-local/` instead (on Windows
//! `%LOCALAPPDATA%\Hangar Drive\dev\drive-local\`), so a Hangar Note that should talk to it needs
//! its folder named, for instance through an environment variable on Hangar Note's side that
//! replaces the folder it reads (the name is Hangar Note's to choose). Without that, a development
//! Drive and Hangar Note do not see each other, and the installed Drive is never disturbed. The
//! notes folder of a development build is not Hangar's: it lies below the same data folder (see
//! [`dev_notes_base`]).

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hangar_drive_local::notes::{
    AttachError, ConsentStore, FolderLook, NotesBackend, NotesService, Refusal, RefusalKind,
    SyncInfo,
};
use hangar_drive_local::state::{
    AccountState, Connection, Direction, ItemQuery, ItemState, NotActive, NotSyncedReason,
    PauseReason,
};
use hangar_drive_local::{consent::Consent, consent::FolderState, files, LocalServer, RelPath};
use hangar_drive_sync::api::{Snapshot, Warning};
use hangar_drive_sync::engine::{EngineHandle, NotesLook, NotesLookState};
use hangar_drive_sync::error::SyncError;
use hangar_drive_sync::item_status::{self as engine_items, ItemStatusError};
use hangar_drive_sync::roots::notes::{NotesBase, NotesRefusal};
use tauri::{AppHandle, Manager as _};

use crate::state::{lock, Shell};

/// How often the server's conditions are looked at again (a file read), however often snapshots
/// come.
const CONDITIONS_EVERY: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------------------------
// Start conditions

/// Whether the local server should run (ADR 0003, section 1): Hangar Note is installed and the
/// account exists. Elevation is the server's own check.
///
/// **Deviation from section 1**, which also lets the server run "while setup is running": this
/// build starts it only once the account exists. Before that every answer would be `notSetUp`,
/// and a listener, a token file and a port that serve nothing but that are not worth opening
/// while the person is still in the setup; Hangar Note shows "Drive is not running" until then
/// and finds the files the moment the account exists. The ADR's text stays as the owner wrote
/// it; this note is the record of the difference.
pub fn server_wanted(note_installed: bool, account_exists: bool) -> bool {
    note_installed && account_exists
}

/// Set to `1`, it makes a development build serve the contract without Hangar Note's
/// `install.json` (a development build of Hangar Note writes none). Ignored in a release build.
pub const DEV_SERVE_VAR: &str = "HANGAR_DRIVE_DEV_LOCAL_SERVER";
/// Set to `1`, it makes a development build treat Hangar as serving "notes-shared" with the scope
/// lock (see [`hangar_ready`]). Ignored in a release build.
pub const DEV_HANGAR_READY_VAR: &str = "HANGAR_DRIVE_DEV_NOTES_SHARED";
/// The folder inside a development build's data folder that stands in for the local data folder
/// the notes folder lies below (`com.feoren.hangar/notes` inside it).
pub const DEV_NOTES_BASE: &str = "notes-base";

/// Whether this build may honour the development switches ([`DEV_SERVE_VAR`],
/// [`DEV_HANGAR_READY_VAR`]) and the development notes base ([`notes_base_here`]): only a build
/// of `pnpm tauri dev`, never a release, also not one built with debug assertions
/// (security review of step 4).
///
/// Debug assertions alone do not tell: a release profile can turn them on. Tauri's `dev` cfg does
/// (`tauri_build` sets it while the `tauri` crate is built without its `custom-protocol` feature,
/// [`tauri::is_dev`]): `tauri dev` builds without that feature, because the window loads the dev
/// server's page, and `tauri build` always enables it, because the window loads the bundled
/// pages. A build without it cannot show the app at all. A Cargo feature of our own cannot do the
/// same: Cargo has no feature per profile, and one that the release tooling must leave off by hand
/// fails open the day someone passes it. Both conditions are required, so neither a release with
/// debug assertions nor a debug build of `tauri build --debug` takes a switch.
pub const DEV_SWITCHES: bool = cfg!(all(dev, debug_assertions));

/// Whether a switch is on: only in a development build, and only with the value `1`.
fn dev_switch(development: bool, value: Option<&std::ffi::OsStr>) -> bool {
    development && value == Some(std::ffi::OsStr::new("1"))
}

/// Whether Hangar on this device is known to take the scope lock around note and index writes
/// (ADR 0003, section 4, "Hangar's version"; security review M-B). Hangar's `install.json`
/// carries `version`, `exe` and `appVersion` only: it names no "notes-shared" level, so there is
/// nothing to read yet, and the way Hangar publishes its level is an open question of the ADR.
/// Until it is settled the answer is no, and the notes folder is `refused` with `hangarTooOld`
/// and nothing is offered or synced. Only a development build may say yes, through
/// [`DEV_HANGAR_READY_VAR`], so the rest can be tried.
pub fn hangar_ready(development: bool, switch: Option<&std::ffi::OsStr>) -> bool {
    dev_switch(development, switch)
}

/// [`hangar_ready`] for this build and this environment.
pub fn hangar_ready_here() -> bool {
    hangar_ready(
        DEV_SWITCHES,
        std::env::var_os(DEV_HANGAR_READY_VAR).as_deref(),
    )
}

/// Another place for the notes folder than Hangar's real one, for a development build: below the
/// build's own data folder, so it never touches `com.feoren.hangar\notes` of the installed
/// Hangar. A development build without a data folder gets a folder below the system's temporary
/// folder that nothing creates, so the notes folder is missing there and never the real one. A
/// release build has no other place (the engine ignores one).
pub fn dev_notes_base(dev_data: Option<&Path>) -> NotesBase {
    match dev_data {
        Some(dir) => NotesBase {
            base: dir.join(DEV_NOTES_BASE),
            home: Some(dir.to_path_buf()),
        },
        None => NotesBase {
            base: std::env::temp_dir().join("hangar-drive-dev-notes-base"),
            home: Some(std::env::temp_dir()),
        },
    }
}

/// The base the engine takes for the notes folder: `None` in a release build (Hangar's own place),
/// the development base in a build of `pnpm tauri dev` ([`DEV_SWITCHES`]).
pub fn notes_base_here() -> Option<NotesBase> {
    DEV_SWITCHES.then(|| dev_notes_base(crate::settings::config_dir().as_deref()))
}

/// Retired elsewhere: whether the snapshot lists the notes folder `notes_folder` among the
/// folders deleted for all devices. A folder that left the account's folder list (deleted
/// everywhere on another device) is noted there by the engine while it can still come back.
fn notes_folder_retired(snapshot: &Snapshot, notes_folder: Option<&str>) -> bool {
    notes_folder.is_some_and(|id| snapshot.deleted_folders.iter().any(|f| f.id == id))
}

/// A consent `granted` whose folder the engine no longer syncs: the run ended between the
/// engine's stop and the stored `declined` (a crash, a full disk on the settings file). Left so,
/// Hangar Note would read `active` for a folder that never syncs again. `engine_root` is the
/// engine's answer, `None` when the engine could not be asked: then nothing is concluded.
fn grant_without_root(granted: bool, engine_root: Option<Option<String>>) -> bool {
    granted && matches!(engine_root, Some(None))
}

/// The look as the service gets it: a folder that passed every check is `hangarTooOld` while
/// Hangar is not known to take the scope lock ([`hangar_ready`]); a folder that failed a check
/// keeps its own reason.
fn gate_look(look: FolderLook, hangar_ready: bool) -> FolderLook {
    if hangar_ready || look.state != FolderState::Ok {
        return look;
    }
    FolderLook {
        state: FolderState::HangarTooOld,
        ..look
    }
}

// ---------------------------------------------------------------------------------------------
// What the snapshot says

/// What the server answers about the account without asking the engine thread: the last snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AppView {
    account: AccountState,
    connection: Connection,
    paused: bool,
    /// What changes an `items/status` answer, to report one change once.
    activity: (u64, Option<i64>, bool, bool),
}

impl AppView {
    fn of(snapshot: &Snapshot) -> Self {
        use hangar_drive_sync::api::{Connection as Sync, SetupState};
        let account = match snapshot.setup {
            SetupState::Needed => AccountState::NotSetUp,
            _ if snapshot.warnings.iter().any(|w| {
                matches!(
                    w,
                    Warning::Removed { .. }
                        | Warning::RecoveryPending { .. }
                        | Warning::UpdateRequired { .. }
                )
            }) =>
            {
                AccountState::NeedsAttention
            }
            _ => AccountState::Ready,
        };
        let online = matches!(snapshot.sync.connection, Sync::Online);
        Self {
            account,
            connection: if online {
                Connection::Online
            } else {
                Connection::Offline
            },
            paused: snapshot.sync.pause.is_some(),
            activity: (
                snapshot.sync.pending_files,
                snapshot.sync.last_sync,
                online,
                snapshot.sync.pause.is_some(),
            ),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The backend

/// [`NotesBackend`] over the engine thread and the last snapshot.
pub struct EngineBackend {
    engine: EngineHandle,
    view: Mutex<AppView>,
    /// Hangar is known to take the scope lock ([`hangar_ready`]).
    hangar_ready: bool,
}

impl EngineBackend {
    fn set_view(&self, view: AppView) {
        *lock(&self.view) = view;
    }

    fn new(engine: EngineHandle, hangar_ready: bool) -> Self {
        Self {
            engine,
            hangar_ready,
            view: Mutex::new(AppView {
                account: AccountState::NotSetUp,
                connection: Connection::Online,
                paused: false,
                activity: (0, None, true, false),
            }),
        }
    }
}

fn level_text(level: &Path) -> String {
    // The extended-length prefix is noise for the person.
    let text = level.to_string_lossy();
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
}

fn look_of(look: NotesLook) -> FolderLook {
    let state = match look.state {
        NotesLookState::Ok => FolderState::Ok,
        NotesLookState::Missing => FolderState::Missing,
        NotesLookState::Refused => FolderState::Refused,
    };
    let refusal = look.refusal.map(|info| Refusal {
        kind: match info.reason {
            NotesRefusal::OpenToOthers => RefusalKind::OpenToOthers,
            NotesRefusal::ForeignOwner => RefusalKind::ForeignOwner,
            NotesRefusal::Link => RefusalKind::Link,
            _ => RefusalKind::Other,
        },
        level: info.level.as_deref().map(level_text),
    });
    FolderLook {
        state,
        marker: look.marker,
        path: look.path.as_deref().map(level_text),
        refusal,
    }
}

impl NotesBackend for EngineBackend {
    fn look(&self) -> FolderLook {
        let look = self.engine.query(|core| core.notes_look()).map_or(
            FolderLook {
                state: FolderState::Missing,
                marker: None,
                path: None,
                refusal: None,
            },
            look_of,
        );
        gate_look(look, self.hangar_ready)
    }

    fn account(&self) -> AccountState {
        lock(&self.view).account
    }

    fn connection(&self) -> Connection {
        lock(&self.view).connection
    }

    fn paused(&self) -> bool {
        lock(&self.view).paused
    }

    fn sync_info(&self) -> Option<SyncInfo> {
        let (name, last) = self.engine.query(|core| core.notes_sync_info()).ok()??;
        Some(SyncInfo {
            name,
            last_sync_ms: last.and_then(|ms| u64::try_from(ms).ok()),
        })
    }

    fn account_has_notes_folder(&self) -> bool {
        self.engine
            .query(|core| core.notes_folder().is_some())
            .unwrap_or(false)
    }

    fn attach(&self) -> Result<String, AttachError> {
        // The service attaches only a folder it saw as `ok`, which never happens while Hangar is
        // not known to take the lock; the engine is not asked at all then.
        if !self.hangar_ready {
            return Err(AttachError::FolderNotUsable);
        }
        match self.engine.call(|core| core.attach_notes_folder()) {
            Ok(Ok(id)) => Ok(id),
            Ok(Err(SyncError::ServerMinimumTooLow)) => Err(AttachError::ServerAdmitsOldApps),
            Ok(Err(SyncError::ServerMinimumUnknown)) => Err(AttachError::MinimumUnknown),
            Ok(Err(SyncError::NotesFolderSyncedElsewhere)) => Err(AttachError::SyncedElsewhere),
            Ok(Err(SyncError::Invalid(_))) => Err(AttachError::FolderNotUsable),
            Ok(Err(error)) | Err(error) => Err(AttachError::Engine(error.to_string())),
        }
    }

    fn detach(&self) -> Result<(), String> {
        self.engine
            .call(|core| core.detach_notes_folder())
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())
    }

    fn items(&self, items: &[ItemQuery]) -> Result<Vec<ItemState>, NotActive> {
        let queries: Vec<engine_items::ItemQuery> = items
            .iter()
            .map(|item| engine_items::ItemQuery {
                path: item.path.as_str().to_owned(),
                sha256: hex(&item.sha256),
            })
            .collect();
        answer_items(&queries, |batch| {
            let batch = batch.to_vec();
            self.engine
                .query(move |core| core.notes_items_status(&batch))
                .unwrap_or(Err(ItemStatusError::UnknownFolder))
        })
    }
}

/// The states for `queries`, in order. `ask` is the engine's `items/status` for the notes folder.
///
/// The wire rule of `hangar_drive_local::wire` and the engine's rule differ in one direction:
/// the engine also refuses names no entry of a notes folder can carry (a `:`, a Windows device
/// name, a trailing dot). Such a path passed the wire check, so the request is valid, and the
/// answer for it is `notSynced` with `unknown`: no entry of the folder has that name. The
/// others are answered as asked.
fn answer_items(
    queries: &[engine_items::ItemQuery],
    mut ask: impl FnMut(
        &[engine_items::ItemQuery],
    ) -> Result<Vec<engine_items::ItemStatus>, ItemStatusError>,
) -> Result<Vec<ItemState>, NotActive> {
    let mut states: Vec<Option<ItemState>> = vec![None; queries.len()];
    let mut open: Vec<usize> = Vec::new();
    for (index, query) in queries.iter().enumerate() {
        if engine_items::path_is_valid(&query.path) {
            open.push(index);
        } else {
            states[index] = Some(ItemState::NotSynced(NotSyncedReason::Unknown));
        }
    }
    if !open.is_empty() {
        let batch: Vec<engine_items::ItemQuery> =
            open.iter().map(|&i| queries[i].clone()).collect();
        let answers = ask(&batch).map_err(|_| NotActive)?;
        if answers.len() != batch.len() {
            // A bug of the engine: the server answers `internal` on a count that does not fit.
            return Ok(Vec::new());
        }
        for (&index, answer) in open.iter().zip(answers) {
            states[index] = Some(map_state(answer.state));
        }
    }
    Ok(states
        .into_iter()
        .map(|s| s.unwrap_or(ItemState::NotSynced(NotSyncedReason::Unknown)))
        .collect())
}

fn hex(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn map_direction(direction: engine_items::Direction) -> Direction {
    match direction {
        engine_items::Direction::Up => Direction::Up,
        engine_items::Direction::Down => Direction::Down,
        engine_items::Direction::Both => Direction::Both,
    }
}

fn map_state(state: engine_items::ItemState) -> ItemState {
    use engine_items::ItemState as E;
    match state {
        E::Synced => ItemState::Synced,
        E::Pending { direction } => ItemState::Pending {
            direction: direction.map(map_direction),
        },
        E::Offline { direction } => ItemState::Offline {
            direction: Some(map_direction(direction)),
        },
        E::Paused { reason, direction } => ItemState::Paused {
            reason: match reason {
                engine_items::PauseReason::Paused => PauseReason::Paused,
                engine_items::PauseReason::NeedsAttention => PauseReason::NeedsAttention,
                engine_items::PauseReason::Locked => PauseReason::Locked,
            },
            direction: Some(map_direction(direction)),
        },
        E::Conflict { with } => ItemState::Conflict {
            with: with
                .iter()
                .filter_map(|p| RelPath::new(p.as_str()).ok())
                .collect(),
        },
        E::NotSynced(reason) => ItemState::NotSynced(match reason {
            engine_items::NotSyncedReason::Unknown => NotSyncedReason::Unknown,
            engine_items::NotSyncedReason::Excluded => NotSyncedReason::Excluded,
            engine_items::NotSyncedReason::TooLargeForNotes => NotSyncedReason::TooLargeForNotes,
            engine_items::NotSyncedReason::CannotSync => NotSyncedReason::CannotSync,
            engine_items::NotSyncedReason::NotAFile => NotSyncedReason::NotAFile,
        }),
    }
}

// ---------------------------------------------------------------------------------------------
// Consent in the settings

/// Consent in the settings file.
struct SettingsStore {
    app: AppHandle,
}

impl ConsentStore for SettingsStore {
    fn save(&self, consent: &Consent) -> std::io::Result<()> {
        let shell = self.app.state::<Shell>();
        let previous = std::mem::replace(&mut lock(&shell.settings).notes, consent.clone());
        shell.save_settings().map_err(|error| {
            // The file was not written: the settings in memory go back with the service.
            lock(&shell.settings).notes = previous;
            std::io::Error::other(error.to_string())
        })
    }
}

// ---------------------------------------------------------------------------------------------
// The runtime

/// The notes service and the local server of this run, managed state of the app.
#[derive(Default)]
pub struct Runtime {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    service: Option<Arc<NotesService>>,
    backend: Option<Arc<EngineBackend>>,
    server: Option<LocalServer>,
    last_activity: Option<(u64, Option<i64>, bool, bool)>,
    checked: Option<Instant>,
    /// Consent and the engine's notes root were compared once in this run.
    reconciled: bool,
}

impl Runtime {
    /// The service, once the engine is open.
    pub fn service(&self) -> Option<Arc<NotesService>> {
        lock(&self.inner).service.clone()
    }

    /// Creates the service over the engine; called once when the engine has opened.
    pub fn open(&self, app: &AppHandle, engine: EngineHandle, consent: Consent) {
        let backend = Arc::new(EngineBackend::new(engine, hangar_ready_here()));
        let service = Arc::new(NotesService::new(
            Arc::clone(&backend) as Arc<dyn NotesBackend>,
            Arc::new(SettingsStore { app: app.clone() }),
            consent,
            || u64::try_from(crate::events::now_ms()).unwrap_or(0),
        ));
        let mut inner = lock(&self.inner);
        inner.service = Some(service);
        inner.backend = Some(backend);
    }

    /// A snapshot came: the account, the connection and the pause are read from it, a change of
    /// what an answer depends on is reported to Hangar Note, and the server starts or stops by
    /// its conditions.
    pub fn on_snapshot(&self, snapshot: &Snapshot) {
        let mut inner = lock(&self.inner);
        let (Some(service), Some(backend)) = (inner.service.clone(), inner.backend.clone()) else {
            return;
        };
        let view = AppView::of(snapshot);
        backend.set_view(view);
        // A notes folder retired on another device: this device declines and stops it.
        let retired = !snapshot.deleted_folders.is_empty()
            && notes_folder_retired(snapshot, self.notes_folder_of(&backend).as_deref());
        // Once per run: a consent left `granted` without its folder becomes `declined`.
        let orphaned = !inner.reconciled
            && grant_without_root(
                service.is_granted(),
                backend.engine.query(|core| core.notes_root_id()).ok(),
            );
        inner.reconciled = true;
        let changed = inner.last_activity != Some(view.activity);
        inner.last_activity = Some(view.activity);
        let due = inner
            .checked
            .is_none_or(|at| at.elapsed() >= CONDITIONS_EVERY);
        if due {
            inner.checked = Some(Instant::now());
            let wanted = server_wanted(
                files::note_dir().is_some_and(|dir| files::note_installed(&dir))
                    || dev_switch(DEV_SWITCHES, std::env::var_os(DEV_SERVE_VAR).as_deref()),
                snapshot.account.is_some(),
            );
            match (wanted, inner.server.is_some()) {
                (true, false) => Self::start_server(&mut inner, &service),
                (false, true) => {
                    service.set_sink(None);
                    if let Some(server) = inner.server.take() {
                        server.stop();
                    }
                }
                _ => {}
            }
        }
        drop(inner);
        if retired || orphaned {
            let _ = service.retired();
        }
        service.refresh();
        if changed {
            service.items_changed();
        }
    }

    fn start_server(inner: &mut Inner, service: &Arc<NotesService>) {
        let Some((dir, dir_kind)) = files::contract_dir(
            cfg!(debug_assertions),
            crate::settings::config_dir().as_deref(),
        ) else {
            return;
        };
        let config = hangar_drive_local::ServerConfig {
            dir,
            dir_kind,
            app_version: crate::family::shown_version(env!("CARGO_PKG_VERSION")),
        };
        match LocalServer::start(
            config,
            Arc::clone(service) as Arc<dyn hangar_drive_local::DriveState>,
        ) {
            Ok(server) => {
                service.set_sink(Some(server.events()));
                inner.server = Some(server);
            }
            // Elevated, no randomness, no port: the contract is off and nothing else suffers.
            Err(error) => eprintln!("hangar-drive: the local server did not start: {error}"),
        }
    }

    /// The folder ID of the notes folder this device syncs, asked of the engine.
    fn notes_folder_of(&self, backend: &EngineBackend) -> Option<String> {
        backend.engine.query(|core| core.notes_root_id()).ok()?
    }

    /// The folder ID of the notes folder this device syncs.
    pub fn notes_folder_id(&self) -> Option<String> {
        let backend = lock(&self.inner).backend.clone()?;
        backend.engine.query(|core| core.notes_root_id()).ok()?
    }

    /// Stops the server (the endpoint file goes with it); at exit.
    pub fn stop(&self) {
        let mut inner = lock(&self.inner);
        if let Some(service) = &inner.service {
            service.set_sink(None);
        }
        if let Some(server) = inner.server.take() {
            server.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hangar_drive_sync::item_status::{ItemState as E, ItemStatus};

    #[test]
    fn only_a_grant_the_engine_has_no_folder_for_is_taken_back() {
        let root = || Some(Some("00112233445566778899aabbccddeeff".to_owned()));
        assert!(grant_without_root(true, Some(None)));
        assert!(!grant_without_root(true, root()), "the folder syncs");
        assert!(!grant_without_root(true, None), "the engine did not answer");
        assert!(!grant_without_root(false, Some(None)), "nothing granted");
    }

    fn query(path: &str) -> engine_items::ItemQuery {
        engine_items::ItemQuery {
            path: path.into(),
            sha256: "0".repeat(64),
        }
    }

    #[test]
    fn the_server_starts_only_where_it_serves_a_purpose() {
        assert!(server_wanted(true, true));
        assert!(!server_wanted(false, true), "no Hangar Note");
        assert!(!server_wanted(true, false), "no account");
    }

    /// Owner's decision of 2026-12-06: a development build serves the contract too, with files of
    /// its own, and never in the folder of the installed app.
    #[test]
    fn a_development_build_serves_from_a_folder_of_its_own() {
        let dev_data = Path::new("dev-data");
        let (dev, _) = files::contract_dir(true, Some(dev_data)).unwrap();
        assert!(dev.starts_with(dev_data));
        if let Some((release, _)) = files::contract_dir(false, Some(dev_data)) {
            assert_ne!(dev, release);
            assert!(!release.starts_with(dev_data));
        }
    }

    /// Security review M-B: nothing tells that Hangar takes the scope lock, so the answer is no
    /// everywhere but in a development build that says so.
    #[test]
    fn hangar_counts_as_ready_only_in_a_development_build_that_says_so() {
        let on = std::ffi::OsStr::new("1");
        assert!(!hangar_ready(false, None));
        assert!(!hangar_ready(false, Some(on)), "never in a release build");
        assert!(!hangar_ready(true, None));
        assert!(!hangar_ready(true, Some(std::ffi::OsStr::new("true"))));
        assert!(hangar_ready(true, Some(on)));
    }

    #[test]
    fn a_folder_that_passed_the_checks_is_hangar_too_old_until_hangar_is_ready() {
        let look = |state| FolderLook {
            state,
            marker: Some("m".into()),
            path: Some("p".into()),
            refusal: None,
        };
        assert_eq!(
            gate_look(look(FolderState::Ok), false).state,
            FolderState::HangarTooOld
        );
        assert_eq!(
            gate_look(look(FolderState::Ok), true).state,
            FolderState::Ok
        );
        // A folder that failed a check keeps its own reason.
        for state in [FolderState::Missing, FolderState::Refused] {
            assert_eq!(gate_look(look(state), false).state, state);
        }
    }

    /// The notes folder of a development build is never Hangar's real one.
    #[test]
    fn a_development_build_looks_for_the_notes_folder_below_its_own_data() {
        let dev_data = Path::new("dev-data");
        let base = dev_notes_base(Some(dev_data));
        assert!(base.base.starts_with(dev_data));
        assert_eq!(base.home.as_deref(), Some(dev_data));
        if let Some(real) = dirs::data_local_dir() {
            assert!(!base.base.starts_with(&real));
            let fallback = dev_notes_base(None);
            assert_ne!(fallback.base, real);
        }
        assert_eq!(notes_base_here().is_some(), DEV_SWITCHES);
    }

    /// Security review of step 4: the switches and the development notes base follow Tauri's
    /// `dev` cfg together with debug assertions, never debug assertions alone. Run with
    /// `--features tauri/custom-protocol` (what `tauri build` enables) this test proves that a
    /// build with debug assertions but without `dev` takes none of them.
    #[test]
    fn only_a_tauri_dev_build_takes_the_development_switches() {
        assert_eq!(DEV_SWITCHES, cfg!(dev) && cfg!(debug_assertions));
        assert_eq!(DEV_SWITCHES, tauri::is_dev() && cfg!(debug_assertions));
        let on = Some(std::ffi::OsStr::new("1"));
        assert_eq!(dev_switch(DEV_SWITCHES, on), DEV_SWITCHES);
        assert_eq!(hangar_ready(DEV_SWITCHES, on), DEV_SWITCHES);
        assert_eq!(notes_base_here().is_some(), DEV_SWITCHES);
        #[cfg(not(dev))]
        {
            assert!(!DEV_SWITCHES, "a build of tauri build never takes a switch");
            assert!(notes_base_here().is_none(), "Hangar's own place");
        }
        // A release build ignores the switches whatever their value.
        assert!(!dev_switch(false, on));
        assert!(!hangar_ready(false, on));
    }

    #[test]
    fn a_notes_folder_in_the_deleted_list_is_retired_elsewhere() {
        use hangar_drive_sync::api::{
            Connection, DeletedFolder, Environment, SetupState, SyncSummary,
        };
        let mut snapshot = Snapshot {
            setup: SetupState::Done,
            sync: SyncSummary {
                connection: Connection::Online,
                pause: None,
                pending_files: 0,
                bytes_left: 0,
                last_sync: None,
                last_file: None,
                waiting_metered: 0,
                waiting_reason: None,
                waiting_budget: 0,
            },
            folders: Vec::new(),
            activity: Vec::new(),
            warnings: Vec::new(),
            notices: Vec::new(),
            storage: None,
            account: None,
            remote_folders: Vec::new(),
            deleted_folders: Vec::new(),
            env: Environment { camera: false },
        };
        assert!(!notes_folder_retired(&snapshot, Some("aa")));
        snapshot.deleted_folders.push(DeletedFolder {
            id: "aa".into(),
            name: "Hangar Note".into(),
            days_left: 30,
        });
        assert!(notes_folder_retired(&snapshot, Some("aa")));
        assert!(!notes_folder_retired(&snapshot, Some("bb")));
        assert!(
            !notes_folder_retired(&snapshot, None),
            "no notes folder here"
        );
    }

    /// The rule of the wire and the rule of the engine decide the same where the contract needs
    /// them to: whatever the engine accepts, the wire accepts, so a request that passed the wire
    /// check never fails in the engine; what the wire accepts and the engine refuses is exactly
    /// a name no notes folder entry can carry, and is answered `notSynced` with `unknown`.
    #[test]
    fn the_wire_rule_and_the_engine_rule_agree_where_it_matters() {
        let accepted_by_both = [
            "general/Einkauf.md",
            "3f2a9c0e5b7d41e8a6c4f0b2d9e1a7c3/Plan.md",
            "general/.trash/trash.json",
            "general/Ünïcode näme.md",
            "a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p",
        ];
        let refused_by_both = [
            "",
            "/general/a.md",
            "general\\a.md",
            "general//a.md",
            "general/./a.md",
            "general/../a.md",
            "C:/Windows/a.md",
            "general/a\u{0}b.md",
            "general/a\tb.md",
            "a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/q",
        ];
        // A `:` is refused on every platform; the names of Windows are refused by the listing of
        // Windows only (`localfs::name_problem`).
        let mut engine_only_refuses = vec!["general/a:b.md", "general/Plan.md:Zone.Identifier"];
        if cfg!(windows) {
            engine_only_refuses.extend(["general/CON.md", "general/AUX", "general/trailing."]);
        }
        for path in accepted_by_both {
            assert!(RelPath::new(path).is_ok(), "{path}");
            assert!(engine_items::path_is_valid(path), "{path}");
        }
        for path in refused_by_both {
            assert!(RelPath::new(path).is_err(), "{path:?}");
            assert!(!engine_items::path_is_valid(path), "{path:?}");
        }
        for path in engine_only_refuses.iter().copied() {
            assert!(RelPath::new(path).is_ok(), "the wire admits {path}");
            assert!(
                !engine_items::path_is_valid(path),
                "the engine refuses {path}"
            );
        }
        // The engine never accepts what the wire refuses (over every path of the lists).
        for path in accepted_by_both
            .iter()
            .chain(&refused_by_both)
            .chain(engine_only_refuses.iter())
        {
            assert!(
                !engine_items::path_is_valid(path) || RelPath::new(*path).is_ok(),
                "{path:?}"
            );
        }
    }

    #[test]
    fn a_name_no_entry_can_carry_is_unknown_and_the_others_are_asked_in_order() {
        let queries = [
            query("general/a.md"),
            query("general/a:b.md"),
            query("general/c.md"),
        ];
        let mut asked: Vec<Vec<String>> = Vec::new();
        let states = answer_items(&queries, |batch| {
            asked.push(batch.iter().map(|q| q.path.clone()).collect());
            Ok(batch
                .iter()
                .enumerate()
                .map(|(i, q)| ItemStatus {
                    path: q.path.clone(),
                    state: if i == 0 {
                        E::Synced
                    } else {
                        E::Pending { direction: None }
                    },
                })
                .collect())
        })
        .unwrap();
        assert_eq!(
            asked,
            vec![vec!["general/a.md".to_owned(), "general/c.md".to_owned()]]
        );
        assert_eq!(
            states,
            vec![
                ItemState::Synced,
                ItemState::NotSynced(NotSyncedReason::Unknown),
                ItemState::Pending { direction: None },
            ]
        );
        // Only such names: the engine is not asked at all.
        let none = answer_items(&[query("general/a:b.md")], |_| panic!("not asked")).unwrap();
        assert_eq!(none, vec![ItemState::NotSynced(NotSyncedReason::Unknown)]);
    }

    #[test]
    fn a_folder_the_engine_does_not_know_is_not_active() {
        let result = answer_items(&[query("general/a.md")], |_| {
            Err(ItemStatusError::UnknownFolder)
        });
        assert_eq!(result, Err(NotActive));
    }
}
