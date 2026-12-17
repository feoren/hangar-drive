//! Hangar Drive backend: owns all file and network access, the frontend only renders.
//!
//! The shell around the sync engine (`hangar_drive_sync`): it starts the engine thread with
//! the real ports (the SQLite index in the platform's config folder, the OS keychain, the
//! local file system, the HTTP client), answers the window's commands ([`commands`]), forwards
//! the engine's events on `hangar-drive://event` ([`events`]) and owns everything of the
//! operating system: tray, single instance, `hangar-drive://` links, autostart, dialogs,
//! notifications, clipboard and the file manager.

mod cleanup;
mod clipboard;
mod commands;
mod compare;
pub mod conditions;
mod confirm;
mod deeplink;
mod documents;
mod error;
mod events;
mod explorer;
mod family;
mod family_os;
mod folder_location;
mod handover;
mod ignore_list;
mod keychain;
mod notes;
mod notifications;
mod platform;
mod print;
mod public_folders;
mod qr;
mod settings;
mod state;
mod texts;
mod traffic;
mod tray;
mod updater;
mod upkeep;

use std::sync::Arc;
use std::time::Duration;

use hangar_drive_sync::engine::{
    counted_server_factory, real_fs_factory, real_root_check, Engine, EngineCore, EngineHandle,
    EnginePorts, EngineSettings,
};
use hangar_drive_sync::error::SyncError;
use hangar_drive_sync::traffic::TrafficCounter;
use tauri::{AppHandle, Manager as _, Url, WindowEvent};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_deep_link::DeepLinkExt as _;

use crate::state::{lock, Shell};

/// The pause between two passes of the engine's control loop while no command arrives: a
/// local change syncs within this, and an idle device asks the server about this often.
const ENGINE_TICK: Duration = Duration::from_secs(5);
/// The argument the autostart entry passes, so a start at sign-in stays in the tray.
const AUTOSTART_ARG: &str = "--autostart";

/// The engine with the real ports, built on the engine thread; its server connections count
/// their traffic on `traffic` for the traffic line.
fn open_engine(
    settings: EngineSettings,
    traffic: Arc<TrafficCounter>,
    conditions: conditions::ConditionsWatch,
) -> Result<EngineCore, SyncError> {
    let index =
        settings::index_path().ok_or(SyncError::NotSetUp("no config folder on this system"))?;
    let store = hangar_drive_sync::index::SqliteStore::open(&index)?;
    let ports = EnginePorts {
        store: Box::new(store),
        keychain: Box::new(keychain::OsKeychain::new(keychain::KeyringStore::default())),
        clock: Box::new(hangar_drive_sync::ports::SystemClock),
        entropy: Box::new(hangar_drive_crypto::OsEntropy),
        fs: real_fs_factory(),
        server: counted_server_factory(traffic),
        roots: real_root_check(),
    };
    let mut core = EngineCore::open(ports, settings)?;
    // Before the first pass, so no large file starts on a metered network.
    core.set_transfer_conditions(Arc::new(conditions));
    Ok(core)
}

/// Hands an opened link to the window and brings it to the front. A link the app was started
/// with waits until the window listens (it is sent after the first `get_snapshot`); a link that
/// arrives later goes out at once.
fn open_link(app: &AppHandle, text: &str, at_start: bool) -> bool {
    if handover::is_add_folder(text) {
        return propose_folder(app, text);
    }
    let Some(link) = deeplink::classify(text) else {
        return false;
    };
    if at_start {
        app.state::<deeplink::Pending>().put(link);
    } else {
        events::emit_open_link(app, &link.link);
    }
    tray::show_main_window(app);
    true
}

/// A folder proposed through `hangar-drive://add-folder` (ADR 0004): a link that is not well
/// formed is dropped, and so is one that comes while another proposal is open or shortly after
/// one ended without a folder added. The rest runs on a thread of its own, which waits for the
/// engine at a start through the link, checks the folder, asks natively and leaves the window a
/// notice where it does not ask. The path stays in the backend.
fn propose_folder(app: &AppHandle, text: &str) -> bool {
    let proposed = match handover::parse(text) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("hangar-drive: an add-folder link was dropped: {error}");
            return false;
        }
    };
    let app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("hangar-drive-handover".into())
        .spawn(move || {
            let gate = app.state::<handover::Gate>();
            let Some(mut ticket) = handover::Ticket::open(&gate, std::time::Instant::now()) else {
                eprintln!("hangar-drive: an add-folder link was dropped: another one is open");
                return;
            };
            tray::show_main_window(&app);
            let shell = app.state::<Shell>();
            let outcome = tauri::async_runtime::block_on(commands::hand_over_folder(
                &shell,
                &commands::Native(&app),
                proposed,
            ));
            ticket.ended(&outcome);
            if let handover::Outcome::Notice(notice) = outcome {
                events::emit_folder_handover(&app, notice);
            }
        });
    if let Err(error) = spawned {
        eprintln!("hangar-drive: an add-folder link was dropped: {error}");
        return false;
    }
    true
}

/// Closing the main window hides it; the first time, a notification says the app keeps
/// running (ux-concept 3). Quitting is in the tray menu only.
fn on_window_event(window: &tauri::Window, event: &WindowEvent) {
    let WindowEvent::CloseRequested { api, .. } = event else {
        return;
    };
    if window.label() != tray::MAIN_WINDOW {
        return;
    }
    api.prevent_close();
    // Hiding inside this callback deadlocks on Windows: the event loop is still handling the
    // close message with the window's state locked, and `hide` waits for that same lock (seen
    // in a hung build, 2026-11-28). From another thread the call is only queued and runs once
    // the callback has returned. A blocking thread rather than an async worker, because the
    // first close also writes the settings file.
    let window = window.clone();
    drop(tauri::async_runtime::spawn_blocking(move || {
        hide_to_tray(&window)
    }));
}

/// Hides the main window after a close; the first time, a notification says the app keeps
/// running in the tray.
fn hide_to_tray(window: &tauri::Window) {
    if let Err(error) = window.hide() {
        eprintln!("hangar-drive: window not hidden: {error}");
    }
    let app = window.app_handle();
    let shell = app.state::<Shell>();
    let first = {
        let mut settings = lock(&shell.settings);
        !std::mem::replace(&mut settings.close_hint_shown, true)
    };
    if first {
        let language = shell.language();
        if let Some(text) = texts::text(language, "tray.stillRunning") {
            let body = texts::fill(language, text, &Default::default());
            let title = texts::text(language, "app.name").unwrap_or("Hangar Drive");
            events::notify(app, title, &body);
        }
        let _ = shell.save_settings();
    }
}

/// The dev server of `pnpm tauri dev` (tauri.conf.json `build.devUrl`).
const DEV_ORIGIN: (&str, &str, u16) = ("http", "localhost", 1420);

/// Whether the main window may load `url` (security review L3): only the app's own origin
/// (`tauri://localhost` on macOS and Linux, `http://tauri.localhost` on Windows, where WebView2
/// maps the scheme), and in a development build the dev server too. Everything else, a link in
/// a file name or a page a compromised script navigates to, stays out of the window.
pub fn main_may_navigate(url: &Url, development: bool) -> bool {
    let host = url.host_str();
    let own = match url.scheme() {
        "tauri" => host == Some("localhost"),
        "http" | "https" => host == Some("tauri.localhost") && url.port().is_none(),
        _ => false,
    };
    let dev = development
        && url.scheme() == DEV_ORIGIN.0
        && host == Some(DEV_ORIGIN.1)
        && url.port() == Some(DEV_ORIGIN.2);
    own || dev
}

/// The main window's size at start, in logical pixels: room for the folder list with its columns
/// and a banner without scrolling (the owner's working size, 2026-12-02).
const MAIN_WINDOW_SIZE: (f64, f64) = (1040.0, 850.0);

/// The smallest main window the layout is made for (ux-concept 12).
const MAIN_WINDOW_MIN_SIZE: (f64, f64) = (640.0, 420.0);

/// The main window, built here rather than from tauri.conf.json so it gets its navigation
/// guard; hidden until `show_main_window`.
fn build_main_window(app: &tauri::App) -> tauri::Result<()> {
    tauri::WebviewWindowBuilder::new(
        app,
        tray::MAIN_WINDOW,
        tauri::WebviewUrl::App("index.html".into()),
    )
    .title("Hangar Drive")
    .inner_size(MAIN_WINDOW_SIZE.0, MAIN_WINDOW_SIZE.1)
    .min_inner_size(MAIN_WINDOW_MIN_SIZE.0, MAIN_WINDOW_MIN_SIZE.1)
    // 850 px are more than a laptop screen holds at 125 % or 150 % scaling. Tauri does not limit
    // a window to its monitor by itself: this shrinks it to the work area (without the taskbar)
    // at creation, and centering keeps the shrunk window from running off its lower edge, which
    // the system's cascading start position would do.
    .prevent_overflow()
    .center()
    .visible(false)
    // Tauri's own handler would give the page the paths of dropped files, and the backend takes
    // places only through its own dialogs (security review, information finding). Off, a drop is
    // a plain HTML5 one: the recovery screen reads the content of a dropped key file (at most
    // 64 KiB) and never learns its path. Dropped anywhere else, a file the WebView would open
    // in place of the app is stopped by the two guards below.
    .disable_drag_drop_handler()
    .on_navigation(|url| main_may_navigate(url, cfg!(debug_assertions)))
    // `window.open` and links with a target would open a second WebView without the navigation
    // guard; the page needs none (security review, hardening).
    .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
    .build()
    .map(drop)
}

/// Whether the device is set up, asked of the engine directly (no event has come yet).
fn is_set_up(engine: &EngineHandle) -> bool {
    engine
        .query(|core| core.snapshot().setup == hangar_drive_sync::api::SetupState::Done)
        .unwrap_or(false)
}

fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle().clone();
    let settings_path = settings::default_path();
    let stored = settings_path
        .as_deref()
        .map(settings::Stored::load)
        .unwrap_or_default();
    let tz = platform::tz_offset_minutes();
    // The global ignore list lives in the configuration folder, never in a synced one.
    let global_ignore = ignore_list::open_global(
        settings::config_dir().as_deref(),
        state::language_of(&stored.language),
    );
    let engine_settings = EngineSettings {
        words: texts::label_words(state::language_of(&stored.language)),
        tz_offset_minutes: tz,
        camera: false,
        auto_exclude_generated: stored.auto_exclude_generated,
        global_ignore,
        // Only while Hangar is known to take the scope lock (ADR 0003, section 4): else the
        // notes root never opens, whatever was agreed.
        notes_granted: stored.notes.is_granted() && notes::hangar_ready_here(),
        notes_base: notes::notes_base_here(),
    };
    let traffic = traffic::Traffic::default();
    let counter = traffic.counter();
    // Once for the life of the app; it ends its thread when the state drops at exit.
    let monitor = conditions::ConditionsMonitor::start();
    let watch = monitor.watch();
    app.manage(monitor);
    let shell = Shell::starting(tz, settings_path, stored);
    let slot = shell.engine_slot();
    app.manage(shell);
    app.manage(deeplink::Pending::default());
    app.manage(handover::Gate::default());
    app.manage(handover::WindowNotices::default());
    app.manage(explorer::Requests::default());
    app.manage(explorer::MenuSync::default());
    app.manage(public_folders::Publisher::new(
        public_folders::default_dir(),
        env!("CARGO_PKG_VERSION"),
    ));
    app.manage(notes::Runtime::default());
    app.manage(tray::TrayState::default());
    app.manage(print::PrintPage::default());
    app.manage(traffic);
    build_main_window(app)?;
    tray::create(&handle)?;
    traffic::spawn(handle.clone());

    // `hangar-drive://` links: registered for this user on Windows and Linux (macOS through
    // the bundle's Info.plist); a release build only, so a development build never takes the
    // scheme from the installed app.
    #[cfg(any(windows, target_os = "linux"))]
    if !cfg!(debug_assertions) {
        if let Err(error) = handle.deep_link().register_all() {
            eprintln!("hangar-drive: link scheme not registered: {error}");
        }
    }
    let links = handle.clone();
    handle.deep_link().on_open_url(move |event| {
        for url in event.urls() {
            open_link(&links, url.as_str(), false);
        }
    });
    let mut started_with_link = false;
    if let Ok(Some(urls)) = handle.deep_link().get_current() {
        for url in &urls {
            started_with_link |= open_link(&handle, url.as_str(), true);
        }
    }
    // `args_os`: `args` panics on an argument that is not Unicode, which any program can pass.
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    started_with_link |= explorer::open_from_args(&handle, &args);

    // A start at sign-in stays in the tray once the device is set up; every other start, and
    // every start before the setup is done, shows the window (ux-concept 3). Only the start at
    // sign-in needs the engine for that, so every other start shows the window right away.
    let autostarted = args.iter().any(|a| a == AUTOSTART_ARG);
    let shown = !autostarted || started_with_link;
    if shown {
        tray::show_main_window(&handle);
    }
    start_engine(handle, slot, engine_settings, counter, watch, !shown);
    Ok(())
}

/// Opens the engine on a thread of its own, after the window and the tray exist: opening reads
/// the index from disk and the identity from the keychain, which can take seconds (a slow
/// disk, a keychain that asks), and the first paint must not wait for that. Commands wait for
/// the engine in [`state::EngineSlot`]; the window gets its first snapshot as an event.
fn start_engine(
    app: AppHandle,
    slot: Arc<state::EngineSlot>,
    settings: EngineSettings,
    counter: Arc<TrafficCounter>,
    watch: conditions::ConditionsWatch,
    show_unless_set_up: bool,
) {
    let fallback = Arc::clone(&slot);
    let spawned = std::thread::Builder::new()
        .name("hangar-drive-open".into())
        .spawn(move || {
            let guard = state::OpenGuard(Arc::clone(&slot));
            apply_autostart_default(&app);
            let for_engine = watch.clone();
            match Engine::spawn(
                move || open_engine(settings, counter, for_engine),
                ENGINE_TICK,
            ) {
                Ok((engine, receiver)) => {
                    // The forwarder listens before a command can make the engine send.
                    events::forward(app.clone(), receiver);
                    let set_up = is_set_up(&engine);
                    // On every start, so the sister apps find this one (family.rs), once the
                    // synced folders are known: no entry ever names a program inside one.
                    match engine.query(|core| core.snapshot().folders) {
                        Ok(folders) => {
                            let roots: Vec<std::path::PathBuf> = folders
                                .iter()
                                .map(|folder| std::path::PathBuf::from(&folder.path))
                                .collect();
                            family::publish_own_install(&roots);
                        }
                        Err(error) => {
                            eprintln!("hangar-drive: install.json not written: {error}");
                        }
                    }
                    upkeep::spawn(watch, engine.clone());
                    let consent = lock(&app.state::<Shell>().settings).notes.clone();
                    app.state::<notes::Runtime>()
                        .open(&app, engine.clone(), consent);
                    slot.set(Ok(engine));
                    if show_unless_set_up && !set_up {
                        tray::show_main_window(&app);
                    }
                }
                Err(error) => {
                    eprintln!("hangar-drive: the sync engine did not start: {error}");
                    slot.set(Err(error.to_string()));
                    if show_unless_set_up {
                        tray::show_main_window(&app);
                    }
                }
            }
            drop(guard);
        });
    if let Err(error) = spawned {
        eprintln!("hangar-drive: the engine thread not started: {error}");
        fallback.set(Err(error.to_string()));
    }
}

/// Autostart is on by default (ux-concept 3, 11), applied once; a release build only, so a
/// development build never registers itself to start at sign-in. It writes to the registry and
/// the settings file, so it runs on the opener thread, not on the setup path.
fn apply_autostart_default(app: &AppHandle) {
    if cfg!(debug_assertions) {
        return;
    }
    let shell = app.state::<Shell>();
    if lock(&shell.settings).autostart_applied {
        // Repairs the unquoted entry an earlier version left behind; an entry turned off stays off.
        quote_autostart_entry(app);
        return;
    }
    if let Err(error) = enable_autostart(app) {
        eprintln!("hangar-drive: autostart not enabled: {error}");
    }
    lock(&shell.settings).autostart_applied = true;
    let _ = shell.save_settings();
}

/// Turns the start at sign-in on, with the program path quoted in the Run value.
pub(crate) fn enable_autostart(app: &AppHandle) -> Result<(), String> {
    app.autolaunch().enable().map_err(|e| e.to_string())?;
    quote_autostart_entry(app);
    Ok(())
}

/// The quoted Run value for `current`, when it is exactly the unquoted
/// `<exe> <args>` that auto-launch 0.6.0 writes; None for every other value.
///
/// Unquoted, a path with a space (`C:\Users\A B\...`) lets Windows try `C:\Users\A.exe`
/// first (CWE-428). A Windows path cannot hold `"`, so wrapping it is enough.
#[cfg_attr(not(windows), allow(dead_code))]
fn quoted_autostart_value(current: &str, exe: &str, args: &[&str]) -> Option<String> {
    let rest = args.join(" ");
    if current != format!("{exe} {rest}") || exe.contains('"') {
        return None;
    }
    Some(format!("\"{exe}\" {rest}"))
}

/// Rewrites the Run value auto-launch just wrote (same name, under the same root) in its
/// quoted form. auto-launch reports the entry as on whenever the value exists, whatever its
/// text, so `is_enabled` keeps answering correctly (auto-launch 0.6.0, `is_registered`).
#[cfg(windows)]
fn quote_autostart_entry(app: &AppHandle) {
    use windows_registry::{CURRENT_USER, LOCAL_MACHINE};
    const RUN: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
    // The plugin names the value after the package and points it at `current_exe` as shown.
    let name = &app.package_info().name;
    let exe = match std::env::current_exe() {
        Ok(path) => path.display().to_string(),
        Err(error) => {
            eprintln!("hangar-drive: autostart entry not checked: {error}");
            return;
        }
    };
    // HKLM too: auto-launch writes there first when the app runs with admin rights.
    for root in [CURRENT_USER, LOCAL_MACHINE] {
        let Ok(key) = root.options().read().write().open(RUN) else {
            continue;
        };
        let Ok(current) = key.get_string(name) else {
            continue;
        };
        if let Some(quoted) = quoted_autostart_value(&current, &exe, &[AUTOSTART_ARG]) {
            if let Err(error) = key.set_string(name, quoted) {
                eprintln!("hangar-drive: autostart entry not quoted: {error}");
            }
        }
    }
}

/// Windows only so far. The macOS launch agent stores program and arguments apart; the Linux
/// `.desktop` entry of auto-launch 0.6.0 has the same unquoted `Exec=` line, to be handled once
/// Linux ships a bundle.
#[cfg(not(windows))]
fn quote_autostart_entry(_app: &AppHandle) {}

/// Starts the app and returns once it quits. With [`cleanup::ARG`] (the uninstaller) it only
/// forgets the account on this device and exits.
pub fn run() -> tauri::Result<()> {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if cleanup::requested(&args) {
        std::process::exit(cleanup::run());
    }
    let context = tauri::generate_context!();
    let updates = updater::Updates {
        enabled: updater::configured(context.config().plugins.0.get("updater")),
    };
    // First: a second start hands its link to this one and exits before anything else of it
    // runs. With the `deep-link` feature the link arrives through `on_open_url`.
    let mut builder =
        tauri::Builder::default().plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            // A context menu verb of the Explorer (explorer.rs); any other second start only
            // shows the window.
            explorer::open_from_args(app, &args);
            tray::show_main_window(app);
        }));
    // Registered only with a public key and an endpoint in tauri.conf.json: its configuration
    // needs both, and without them no update may run (`install_update` refuses).
    if updates.enabled {
        builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    }
    builder
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec![AUTOSTART_ARG]),
        ))
        .manage(updates)
        .register_uri_scheme_protocol(print::SCHEME, print::respond)
        .setup(setup)
        .on_window_event(on_window_event)
        .invoke_handler(command_handler!())
        .build(context)?
        .run(|app, event| match event {
            // The tray keeps the app alive without a visible window; only `quit` (an exit
            // with a code) ends it.
            tauri::RunEvent::ExitRequested {
                code: None, api, ..
            } => api.prevent_exit(),
            // Every way out (the window's and the tray's Quit, the system ending the session)
            // passes here; a copied code must not outlive the app (security review LOW 2).
            tauri::RunEvent::Exit => {
                commands::clear_copied_secret(app);
                app.state::<notes::Runtime>().stop();
            }
            _ => {}
        });
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    // Security review L3: the main window loads only the app's own origin, and the dev server
    // only in a development build.
    #[test]
    fn the_main_window_stays_on_its_own_origin() {
        let url = |t: &str| tauri::Url::parse(t).unwrap();
        for own in [
            "tauri://localhost/",
            "tauri://localhost/index.html#/settings",
            "http://tauri.localhost/",
            "https://tauri.localhost/index.html",
        ] {
            assert!(super::main_may_navigate(&url(own), false), "{own}");
        }
        assert!(super::main_may_navigate(
            &url("http://localhost:1420/"),
            true
        ));
        assert!(!super::main_may_navigate(
            &url("http://localhost:1420/"),
            false
        ));
        for other in [
            "https://drive.example/",
            "http://localhost:1421/",
            "http://tauri.localhost.evil/",
            "http://tauri.localhost:8080/",
            "file:///C:/Windows/",
            "hangar-print://localhost/x",
            "http://hangar-print.localhost/x",
            "javascript:alert(1)",
            "data:text/html,x",
        ] {
            assert!(!super::main_may_navigate(&url(other), true), "{other}");
        }
        // The main window is built in code (with the guard), not from the config.
        let conf: Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(conf["app"]["windows"], serde_json::json!([]));
    }

    // ADR 0004: the deep link plugin hands a link over as a parsed `Url`, and `open_link` reads
    // `as_str()`. That round trip keeps the encoding and the form, so `parse` finds the same
    // path as in the link Hangar wrote: escaped spaces, `%2B`, UTF-8 escapes, and raw
    // characters the URL parser escapes itself.
    #[test]
    fn an_add_folder_link_survives_the_url_parser_of_the_plugin() {
        let (written, expected) = if cfg!(windows) {
            (
                [
                    "hangar-drive://add-folder?path=C%3A%5CUsers%5Cmarker%5CMy%20Project",
                    "hangar-drive://add-folder?path=C%3A%5CC%2B%2B%20Work%5CB%C3%BCro",
                    "hangar-drive://add-folder?path=C:/Users/marker/Caf\u{e9} \u{65e5}\u{672c}",
                    "hangar-drive://add-folder/?path=C%3A%5Cmarker",
                ],
                [
                    r"C:\Users\marker\My Project",
                    "C:\\C++ Work\\B\u{fc}ro",
                    "C:/Users/marker/Caf\u{e9} \u{65e5}\u{672c}",
                    r"C:\marker",
                ],
            )
        } else {
            (
                [
                    "hangar-drive://add-folder?path=%2Fhome%2Fmarker%2FMy%20Project",
                    "hangar-drive://add-folder?path=%2Fsrv%2FC%2B%2B%20Work%2FB%C3%BCro",
                    "hangar-drive://add-folder?path=/home/marker/Caf\u{e9} \u{65e5}\u{672c}",
                    "hangar-drive://add-folder/?path=%2Fmarker",
                ],
                [
                    "/home/marker/My Project",
                    "/srv/C++ Work/B\u{fc}ro",
                    "/home/marker/Caf\u{e9} \u{65e5}\u{672c}",
                    "/marker",
                ],
            )
        };
        for (link, path) in written.iter().zip(expected) {
            let url = tauri::Url::parse(link).unwrap();
            let handed = url.as_str();
            assert!(crate::handover::is_add_folder(handed), "{handed}");
            assert_eq!(
                crate::handover::parse(handed).unwrap(),
                std::path::PathBuf::from(path),
                "{link} became {handed}"
            );
            // A link that was percent-encoded already comes through unchanged.
            if !link.contains(' ') {
                assert_eq!(handed, *link);
            }
        }
        // What the URL parser cannot repair stays refused: a fragment and a second parameter.
        for bad in [
            "hangar-drive://add-folder?path=%2Fmarker#x",
            "hangar-drive://add-folder?path=%2Fmarker&mode=silent",
        ] {
            let url = tauri::Url::parse(bad).unwrap();
            assert!(crate::handover::parse(url.as_str()).is_err(), "{bad}");
        }
    }

    /// Hangar's encoder for the link (its `hangar_drive::percent_encode`, ADR 0004 addendum
    /// 2026-11-29): every byte outside the RFC 3986 unreserved set as `%XX`, upper case.
    fn encoded_as_hangar_does(path: &str) -> String {
        let mut out = String::from("hangar-drive://add-folder?path=");
        for byte in path.bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
                out.push(char::from(byte));
            } else {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
        out
    }

    // The sender's side of the contract: characters that end or split a query (`#`, `&`, `=`,
    // `%`) and every other reserved one stand in folder names, and Hangar escapes them all, so
    // the encoded link must come through the plugin's URL parser and `parse` as the same path.
    #[test]
    fn a_link_encoded_as_hangar_encodes_it_names_the_same_folder() {
        let paths: Vec<String> = if cfg!(windows) {
            [
                r"C:\Users\marker\R&D #1 (100%)",
                r"D:\marker\a=b; c,d [e] {f} @g $h !i 'j' ~k",
                "C:\\Users\\marker\\Gr\u{fc}\u{df}e \u{65e5}\u{672c} C++",
            ]
            .map(String::from)
            .to_vec()
        } else {
            [
                "/home/marker/R&D #1 (100%)",
                "/srv/marker/a=b; c,d [e] {f} @g $h !i 'j' ~k ?l *m <n> |o \"p\" q:r \\s",
                "/home/marker/Gr\u{fc}\u{df}e \u{65e5}\u{672c} C++",
            ]
            .map(String::from)
            .to_vec()
        };
        for path in &paths {
            let link = encoded_as_hangar_does(path);
            let url = tauri::Url::parse(&link).unwrap();
            assert_eq!(url.as_str(), link, "the URL parser changed {link}");
            assert_eq!(
                crate::handover::parse(url.as_str()).unwrap(),
                std::path::PathBuf::from(path),
                "{link}"
            );
        }
    }

    // ADR 0004: Hangar reads `folders.json` at a fixed place, so the place is part of the
    // contract: `dirs::config_local_dir()/Hangar Drive/public/` for a release build (on Linux
    // `$XDG_CONFIG_HOME` or `~/.config`, not `~/.local/share`), `.../Hangar Drive/dev/public/`
    // for a development build. Moving the index would move the file and break every reader.
    #[test]
    fn the_folder_list_lies_where_the_contract_says() {
        let Some(base) = dirs::config_local_dir() else {
            return;
        };
        let product = base.join("Hangar Drive");
        let expected = if cfg!(debug_assertions) {
            product.join("dev").join("public")
        } else {
            product.join("public")
        };
        assert_eq!(crate::public_folders::default_dir(), Some(expected));
    }

    /// The source of `build_main_window`, up to the next function.
    fn main_window_builder() -> &'static str {
        let source = include_str!("lib.rs");
        let start = source.find("fn build_main_window").unwrap();
        let end = start
            + source[start..]
                .find(
                    "
}
",
                )
                .unwrap();
        &source[start..end]
    }

    // Security review, information finding: the page never gets the path of a dropped file; the
    // builder turns Tauri's drag and drop handler off. (The page may read a dropped file's
    // content through HTML5, as the recovery screen does with a key file.)
    #[test]
    fn the_main_window_gets_no_paths_of_dropped_files() {
        let builder = main_window_builder();
        assert!(
            builder.contains(".disable_drag_drop_handler()"),
            "{builder}"
        );
        assert!(builder.contains(".build()"));
    }

    // The window starts at the owner's working size, never below the minimum the layout is made
    // for, and never larger than the monitor's work area (a laptop at 150 % scaling).
    #[test]
    fn the_main_window_starts_large_but_inside_the_screen() {
        let (width, height) = super::MAIN_WINDOW_SIZE;
        let (min_width, min_height) = super::MAIN_WINDOW_MIN_SIZE;
        assert_eq!((width, height), (1040.0, 850.0));
        assert!(width >= min_width && height >= min_height);
        let builder = main_window_builder();
        for call in [
            ".inner_size(MAIN_WINDOW_SIZE.0, MAIN_WINDOW_SIZE.1)",
            ".min_inner_size(MAIN_WINDOW_MIN_SIZE.0, MAIN_WINDOW_MIN_SIZE.1)",
            ".prevent_overflow()",
            ".center()",
        ] {
            assert!(builder.contains(call), "{call}");
        }
    }

    // Hardening: neither window lets its page open another one, and the page's prototypes are
    // frozen; the CSP names every source kind the page does not use.
    #[test]
    fn the_pages_open_no_windows_and_load_only_their_own_scripts() {
        let deny = ".on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)";
        assert!(main_window_builder().contains(deny));
        let commands = include_str!("commands.rs");
        let print = &commands[commands.find("crate::print::WINDOW,").unwrap()..];
        assert!(print[..print.find(".build()").unwrap()].contains(deny));
        let conf: Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let security = &conf["app"]["security"];
        assert_eq!(security["freezePrototype"], Value::Bool(true));
        let csp = security["csp"].as_str().unwrap();
        for directive in [
            "default-src 'self'",
            "script-src 'self'",
            "frame-src 'none'",
            "worker-src 'none'",
            "object-src 'none'",
            "form-action 'none'",
            "frame-ancestors 'none'",
        ] {
            assert!(csp.split("; ").any(|d| d == directive), "{directive}");
        }
        assert!(!csp.contains("unsafe-eval"));
        assert!(!csp.contains("script-src 'self' 'unsafe-inline'"));
    }

    // ADR 0001, section 8: the installer ships the notices of every third-party component, and
    // `get_licenses` reads them under the name the bundle gives them (generated by
    // tools/third_party_notices.py, checked against the lock files there).
    #[test]
    fn the_bundle_ships_the_third_party_notices() {
        let conf: Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(
            conf["bundle"]["resources"]["../THIRD_PARTY_NOTICES.md"],
            crate::commands::NOTICES_RESOURCE
        );
        let notices = include_str!("../../THIRD_PARTY_NOTICES.md");
        for name in [
            "option-ext",
            "xxhash-rust",
            "ring",
            "ed25519-dalek",
            "react",
            "Rust standard library",
        ] {
            assert!(notices.contains(&format!("\n| {name} | ")), "{name}");
        }
        assert!(notices.contains("Mozilla Public License Version 2.0"));
    }

    fn version_in(json: &str) -> String {
        let value: Value = serde_json::from_str(json).unwrap();
        value["version"].as_str().unwrap().to_owned()
    }

    // The code always carries the upcoming version, in all three places at once: the crate, the
    // Tauri config (installer and window) and package.json (frontend).
    #[test]
    fn crate_tauri_config_and_package_json_carry_the_same_version() {
        let crate_version = env!("CARGO_PKG_VERSION");
        assert_eq!(
            version_in(include_str!("../tauri.conf.json")),
            crate_version,
            "tauri.conf.json"
        );
        assert_eq!(
            version_in(include_str!("../../package.json")),
            crate_version,
            "package.json"
        );
    }

    /// X.Y.Z of `X.Y.Z` or `X.Y.Z+B` (ADR 0002); `None` for anything else, such as `X.Y.Z-B`.
    fn base_version(version: &str) -> Option<[u64; 3]> {
        let (base, build) = match version.split_once('+') {
            Some((base, build)) => (base, Some(build)),
            None => (version, None),
        };
        if build.is_some_and(|build| build.is_empty() || !build.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        let mut parts = base.split('.').map(|part| {
            (!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
                .then(|| part.parse::<u64>().ok())
                .flatten()
        });
        let parsed = [parts.next()??, parts.next()??, parts.next()??];
        parts.next().is_none().then_some(parsed)
    }

    #[test]
    fn base_version_reads_only_the_internal_forms() {
        assert_eq!(base_version("0.12.224+1548"), Some([0, 12, 224]));
        assert_eq!(base_version("0.10.0"), Some([0, 10, 0]));
        assert_eq!(base_version("0.1.0-12"), None);
        assert_eq!(base_version("0.1.0+"), None);
        assert_eq!(base_version("0.1"), None);
        assert_eq!(base_version("0.1.0.4"), None);
    }

    // The internal form is X.Y.Z or X.Y.Z+B: NSIS takes the Windows file version X.Y.Z.B only from
    // the build metadata after "+", and "-B" would make it a pre-release.
    #[test]
    fn the_crate_version_follows_the_scheme() {
        let version = env!("CARGO_PKG_VERSION");
        assert!(base_version(version).is_some(), "{version}");
    }

    // The code carries the upcoming version, so its X.Y.Z is the highest entry in the changelog.
    #[test]
    fn the_crate_version_is_the_highest_changelog_entry() {
        let changelog: Value =
            serde_json::from_str(include_str!("../../src/changelog.json")).unwrap();
        let highest = changelog
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| base_version(entry["version"].as_str().unwrap()).unwrap())
            .max()
            .unwrap();
        assert_eq!(
            base_version(env!("CARGO_PKG_VERSION")).unwrap(),
            highest,
            "changelog.json"
        );
    }

    // CWE-428 (security review, low): auto-launch 0.6.0 writes the Run value as
    // `<exe> --autostart` without quotes. With a space in the path Windows may start
    // `C:\Program.exe` or `C:\Users\A.exe` first. Only that exact unquoted form of this exe is
    // replaced by its quoted form; anything else in the value is left alone.
    #[test]
    fn the_autostart_value_quotes_the_path() {
        let exe = r"C:\Users\A B\AppData\Local\Hangar Drive\hangar-drive.exe";
        let unquoted = format!("{exe} --autostart");
        let quoted = format!("\"{exe}\" --autostart");
        assert_eq!(
            super::quoted_autostart_value(&unquoted, exe, &["--autostart"]),
            Some(quoted.clone())
        );
        // Already quoted, written by someone else, or for another exe: nothing to rewrite.
        for other in [
            quoted.as_str(),
            r"C:\Other\tool.exe --autostart",
            r"C:\Users\A B\AppData\Local\Hangar Drive\hangar-drive.exe",
            "",
        ] {
            assert_eq!(
                super::quoted_autostart_value(other, exe, &["--autostart"]),
                None,
                "{other}"
            );
        }
        // A path without spaces is quoted too, so the value has one form only.
        assert_eq!(
            super::quoted_autostart_value(
                r"C:\HD\hd.exe --autostart",
                r"C:\HD\hd.exe",
                &["--autostart"]
            ),
            Some(r#""C:\HD\hd.exe" --autostart"#.to_string())
        );
    }

    // How Windows splits the value into program and arguments (`CommandLineToArgvW`, the
    // rules of the C runtime): the quoted value names the whole path and the one argument;
    // the unquoted one, as auto-launch writes it, breaks the path at its first space. Builds
    // the value only, the registry is not touched.
    #[cfg(windows)]
    #[test]
    fn windows_reads_the_quoted_autostart_value_as_one_program_and_its_argument() {
        fn split(command: &str) -> Vec<String> {
            use windows_sys::Win32::Foundation::LocalFree;
            use windows_sys::Win32::UI::Shell::CommandLineToArgvW;
            let wide: Vec<u16> = command.encode_utf16().chain(Some(0)).collect();
            let mut count = 0;
            // SAFETY: `wide` is NUL-terminated and outlives the call; the returned array holds
            // `count` NUL-terminated strings and is freed once with `LocalFree`.
            unsafe {
                let argv = CommandLineToArgvW(wide.as_ptr(), &mut count);
                assert!(!argv.is_null());
                let parts = (0..usize::try_from(count).unwrap())
                    .map(|i| {
                        let arg = *argv.add(i);
                        let len = (0..).take_while(|&n| *arg.add(n) != 0).count();
                        String::from_utf16(std::slice::from_raw_parts(arg, len)).unwrap()
                    })
                    .collect();
                LocalFree(argv.cast());
                parts
            }
        }
        let exe = r"C:\Users\A B\AppData\Local\Hangar Drive\hangar-drive.exe";
        let unquoted = format!("{exe} --autostart");
        let quoted =
            super::quoted_autostart_value(&unquoted, exe, &[super::AUTOSTART_ARG]).unwrap();
        assert_eq!(split(&quoted), [exe, "--autostart"]);
        assert_eq!(split(&unquoted)[0], r"C:\Users\A");
    }
}
