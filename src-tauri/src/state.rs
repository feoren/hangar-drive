//! What the shell keeps between commands: the engine handle, its settings file, the recovery
//! code on screen, open pairing links, the newest snapshot and the notification policy.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use hangar_drive_sync::api::Snapshot;
use hangar_drive_sync::engine::{EngineCore, EngineHandle};
use hangar_drive_sync::error::SyncError;

use crate::commands::PickPurpose;
use crate::documents::ShownCode;
use crate::error::CommandError;
use crate::folder_location::Proposal;
use crate::notifications::Policy;
use crate::settings::Stored;

/// Pairing links kept for "copy link" (ux-concept 5); older offers fall out.
const MAX_OFFERS: usize = 8;
/// Folder places the window holds a token for; older ones fall out.
const MAX_PLACES: usize = 32;

/// The writes of the settings file. Every command changes the settings under their lock and then
/// writes a copy on a blocking thread; two quick changes could write their copies in either order,
/// and the older one would land last (security review 0.2.0, low finding). So each copy is
/// numbered when it is taken, under the settings lock, and never written over a newer one: one
/// write at a time, which also keeps two writes off the one temporary file.
#[derive(Debug, Default)]
struct SettingsWrites {
    /// The number of the last copy taken.
    taken: AtomicU64,
    /// The number of the copy the file holds.
    written: Mutex<u64>,
}

impl SettingsWrites {
    /// Writes copy `number` unless the file holds a newer one already.
    fn write(&self, path: &Path, stored: &Stored, number: u64) -> std::io::Result<()> {
        let mut written = lock(&self.written);
        if number < *written {
            return Ok(());
        }
        stored.save(path)?;
        *written = number;
        Ok(())
    }
}

/// Folder places the backend chose (a picked folder, the proposed default, the proposed place
/// of an account folder), each behind a random token (security review L2). The window only ever
/// hands back a token, so a compromised page cannot make the backend sync, create or count a
/// path of its own choosing.
#[derive(Debug, Default)]
pub struct Places(Mutex<Vec<(String, Place)>>);

/// A place behind a token: one the person picked in the folder dialog for a purpose, which the
/// token keeps (security review 2026-12-03, L2), or one the app proposed, which is created as a
/// new folder before it syncs (`folder_location::create`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Picked { path: PathBuf, purpose: PickPurpose },
    Proposed(Proposal),
}

impl Place {
    pub fn path(&self) -> &Path {
        match self {
            Self::Picked { path, .. } => path,
            Self::Proposed(proposal) => proposal.path(),
        }
    }
}

impl Places {
    /// A new token for `path`, a folder picked in the folder dialog for `purpose`.
    pub fn issue(&self, path: PathBuf, purpose: PickPurpose) -> Result<String, CommandError> {
        self.issue_place(Place::Picked { path, purpose })
    }

    /// A new token for a place the app proposes.
    pub fn issue_proposal(&self, proposal: Proposal) -> Result<String, CommandError> {
        self.issue_place(Place::Proposed(proposal))
    }

    fn issue_place(&self, place: Place) -> Result<String, CommandError> {
        use hangar_drive_crypto::Entropy as _;
        let mut bytes = [0u8; 16];
        hangar_drive_crypto::OsEntropy
            .fill(&mut bytes)
            .map_err(|_| CommandError::unexpected("no randomness for a folder token"))?;
        let token = hangar_drive_protocol::ids::base64url(&bytes);
        let mut places = lock(&self.0);
        places.push((token.clone(), place));
        let excess = places.len().saturating_sub(MAX_PLACES);
        places.drain(..excess);
        Ok(token)
    }

    /// The place behind `token`.
    pub fn place(&self, token: &str) -> Result<Place, CommandError> {
        lock(&self.0)
            .iter()
            .find(|(t, _)| t == token)
            .map(|(_, p)| p.clone())
            .ok_or_else(|| CommandError::invalid("unknown folder token"))
    }

    /// The path behind `token`.
    pub fn path(&self, token: &str) -> Result<PathBuf, CommandError> {
        self.place(token).map(|place| place.path().to_path_buf())
    }

    /// The place behind `token`, which is used up.
    pub fn take(&self, token: &str) -> Result<Place, CommandError> {
        let mut places = lock(&self.0);
        let at = places
            .iter()
            .position(|(t, _)| t == token)
            .ok_or_else(|| CommandError::invalid("unknown folder token"))?;
        Ok(places.remove(at).1)
    }
}

/// The engine handle, filled once the engine opened. The engine opens off the setup path
/// (lib.rs), so a slow disk or keychain never holds back the window and the tray; a command
/// that needs the engine before then waits for it on a blocking thread.
#[derive(Default)]
pub struct EngineSlot {
    engine: Mutex<Option<Result<EngineHandle, String>>>,
    opened: Condvar,
}

impl EngineSlot {
    /// Fills the slot once; a later value is ignored, so the guard that reports a vanished
    /// opener never overwrites a real result.
    pub fn set(&self, engine: Result<EngineHandle, String>) {
        let mut slot = lock(&self.engine);
        if slot.is_none() {
            *slot = Some(engine);
            self.opened.notify_all();
        }
    }

    /// The engine, waiting until it opened or failed to. Blocks: call it off the async workers.
    pub fn wait(&self) -> Result<EngineHandle, String> {
        let mut slot = lock(&self.engine);
        loop {
            if let Some(engine) = slot.as_ref() {
                return engine.clone();
            }
            slot = self
                .opened
                .wait(slot)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    /// Why the engine did not start, once that is known; `None` while it opens or after it did.
    pub fn error(&self) -> Option<String> {
        lock(&self.engine)
            .as_ref()
            .and_then(|engine| engine.as_ref().err().cloned())
    }
}

/// Fills an [`EngineSlot`] with an error if the opener ends without filling it (a panic on the
/// way), so no command waits forever.
pub struct OpenGuard(pub Arc<EngineSlot>);

impl Drop for OpenGuard {
    fn drop(&mut self) {
        self.0.set(Err("the engine opener ended".into()));
    }
}

pub struct Shell {
    engine: Arc<EngineSlot>,
    /// A "sync now" waits for the engine on a blocking thread; while one does, another adds
    /// nothing.
    nudging: Arc<AtomicBool>,
    /// A "sync now" asked to let the held large files go; the next engine call of a nudge
    /// takes it.
    release: Arc<AtomicBool>,
    pub tz_offset_minutes: i32,
    pub settings_path: Option<PathBuf>,
    pub settings: Mutex<Stored>,
    settings_writes: Arc<SettingsWrites>,
    pub shown: Mutex<Option<ShownCode>>,
    offers: Mutex<Vec<(String, String)>>,
    /// The device name chosen before the device belongs to an account (pairing, recovery).
    pub device_name: Mutex<Option<String>>,
    pub snapshot: Mutex<Option<Snapshot>>,
    pub policy: Mutex<Policy>,
    /// A file dialog is open; a second one waits for nothing and is refused as busy.
    pub dialog_open: AtomicBool,
    /// Taken while the files below generated directories are counted off the engine thread
    /// (`count_generated`): counts walk the disk one at a time, a second waits for the first, so
    /// asking again and again never walks it more than once at once (security re-check N-new-1).
    /// The async lock lets a waiting count hold no blocking thread.
    pub counting: tauri::async_runtime::Mutex<()>,
    /// Counts clipboard writes, so a delayed clear never removes what was copied after it.
    pub clipboard_writes: Arc<AtomicU64>,
    /// The code or link last copied, cleared from the clipboard before the app ends (security
    /// review LOW 2).
    pub clipboard_secret: crate::clipboard::HeldSecret,
    /// Folder places behind tokens (security review L2).
    pub places: Places,
}

/// Locks a mutex; a poisoned lock still holds a usable value for the shell's plain data.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Shell {
    /// A shell with an engine that already opened (or failed to), for tests.
    #[cfg(test)]
    pub fn new(
        engine: Result<EngineHandle, String>,
        tz_offset_minutes: i32,
        settings_path: Option<PathBuf>,
        settings: Stored,
    ) -> Self {
        let shell = Self::starting(tz_offset_minutes, settings_path, settings);
        shell.engine.set(engine);
        shell
    }

    /// A shell whose engine is still opening; the opener fills [`Shell::engine_slot`].
    pub fn starting(
        tz_offset_minutes: i32,
        settings_path: Option<PathBuf>,
        settings: Stored,
    ) -> Self {
        Self {
            engine: Arc::default(),
            nudging: Arc::new(AtomicBool::new(false)),
            release: Arc::new(AtomicBool::new(false)),
            tz_offset_minutes,
            settings_path,
            settings: Mutex::new(settings),
            settings_writes: Arc::default(),
            shown: Mutex::new(None),
            offers: Mutex::new(Vec::new()),
            device_name: Mutex::new(None),
            snapshot: Mutex::new(None),
            policy: Mutex::new(Policy::default()),
            dialog_open: AtomicBool::new(false),
            counting: tauri::async_runtime::Mutex::new(()),
            clipboard_writes: Arc::new(AtomicU64::new(0)),
            clipboard_secret: crate::clipboard::HeldSecret::default(),
            places: Places::default(),
        }
    }

    /// Why the engine did not start, for the error report.
    pub fn engine_error(&self) -> Option<String> {
        self.engine.error()
    }

    /// Where the opener puts the engine.
    pub fn engine_slot(&self) -> Arc<EngineSlot> {
        Arc::clone(&self.engine)
    }

    /// The language of the backend texts: the chosen one, or the system's.
    pub fn language(&self) -> &'static str {
        let chosen = lock(&self.settings).language.clone();
        language_of(&chosen)
    }

    /// Runs `command` on the engine thread, off the main thread, and flattens both errors.
    pub async fn engine<T: Send + 'static>(
        &self,
        command: impl FnOnce(&mut EngineCore) -> Result<T, SyncError> + Send + 'static,
    ) -> Result<T, CommandError> {
        let slot = Arc::clone(&self.engine);
        tauri::async_runtime::spawn_blocking(move || {
            let handle = slot.wait().map_err(not_started)?;
            handle
                .call(command)
                .map_err(CommandError::from)?
                .map_err(CommandError::from)
        })
        .await
        .map_err(|e| CommandError::unexpected(e.to_string()))?
    }

    /// Lets the engine run a pass now without waiting for it: every command is followed by one
    /// pass of its control loop, and the window learns the outcome from the events. During a
    /// long round the engine answers only between slices of work, so waiting here would keep
    /// the button busy that long; a nudge while one is under way adds nothing.
    pub fn nudge(&self) -> Result<(), CommandError> {
        if let Some(error) = self.engine.error() {
            return Err(not_started(error));
        }
        if self.nudging.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let slot = Arc::clone(&self.engine);
        let nudging = Arc::clone(&self.nudging);
        let release = Arc::clone(&self.release);
        drop(tauri::async_runtime::spawn_blocking(move || loop {
            let Ok(handle) = slot.wait() else {
                // No engine: nothing to let go either.
                nudging.store(false, Ordering::SeqCst);
                break;
            };
            let taken = Arc::clone(&release);
            let _ = handle.call(move |core| {
                // Both buttons ask the server at once, also below its minimum app version.
                core.ask_server_now();
                if taken.swap(false, Ordering::SeqCst) {
                    core.release_held_transfers();
                }
            });
            nudging.store(false, Ordering::SeqCst);
            // A "sync now" that came after the call took the flag found this nudge busy and
            // added nothing: one more call for it, unless a new nudge took over.
            if !release.load(Ordering::SeqCst) || nudging.swap(true, Ordering::SeqCst) {
                break;
            }
        }));
        Ok(())
    }

    /// "Sync now": the held large files go in the next pass, whatever the network and the
    /// energy saver say, and the pass starts at once ([`Shell::nudge`]).
    pub fn sync_now(&self) -> Result<(), CommandError> {
        self.release.store(true, Ordering::SeqCst);
        self.nudge()
    }

    /// Whether a release of "sync now" still waits for the engine (for tests).
    #[cfg(test)]
    pub fn release_pending(&self) -> bool {
        self.release.load(Ordering::SeqCst)
    }

    /// Whether a nudge still waits for the engine (for tests of the coalescing).
    #[cfg(test)]
    pub fn nudge_pending(&self) -> bool {
        self.nudging.load(Ordering::SeqCst)
    }

    pub fn remember_offer(&self, id: String, link: String) {
        let mut offers = lock(&self.offers);
        offers.retain(|(i, _)| *i != id);
        offers.push((id, link));
        let excess = offers.len().saturating_sub(MAX_OFFERS);
        offers.drain(..excess);
    }

    pub fn offer_link(&self, id: &str) -> Option<String> {
        lock(&self.offers)
            .iter()
            .find(|(i, _)| i == id)
            .map(|(_, l)| l.clone())
    }

    /// A copy of the settings to write, with its number in the order of the changes.
    fn settings_copy(&self) -> (Stored, u64) {
        let settings = lock(&self.settings);
        let number = self.settings_writes.taken.fetch_add(1, Ordering::SeqCst) + 1;
        (settings.clone(), number)
    }

    pub fn save_settings(&self) -> Result<(), CommandError> {
        let Some(path) = &self.settings_path else {
            return Err(CommandError::unexpected("no config folder"));
        };
        let (stored, number) = self.settings_copy();
        self.settings_writes
            .write(path, &stored, number)
            .map_err(CommandError::from)
    }

    /// [`Shell::save_settings`] for a command: the file is written on a blocking thread from a
    /// copy taken now, so the async workers never wait on the disk.
    pub async fn save_settings_off_thread(&self) -> Result<(), CommandError> {
        let Some(path) = self.settings_path.clone() else {
            return Err(CommandError::unexpected("no config folder"));
        };
        let (stored, number) = self.settings_copy();
        let writes = Arc::clone(&self.settings_writes);
        tauri::async_runtime::spawn_blocking(move || writes.write(&path, &stored, number))
            .await
            .map_err(|e| CommandError::unexpected(e.to_string()))?
            .map_err(CommandError::from)
    }
}

fn not_started(error: String) -> CommandError {
    CommandError::unexpected(format!("the sync engine did not start: {error}"))
}

/// The language of a choice of the settings: `system` asks the OS.
pub fn language_of(choice: &str) -> &'static str {
    if choice == "system" {
        crate::texts::resolve(&crate::platform::os_language().unwrap_or_default())
    } else {
        crate::texts::resolve(choice)
    }
}

/// While it lives, the shell's one file dialog is open.
#[derive(Debug)]
pub struct DialogGuard<'a>(&'a AtomicBool);

impl<'a> DialogGuard<'a> {
    pub fn enter(flag: &'a AtomicBool) -> Result<Self, CommandError> {
        if flag.swap(true, Ordering::SeqCst) {
            return Err(CommandError::busy("a dialog is open"));
        }
        Ok(Self(flag))
    }
}

impl Drop for DialogGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Pairing links by offer id, newest last (for tests of the bound).
#[cfg(test)]
pub fn offers_of(shell: &Shell) -> std::collections::BTreeMap<String, String> {
    lock(&shell.offers).iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell() -> Shell {
        Shell::new(Err("not started".into()), 0, None, Stored::default())
    }

    fn settings_file(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir.join(crate::settings::FILE_NAME)
    }

    // Security review 0.2.0, low: of two quick changes, the copy of the first may reach the disk
    // after the copy of the second; the file still keeps the second.
    #[test]
    fn an_older_copy_of_the_settings_never_overwrites_a_newer_one() {
        let path = settings_file("settings-order");
        let shell = Shell::new(
            Err("not started".into()),
            0,
            Some(path.clone()),
            Stored::default(),
        );
        lock(&shell.settings).recovery_reminded_ms = Some(1);
        let (older, first) = shell.settings_copy();
        lock(&shell.settings).recovery_reminded_ms = Some(2);
        let (newer, second) = shell.settings_copy();
        shell.settings_writes.write(&path, &newer, second).unwrap();
        shell.settings_writes.write(&path, &older, first).unwrap();
        assert_eq!(Stored::load(&path).recovery_reminded_ms, Some(2));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    // Many saves at once, as from quick clicks: none fails on the shared temporary file, and the
    // file ends with the last change.
    #[test]
    fn saves_at_once_end_with_the_last_change() {
        let path = settings_file("settings-at-once");
        let shell = Arc::new(Shell::new(
            Err("not started".into()),
            0,
            Some(path.clone()),
            Stored::default(),
        ));
        let threads: Vec<_> = (1..=16)
            .map(|i| {
                let shell = Arc::clone(&shell);
                std::thread::spawn(move || {
                    lock(&shell.settings).recovery_reminded_ms = Some(i);
                    tauri::async_runtime::block_on(shell.save_settings_off_thread())
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap().unwrap();
        }
        assert_eq!(
            Stored::load(&path).recovery_reminded_ms,
            lock(&shell.settings).recovery_reminded_ms
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn offers_are_bounded_and_found_by_id() {
        let shell = shell();
        for i in 0..10 {
            shell.remember_offer(format!("o{i}"), format!("hangar-drive://pair#{i}"));
        }
        assert_eq!(offers_of(&shell).len(), MAX_OFFERS);
        assert_eq!(shell.offer_link("o0"), None);
        assert_eq!(
            shell.offer_link("o9").as_deref(),
            Some("hangar-drive://pair#9")
        );
    }

    #[test]
    fn one_dialog_at_a_time() {
        let shell = shell();
        let first = DialogGuard::enter(&shell.dialog_open).unwrap();
        assert_eq!(
            DialogGuard::enter(&shell.dialog_open).unwrap_err().code,
            "busy"
        );
        drop(first);
        assert!(DialogGuard::enter(&shell.dialog_open).is_ok());
    }

    #[test]
    fn without_an_engine_commands_fail_cleanly() {
        let shell = shell();
        let result = tauri::async_runtime::block_on(shell.engine(|core| Ok(core.snapshot())));
        let error = result.unwrap_err();
        assert_eq!(error.code, "unexpected");
        assert!(error.message.contains("did not start"));
        assert_eq!(shell.engine_error().as_deref(), Some("not started"));
        assert!(
            shell.nudge().is_err(),
            "a nudge says the engine did not start"
        );
    }

    // The window and the tray come up before the engine opened: a command waits for the
    // engine, and the opener's result reaches it.
    #[test]
    fn commands_wait_for_an_engine_that_still_opens() {
        let shell = Shell::starting(0, None, Stored::default());
        assert_eq!(shell.engine_error(), None, "nothing known while it opens");
        let slot = shell.engine_slot();
        let opener = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            slot.set(Err("no keychain".into()));
        });
        let result = tauri::async_runtime::block_on(shell.engine(|core| Ok(core.snapshot())));
        opener.join().unwrap();
        assert!(result.unwrap_err().message.contains("no keychain"));
        assert_eq!(shell.engine_error().as_deref(), Some("no keychain"));
    }

    #[test]
    fn an_opener_that_vanishes_ends_the_wait() {
        let shell = Shell::starting(0, None, Stored::default());
        drop(OpenGuard(shell.engine_slot()));
        assert_eq!(
            shell.engine_error().as_deref(),
            Some("the engine opener ended")
        );
        // A later result does not replace the first one.
        shell.engine_slot().set(Err("later".into()));
        assert_eq!(
            shell.engine_error().as_deref(),
            Some("the engine opener ended")
        );
    }

    // "Sync now" returns at once; clicks while one waits for the engine add nothing.
    #[test]
    fn nudges_return_at_once_and_coalesce() {
        let shell = Shell::starting(0, None, Stored::default());
        assert!(shell.nudge().is_ok());
        assert!(shell.nudge_pending());
        assert!(shell.nudge().is_ok());
        shell.engine_slot().set(Err("stopped".into()));
        let started = std::time::Instant::now();
        while shell.nudge_pending() && started.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!shell.nudge_pending(), "the waiting nudge ended");
    }

    #[test]
    fn folder_tokens_name_only_backend_places() {
        let shell = shell();
        let token = shell
            .places
            .issue(PathBuf::from("C:\\Users\\a\\Docs"), PickPurpose::New)
            .unwrap();
        assert_eq!(token.len(), 22);
        // The purpose stays with the token (L2).
        assert_eq!(
            shell.places.place(&token).unwrap(),
            Place::Picked {
                path: PathBuf::from("C:\\Users\\a\\Docs"),
                purpose: PickPurpose::New
            }
        );
        assert_eq!(
            shell.places.path(&token).unwrap(),
            PathBuf::from("C:\\Users\\a\\Docs")
        );
        assert!(
            shell.places.path("C:\\Windows").is_err(),
            "a path is no token"
        );
        assert!(shell.places.take(&token).is_ok());
        assert!(shell.places.take(&token).is_err(), "used up");
        let first = shell
            .places
            .issue(PathBuf::from("a"), PickPurpose::New)
            .unwrap();
        for i in 0..MAX_PLACES {
            shell
                .places
                .issue(PathBuf::from(format!("p{i}")), PickPurpose::New)
                .unwrap();
        }
        assert!(shell.places.path(&first).is_err(), "older tokens fall out");
        // A proposal stays a proposal behind its token, so it is created as a new folder.
        let proposal = Proposal::Default(PathBuf::from("Hangar Drive"));
        let token = shell.places.issue_proposal(proposal.clone()).unwrap();
        assert_eq!(
            shell.places.place(&token).unwrap(),
            Place::Proposed(proposal)
        );
        assert_eq!(
            shell.places.path(&token).unwrap(),
            PathBuf::from("Hangar Drive")
        );
    }
}
