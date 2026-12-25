//! The Explorer's context menu (Windows, stage 0 of the Explorer integration, ADR 0001 amendment
//! 2026-12-03): "Show in Hangar Drive" on a file or folder inside a synced folder, and "Earlier
//! versions" on a file. Classic static verbs below `HKCU\Software\Classes`, limited to the synced
//! folders by `AppliesTo`, so no shell extension DLL, no package, no signature and no admin rights
//! are needed; Windows 11 shows them under "Show more options".
//!
//! - [`menu`] builds the wanted registry keys from the folder list (pure), [`registry`] brings the
//!   registry in line with them (idempotent, behind a port so tests never touch the real hive).
//!   [`MenuSync`] runs both with every snapshot and after a language change, in release builds
//!   only (module docs of [`MenuSync`]).
//! - A chosen verb starts `hangar-drive.exe --explorer-show|--explorer-versions "<path>"`; the
//!   running app gets those arguments through the single instance plugin. They come from outside
//!   the app, so [`args`] takes only the two switches with exactly one path, checks the path as
//!   text before any file system access and then on its canonical form, and the window only ever
//!   shows the folder or opens the file's history ([`Target`]). Nothing runs, opens or changes.
//!
//! On macOS and Linux nothing of this exists: [`open_from_args`] takes nothing and [`MenuSync`]
//! never writes.

#[cfg(windows)]
mod args;
#[cfg(windows)]
mod menu;
#[cfg(windows)]
mod registry;

use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use hangar_drive_sync::api::{SetupState, Snapshot};
use serde::Serialize;
use tauri::AppHandle;
#[cfg(windows)]
use tauri::Manager as _;

use crate::state::lock;

/// What a verb asked the window for, checked by the backend: the item lies in the synced folder
/// `folder_id`, at `path` (relative to the folder, `/` separated, `None` for the folder itself).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
// Only the Windows argument check (args.rs) builds one; elsewhere the menu does not exist.
#[cfg_attr(not(windows), allow(dead_code))]
pub enum Target {
    /// Bring the folder into view and mark it; an item inside is named, a file with a way to its
    /// history.
    #[serde(rename_all = "camelCase")]
    Show {
        folder_id: String,
        path: Option<String>,
        file: bool,
    },
    /// The earlier versions of the file at `path`.
    #[serde(rename_all = "camelCase")]
    Versions { folder_id: String, path: String },
}

/// The window's requests from the Explorer. One that is resolved before the window listens (a
/// start through the menu) waits, like a start link, until the window asked for its first
/// snapshot; only the newest waits. At most one request is resolved at a time, so a flood of
/// starts (or of `WM_COPYDATA` messages from another program) never piles up threads.
#[derive(Debug)]
pub struct Requests {
    delivery: Mutex<Delivery>,
    resolving: AtomicBool,
}

#[derive(Debug)]
enum Delivery {
    Waiting(Option<Target>),
    Listening,
}

impl Default for Requests {
    fn default() -> Self {
        Self {
            delivery: Mutex::new(Delivery::Waiting(None)),
            resolving: AtomicBool::new(false),
        }
    }
}

impl Requests {
    /// The request to send now, or `None` when it waits for the window.
    pub fn deliver(&self, target: Target) -> Option<Target> {
        let mut delivery = lock(&self.delivery);
        match &mut *delivery {
            Delivery::Listening => Some(target),
            Delivery::Waiting(held) => {
                *held = Some(target);
                None
            }
        }
    }

    /// The window listens from now on; the request that waited for it, if any.
    pub fn window_listens(&self) -> Option<Target> {
        let mut delivery = lock(&self.delivery);
        match std::mem::replace(&mut *delivery, Delivery::Listening) {
            Delivery::Waiting(held) => held,
            Delivery::Listening => None,
        }
    }

    /// Takes the one resolving slot; `false` while another request is resolved.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn begin(&self) -> bool {
        !self.resolving.swap(true, Ordering::SeqCst)
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn end(&self) {
        self.resolving.store(false, Ordering::SeqCst);
    }
}

/// The synced folders a request may point into: `(folder id, local path)` of a set-up device,
/// none before the setup or after a sign-out.
pub fn synced_folders(snapshot: &Snapshot) -> Vec<(String, String)> {
    if snapshot.setup != SetupState::Done {
        return Vec::new();
    }
    snapshot
        .folders
        .iter()
        .map(|folder| (folder.id.clone(), folder.path.clone()))
        .collect()
}

/// Takes an Explorer request from the arguments of a start (`args[0]` is the program); whether
/// they carried one of the Explorer switches, well formed or not. A well formed request is
/// resolved on a thread of its own (it may wait for the engine at a start) and reaches the
/// window as an `explorerRequest` event; anything else is logged and dropped. The caller shows
/// the window either way, as for any second start. Arguments that are not Unicode are taken as
/// they come (`args_os`), so no start can panic on them.
#[cfg(windows)]
pub fn open_from_args<A: AsRef<OsStr>>(app: &AppHandle, args: &[A]) -> bool {
    let request = match args::parse(args) {
        Ok(None) => return false,
        Ok(Some(request)) => request,
        Err(error) => {
            eprintln!("hangar-drive: an Explorer request was dropped: {error}");
            return true;
        }
    };
    let Some(requests) = app.try_state::<Requests>() else {
        return true;
    };
    if !requests.begin() {
        eprintln!("hangar-drive: an Explorer request was dropped: another one is resolved");
        return true;
    }
    let app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("hangar-drive-explorer".into())
        .spawn(move || {
            let target = folders_now(&app).and_then(|folders| {
                let roots: Vec<args::Root> = folders
                    .into_iter()
                    .map(|(folder_id, path)| args::Root { folder_id, path })
                    .collect();
                args::resolve(&request, &roots)
            });
            match target {
                Some(target) => crate::events::emit_explorer_request(&app, target),
                None => {
                    eprintln!(
                        "hangar-drive: an Explorer request was dropped: not in a synced folder"
                    )
                }
            }
            app.state::<Requests>().end();
        });
    if let Err(error) = spawned {
        eprintln!("hangar-drive: an Explorer request was dropped: {error}");
        requests.end();
    }
    true
}

/// Not on this platform: no menu entry exists that would pass these arguments.
#[cfg(not(windows))]
pub fn open_from_args<A: AsRef<OsStr>>(_app: &AppHandle, _args: &[A]) -> bool {
    false
}

/// The synced folders from the newest snapshot the window has, else from the engine once it
/// opened (a start through the menu); `None` when the engine did not start.
#[cfg(windows)]
fn folders_now(app: &AppHandle) -> Option<Vec<(String, String)>> {
    let shell = app.state::<crate::state::Shell>();
    let cached = lock(&shell.snapshot).as_ref().map(synced_folders);
    if let Some(folders) = cached {
        return Some(folders);
    }
    let engine = shell.engine_slot().wait().ok()?;
    engine.query(|core| synced_folders(&core.snapshot())).ok()
}

/// What the menu entries reflect: the paths of the synced folders and the language.
type MenuInput = (Vec<String>, &'static str);

/// Writes the entries for a [`MenuInput`] (`apply_menu`; a recorder in tests).
type WriteMenu = dyn Fn(&[String], &'static str) -> Result<(), String> + Send;
type ApplyMenu = Box<WriteMenu>;

/// How long the worker waits after a failed write before it tries again.
const MENU_RETRY: Duration = Duration::from_secs(60);

/// Keeps the context menu entries in line with the synced folders and the language.
///
/// The registry is written on a worker of its own, never on the thread that forwards the
/// engine's events (or a command's thread): [`MenuSync::sync`] only leaves the newest input
/// there, and an input that arrives while one is written replaces any that still waits. After a
/// failed write the worker pauses for [`MENU_RETRY`] and then tries the newest input, so a
/// registry that refuses is not tried again with every snapshot.
///
/// Only a release build writes: a development build shares the app identifier with the
/// installed app (project rules) but keeps its own folders under `dev\`, so its entries would
/// replace the installed app's with ones that start `target\debug\hangar-drive.exe` for other
/// folders, and the installed app would put its own back at its next snapshot. A separate key
/// for development builds is no way out either: the verbs live in the one `*\shell` and
/// `Directory\shell` the shell reads, so a second set would show twice. Development builds still
/// take the arguments, so the flow can be tried from a command line.
pub struct MenuSync {
    /// The worker's queue; `None` in a development build or off Windows.
    worker: Option<Arc<MenuQueue>>,
}

struct MenuQueue {
    state: Mutex<MenuState>,
    wake: Condvar,
}

#[derive(Default)]
struct MenuState {
    /// The input the worker takes next.
    newest: Option<MenuInput>,
    /// The last input handed over, so an unchanged snapshot wakes nothing.
    posted: Option<MenuInput>,
    closed: bool,
}

impl Default for MenuSync {
    fn default() -> Self {
        if cfg!(windows) && !cfg!(debug_assertions) {
            Self::start(Box::new(apply_menu), MENU_RETRY)
        } else {
            Self { worker: None }
        }
    }
}

impl Drop for MenuSync {
    fn drop(&mut self) {
        if let Some(queue) = &self.worker {
            lock(&queue.state).closed = true;
            queue.wake.notify_one();
        }
    }
}

impl MenuSync {
    fn start(apply: ApplyMenu, retry: Duration) -> Self {
        let queue = Arc::new(MenuQueue {
            state: Mutex::new(MenuState::default()),
            wake: Condvar::new(),
        });
        let worker = Arc::clone(&queue);
        let spawned = std::thread::Builder::new()
            .name("hangar-drive-explorer-menu".into())
            .spawn(move || run_menu_worker(&worker, &*apply, retry));
        match spawned {
            Ok(_) => Self {
                worker: Some(queue),
            },
            Err(error) => {
                eprintln!("hangar-drive: the Explorer menu stays as it is: {error}");
                Self { worker: None }
            }
        }
    }

    /// Hands the worker `snapshot` in `language`: the entries are written when the folders or
    /// the language changed and removed when no folder is left. Returns at once.
    pub fn sync(&self, snapshot: &Snapshot, language: &'static str) {
        let paths: Vec<String> = synced_folders(snapshot)
            .into_iter()
            .map(|(_, path)| path)
            .collect();
        self.post((paths, language));
    }

    fn post(&self, input: MenuInput) {
        let Some(queue) = &self.worker else {
            return;
        };
        let mut state = lock(&queue.state);
        if state.posted.as_ref() == Some(&input) {
            return;
        }
        state.posted = Some(input.clone());
        state.newest = Some(input);
        queue.wake.notify_one();
    }
}

/// The worker of [`MenuSync`]: the newest input, written once; after a failure a pause, then
/// the newest input again (the failed one when nothing newer came).
fn run_menu_worker(queue: &MenuQueue, apply: &WriteMenu, retry: Duration) {
    let mut applied: Option<MenuInput> = None;
    let mut failed: Option<MenuInput> = None;
    loop {
        let input = {
            let mut state = lock(&queue.state);
            loop {
                if state.closed {
                    return;
                }
                if let Some(newest) = state.newest.take() {
                    failed = None;
                    break newest;
                }
                if let Some(again) = failed.take() {
                    break again;
                }
                state = queue
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        if applied.as_ref() == Some(&input) {
            continue;
        }
        match apply(&input.0, input.1) {
            Ok(()) => applied = Some(input),
            Err(error) => {
                eprintln!("hangar-drive: the Explorer menu was not updated: {error}");
                failed = Some(input);
                let until = Instant::now() + retry;
                let mut state = lock(&queue.state);
                while !state.closed {
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    state = queue
                        .wake
                        .wait_timeout(state, left)
                        .map(|(state, _)| state)
                        .unwrap_or_else(|poisoned| poisoned.into_inner().0);
                }
            }
        }
    }
}

#[cfg(windows)]
fn apply_menu(paths: &[String], language: &'static str) -> Result<(), String> {
    let roots = menu::root_forms(paths, |path| std::fs::canonicalize(path).ok());
    let texts = menu::Texts {
        show: menu_text(language, "explorer.menu.show"),
        versions: menu_text(language, "explorer.menu.versions"),
    };
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let desired = menu::desired(&roots, &exe.to_string_lossy(), &texts);
    let store = registry::WinStore::user_classes().map_err(|e| e.to_string())?;
    let outcome = registry::apply(&store, &desired).map_err(|e| e.to_string())?;
    if outcome != registry::Outcome::Unchanged {
        registry::notify_shell();
    }
    Ok(())
}

#[cfg(not(windows))]
fn apply_menu(_paths: &[String], _language: &'static str) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
fn menu_text(language: &'static str, key: &str) -> String {
    let text = crate::texts::text(language, key).unwrap_or("Hangar Drive");
    crate::texts::fill(language, text, &Default::default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn show(folder: &str) -> Target {
        Target::Show {
            folder_id: folder.into(),
            path: None,
            file: false,
        }
    }

    #[test]
    fn a_request_waits_until_the_window_listens() {
        let requests = Requests::default();
        assert_eq!(requests.deliver(show("a")), None);
        assert_eq!(requests.deliver(show("b")), None, "the newest waits");
        assert_eq!(requests.window_listens(), Some(show("b")));
        assert_eq!(requests.window_listens(), None);
        assert_eq!(requests.deliver(show("c")), Some(show("c")));
    }

    #[test]
    fn one_request_is_resolved_at_a_time() {
        let requests = Requests::default();
        assert!(requests.begin());
        assert!(
            !requests.begin(),
            "a second waits for nothing and is dropped"
        );
        requests.end();
        assert!(requests.begin());
    }

    #[test]
    fn targets_have_the_window_shape() {
        assert_eq!(
            serde_json::to_value(Target::Show {
                folder_id: "f1".into(),
                path: Some("Berichte/März 2026.pdf".into()),
                file: true,
            })
            .unwrap(),
            json!({ "kind": "show", "folderId": "f1", "path": "Berichte/März 2026.pdf", "file": true })
        );
        assert_eq!(
            serde_json::to_value(show("f1")).unwrap(),
            json!({ "kind": "show", "folderId": "f1", "path": null, "file": false })
        );
        assert_eq!(
            serde_json::to_value(Target::Versions {
                folder_id: "f1".into(),
                path: "a/b.txt".into(),
            })
            .unwrap(),
            json!({ "kind": "versions", "folderId": "f1", "path": "a/b.txt" })
        );
    }

    // A development build never writes the owner's registry (MenuSync docs); tests run as one.
    #[test]
    fn a_development_build_never_writes_the_menu() {
        if cfg!(debug_assertions) {
            assert!(MenuSync::default().worker.is_none());
        }
    }

    /// A worker whose writes are recorded; `fail` decides per call whether it fails, `gate`
    /// holds the first write until the test lets it go.
    struct Recorder {
        calls: Arc<Mutex<Vec<MenuInput>>>,
        started: std::sync::mpsc::Receiver<()>,
        release: std::sync::mpsc::Sender<()>,
    }

    fn recorder(fail: fn(usize) -> bool, gate: bool, retry: Duration) -> (MenuSync, Recorder) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let (started_tx, started) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let seen = Arc::clone(&calls);
        let release_rx = Mutex::new(release_rx);
        let apply: ApplyMenu = Box::new(move |paths: &[String], language: &'static str| {
            let n = {
                let mut calls = lock(&seen);
                calls.push((paths.to_vec(), language));
                calls.len()
            };
            let _ = started_tx.send(());
            if gate && n == 1 {
                let _ = lock(&release_rx).recv_timeout(Duration::from_secs(10));
            }
            if fail(n) {
                Err("refused".into())
            } else {
                Ok(())
            }
        });
        let sync = MenuSync::start(apply, retry);
        (
            sync,
            Recorder {
                calls,
                started,
                release,
            },
        )
    }

    fn input(path: &str) -> MenuInput {
        (vec![path.to_owned()], "de")
    }

    fn wait_for(calls: &Arc<Mutex<Vec<MenuInput>>>, count: usize) -> Vec<MenuInput> {
        let until = Instant::now() + Duration::from_secs(10);
        while lock(calls).len() < count && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        lock(calls).clone()
    }

    // `sync` returns while a write runs; of the inputs that came meanwhile only the newest is
    // written, and an unchanged input writes nothing.
    #[test]
    fn the_menu_is_written_on_its_own_worker_and_the_newest_input_wins() {
        let (sync, rec) = recorder(|_| false, true, Duration::from_secs(60));
        sync.post(input(r"C:\A"));
        rec.started
            .recv_timeout(Duration::from_secs(10))
            .expect("the first write started");
        // The first write still runs; these return at once.
        sync.post(input(r"C:\B"));
        sync.post(input(r"C:\C"));
        sync.post(input(r"C:\D"));
        sync.post(input(r"C:\D"));
        rec.release.send(()).unwrap();
        assert_eq!(wait_for(&rec.calls, 2), [input(r"C:\A"), input(r"C:\D")]);
        sync.post(input(r"C:\D"));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            lock(&rec.calls).len(),
            2,
            "an unchanged input writes nothing"
        );
    }

    // A failed write is tried again after the pause, not with every snapshot; an input that
    // came during the pause is the one tried, and without one the failed input is tried again.
    #[test]
    fn a_failed_write_is_tried_again_after_a_pause() {
        let pause = Duration::from_millis(300);
        let (sync, rec) = recorder(|n| n == 1, false, pause);
        let began = Instant::now();
        sync.post(input(r"C:\A"));
        rec.started.recv_timeout(Duration::from_secs(10)).unwrap();
        sync.post(input(r"C:\B"));
        sync.post(input(r"C:\C"));
        std::thread::sleep(pause / 3);
        // On a busy machine the sleep can outlast the pause; the count says something only if the
        // pause, which began after `began`, was still running when it was taken.
        let calls = lock(&rec.calls).len();
        if began.elapsed() < pause {
            assert_eq!(calls, 1, "nothing during the pause");
        }
        assert_eq!(wait_for(&rec.calls, 2), [input(r"C:\A"), input(r"C:\C")]);
        assert!(began.elapsed() >= pause);

        let (sync, rec) = recorder(|n| n == 1, false, pause);
        sync.post(input(r"C:\A"));
        assert_eq!(wait_for(&rec.calls, 2), [input(r"C:\A"), input(r"C:\A")]);
        std::thread::sleep(pause * 2);
        assert_eq!(lock(&rec.calls).len(), 2, "once written, it rests");
        drop(sync);
    }
}
