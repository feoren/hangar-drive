//! `public/folders.json` (ADR 0004): which folders this device syncs, for other programs of the
//! same user, Hangar first of all. Contract `drive-folders 1`, exactly:
//!
//! `{"contract":"drive-folders 1","appVersion":"X.Y.Z","updated":<ms>,"setUp":<bool>,
//! "folders":[{"path":"<absolute local path>","name":"<display name>","state":"active|paused|stopped"}]}`
//!
//! Nothing else goes in: no IDs, no server, no secrets. The file lives in `public/` next to the
//! sync index (a development build's `dev/public/`), is replaced atomically and is written only
//! when its content (without `updated`) changed. A failed write is logged and tried again with
//! the next snapshot; it never disturbs the app.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use hangar_drive_sync::api::{FolderStatus, SetupState, Snapshot};
use serde::{Deserialize, Serialize};

use crate::state::lock;

/// The contract's name and major version; a reader refuses any other.
pub const CONTRACT: &str = "drive-folders 1";
pub const DIR_NAME: &str = "public";
pub const FILE_NAME: &str = "folders.json";
/// A file larger than this at start is not ours and is simply replaced.
const MAX_FILE_LEN: u64 = 1024 * 1024;

/// A folder's state in the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PublicState {
    /// Syncs: up to date, uploading or downloading.
    Active,
    /// Paused, the folder alone or all of the sync.
    Paused,
    /// Stopped and waiting for the person (missing, older state, removed device, limits).
    Stopped,
}

/// The contract state of a folder with `status`, while all of the sync is paused or not.
pub fn public_state(status: &FolderStatus, sync_paused: bool) -> PublicState {
    match status {
        FolderStatus::Stopped { .. } => PublicState::Stopped,
        FolderStatus::Paused => PublicState::Paused,
        FolderStatus::UpToDate
        | FolderStatus::Uploading { .. }
        | FolderStatus::Downloading { .. } => {
            if sync_paused {
                PublicState::Paused
            } else {
                PublicState::Active
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicFolder {
    pub path: String,
    pub name: String,
    pub state: PublicState,
}

/// Everything of the file but `updated`: what decides whether it is written again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Content {
    pub app_version: String,
    pub set_up: bool,
    pub folders: Vec<PublicFolder>,
}

/// The file as it is written, in the contract's field order.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct File {
    contract: String,
    app_version: String,
    updated: i64,
    set_up: bool,
    folders: Vec<PublicFolder>,
}

/// The content for `snapshot`: without an account (never set up, signed out, reset) the device
/// is not set up and lists no folder.
pub fn content_of(snapshot: &Snapshot, app_version: &str) -> Content {
    let set_up = snapshot.setup == SetupState::Done;
    let paused = snapshot.sync.pause.is_some();
    let folders = if set_up {
        snapshot
            .folders
            .iter()
            .map(|f| PublicFolder {
                path: f.path.clone(),
                name: f.name.clone(),
                state: public_state(&f.status, paused),
            })
            .collect()
    } else {
        Vec::new()
    };
    Content {
        app_version: app_version.to_owned(),
        set_up,
        folders,
    }
}

/// X.Y.Z of the crate version: the contract names the version without build metadata.
pub fn app_version(version: &str) -> &str {
    version.split(['+', '-']).next().unwrap_or(version)
}

/// The file's bytes for `content` at `updated` (milliseconds since the epoch).
pub fn render(content: &Content, updated: i64) -> Result<Vec<u8>, serde_json::Error> {
    serde_json::to_vec(&File {
        contract: CONTRACT.to_owned(),
        app_version: content.app_version.clone(),
        updated,
        set_up: content.set_up,
        folders: content.folders.clone(),
    })
}

/// The content of a file this contract wrote, or `None` for anything else.
fn read_content(path: &Path) -> Option<Content> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE_LEN {
        return None;
    }
    let file: File = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    (file.contract == CONTRACT).then_some(Content {
        app_version: file.app_version,
        set_up: file.set_up,
        folders: file.folders,
    })
}

/// Replaces `dir/folders.json` with `bytes` through a temporary file in the same folder and a
/// rename, so a reader sees the old file or the new one, never half of one.
///
/// Unix: the folder is narrowed to 0700 and the file is created 0600, so only this user reads
/// it. Windows: the folder lies in `%LOCALAPPDATA%` and inherits the profile's ACL, which admits
/// the user, SYSTEM and the administrators; other users of the computer cannot read it, every
/// program of the same user can, which is the file's purpose.
pub fn write_atomically(dir: &Path, bytes: &[u8]) -> std::io::Result<()> {
    replace_private(dir, FILE_NAME, bytes)
}

/// [`write_atomically`] for any file `name` in `dir`, with the same protection; the family's
/// `install.json` is written this way too (family.rs).
pub fn replace_private(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let temp = dir.join(format!(".{name}.tmp"));
    let written = write_private(&temp, bytes).and_then(|()| std::fs::rename(&temp, dir.join(name)));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

/// Writes `bytes` to a new file at `path` that only this user may read (security review I3): a
/// file or link left there (a crash, or another process of the user) is removed first, then the
/// file is created exclusively, on Unix with mode 0600 and without following a link that
/// appeared in between (`O_NOFOLLOW`), so nothing is written through a planted link.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// The folder of the public file: `public/` next to the sync index.
pub fn default_dir() -> Option<PathBuf> {
    crate::settings::index_path().and_then(|index| index.parent().map(|dir| dir.join(DIR_NAME)))
}

/// Writes the file from the snapshots, only when its content changed.
#[derive(Debug)]
pub struct Publisher {
    dir: Option<PathBuf>,
    app_version: String,
    /// What the file holds now, as far as this run knows: read at start, so a start with the
    /// same folders writes nothing.
    written: Mutex<Option<Content>>,
}

impl Publisher {
    pub fn new(dir: Option<PathBuf>, version: &str) -> Self {
        let written = dir
            .as_deref()
            .and_then(|d| read_content(&d.join(FILE_NAME)));
        Self {
            dir,
            app_version: app_version(version).to_owned(),
            written: Mutex::new(written),
        }
    }

    /// Brings the file in line with `snapshot` at `now` (ms); whether it was written. Errors are
    /// logged; the content stays unwritten, so the next snapshot tries again.
    pub fn publish(&self, snapshot: &Snapshot, now: i64) -> bool {
        let Some(dir) = &self.dir else {
            return false;
        };
        let content = content_of(snapshot, &self.app_version);
        let mut written = lock(&self.written);
        if written.as_ref() == Some(&content) {
            return false;
        }
        let result = render(&content, now)
            .map_err(std::io::Error::other)
            .and_then(|bytes| write_atomically(dir, &bytes));
        match result {
            Ok(()) => {
                *written = Some(content);
                true
            }
            Err(error) => {
                eprintln!("hangar-drive: the public folder list was not written: {error}");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hangar_drive_sync::api::{Folder, StopReasonApi};
    use serde_json::{json, Value};

    fn dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn folder(name: &str, path: &str, status: FolderStatus) -> Folder {
        Folder {
            id: "00112233445566778899aabbccddeeff".into(),
            name: name.into(),
            path: path.into(),
            status,
            phase: hangar_drive_sync::api::FolderPhase::Idle,
            freeze_days: None,
            not_synced_count: 0,
            held_count: 0,
            bytes: Some(1),
            file_count: Some(1),
            excluded_count: 0,
            old_git_bytes: 0,
        }
    }

    /// A snapshot of a set-up device with `folders`, from the engine's own empty one.
    fn snapshot(set_up: bool, folders: Vec<Folder>) -> Snapshot {
        let mut snapshot: Snapshot = empty_snapshot();
        snapshot.setup = if set_up {
            SetupState::Done
        } else {
            SetupState::Needed
        };
        snapshot.folders = folders;
        snapshot
    }

    fn empty_snapshot() -> Snapshot {
        use hangar_drive_sync::engine::{Engine, EngineCore, EnginePorts, EngineSettings};
        use hangar_drive_sync::memory::{
            ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom,
        };
        let (handle, _events) = Engine::spawn(
            || {
                let shared = MemServer::new_shared();
                EngineCore::open(
                    EnginePorts {
                        store: Box::new(MemStore::new()),
                        keychain: Box::new(MemKeychain::default()),
                        clock: Box::new(ManualClock::at(1_795_651_200_000)),
                        entropy: Box::new(SeededRandom::new(5)),
                        fs: Box::new(|_path: &Path| {
                            Ok((
                                Box::new(std::sync::Arc::new(MemFs::new(true)))
                                    as Box<dyn hangar_drive_sync::ports::FileSystem>,
                                None,
                            ))
                        }),
                        server: Box::new(move |_config, _identity| {
                            Ok(Box::new(MemServer::connect(
                                &shared,
                                hangar_drive_protocol::ids::DeviceId::from_bytes([0; 16]),
                            )) as Box<_>)
                        }),
                        roots: Box::new(
                            |path: &Path, _existing: &[PathBuf]| Ok(path.to_path_buf()),
                        ),
                    },
                    EngineSettings::default(),
                )
            },
            std::time::Duration::from_millis(5),
        )
        .unwrap();
        handle.call(|core| core.snapshot()).unwrap()
    }

    #[test]
    fn folder_states_map_onto_the_three_values() {
        let stopped = FolderStatus::Stopped {
            reason: StopReasonApi::Missing,
        };
        for (status, paused, expected) in [
            (FolderStatus::UpToDate, false, PublicState::Active),
            (
                FolderStatus::Uploading { count: 3 },
                false,
                PublicState::Active,
            ),
            (
                FolderStatus::Downloading { count: 3 },
                false,
                PublicState::Active,
            ),
            (FolderStatus::Paused, false, PublicState::Paused),
            (stopped, false, PublicState::Stopped),
            // All of the sync paused: every running folder is paused, a stopped one stays so.
            (FolderStatus::UpToDate, true, PublicState::Paused),
            (
                FolderStatus::Uploading { count: 3 },
                true,
                PublicState::Paused,
            ),
            (FolderStatus::Paused, true, PublicState::Paused),
            (stopped, true, PublicState::Stopped),
        ] {
            assert_eq!(
                public_state(&status, paused),
                expected,
                "{status:?} {paused}"
            );
        }
    }

    #[test]
    fn the_file_has_exactly_the_contract_shape() {
        let snapshot = snapshot(
            true,
            vec![
                folder("Docs", r"C:\Users\marker\Docs", FolderStatus::UpToDate),
                folder("Fotos", "/home/marker/Fotos", FolderStatus::Paused),
            ],
        );
        let content = content_of(&snapshot, "0.1.0");
        let bytes = render(&content, 1_795_651_200_123).unwrap();
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(
            text.starts_with(r#"{"contract":"drive-folders 1","appVersion":"0.1.0","updated":1795651200123,"setUp":true,"folders":[{"path":"#),
            "{text}"
        );
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            value,
            json!({
                "contract": "drive-folders 1",
                "appVersion": "0.1.0",
                "updated": 1_795_651_200_123_i64,
                "setUp": true,
                "folders": [
                    { "path": r"C:\Users\marker\Docs", "name": "Docs", "state": "active" },
                    { "path": "/home/marker/Fotos", "name": "Fotos", "state": "paused" },
                ],
            })
        );
        // No ID, no server, nothing else.
        assert!(!text.contains("00112233"), "{text}");
        assert!(!text.contains("localhost"), "{text}");
    }

    #[test]
    fn without_an_account_the_device_is_not_set_up_and_lists_nothing() {
        let snapshot = snapshot(
            false,
            vec![folder("Docs", "/home/marker/Docs", FolderStatus::UpToDate)],
        );
        let content = content_of(&snapshot, "0.1.0");
        assert!(!content.set_up);
        assert!(content.folders.is_empty());
        let value: Value = serde_json::from_slice(&render(&content, 5).unwrap()).unwrap();
        assert_eq!(value["setUp"], json!(false));
        assert_eq!(value["folders"], json!([]));
    }

    #[test]
    fn the_version_is_named_without_build_metadata() {
        assert_eq!(app_version("0.1.0"), "0.1.0");
        assert_eq!(app_version("0.12.224+1548"), "0.12.224");
        assert_eq!(app_version("0.1.0-38"), "0.1.0");
        assert_eq!(app_version(env!("CARGO_PKG_VERSION")).split('.').count(), 3);
    }

    #[test]
    fn the_file_is_replaced_atomically_and_leaves_no_temporary_file() {
        let dir = dir("public-atomic");
        write_atomically(&dir, b"{\"first\":1}").unwrap();
        assert_eq!(
            std::fs::read(dir.join(FILE_NAME)).unwrap(),
            b"{\"first\":1}"
        );
        // A temporary file left from a crash is replaced, not appended to.
        std::fs::write(
            dir.join(format!(".{FILE_NAME}.tmp")),
            b"left over from a crash",
        )
        .unwrap();
        write_atomically(&dir, b"{\"second\":2}").unwrap();
        assert_eq!(
            std::fs::read(dir.join(FILE_NAME)).unwrap(),
            b"{\"second\":2}"
        );
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![FILE_NAME.to_owned()]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(&dir.join(FILE_NAME)), 0o600);
            // Security review I3: a link planted at the temporary file's place is removed, not
            // written through.
            let outside = dir.with_file_name("public-atomic-outside.txt");
            std::fs::write(&outside, b"marker").unwrap();
            std::os::unix::fs::symlink(&outside, dir.join(format!(".{FILE_NAME}.tmp"))).unwrap();
            write_atomically(&dir, b"{\"third\":3}").unwrap();
            assert_eq!(std::fs::read(&outside).unwrap(), b"marker");
            assert_eq!(
                std::fs::read(dir.join(FILE_NAME)).unwrap(),
                b"{\"third\":3}"
            );
            assert_eq!(mode(&dir.join(FILE_NAME)), 0o600);
            let _ = std::fs::remove_file(&outside);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_write_is_tried_again_and_never_panics() {
        let base = dir("public-blocked");
        std::fs::create_dir_all(&base).unwrap();
        // A file where the folder should be: every write fails.
        let blocked = base.join("public");
        std::fs::write(&blocked, b"x").unwrap();
        let publisher = Publisher::new(Some(blocked.clone()), "0.1.0");
        let snapshot = snapshot(true, Vec::new());
        assert!(!publisher.publish(&snapshot, 1));
        std::fs::remove_file(&blocked).unwrap();
        assert!(
            publisher.publish(&snapshot, 2),
            "the next snapshot writes it"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_file_is_written_only_when_its_content_changes() {
        let dir = dir("public-changes");
        let path = dir.join(FILE_NAME);
        let docs = || folder("Docs", "/home/marker/Docs", FolderStatus::UpToDate);
        let publisher = Publisher::new(Some(dir.clone()), "0.1.0+38");
        assert!(
            publisher.publish(&snapshot(true, vec![docs()]), 100),
            "at start"
        );
        let first: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(first["appVersion"], json!("0.1.0"));
        assert_eq!(first["updated"], json!(100));
        // Progress, sizes and counts are not in the file: no write, `updated` stays.
        let mut busy = docs();
        busy.status = FolderStatus::Uploading { count: 7 };
        busy.bytes = Some(99);
        assert!(!publisher.publish(&snapshot(true, vec![docs()]), 200));
        assert!(!publisher.publish(&snapshot(true, vec![busy]), 300));
        let unchanged: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(unchanged["updated"], json!(100));
        // A state, a new folder, a sign-out: written.
        let mut paused = docs();
        paused.status = FolderStatus::Paused;
        assert!(publisher.publish(&snapshot(true, vec![paused.clone()]), 400));
        let photos = folder("Fotos", "/home/marker/Fotos", FolderStatus::UpToDate);
        assert!(publisher.publish(&snapshot(true, vec![paused, photos]), 500));
        assert!(publisher.publish(&snapshot(false, Vec::new()), 600));
        let last: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(last["setUp"], json!(false));
        assert_eq!(last["updated"], json!(600));

        // A new start with the same content writes nothing; another version writes.
        let again = Publisher::new(Some(dir.clone()), "0.1.0");
        assert!(!again.publish(&snapshot(false, Vec::new()), 700));
        let newer = Publisher::new(Some(dir.clone()), "0.2.0");
        assert!(newer.publish(&snapshot(false, Vec::new()), 800));
        // A file of another contract or no JSON at all is replaced.
        std::fs::write(&path, b"{\"contract\":\"drive-folders 2\"}").unwrap();
        let other = Publisher::new(Some(dir.clone()), "0.2.0");
        assert!(other.publish(&snapshot(false, Vec::new()), 900));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_file_lives_in_public_next_to_the_index() {
        if let (Some(dir), Some(index)) = (default_dir(), crate::settings::index_path()) {
            assert_eq!(dir.parent(), index.parent());
            assert!(dir.ends_with(DIR_NAME));
        }
    }
}
