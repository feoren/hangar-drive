//! Attaching the notes folder in the engine (ADR 0003, sections 4 to 6): the minimum version
//! gate before the account's notes folder is created, joining one the account has, the check
//! at every start, what stopping or retiring does to the folder's state, and the identity
//! check between the check and the open of the root.
//!
//! The notes folder lies below `tests/.tmp/` through the debug-only base of
//! [`NotesBase`]; the engine runs on the in-memory server and a real [`LocalFs`], so the root
//! marker and the swap of a level are real.

// The base override exists only in builds with debug assertions (I6).
#![cfg(debug_assertions)]

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use hangar_drive_protocol::ids::{base64url, DeviceId};
use hangar_drive_protocol::version::AppVersion;
use hangar_drive_sync::api::{ApiResult, FolderStatus, StopReasonApi};
use hangar_drive_sync::engine::{
    EngineCore, EnginePorts, EngineSettings, NotesLookState, NOTES_FOLDER_NAME,
};
use hangar_drive_sync::error::SyncError;
use hangar_drive_sync::folder::marker_path;
use hangar_drive_sync::localfs::LocalFs;
use hangar_drive_sync::memory::{
    ManualClock, MemServer, MemStore, SeededRandom, ServerState, SharedKeychain,
};
use hangar_drive_sync::ports::FileSystem;
use hangar_drive_sync::roots::notes::{NotesBase, NotesRefusal, APP_DIR, NOTES_DIR};
use hangar_drive_sync::scratch::ScratchDir;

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

/// Owned by this user and writable by nobody else; the scratch directory itself may inherit
/// wider rights (a data drive on Windows grants Authenticated Users modify).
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

#[cfg(unix)]
fn make_private(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

/// Lets other users write to `path`.
#[cfg(windows)]
fn open_to_others(path: &Path) {
    icacls(path, &["/grant", "*S-1-5-4:(OI)(CI)M"]);
}

#[cfg(unix)]
fn open_to_others(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o777)).unwrap();
}

/// What runs once before the factory opens a root.
type BeforeOpen = Rc<RefCell<Option<Box<dyn FnOnce()>>>>;

/// One device: an engine whose stores outlive it, so a restart is a new engine over the same
/// ones.
struct Rig {
    dir: ScratchDir,
    base: PathBuf,
    shared: Rc<RefCell<ServerState>>,
    store: MemStore,
    keychain: SharedKeychain,
    clock: ManualClock,
    /// Run once, right before the factory opens a root, then disarmed.
    before_open: BeforeOpen,
    /// Run once, right after the factory opened a root, then disarmed.
    after_open: BeforeOpen,
}

impl Rig {
    fn new(tag: &str) -> Rig {
        let dir = ScratchDir::new(tag);
        let base = dir.join("base");
        std::fs::create_dir_all(&base).unwrap();
        make_private(&base);
        Rig {
            dir,
            base,
            shared: MemServer::new_shared(),
            store: MemStore::default(),
            keychain: SharedKeychain::default(),
            clock: ManualClock::at(1_795_651_200_000),
            before_open: Rc::default(),
            after_open: Rc::default(),
        }
    }

    fn notes_dir(&self) -> PathBuf {
        self.base.join(APP_DIR).join(NOTES_DIR)
    }

    /// Hangar's notes folder, as Hangar would have made it.
    fn make_notes_folder(&self) {
        std::fs::create_dir_all(self.notes_dir()).unwrap();
    }

    fn start(&self, granted: bool) -> EngineCore {
        let server = Rc::clone(&self.shared);
        let hook = Rc::clone(&self.before_open);
        let after = Rc::clone(&self.after_open);
        let ports = EnginePorts {
            store: Box::new(self.store.clone()),
            keychain: Box::new(self.keychain.clone()),
            clock: Box::new(self.clock.clone()),
            entropy: Box::new(SeededRandom::new(5)),
            fs: Box::new(move |path: &Path| {
                if let Some(run) = hook.borrow_mut().take() {
                    run();
                }
                let fs = LocalFs::new(path)?;
                if let Some(run) = after.borrow_mut().take() {
                    run();
                }
                Ok((Box::new(fs) as Box<dyn FileSystem>, None))
            }),
            server: Box::new(move |config, identity| {
                let device = identity.map_or(DeviceId::from_bytes([0; 16]), |i| i.device);
                Ok(Box::new(MemServer::connect_pinned(&server, device, config.pin)) as Box<_>)
            }),
            roots: Box::new(|path: &Path, _existing: &[PathBuf]| Ok(path.to_path_buf())),
        };
        let settings = EngineSettings {
            notes_granted: granted,
            notes_base: Some(NotesBase {
                base: self.base.clone(),
                home: Some(self.dir.to_path_buf()),
            }),
            ..EngineSettings::default()
        };
        EngineCore::open(ports, settings).unwrap()
    }

    /// A new account on a started engine, through the setup.
    fn account(&self) -> EngineCore {
        let mut engine = self.start(false);
        let link = format!("http://localhost:8080/join#{}", base64url(&[9; 16]));
        let ApiResult::Ok(code) = engine.begin_account(&link, "Laptop").unwrap() else {
            panic!("begin");
        };
        let group = code.groups[code.check_group as usize - 1].clone();
        assert!(engine.confirm_recovery_group(&group).unwrap());
        engine
    }

    fn set_minimum(&self, minimum: Option<AppVersion>) {
        self.shared.borrow_mut().minimum_client_version = minimum;
    }

    fn folders_on_server(&self, engine: &EngineCore) -> usize {
        engine.snapshot().folders.len() + engine.snapshot().remote_folders.len()
    }
}

const GATE: AppVersion = AppVersion::new(0, 3, 0);

fn marker_on_disk(notes: &Path) -> Option<String> {
    let fs = LocalFs::new(notes).ok()?;
    let mut buf = [0u8; 64];
    let n = fs.read_at(&marker_path(), 0, &mut buf).ok()?;
    (n > 0).then(|| String::from_utf8_lossy(&buf[..n]).into_owned())
}

fn assert_nothing_created(rig: &Rig, engine: &EngineCore) {
    assert_eq!(engine.notes_root_id(), None, "no notes root");
    assert_eq!(engine.notes_folder(), None, "no folder in the account");
    assert_eq!(rig.folders_on_server(engine), 0);
    assert!(
        !rig.notes_dir().join(".hangar-drive").exists(),
        "no marker, nothing in the folder"
    );
}

#[test]
fn without_a_minimum_version_nothing_is_created() {
    let rig = Rig::new("attach-no-minimum");
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(None);
    let error = engine.attach_notes_folder().unwrap_err();
    assert!(matches!(error, SyncError::ServerMinimumTooLow), "{error:?}");
    assert_nothing_created(&rig, &engine);
}

#[test]
fn a_minimum_below_the_first_profile_version_creates_nothing() {
    let rig = Rig::new("attach-minimum-low");
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(Some(AppVersion::new(0, 2, 2)));
    let error = engine.attach_notes_folder().unwrap_err();
    assert!(matches!(error, SyncError::ServerMinimumTooLow), "{error:?}");
    assert_nothing_created(&rig, &engine);
}

#[test]
fn a_health_check_that_fails_is_a_minimum_that_is_not_known() {
    let rig = Rig::new("attach-minimum-unknown");
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(Some(GATE));
    rig.shared.borrow_mut().health_fails = true;
    let error = engine.attach_notes_folder().unwrap_err();
    assert!(
        matches!(error, SyncError::ServerMinimumUnknown),
        "not `too low` and not an engine failure: {error:?}"
    );
    assert_nothing_created(&rig, &engine);
}

#[test]
fn at_the_first_profile_version_the_folder_is_created_with_the_profile_and_a_marker() {
    let rig = Rig::new("attach-minimum-ok");
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(Some(GATE));
    let id = engine.attach_notes_folder().expect("attached");
    assert_eq!(engine.notes_root_id().as_deref(), Some(id.as_str()));
    assert_eq!(
        engine.notes_folder().map(|f| f.to_hex()).as_deref(),
        Some(id.as_str()),
        "the account lists it with the notes profile"
    );
    assert_eq!(
        marker_on_disk(&rig.notes_dir()).as_deref(),
        Some(id.as_str())
    );
    let folder = &engine.snapshot().folders[0];
    assert_eq!(folder.name, NOTES_FOLDER_NAME);
    assert_eq!(folder.id, id);
}

#[test]
fn a_notes_folder_the_account_has_is_joined_without_the_gate() {
    let rig = Rig::new("attach-join");
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(Some(GATE));
    let created = engine.attach_notes_folder().expect("created");
    // This device lets go of it; the account keeps it. The server's minimum is not set now.
    engine.detach_notes_folder().expect("detached");
    rig.set_minimum(None);
    let joined = engine.attach_notes_folder().expect("joined");
    assert_eq!(joined, created, "the same folder, not a second one");
    assert_eq!(engine.notes_root_id().as_deref(), Some(created.as_str()));
}

#[test]
fn a_missing_notes_folder_is_not_usable_and_nothing_is_created() {
    let rig = Rig::new("attach-missing");
    let mut engine = rig.account();
    rig.set_minimum(Some(GATE));
    let error = engine.attach_notes_folder().unwrap_err();
    assert!(matches!(error, SyncError::Invalid(_)), "{error:?}");
    assert_nothing_created(&rig, &engine);
    assert!(!rig.base.join(APP_DIR).exists(), "no level was made");
}

#[test]
fn the_look_tells_ok_missing_and_refused_with_the_level() {
    let rig = Rig::new("attach-look");
    let engine = rig.start(false);
    assert_eq!(engine.notes_look().state, NotesLookState::Missing);

    rig.make_notes_folder();
    let look = engine.notes_look();
    assert_eq!(look.state, NotesLookState::Ok);
    assert!(look.path.is_some());
    assert_eq!(look.marker, None, "no marker before the folder is synced");

    // The level `com.feoren.hangar` is writable by others: refused, naming that level.
    open_to_others(&rig.base.join(APP_DIR));
    let look = engine.notes_look();
    assert_eq!(look.state, NotesLookState::Refused);
    let refusal = look.refusal.expect("a refusal");
    assert_eq!(refusal.reason, NotesRefusal::OpenToOthers);
    assert_eq!(
        refusal.level.as_deref(),
        Some(rig.base.join(APP_DIR).as_path())
    );
}

#[test]
fn after_a_restart_without_consent_the_folder_stops_as_missing() {
    let rig = Rig::new("attach-restart");
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(Some(GATE));
    let id = engine.attach_notes_folder().expect("attached");
    drop(engine);

    // The consent is not stored: the root never opens, whatever the folder on disk is.
    let engine = rig.start(false);
    assert_eq!(engine.notes_root_id().as_deref(), Some(id.as_str()));
    let folder = &engine.snapshot().folders[0];
    assert!(matches!(
        folder.status,
        FolderStatus::Stopped {
            reason: StopReasonApi::Missing
        }
    ));
    drop(engine);

    // With the consent it opens again.
    let engine = rig.start(true);
    assert!(!matches!(
        engine.snapshot().folders[0].status,
        FolderStatus::Stopped { .. }
    ));
}

#[test]
fn the_notes_folder_is_never_moved() {
    let rig = Rig::new("attach-relocate");
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(Some(GATE));
    let id = engine.attach_notes_folder().expect("attached");
    let elsewhere = rig.dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let error = engine
        .relocate_folder(&id, elsewhere.to_str().unwrap())
        .unwrap_err();
    assert!(matches!(error, SyncError::Invalid(_)), "{error:?}");
    assert_eq!(engine.notes_root_id().as_deref(), Some(id.as_str()));
}

/// The notes folder attached, then a start that stops it as missing: without the consent when
/// `granted` is false, or with Hangar's folder gone.
fn notes_folder_stopped_as_missing(rig: &Rig, granted: bool) -> (EngineCore, String) {
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(Some(GATE));
    let id = engine.attach_notes_folder().expect("attached");
    drop(engine);
    let engine = rig.start(granted);
    assert_stopped_as_missing(&engine, &id);
    (engine, id)
}

/// Still the notes folder, still stopped as missing: no local root was opened for it.
fn assert_stopped_as_missing(engine: &EngineCore, id: &str) {
    assert_eq!(engine.notes_root_id().as_deref(), Some(id));
    let status = &engine.snapshot().folders[0].status;
    assert!(
        matches!(
            status,
            FolderStatus::Stopped {
                reason: StopReasonApi::Missing
            }
        ),
        "{status:?}"
    );
}

/// "Erneut herunterladen" must never open the notes folder around its check (ADR 0003, section
/// 5): without the consent the root stays closed although Hangar's folder is there.
#[test]
fn download_again_never_opens_the_notes_folder_without_consent() {
    let rig = Rig::new("attach-redownload-declined");
    let (mut engine, id) = notes_folder_stopped_as_missing(&rig, false);
    let marker = rig.notes_dir().join(".hangar-drive");
    std::fs::remove_dir_all(&marker).unwrap();

    let error = engine.redownload_path(&id).unwrap_err();
    assert!(matches!(error, SyncError::Invalid(_)), "{error:?}");
    let error = engine.redownload_folder(&id).unwrap_err();
    assert!(matches!(error, SyncError::Invalid(_)), "{error:?}");
    assert_stopped_as_missing(&engine, &id);
    assert!(!marker.exists(), "nothing was written to Hangar's folder");
}

/// The same with Hangar's folder gone: Drive never creates either level (ADR 0003, section 5,
/// step 2), and the path the app would create is refused before it asks for it.
#[test]
fn download_again_never_creates_a_missing_notes_folder() {
    let rig = Rig::new("attach-redownload-missing");
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(Some(GATE));
    let id = engine.attach_notes_folder().expect("attached");
    drop(engine);
    std::fs::remove_dir_all(rig.base.join(APP_DIR)).unwrap();
    let mut engine = rig.start(true);
    assert_stopped_as_missing(&engine, &id);

    let error = engine.redownload_path(&id).unwrap_err();
    assert!(matches!(error, SyncError::Invalid(_)), "{error:?}");
    let error = engine.redownload_folder(&id).unwrap_err();
    assert!(matches!(error, SyncError::Invalid(_)), "{error:?}");
    assert_stopped_as_missing(&engine, &id);
    assert!(!rig.base.join(APP_DIR).exists(), "no level was made");
}

/// Joining the folder of the notes root again at a place picked freely would move it around
/// "Ordner verschieben" (ADR 0003, section 5, step 7).
#[test]
fn the_notes_folder_is_never_joined_again_at_another_place() {
    let rig = Rig::new("attach-join-elsewhere");
    let (mut engine, id) = notes_folder_stopped_as_missing(&rig, false);
    let elsewhere = rig.dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();

    let error = engine.check_join(&id).unwrap_err();
    assert!(matches!(error, SyncError::Invalid(_)), "{error:?}");
    let error = engine
        .add_account_folder(&id, elsewhere.to_str().unwrap())
        .unwrap_err();
    assert!(matches!(error, SyncError::Invalid(_)), "{error:?}");
    assert_stopped_as_missing(&engine, &id);
    assert!(
        !elsewhere.join(".hangar-drive").exists(),
        "no marker at the other place"
    );
}

/// The way out the banner names: Hangar made its folder again, empty, so the stored stop stays
/// at every start (the marker is gone with the old folder); turning the notes switch off and on
/// again (stop, then attach through the check) syncs it again.
#[test]
fn a_notes_folder_hangar_made_again_syncs_after_the_switch_is_turned_off_and_on() {
    let rig = Rig::new("attach-made-again");
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(Some(GATE));
    let id = engine.attach_notes_folder().expect("attached");
    engine.tick();
    std::fs::remove_dir_all(rig.notes_dir()).unwrap();
    engine.tick();
    assert_stopped_as_missing(&engine, &id);
    rig.make_notes_folder();
    drop(engine);

    let mut engine = rig.start(true);
    engine.tick();
    assert_stopped_as_missing(&engine, &id);

    engine.detach_notes_folder().expect("switched off");
    let again = engine.attach_notes_folder().expect("switched on");
    assert_eq!(again, id, "the account's notes folder is joined again");
    engine.tick();
    assert!(
        !matches!(
            engine.snapshot().folders[0].status,
            FolderStatus::Stopped { .. }
        ),
        "{:?}",
        engine.snapshot().folders[0].status
    );
    assert_eq!(
        marker_on_disk(&rig.notes_dir()).as_deref(),
        Some(id.as_str())
    );
}

#[test]
fn stopping_the_folder_takes_the_notes_root_and_the_consent_away() {
    let rig = Rig::new("attach-stop");
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(Some(GATE));
    let id = engine.attach_notes_folder().expect("attached");
    engine
        .stop_folder(&id)
        .expect("stopped through the general call");
    assert_eq!(engine.notes_root_id(), None);
    drop(engine);
    // A start with the consent still stored by the app finds no notes root and no folder.
    let engine = rig.start(true);
    assert_eq!(engine.notes_root_id(), None);
    assert!(engine.snapshot().folders.is_empty());
}

#[test]
fn deleting_the_folder_everywhere_takes_the_notes_root_and_the_consent_away() {
    let rig = Rig::new("attach-delete");
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(Some(GATE));
    let id = engine.attach_notes_folder().expect("attached");
    engine
        .delete_folder_everywhere(&id)
        .expect("deleted through the general call");
    assert_eq!(engine.notes_root_id(), None);
    drop(engine);
    let engine = rig.start(true);
    assert_eq!(engine.notes_root_id(), None);
    assert!(engine.snapshot().folders.is_empty());
}

// ------------------------------------------------------------------------------------------
// N-1: the level swapped between the check and the open
// ------------------------------------------------------------------------------------------

/// A junction (Windows) or a symbolic link (Unix) at `link` to `target`.
fn link_dir(link: &Path, target: &Path) {
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}

/// What the swap of a level found: `Some(true)` when `com.feoren.hangar` could be renamed away
/// and a link put in its place, `Some(false)` when the system refused the rename, `None` while
/// the swap did not run.
type Swapped = Rc<Cell<Option<bool>>>;

/// Arms the factory: right before it opens the root of the notes folder, `com.feoren.hangar` is
/// renamed away and a link to another folder (which has a `notes` of its own) takes its place.
/// Returns the other folder and what the swap found.
fn arm_swap(rig: &Rig) -> (PathBuf, Swapped) {
    let elsewhere = rig.dir.join("elsewhere");
    std::fs::create_dir_all(elsewhere.join(NOTES_DIR)).unwrap();
    make_private(&elsewhere);
    let swapped: Swapped = Rc::default();
    let (app, moved, target, done) = (
        rig.base.join(APP_DIR),
        rig.base.join("hangar.moved"),
        elsewhere.clone(),
        Rc::clone(&swapped),
    );
    *rig.before_open.borrow_mut() = Some(Box::new(move || {
        let renamed = std::fs::rename(&app, &moved).is_ok();
        if renamed {
            link_dir(&app, &target);
        }
        done.set(Some(renamed));
    }));
    (elsewhere, swapped)
}

/// N-1 of the security review. A level swapped for a link between the check of the notes folder
/// and the open of its root (the root opens by path) must never end with a root in the folder
/// the link points to. On Windows the open handle of the check keeps its ancestors from being
/// renamed, so the engine has to hold it until the root is open (measured: the rename is
/// refused with access denied); on Unix a rename is allowed, and the comparison of the checked
/// directory with the path that is opened catches the swap.
#[test]
fn a_level_swapped_for_a_link_while_attaching_never_becomes_the_root() {
    let rig = Rig::new("attach-swap");
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(Some(GATE));
    let (elsewhere, swapped) = arm_swap(&rig);

    let result = engine.attach_notes_folder();
    let swapped = swapped.get().expect("the swap ran between check and open");
    #[cfg(windows)]
    assert!(!swapped, "the checked handle holds the level in place");
    assert!(
        !elsewhere.join(NOTES_DIR).join(".hangar-drive").exists(),
        "nothing was written through the link"
    );
    if swapped {
        assert!(matches!(result, Err(SyncError::Fs(_))), "{result:?}");
        assert_eq!(engine.notes_root_id(), None);
        assert!(engine.snapshot().folders.is_empty());
    } else {
        assert!(result.is_ok(), "{result:?}");
    }
}

/// The same at a start: the root opens only at the folder that passed the check.
#[test]
fn a_level_swapped_for_a_link_at_start_never_becomes_the_root() {
    let rig = Rig::new("attach-swap-start");
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(Some(GATE));
    engine.attach_notes_folder().expect("attached");
    drop(engine);

    let (elsewhere, swapped) = arm_swap(&rig);
    let engine = rig.start(true);
    let swapped = swapped.get().expect("the swap ran between check and open");
    #[cfg(windows)]
    assert!(!swapped, "the checked handle holds the level in place");
    assert!(
        !elsewhere.join(NOTES_DIR).join(".hangar-drive").exists(),
        "nothing was written through the link"
    );
    let status = &engine.snapshot().folders[0].status;
    if swapped {
        assert!(
            matches!(status, FolderStatus::Stopped { .. }),
            "stopped, not synced from the folder the link points to: {status:?}"
        );
    } else {
        assert!(
            !matches!(status, FolderStatus::Stopped { .. }),
            "{status:?}"
        );
    }
}

/// N-1 of the security review, the rest: `notes` itself is not held by the checked handle (it is
/// opened with `FILE_SHARE_DELETE`; on Unix nothing is held). Swapped for another plain folder
/// right before the root opens and swapped back right after, a second open of the path would find
/// the checked folder again. The identity of the root's own handle is compared instead, so the
/// root opened on the other folder is refused.
#[test]
fn notes_swapped_for_another_folder_around_the_open_never_becomes_the_root() {
    let rig = Rig::new("attach-swap-notes");
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(Some(GATE));
    let other = rig.dir.join("other-notes");
    std::fs::create_dir_all(&other).unwrap();
    let notes = rig.notes_dir();
    let moved = rig.base.join(APP_DIR).join("notes.moved");
    let swapped: Swapped = Rc::default();
    let (n, m, o, done) = (
        notes.clone(),
        moved.clone(),
        other.clone(),
        Rc::clone(&swapped),
    );
    *rig.before_open.borrow_mut() = Some(Box::new(move || {
        let renamed = std::fs::rename(&n, &m).is_ok() && std::fs::rename(&o, &n).is_ok();
        done.set(Some(renamed));
    }));
    let (n, m, o) = (notes.clone(), moved.clone(), other.clone());
    *rig.after_open.borrow_mut() = Some(Box::new(move || {
        std::fs::rename(&n, &o).unwrap();
        std::fs::rename(&m, &n).unwrap();
    }));

    let result = engine.attach_notes_folder();
    assert_eq!(
        swapped.get(),
        Some(true),
        "notes itself can be renamed while the checked handle is open"
    );
    assert!(notes.is_dir() && other.is_dir(), "swapped back");
    assert!(
        matches!(result, Err(SyncError::Fs(_))),
        "the root on the other folder is refused: {result:?}"
    );
    assert_eq!(engine.notes_root_id(), None);
    assert!(engine.snapshot().folders.is_empty());
}

// ------------------------------------------------------------------------------------------
// O1: the account's notes folder synced at a place of the person's choice before the consent
// ------------------------------------------------------------------------------------------

/// A scope of Hangar Note's layout.
const SCOPE: &str = "3f2a9c0e5b7d41e8a6c4f0b2d9e1a7c3";

/// Rounds past the settle time of new files and the delay of deletions, until nothing moves.
fn settle(rig: &Rig, engine: &mut EngineCore) {
    for _ in 0..6 {
        rig.clock.advance(60_000);
        engine.tick();
    }
}

/// The account's notes folder may sync at a place the person picked (ADR 0003, section 6). A
/// "Synchronisieren" on the card afterwards must never carry the stored state of that place over
/// to Hangar's notes path: the files only there would look deleted at the new place and the
/// deletions would go out to every device. The attach is refused while the folder syncs at the
/// other place, and the file is still on the server afterwards: a fresh join at a third place
/// downloads it.
#[test]
fn consent_after_a_free_place_never_deletes_what_is_only_there() {
    let rig = Rig::new("attach-free-place");
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(Some(GATE));
    // The account gets its notes folder; this device lets go of it at Hangar's path again.
    let id = engine.attach_notes_folder().expect("created");
    engine.detach_notes_folder().expect("detached");

    // A note of the profile's layout: `<scope>/<name>.md`.
    let free = rig.dir.join("free-place");
    std::fs::create_dir_all(free.join(SCOPE)).unwrap();
    std::fs::write(free.join(SCOPE).join("note.md"), b"only at the free place").unwrap();
    engine
        .add_account_folder(&id, free.to_str().unwrap())
        .expect("joined at a free place");
    settle(&rig, &mut engine);
    assert_eq!(engine.snapshot().folders[0].file_count, Some(1), "uploaded");

    // Refused while the free place syncs it: the person stops it there first.
    let error = engine.attach_notes_folder().unwrap_err();
    assert!(
        matches!(error, SyncError::NotesFolderSyncedElsewhere),
        "{error:?}"
    );
    assert_eq!(engine.notes_root_id(), None, "no notes root");
    assert_eq!(engine.snapshot().folders.len(), 1);
    assert_eq!(engine.snapshot().folders[0].path, free.to_str().unwrap());
    settle(&rig, &mut engine);
    assert!(free.join(SCOPE).join("note.md").is_file());

    // A fresh join elsewhere shows what the server holds.
    engine.stop_folder(&id).expect("stopped at the free place");
    let check = rig.dir.join("check-place");
    std::fs::create_dir_all(&check).unwrap();
    engine
        .add_account_folder(&id, check.to_str().unwrap())
        .expect("joined to look");
    settle(&rig, &mut engine);
    assert!(
        check.join(SCOPE).join("note.md").is_file(),
        "the file of the free place was deleted on the server"
    );
}

/// O3 of the security review: "Edit ignore list" never names the notes root, or the app would
/// write `.hangarignore` into Hangar's folder; any other folder still gets its place.
#[test]
fn the_ignore_list_is_never_edited_in_the_notes_root() {
    let rig = Rig::new("attach-ignore-file");
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(Some(GATE));
    let id = engine.attach_notes_folder().expect("attached");
    let error = engine.ignore_file_root(&id).unwrap_err();
    assert!(matches!(error, SyncError::Invalid(_)), "{error:?}");

    let docs = rig.dir.join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let other = engine
        .add_folder(docs.to_str().unwrap(), "Docs")
        .expect("added");
    assert_eq!(
        engine.ignore_file_root(&other).expect("a plain folder"),
        docs.to_str().unwrap()
    );
}

// Notes are Hangar's files: equal versions of one are a question, never tidied by themselves.
#[test]
fn equal_copies_of_a_note_are_not_tidied() {
    let rig = Rig::new("attach-equal-copies");
    rig.make_notes_folder();
    let mut engine = rig.account();
    rig.set_minimum(Some(GATE));
    engine.attach_notes_folder().unwrap();
    let names = ["note.md", "note (conflict Laptop 2026-11-26).md"];
    let general = rig.notes_dir().join("general");
    std::fs::create_dir_all(&general).unwrap();
    for name in names {
        std::fs::write(general.join(name), b"same").unwrap();
    }
    let rounds = |engine: &mut EngineCore| {
        for _ in 0..4 {
            rig.clock
                .advance(hangar_drive_sync::engine::FULL_SCAN_INTERVAL_MS);
            engine.tick();
        }
    };
    rounds(&mut engine);
    let folder = engine.notes_folder().unwrap().to_string();
    let path = |name: &str| vec!["general".to_owned(), name.to_owned()];
    engine
        .forge_conflicts(&folder, &path(names[0]), &[path(names[1])])
        .unwrap();
    rounds(&mut engine);
    assert_eq!(engine.list_conflicts().len(), 1);
    for name in names {
        assert!(general.join(name).exists(), "{name}");
    }
}
