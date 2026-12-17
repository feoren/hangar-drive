//! The window's commands: one per method of the `Backend` interface (src/backend/types.ts), in
//! snake case, with the window's camelCase arguments. Each is a thin layer: it reads its input,
//! calls one engine method on the engine thread (`Shell::engine`) or one OS service of the
//! shell (dialogs, clipboard, file manager, tray, autostart), and shapes the answer as the
//! window's decoders read it (src/backend/tauri/decoders.ts). The logic stays in the engine.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hangar_drive_sync::api::{
    AcceptedHeads, ApiResult, BeginError, ChangePage, ConflictGroup, Device, DeviceList,
    DeviceNameError, FixServerError, FolderRefusal, FolderRefusalView, GeneratedAnswer,
    GeneratedEntry, GeneratedFiles, InspectedLink, InviteCheck, InviteError, KeyRecovery,
    LinkProblem, NameError, NameIssue, NotSyncedEntry, NumberRows, PairError, PauseDuration,
    QrMatrix, RecoverError, RecoveryCodeView, RecoveryReminder, RenameError, RestoreOutcome,
    ServerNumberView, SetupState, Snapshot, StorageOverview, Timeline, TrashItem, VersionTree,
    Warning,
};
use hangar_drive_sync::error::SyncError;
use hangar_drive_sync::folder::ReanchorOutcome;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager as _, State};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_clipboard_manager::ClipboardExt as _;
use tauri_plugin_dialog::DialogExt as _;
use zeroize::Zeroizing;

use crate::clipboard::{Clipboard, ClipboardError};
use crate::documents::{SheetDocument, ShownCode};
use crate::error::CommandError;
use crate::folder_location::{Created, FreshFolder, NotCreated, Proposal};
use crate::handover::{Notice, Outcome};
use crate::state::{lock, DialogGuard, Place, Shell};

type Answer<T> = Result<T, CommandError>;
/// Counting local files stops here (ux-concept 6.5 shows "at least").
const COUNT_LIMIT: u64 = 1_000_000;
const TIMELINE_LIMIT: usize = 500;
const TRASH_DEPTH: usize = 200;

// ---------------------------------------------------------------------------------------------
// Shapes the window reads

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PickResult {
    /// `token` names the place in every later command (security review L2); `path` is for
    /// display only.
    Picked {
        path: String,
        name: String,
        token: String,
    },
    Cancelled,
    Refused {
        reason: FolderRefusal,
        folder: Option<String>,
    },
}

impl From<FolderRefusalView> for PickResult {
    fn from(view: FolderRefusalView) -> Self {
        PickResult::Refused {
            reason: view.reason,
            folder: view.folder,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SaveResult {
    Saved {
        path: String,
    },
    Cancelled,
    InSyncFolder,
    /// The chosen place lies in another sync client's or a cloud folder (OneDrive, Dropbox,
    /// Google Drive, iCloud Drive; security review M2); recovery file only.
    InCloudFolder,
}

#[derive(Debug, Serialize)]
pub struct FolderPlace {
    path: String,
    name: String,
    token: String,
}

#[derive(Debug, Serialize)]
pub struct PairWaiting {
    path: &'static str,
    safety: NumberRows,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountFolder {
    id: String,
    name: String,
    size: u64,
    proposed_path: String,
    proposed_token: String,
}

#[derive(Debug, Serialize)]
pub struct AccountFolders {
    folders: Vec<AccountFolder>,
    free: u64,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FolderNumber {
    Number { number: NumberRows },
    Offline,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoToken {
    undo_token: String,
}

/// The engine's offer with the QR code the shell draws: `qr` as the window's type names it, and
/// `qrSvg`, the same code as an SVG document.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingOffer {
    id: String,
    link: String,
    code: Vec<String>,
    host: String,
    account: String,
    qr: QrMatrix,
    qr_svg: String,
    expires_at: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    autostart: bool,
    language: String,
    folder_view: String,
    show_traffic: bool,
    folder_groups: Vec<crate::settings::FolderGroup>,
    auto_update_check: bool,
    auto_exclude_generated: bool,
}

/// Where new folders go, as the settings show it (`folder_location::FolderLocation`).
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FolderLocationView {
    Standard {
        path: String,
    },
    Chosen {
        path: String,
    },
    /// The chosen `path` is not there now; new folders go to `fallback`.
    Unreachable {
        path: String,
        fallback: String,
    },
    /// The chosen `path` no longer passes the checks; new folders go to `fallback`.
    Refused {
        path: String,
        fallback: String,
    },
}

impl From<&crate::folder_location::FolderLocation> for FolderLocationView {
    fn from(location: &crate::folder_location::FolderLocation) -> Self {
        use crate::folder_location::FolderLocation;
        match location {
            FolderLocation::Standard(path) => Self::Standard {
                path: path_text(path),
            },
            FolderLocation::Chosen(path) => Self::Chosen {
                path: path_text(path),
            },
            FolderLocation::Unreachable { chosen, standard } => Self::Unreachable {
                path: path_text(chosen),
                fallback: path_text(standard),
            },
            FolderLocation::Refused { chosen, standard } => Self::Refused {
                path: path_text(chosen),
                fallback: path_text(standard),
            },
        }
    }
}

/// How `chooseFolderLocation` ended.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum LocationChoice {
    /// The place is kept in the settings; new folders go there.
    Chosen {
        location: FolderLocationView,
    },
    Cancelled,
    /// Nothing changed; `folder` names the synced folder the place lies in.
    Refused {
        reason: crate::folder_location::Refusal,
        folder: Option<String>,
    },
}

#[derive(Debug, Serialize)]
pub struct About {
    version: String,
    build: Option<u64>,
    /// Updates are set up (`updater::Updates::enabled`), so the window offers them.
    updates: bool,
}

/// How `deleteFolderEverywhere` ended, after the native confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DeleteOutcome {
    /// The person confirmed; the folder is deleted on every device.
    Deleted,
    /// The person said no in the native dialog; nothing changed.
    Kept,
}

/// How `confirmServerNumber` ended, after the native confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ServerConfirm {
    /// The person confirmed; the key whose number was shown is the pin now.
    Confirmed,
    /// The person said no in the native dialog; nothing changed.
    Declined,
}

/// How an action behind a native confirmation ended (security review M4): removing a device,
/// resetting or disconnecting this device, re-anchoring a folder, turning autostart off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Confirmation {
    /// The person confirmed; the action ran.
    Confirmed,
    /// The person said no in the native dialog; nothing changed.
    Declined,
}

/// How `resetDevice` ended. `RecoveryPending`: a recovery sent its change and this device has
/// not joined yet, so its key may be the account's only one (follow-up review LOW 7); nothing
/// was asked and nothing changed, and the window explains before it offers
/// `resetDeviceDiscardingRecovery`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ResetOutcome {
    /// The person confirmed; this device was reset.
    Confirmed,
    /// The person said no in the native dialog; nothing changed.
    Declined,
    /// Refused while a recovery is pending; nothing changed.
    RecoveryPending,
}

/// How `reanchor` ended. `Held`: the person confirmed, and the re-anchor stopped before anything
/// went out, because many files on the disk look encrypted (security review S1 of the
/// re-anchor); the folder waits for the decision on them, not "running again".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ReanchorAnswer {
    /// The person confirmed; the re-anchor commit went out.
    Confirmed,
    /// The person said no in the native dialog; nothing changed.
    Declined,
    /// The person confirmed; the folder stopped for files that look encrypted instead.
    Held,
}

impl From<ReanchorOutcome> for ReanchorAnswer {
    fn from(outcome: ReanchorOutcome) -> Self {
        match outcome {
            ReanchorOutcome::Reanchored => Self::Confirmed,
            ReanchorOutcome::StoppedSuspicious => Self::Held,
        }
    }
}

impl From<bool> for Confirmation {
    fn from(yes: bool) -> Self {
        if yes {
            Self::Confirmed
        } else {
            Self::Declined
        }
    }
}

/// How `confirmRecoveryGroup` ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RecoveryCheck {
    /// The group matched: the account came into being, or the renewed code replaced the old one.
    Confirmed,
    /// The typed group is not the asked one.
    Wrong,
    /// The group matched a renewed code, but the person said no in the native dialog; the old
    /// code stays valid.
    Declined,
}

/// Why the last step of a recovery (`finishRecoveryCleanup`) did not add this device, where the
/// window has something to say beyond a general error. `ListChanged`: nothing was written, the
/// person chooses again from the new list. `Unreachable`: the same step is tried again. The
/// others: the step cannot succeed with this sheet, so the window offers to start the recovery
/// again. Any other engine error stays an error. The engine keeps the choice (or, after the
/// append, the pending recovery) in every case but a new start, so trying again is safe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RecoveryCleanupError {
    /// The account's devices changed since they were shown; nothing was written.
    ListChanged,
    /// The server could not be reached; the step can be tried again.
    Unreachable,
    /// The code stopped working between the steps (another device removed its recovery device).
    Used,
    /// The code does not belong to the account (any more).
    Unknown,
    /// The server's identity does not match the sheet, or the connection is not secure.
    Insecure,
}

impl RecoveryCleanupError {
    /// Only the engine's typed refusals name a reason; a message text never does, so a reworded
    /// error falls back to a plain (repeatable) error instead of a wrong reason.
    fn of(error: &SyncError) -> Option<Self> {
        use hangar_drive_sync::ports::NetError;
        match error {
            SyncError::RecoveryListChanged => Some(Self::ListChanged),
            SyncError::RecoveryCodeUsed => Some(Self::Used),
            SyncError::RecoveryCodeUnknown => Some(Self::Unknown),
            SyncError::Net(NetError::PinMismatch | NetError::Tls(_)) => Some(Self::Insecure),
            SyncError::Net(net) if net.is_transient() => Some(Self::Unreachable),
            _ => None,
        }
    }
}

/// How `resolveMassDelete` ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MassDeleteOutcome {
    /// Restored or deleted, `count` files.
    Resolved { count: u64 },
    /// "Delete" was declined in the native dialog; the deletions still wait.
    Declined,
}

/// How `acceptRemovedHeads` ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum HeadsAnswer {
    /// The changes are taken in.
    Accepted(AcceptedHeads),
    /// The person said no in the native dialog; the folder stays stopped.
    Declined,
}

/// How joining an account folder at a place ended (`addAccountFolder`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JoinOutcome {
    /// The folder syncs at the place.
    Joined,
    /// The place holds files and the person chose another folder in the native dialog
    /// (security review H1); nothing was joined.
    Declined,
}

/// Who answers a native confirmation: the operating system's dialog ([`Native`]), or in tests a
/// fixed answer. Generic rather than an enum, so a test never instantiates the native dialog:
/// its Windows API (`TaskDialogIndirect`) needs the Common Controls 6 manifest, which only the
/// app's binary carries, not the test binary.
pub trait Ask: Sync {
    fn ask(
        &self,
        shell: &Shell,
        confirm: crate::confirm::Confirm,
    ) -> impl std::future::Future<Output = Answer<bool>> + Send;
}

/// The operating system's dialog, one at a time, off the async runtime.
pub struct Native<'a>(pub &'a AppHandle);

impl Ask for Native<'_> {
    async fn ask(&self, shell: &Shell, confirm: crate::confirm::Confirm) -> Answer<bool> {
        native_confirm(self.0, shell, confirm).await
    }
}

/// A fixed answer that keeps the questions it was asked.
#[cfg(test)]
pub struct Fixed<'a>(
    pub bool,
    pub &'a std::sync::Mutex<Vec<crate::confirm::Confirm>>,
);

#[cfg(test)]
impl Ask for Fixed<'_> {
    async fn ask(&self, _shell: &Shell, confirm: crate::confirm::Confirm) -> Answer<bool> {
        lock(self.1).push(confirm);
        Ok(self.0)
    }
}

/// How `answerPairRequest` ended, after the native confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PairAnswer {
    /// The device was added.
    Added,
    /// The window or the native dialog declined it.
    Declined,
}

/// What a folder from the dialog is for. Its token keeps it (security review 2026-12-03, L2), so
/// a place picked for one purpose is never used for another: `add_folder` takes only `New`,
/// `finish_setup` only `Setup`, and joining an account folder only `Account` of that folder.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PickPurpose {
    /// Another folder of this device (`main.addFolder` in the window).
    New,
    /// The first folder of a new account (setup step 3), added through `finish_setup`, which
    /// asks before it uploads what the place holds.
    Setup,
    /// A place for an account folder; which folder does not change the check.
    Account {
        #[serde(rename = "folderId")]
        folder_id: String,
    },
    Find {
        #[serde(rename = "folderId")]
        folder_id: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PairInput {
    Link {
        link: String,
    },
    /// Read so the window's shape is accepted, then refused (see `start_pairing`).
    #[allow(dead_code)]
    Typed {
        server: String,
        code: String,
    },
}

/// An account folder and the place for it, as a token of `pickFolder` or `listAccountFolders`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderChoice {
    folder_id: String,
    token: String,
}

/// Why `startPairing` failed: the pairing's own reasons and the device name rule (N5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PairStartError {
    NotALink,
    Expired,
    Typo,
    Declined,
    TooMany,
    OtherAccount,
    Unreachable,
    Insecure,
    Blank,
    EdgeWhitespace,
}

impl From<PairError> for PairStartError {
    fn from(error: PairError) -> Self {
        match error {
            PairError::NotALink => Self::NotALink,
            PairError::Expired => Self::Expired,
            PairError::Typo => Self::Typo,
            PairError::Declined => Self::Declined,
            PairError::TooMany => Self::TooMany,
            PairError::OtherAccount => Self::OtherAccount,
            PairError::Unreachable => Self::Unreachable,
            PairError::Insecure => Self::Insecure,
        }
    }
}

impl From<NameError> for PairStartError {
    fn from(error: NameError) -> Self {
        match error {
            NameError::Blank => Self::Blank,
            NameError::EdgeWhitespace => Self::EdgeWhitespace,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum MassDeleteDecision {
    Restore,
    Delete,
}

/// The person's answer after a folder stopped for changes that look encrypted.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SuspiciousDecision {
    /// Put the changed files in the recycle bin and bring the server's versions back.
    Revert,
    /// "That was me": the changes go out.
    Continue,
}

// ---------------------------------------------------------------------------------------------
// Helpers

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The last name of a path, the folder's name in the account.
fn folder_name_of(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Hangar Drive".to_owned())
}

/// A folder name as a directory name: the characters no platform allows become `_`, a leading
/// dot becomes `_` too, so the folder is never hidden and never named like the dot folders of
/// other programs (security review N8), and the result never names a parent.
pub fn safe_dir_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_end_matches(['.', ' ']);
    if cleaned.is_empty() {
        return "Hangar Drive".to_owned();
    }
    match cleaned.strip_prefix('.') {
        Some(rest) => format!("_{rest}"),
        None => cleaned.to_owned(),
    }
}

/// The longest root name in UTF-16 units, so that `Name (99)` still fits Windows' 255.
pub const ROOT_NAME_UNITS: usize = 200;

/// A folder name from the account as the name of a new sync root (security review MEDIUM 1).
/// The name was chosen on another device, so after [`safe_dir_name`] it loses everything the
/// Windows shell or the macOS Finder would read as more than a folder: a `.{GUID}` ending,
/// which makes Explorer treat the folder as a namespace junction whose "open" shows another
/// place, loses its dot; a reserved device name gets a leading `_`; the shape of an 8.3 short
/// name, which can address another entry of the same directory, loses its `~`; an overlong name
/// is cut; and a bundle ending (`.app` and the like, [`crate::platform::is_bundle_name`]), which
/// `open` would run instead of showing, loses its dot. Every platform applies every rule, so a
/// folder gets the same name on each device of the account.
pub fn root_dir_name(name: &str) -> String {
    use hangar_drive_protocol::name::{windows_problem, WindowsNameProblem};
    let cut: String = name
        .chars()
        .scan(0usize, |units, c| {
            *units += c.len_utf16();
            (*units <= ROOT_NAME_UNITS).then_some(c)
        })
        .collect();
    let mut dir = safe_dir_name(&cut);
    // Each step removes its own problem and cannot bring back an earlier one; the bound only
    // keeps a rule this function does not know from looping.
    for _ in 0..4 {
        dir = match windows_problem(&dir) {
            None if crate::platform::is_bundle_name(&dir) => without_last_dot(&dir),
            None => return dir,
            // The ending is `.{GUID}`: the last dot is the one before the brace.
            Some(WindowsNameProblem::ShellJunction) => without_last_dot(&dir),
            Some(WindowsNameProblem::Reserved) => format!("_{dir}"),
            Some(WindowsNameProblem::ShortNameAlias) => dir.replace('~', "_"),
            // `safe_dir_name` already replaced forbidden and control characters and trimmed
            // trailing dots and spaces, and the name was cut above.
            Some(_) => break,
        };
    }
    "Hangar Drive".to_owned()
}

/// `name` with its last dot replaced by `_`.
fn without_last_dot(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) => format!("{stem}_{ext}"),
        None => name.to_owned(),
    }
}

/// How many places `proposed_place` tries for one folder: `Name`, `Name (2)` ... `Name (99)`.
pub const PROPOSAL_TRIES: u32 = 99;

/// The place proposed for an account folder: always a new folder below `base` (`~/Hangar
/// Drive`), never an existing one and never a direct child of the home folder, where folders
/// like Documents live that a stranger's account must not be offered (security review H1, N8).
/// `taken` says whether a candidate is out (it exists, the engine refuses it, or another folder
/// of the same list got it). The name is the account's, so it goes through [`root_dir_name`].
pub fn proposed_place(base: &Path, name: &str, taken: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let dir = root_dir_name(name);
    (1..=PROPOSAL_TRIES)
        .map(|n| {
            if n == 1 {
                base.join(&dir)
            } else {
                base.join(format!("{dir} ({n})"))
            }
        })
        .find(|candidate| !taken(candidate))
}

/// `inside`, a `/` separated path in a synced folder, below `root`; `None` for anything that
/// could leave it.
pub fn path_inside(root: &Path, inside: &str) -> Option<PathBuf> {
    let mut out = root.to_path_buf();
    for part in inside.split('/').filter(|p| !p.is_empty()) {
        let mut components = Path::new(part).components();
        let ok = matches!(components.next(), Some(Component::Normal(_)))
            && components.next().is_none()
            && !part.contains('\\')
            && !part.contains(':');
        if !ok {
            return None;
        }
        out.push(part);
    }
    Some(out)
}

fn device_name(shell: &Shell) -> String {
    lock(&shell.device_name)
        .clone()
        .unwrap_or_else(crate::platform::device_name)
}

/// The window's name rule (rule N5) before the device belongs to an account.
fn name_error(name: &str) -> Option<NameError> {
    use hangar_drive_protocol::name::{check_display_name, DisplayNameError};
    match check_display_name(name, hangar_drive_protocol::api::MAX_DEVICE_NAME_LEN) {
        Ok(()) => None,
        Err(DisplayNameError::EdgeWhitespace) => Some(NameError::EdgeWhitespace),
        Err(_) => Some(NameError::Blank),
    }
}

fn remember_code(shell: &Shell, view: &RecoveryCodeView, renewal: bool) {
    *lock(&shell.shown) = Some(ShownCode {
        code: Zeroizing::new(view.groups.join("-")),
        check_group: view.check_group,
        renewal,
    });
}

/// The system clipboard through the clipboard plugin.
struct AppClipboard(AppHandle);

impl Clipboard for AppClipboard {
    fn write_secret(&self, text: &str) -> Result<(), ClipboardError> {
        self.0
            .clipboard()
            .write_secret(text)
            .map_err(|_| ClipboardError)
    }
    fn write_text(&self, text: &str) -> Result<(), ClipboardError> {
        self.0
            .clipboard()
            .write_text(text)
            .map_err(|_| ClipboardError)
    }
    fn read_text(&self) -> Option<String> {
        self.0.clipboard().read_text().ok()
    }
}

/// Copies a code or link as a secret and clears it after a minute (security review M1).
fn copy_and_clear(app: &AppHandle, shell: &Shell, text: Zeroizing<String>) -> Answer<()> {
    crate::clipboard::copy_and_clear(
        Arc::new(AppClipboard(app.clone())),
        Arc::clone(&shell.clipboard_writes),
        Arc::clone(&shell.clipboard_secret),
        text,
        crate::clipboard::CLEAR_AFTER,
    )
    .map_err(|e| CommandError::unexpected(e.to_string()))
}

/// Takes a code or link the app copied off the clipboard now, if it is still there, before the
/// app ends: on exit (lib.rs, `RunEvent::Exit`) and before an update installs, which on Windows
/// ends the process without that event (security review LOW 2).
pub fn clear_copied_secret(app: &AppHandle) {
    if let Some(shell) = app.try_state::<Shell>() {
        crate::clipboard::clear_now(&AppClipboard(app.clone()), &shell.clipboard_secret);
    }
}

/// The canonical form of `inside` (a `/` separated path in the synced folder `root`), which must
/// still lie in the folder once links and `..` are resolved (security review L5).
fn checked_inside(root: &Path, inside: &str) -> Answer<PathBuf> {
    use hangar_drive_sync::roots::{key, within};
    let target = path_inside(root, inside)
        .ok_or_else(|| CommandError::invalid("path outside the folder"))?;
    let root = std::fs::canonicalize(root)?;
    let target = std::fs::canonicalize(target)?;
    if !within(&key(&target), &key(&root)) {
        return Err(CommandError::invalid("path outside the folder"));
    }
    Ok(target)
}

/// Checks a place as a new sync root before anything is created there (security review L4),
/// then creates it.
async fn check_then_create(
    shell: &Shell,
    path: &Path,
    except: Option<String>,
) -> Answer<Result<(), FolderRefusalView>> {
    let probe = path_text(path);
    let refusal = shell
        .engine(move |core| Ok(core.check_folder(&probe, except.as_deref())))
        .await?;
    if let Some(refusal) = refusal {
        return Ok(Err(refusal));
    }
    let path = path.to_path_buf();
    blocking(move || std::fs::create_dir_all(path).map_err(CommandError::from)).await?;
    Ok(Ok(()))
}

fn refused(view: FolderRefusalView) -> CommandError {
    CommandError::invalid(format!("the folder is refused: {:?}", view.reason))
}

/// Makes the place behind a token ready to sync, before anything is asked about it. A folder
/// from the dialog is checked as a sync root and created if it is gone ([`check_then_create`]);
/// a proposal becomes a new folder through [`crate::folder_location::create`], which checks
/// every name it tries with the engine and never takes a link or a folder that appeared under
/// the proposed name (security review 2026-12-03). It runs on the engine thread for those
/// checks; creating one folder is as quick as the check itself.
async fn ready_place(shell: &Shell, place: Place) -> Answer<Created> {
    match place {
        Place::Picked { path, .. } => {
            check_then_create(shell, &path, None)
                .await?
                .map_err(refused)?;
            Ok(Created { path, fresh: false })
        }
        Place::Proposed(proposal) => shell
            .engine(move |core| {
                Ok(crate::folder_location::create(&proposal, |candidate| {
                    core.check_folder(&path_text(candidate), None)
                }))
            })
            .await?
            .map_err(|error| match error {
                NotCreated::Refused(view) => refused(view),
                NotCreated::Io(error) => error.into(),
                other => CommandError::invalid(other.to_string()),
            }),
    }
}

/// The place behind `token` for a step that takes proposals and folders picked for a purpose
/// `fits` accepts (security review 2026-12-03, L2). Checked before anything is created.
fn place_for(shell: &Shell, token: &str, fits: impl Fn(&PickPurpose) -> bool) -> Answer<Place> {
    let place = shell.places.place(token)?;
    match &place {
        Place::Picked { purpose, .. } if !fits(purpose) => Err(CommandError::invalid(
            "the folder was picked for another purpose",
        )),
        _ => Ok(place),
    }
}

/// The server of this device's account, for the native questions.
async fn account_host(shell: &Shell) -> Answer<String> {
    Ok(fresh_snapshot(shell)
        .await?
        .account
        .map(|a| a.host)
        .unwrap_or_default())
}

/// A file dialog owned by the main window: without an owner Windows may open it behind the app,
/// where the person waits for a dialog they cannot see.
fn with_main_parent(
    app: &AppHandle,
    dialog: tauri_plugin_dialog::FileDialogBuilder<tauri::Wry>,
) -> tauri_plugin_dialog::FileDialogBuilder<tauri::Wry> {
    match app.get_webview_window(crate::tray::MAIN_WINDOW) {
        Some(window) => dialog.set_parent(&window),
        None => dialog,
    }
}

async fn pick_directory(app: &AppHandle, shell: &Shell) -> Answer<Option<PathBuf>> {
    let _dialog = DialogGuard::enter(&shell.dialog_open)?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut dialog = with_main_parent(&app, app.dialog().file());
        if let Some(home) = dirs::home_dir() {
            dialog = dialog.set_directory(home);
        }
        dialog
            .blocking_pick_folder()
            .and_then(|p| p.into_path().ok())
    })
    .await
    .map_err(|e| CommandError::unexpected(e.to_string()))
}

async fn save_dialog(
    app: &AppHandle,
    shell: &Shell,
    directory: Option<PathBuf>,
    name: String,
) -> Answer<Option<PathBuf>> {
    let _dialog = DialogGuard::enter(&shell.dialog_open)?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut dialog = with_main_parent(&app, app.dialog().file()).set_file_name(name);
        if let Some(dir) = directory {
            dialog = dialog.set_directory(dir);
        }
        dialog
            .add_filter("Text", &["txt"])
            .blocking_save_file()
            .and_then(|p| p.into_path().ok())
    })
    .await
    .map_err(|e| CommandError::unexpected(e.to_string()))
}

/// Whether `path` lies inside one of the synced folders (the recovery file must not travel to
/// the server next to the data it opens).
fn inside_synced_folder(path: &Path, snapshot: &Snapshot) -> bool {
    let target = path
        .parent()
        .and_then(|dir| std::fs::canonicalize(dir).ok())
        .map(|dir| hangar_drive_sync::roots::key(&dir));
    let Some(target) = target else {
        return false;
    };
    snapshot.folders.iter().any(|f| {
        std::fs::canonicalize(&f.path)
            .map(|p| hangar_drive_sync::roots::within(&target, &hangar_drive_sync::roots::key(&p)))
            .unwrap_or(false)
    })
}

/// Writes a file only this user may read: on Unix it is created with mode 0600, and a file the
/// save dialog lets the person replace is narrowed to 0600 before its new content goes in
/// (security review N11). On Windows the file inherits the ACL of its folder, which for the
/// user's own folders admits only the user, the system and administrators.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, PRIVATE_MODE);
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(PRIVATE_MODE))?;
    }
    file.write_all(bytes)?;
    file.sync_all()
}

/// Owner read and write, nothing for anyone else.
#[cfg(unix)]
const PRIVATE_MODE: u32 = 0o600;

async fn fresh_snapshot(shell: &Shell) -> Answer<Snapshot> {
    shell.engine(|core| Ok(core.snapshot())).await
}

fn folder_of_warning(snapshot: &Snapshot, warning_id: &str) -> Option<String> {
    snapshot.warnings.iter().find_map(|w| match w {
        Warning::MassDelete { id, folder_id, .. } if id == warning_id => Some(folder_id.clone()),
        _ => None,
    })
}

/// The folder of a shown `incomingDelete` warning; an ID of any other kind is refused.
fn folder_of_incoming(snapshot: &Snapshot, warning_id: &str) -> Option<String> {
    snapshot.warnings.iter().find_map(|w| match w {
        Warning::IncomingDelete { id, folder_id, .. } if id == warning_id => {
            Some(folder_id.clone())
        }
        _ => None,
    })
}

fn folder_path(snapshot: &Snapshot, folder_id: Option<&str>) -> Option<PathBuf> {
    let folder = match folder_id {
        Some(id) => snapshot.folders.iter().find(|f| f.id == id),
        None => snapshot.folders.first(),
    }?;
    Some(PathBuf::from(&folder.path))
}

// ---------------------------------------------------------------------------------------------
// Snapshot and clipboard

/// The window asks for the first snapshot right after it subscribed, so a link the app was
/// started with (`openLink`) is sent a moment later, once the window listens.
#[tauri::command]
pub async fn get_snapshot(
    app: AppHandle,
    shell: State<'_, Shell>,
    links: State<'_, crate::deeplink::Pending>,
    notices: State<'_, crate::handover::WindowNotices>,
    explorer: State<'_, crate::explorer::Requests>,
) -> Answer<Snapshot> {
    if let Some(link) = links.take() {
        let app = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(LINK_DELAY);
            crate::events::emit_open_link(&app, &link.link);
        });
    }
    // The same for the notice of a folder proposed before the window listened.
    if let Some(notice) = notices.window_listens() {
        let app = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(LINK_DELAY);
            crate::events::emit_held_folder_handover(&app, notice);
        });
    }
    // And for a context menu verb of the Explorer that started the app.
    if let Some(request) = explorer.window_listens() {
        let app = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(LINK_DELAY);
            crate::events::emit_held_explorer_request(&app, request);
        });
    }
    // The window asks for its first snapshot when it opens. While the engine works through a
    // long round it answers commands only between slices of work, so the newest snapshot the
    // engine already sent is the answer here; later ones arrive as events anyway. Only before
    // the first one is the engine asked (a blank window waited minutes on a large first
    // upload, 2026-11-28).
    window_snapshot(&shell).await
}

/// The snapshot for a window that opens: the newest one the engine sent, kept by the event
/// thread (`events::forward`), and the engine's own answer only before the first one.
async fn window_snapshot(shell: &Shell) -> Answer<Snapshot> {
    let cached = lock(&shell.snapshot).clone();
    match cached {
        Some(snapshot) => Ok(snapshot),
        None => fresh_snapshot(shell).await,
    }
}

/// The last minute of network traffic, for a traffic line that missed readings (it opened, or
/// traffic started again after a quiet minute). Read from the sampler's meter, never from the
/// engine thread.
#[tauri::command]
pub async fn get_traffic(
    traffic: State<'_, crate::traffic::Traffic>,
) -> Answer<hangar_drive_sync::traffic::TrafficHistory> {
    Ok(traffic.history())
}

/// How long after the first snapshot a start link is sent.
const LINK_DELAY: Duration = Duration::from_millis(400);

/// Only text that looks like a Hangar Drive link or code, else `""` (security review L2).
#[tauri::command]
pub async fn read_clipboard_text(app: AppHandle) -> Answer<String> {
    let text = Zeroizing::new(app.clipboard().read_text().unwrap_or_default());
    Ok(crate::clipboard::readable(&text))
}

// ---------------------------------------------------------------------------------------------
// Setup, new account

#[tauri::command]
pub async fn check_invite(
    shell: State<'_, Shell>,
    link: String,
) -> Answer<ApiResult<InviteCheck, InviteError>> {
    shell.engine(move |core| Ok(core.check_invite(&link))).await
}

#[tauri::command]
pub async fn default_device_name(shell: State<'_, Shell>) -> Answer<String> {
    Ok(device_name(&shell))
}

#[tauri::command]
pub async fn begin_account(
    shell: State<'_, Shell>,
    link: String,
    device_name: String,
) -> Answer<ApiResult<RecoveryCodeView, BeginError>> {
    let name = device_name.clone();
    let result = shell
        .engine(move |core| core.begin_account(&link, &device_name))
        .await?;
    if let ApiResult::Ok(view) = &result {
        *lock(&shell.device_name) = Some(name);
        remember_code(&shell, view, false);
    }
    Ok(result)
}

/// Prints the sheet the window put into words: a window of its own shows it laid out with the
/// QR code of its link, and opens the system's print dialog. The page has no script and no
/// access to the backend (the window has no capability); it is served once from memory over the
/// `hangar-print` scheme in an incognito WebView and dropped after that, and nothing of it is
/// written to disk (security review M3, [`crate::print`]).
#[tauri::command]
pub async fn print_recovery_sheet(app: AppHandle, document: SheetDocument) -> Answer<()> {
    let document = document
        .checked()
        .map_err(|e| CommandError::invalid(e.to_string()))?;
    let (_, svg) = crate::qr::encode(&document.qr_link)
        .map_err(|e| CommandError::unexpected(e.to_string()))?;
    // The SVG carries the link, which names the account; it is wiped with the page.
    let svg = Zeroizing::new(svg);
    let html = document.html(&svg);
    let mut token = [0u8; 16];
    {
        use hangar_drive_crypto::Entropy as _;
        hangar_drive_crypto::OsEntropy
            .fill(&mut token)
            .map_err(|_| CommandError::unexpected("no randomness for the print page"))?;
    }
    let token = hangar_drive_protocol::ids::base64url(&token);
    let url = crate::print::page_url(&token)
        .ok_or_else(|| CommandError::unexpected("no print page URL"))?;
    if let Some(old) = app.get_webview_window(crate::print::WINDOW) {
        let _ = old.destroy();
    }
    app.state::<crate::print::PrintPage>().put(token, html);
    tauri::WebviewWindowBuilder::new(
        &app,
        crate::print::WINDOW,
        tauri::WebviewUrl::CustomProtocol(url),
    )
    .title(&document.title)
    .inner_size(720.0, 900.0)
    .incognito(true)
    .on_navigation(crate::print::may_navigate)
    .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
    .on_page_load(|window, payload| {
        // The callback runs inside the WebView's event handling; the print dialog is opened
        // after it returned, so the window finishes its load and paints first.
        if payload.event() == tauri::webview::PageLoadEvent::Finished {
            drop(tauri::async_runtime::spawn_blocking(move || {
                if let Err(error) = window.print() {
                    eprintln!("hangar-drive: print dialog not opened: {error}");
                }
            }));
        }
    })
    .build()?;
    Ok(())
}

#[tauri::command]
pub async fn save_recovery_file(
    app: AppHandle,
    shell: State<'_, Shell>,
    document: SheetDocument,
) -> Answer<SaveResult> {
    let document = document
        .checked()
        .map_err(|e| CommandError::invalid(e.to_string()))?;
    let name = document.file_name.clone();
    // Downloads, not Documents: Windows often redirects Documents into OneDrive (M2).
    let Some(path) = save_dialog(&app, &shell, dirs::download_dir(), name).await? else {
        return Ok(SaveResult::Cancelled);
    };
    let snapshot = fresh_snapshot(&shell).await?;
    let text = document.text();
    blocking(move || {
        if inside_synced_folder(&path, &snapshot) {
            return Ok(SaveResult::InSyncFolder);
        }
        if path.parent().is_some_and(|dir| {
            crate::platform::in_cloud_folder(dir, &crate::platform::cloud_roots())
        }) {
            return Ok(SaveResult::InCloudFolder);
        }
        write_private(&path, text.as_bytes())?;
        Ok(SaveResult::Saved {
            path: path_text(&path),
        })
    })
    .await
}

#[tauri::command]
pub async fn copy_recovery_code(app: AppHandle, shell: State<'_, Shell>) -> Answer<()> {
    let code = lock(&shell.shown)
        .as_ref()
        .map(|s| s.code.clone())
        .ok_or_else(|| CommandError::invalid("no recovery code is shown"))?;
    copy_and_clear(&app, &shell, code)
}

/// Checks the typed group. For a renewed code the old one stops working on success, so a
/// matching group is confirmed once more in a native dialog first (security review M4); "no"
/// there keeps the old code and is not an error.
#[tauri::command]
pub async fn confirm_recovery_group(
    app: AppHandle,
    shell: State<'_, Shell>,
    group: String,
) -> Answer<RecoveryCheck> {
    check_recovery_group(&shell, &Native(&app), group).await
}

async fn check_recovery_group(
    shell: &Shell,
    asker: &impl Ask,
    group: String,
) -> Answer<RecoveryCheck> {
    let renewal_matches = lock(&shell.shown)
        .as_ref()
        .is_some_and(|shown| shown.renewal && shown.group_matches(&group));
    if renewal_matches {
        // Without a valid code (warning `noRecoveryCode`) there is no old one to replace, and
        // the question must not say so.
        let has_code = !fresh_snapshot(shell)
            .await?
            .warnings
            .iter()
            .any(|w| matches!(w, Warning::NoRecoveryCode { .. }));
        let confirm = crate::confirm::renew_code(shell.language(), has_code);
        if !asker.ask(shell, confirm).await? {
            return Ok(RecoveryCheck::Declined);
        }
    }
    let ok = shell
        .engine(move |core| core.confirm_recovery_group(&group))
        .await?;
    if !ok {
        return Ok(RecoveryCheck::Wrong);
    }
    *lock(&shell.shown) = None;
    Ok(RecoveryCheck::Confirmed)
}

/// The place of the first folder (`FolderLocation::first_folder`): the default place itself, or
/// a new folder in a chosen place.
#[tauri::command]
pub async fn default_folder_place(shell: State<'_, Shell>) -> Answer<FolderPlace> {
    first_folder_place(&shell).await
}

async fn first_folder_place(shell: &Shell) -> Answer<FolderPlace> {
    let location = folder_location(shell).await?;
    let proposal = blocking(move || {
        location
            .first_folder()
            .ok_or(SyncError::Invalid("no free place for the first folder").into())
    })
    .await?;
    let path = path_text(proposal.path());
    Ok(FolderPlace {
        name: folder_name_of(&path),
        path,
        token: shell.places.issue_proposal(proposal)?,
    })
}

#[tauri::command]
pub async fn pick_folder(
    app: AppHandle,
    shell: State<'_, Shell>,
    purpose: PickPurpose,
) -> Answer<PickResult> {
    let Some(path) = pick_directory(&app, &shell).await? else {
        return Ok(PickResult::Cancelled);
    };
    let text = path_text(&path);
    let except = match &purpose {
        PickPurpose::Find { folder_id } => Some(folder_id.clone()),
        PickPurpose::New | PickPurpose::Setup | PickPurpose::Account { .. } => None,
    };
    let probe = text.clone();
    let refusal = shell
        .engine(move |core| Ok(core.check_folder(&probe, except.as_deref())))
        .await?;
    Ok(match refusal {
        Some(view) => view.into(),
        None => PickResult::Picked {
            name: folder_name_of(&text),
            path: text,
            token: shell.places.issue(path, purpose)?,
        },
    })
}

/// `token` of `pickFolder`, `defaultFolderPlace` or `listAccountFolders` (security review L2).
#[tauri::command]
pub async fn count_local_files(shell: State<'_, Shell>, token: String) -> Answer<u64> {
    let path = shell.places.path(&token)?;
    tauri::async_runtime::spawn_blocking(move || {
        hangar_drive_sync::roots::count_files(&path, COUNT_LIMIT)
    })
    .await
    .map_err(|e| CommandError::unexpected(e.to_string()))
}

/// Adds the first folder of a new account. A place that holds files already (the default place
/// after "Reset this device", or a folder from the dialog) is added only after a native question
/// that names the place, the number of files and the server they go to; "no" changes nothing,
/// keeps the token and leaves the window in its step.
#[tauri::command]
pub async fn finish_setup(
    app: AppHandle,
    shell: State<'_, Shell>,
    token: String,
) -> Answer<Confirmation> {
    set_up_first_folder(&shell, &Native(&app), &token).await
}

async fn set_up_first_folder(shell: &Shell, asker: &impl Ask, token: &str) -> Answer<Confirmation> {
    let place = place_for(shell, token, |purpose| *purpose == PickPurpose::Setup)?;
    let created = ready_place(shell, place).await?;
    // Every way out below but the added folder takes a folder made just now away again (L3).
    let fresh = FreshFolder::of(&created);
    let files = files_at(&created.path).await?;
    if files > 0 {
        let host = account_host(shell).await?;
        let confirm =
            crate::confirm::first_folder(shell.language(), &path_text(&created.path), files, &host);
        if !asker.ask(shell, confirm).await? {
            return Ok(Confirmation::Declined);
        }
    }
    shell.places.take(token)?;
    let path = path_text(&created.path);
    let name = folder_name_of(&path);
    shell
        .engine(move |core| core.add_folder(&path, &name).map(drop))
        .await?;
    fresh.keep();
    Ok(Confirmation::Confirmed)
}

// ---------------------------------------------------------------------------------------------
// Setup, additional device and recovery

/// No camera support in version 1 (`env.camera` is false, so the window never offers it).
#[tauri::command]
pub async fn scan_with_camera() -> Answer<Option<String>> {
    Ok(None)
}

/// N2: what a link names (invite, pairing offer, recovery sheet), read offline and shown
/// before anything is sent.
#[tauri::command]
pub async fn inspect_link(
    shell: State<'_, Shell>,
    link: String,
) -> Answer<ApiResult<InspectedLink, LinkProblem>> {
    shell.engine(move |core| Ok(core.inspect_link(&link))).await
}

/// `device_name` is this new device's name (trimmed by the window), which the other device shows
/// in its question; it follows the device name rule (N5) like every device name.
#[tauri::command]
pub async fn start_pairing(
    shell: State<'_, Shell>,
    input: PairInput,
    device_name: String,
) -> Answer<ApiResult<PairWaiting, PairStartError>> {
    pair(&shell, input, device_name).await
}

async fn pair(
    shell: &Shell,
    input: PairInput,
    device_name: String,
) -> Answer<ApiResult<PairWaiting, PairStartError>> {
    // Only a device without an account pairs (security review H1): a set-up device that joined
    // another account would hand that account the folders the person adds next. The engine
    // refuses as well; the shell does not even pass the link on.
    if fresh_snapshot(shell).await?.account.is_some() {
        return Err(SyncError::AlreadySetUp.into());
    }
    let PairInput::Link { link } = input else {
        // The typed path needs the offer's log head, which a typed code does not carry; the
        // engine of version 1 pairs through the link or QR code only.
        return Ok(ApiResult::Err(PairStartError::NotALink));
    };
    if let Some(error) = name_error(&device_name) {
        return Ok(ApiResult::Err(error.into()));
    }
    let name = device_name.clone();
    let result = shell
        .engine(move |core| core.start_pairing(&link, &name))
        .await?;
    Ok(match result {
        ApiResult::Ok(safety) => {
            *lock(&shell.device_name) = Some(device_name);
            ApiResult::Ok(PairWaiting {
                path: "link",
                safety,
            })
        }
        ApiResult::Err(e) => ApiResult::Err(e.into()),
    })
}

#[tauri::command]
pub async fn cancel_pairing(shell: State<'_, Shell>) -> Answer<()> {
    shell
        .engine(|core| {
            core.cancel_pairing();
            Ok(())
        })
        .await
}

#[tauri::command]
pub async fn list_account_folders(shell: State<'_, Shell>) -> Answer<AccountFolders> {
    account_folders(&shell).await
}

async fn account_folders(shell: &Shell) -> Answer<AccountFolders> {
    let base = folder_location(shell).await?.base().to_path_buf();
    let probe = base.clone();
    let proposals = shell
        .engine(move |core| {
            let mut chosen: Vec<PathBuf> = Vec::new();
            let mut out = Vec::new();
            for f in core.snapshot().remote_folders {
                let used =
                    |p: &Path| crate::folder_location::occupied(p) || chosen.iter().any(|c| c == p);
                // A place the engine would refuse (inside a synced folder) only when nothing
                // else is free, so the window shows that refusal instead of no proposal.
                let place = proposed_place(&probe, &f.name, |p| {
                    used(p) || core.check_folder(&path_text(p), None).is_some()
                })
                .or_else(|| proposed_place(&probe, &f.name, used))
                .ok_or(SyncError::Invalid("no free place for an account folder"))?;
                chosen.push(place.clone());
                out.push((f, place));
            }
            Ok(out)
        })
        .await?;
    let mut folders = Vec::with_capacity(proposals.len());
    for (f, place) in proposals {
        let proposed_path = path_text(&place);
        let proposal = Proposal::New {
            base: base.clone(),
            name: f.name.clone(),
            path: place,
        };
        folders.push(AccountFolder {
            id: f.id,
            name: f.name,
            size: f.size,
            proposed_path,
            proposed_token: shell.places.issue_proposal(proposal)?,
        });
    }
    // The free space of the volume the folders go to: the place, or the nearest folder above it
    // that is there (the default place is created with its first folder).
    let free = blocking(move || {
        Ok(base
            .ancestors()
            .find(|dir| dir.is_dir())
            .and_then(crate::platform::free_bytes)
            .unwrap_or(0))
    })
    .await?;
    Ok(AccountFolders { folders, free })
}

/// Joins every chosen folder; answers the IDs of those whose place holds files and for which
/// the person chose another folder in the native dialog (security review H1).
#[tauri::command]
pub async fn join_folders(
    app: AppHandle,
    shell: State<'_, Shell>,
    choices: Vec<FolderChoice>,
) -> Answer<Vec<String>> {
    let mut declined = Vec::new();
    for choice in choices {
        let outcome =
            join_account_folder(&shell, &Native(&app), &choice.folder_id, &choice.token).await?;
        if outcome == JoinOutcome::Declined {
            declined.push(choice.folder_id);
        }
    }
    Ok(declined)
}

/// `sheet` is the sheet's link `hangar-drive://recover#...`: only the link carries the genesis
/// anchor and the pin a recovery is checked against (N1).
#[tauri::command]
pub async fn recover_account(
    shell: State<'_, Shell>,
    sheet: String,
    code: String,
    device_name: String,
) -> Answer<ApiResult<(), RecoverError>> {
    let code = Zeroizing::new(code);
    let name = device_name.clone();
    let result = shell
        .engine(move |core| core.recover_account(&sheet, &code, &device_name))
        .await?;
    if result == ApiResult::Ok(()) {
        *lock(&shell.device_name) = Some(name);
    }
    Ok(result)
}

/// Recovery without the sheet's link: `server` is the address as the person typed it, `key` the
/// recovery code.
#[tauri::command]
pub async fn recover_with_key(
    shell: State<'_, Shell>,
    server: String,
    key: String,
    device_name: String,
) -> Answer<ApiResult<KeyRecovery, RecoverError>> {
    let key = Zeroizing::new(key);
    let name = device_name.clone();
    let result = shell
        .engine(move |core| core.recover_with_key(&server, &key, &device_name))
        .await?;
    if matches!(result, ApiResult::Ok(_)) {
        *lock(&shell.device_name) = Some(name);
    }
    Ok(result)
}

/// With an account, a name that looks like another device's is taken only after a native
/// question that names that device (skeleton check of device names).
#[tauri::command]
pub async fn set_device_name(
    app: AppHandle,
    shell: State<'_, Shell>,
    name: String,
) -> Answer<ApiResult<(), DeviceNameError>> {
    let snapshot = fresh_snapshot(&shell).await?;
    if snapshot.account.is_none() {
        if let Some(error) = name_error(&name) {
            return Ok(ApiResult::Err(error.into()));
        }
        *lock(&shell.device_name) = Some(name);
        return Ok(ApiResult::Ok(()));
    }
    let this = shell
        .engine(|core| {
            core.device_list()?
                .devices
                .into_iter()
                .find(|d| d.is_this)
                .map(|d| d.id)
                .ok_or(SyncError::NotSetUp("this device is not in the list"))
        })
        .await?;
    rename_checked(&shell, &Native(&app), this, name).await
}

#[tauri::command]
pub async fn recovery_devices(shell: State<'_, Shell>) -> Answer<Vec<Device>> {
    shell.engine(|core| core.recovery_devices()).await
}

/// Removing regular devices asks natively first and names them (follow-up check N-2); the
/// window asks nothing before it. `Ok(None)`: the person said no and nothing was removed. Only
/// devices the engine offered for removal are passed on, so nothing is removed that the
/// question did not name. `Err`: this device was not added, for a reason the window explains
/// (see [`RecoveryCleanupError`]); any other failure is an error, and the same call is tried
/// again.
#[tauri::command]
pub async fn finish_recovery_cleanup(
    app: AppHandle,
    shell: State<'_, Shell>,
    remove: Vec<String>,
) -> Answer<ApiResult<Option<RecoveryCodeView>, RecoveryCleanupError>> {
    cleanup_after_recovery(&shell, &Native(&app), remove).await
}

async fn cleanup_after_recovery(
    shell: &Shell,
    asker: &impl Ask,
    remove: Vec<String>,
) -> Answer<ApiResult<Option<RecoveryCodeView>, RecoveryCleanupError>> {
    let offered = shell.engine(|core| core.recovery_devices()).await?;
    let chosen: Vec<&Device> = offered.iter().filter(|d| remove.contains(&d.id)).collect();
    if !chosen.is_empty() {
        let language = shell.language();
        // Before the join the recovery session cannot open the sealed names: such a device is
        // named by the day it was added, as the window lists it.
        let labels: Vec<String> = chosen
            .iter()
            .map(|d| {
                crate::confirm::recovery_device_label(
                    language,
                    &d.name,
                    d.added,
                    shell.tz_offset_minutes,
                )
            })
            .collect();
        let confirm = crate::confirm::recovery_cleanup(language, &labels);
        if !asker.ask(shell, confirm).await? {
            return Ok(ApiResult::Ok(None));
        }
    }
    let remove: Vec<String> = chosen.into_iter().map(|d| d.id.clone()).collect();
    let finished = shell
        .engine(move |core| match core.finish_recovery_cleanup(&remove) {
            Ok(view) => Ok(ApiResult::Ok(view)),
            Err(error) => match RecoveryCleanupError::of(&error) {
                Some(reason) => Ok(ApiResult::Err(reason)),
                None => Err(error),
            },
        })
        .await?;
    Ok(match finished {
        ApiResult::Ok(view) => {
            remember_code(shell, &view, false);
            ApiResult::Ok(Some(view))
        }
        ApiResult::Err(reason) => ApiResult::Err(reason),
    })
}

// ---------------------------------------------------------------------------------------------
// Everyday

#[tauri::command]
pub async fn open_folder(
    shell: State<'_, Shell>,
    folder_id: Option<String>,
    path: Option<String>,
) -> Answer<()> {
    // The folder's place is in the snapshot the window shows; asking the engine would wait for
    // the end of its current slice of work, which in a long round is many seconds.
    let snapshot = window_snapshot(&shell).await?;
    let root = folder_path(&snapshot, folder_id.as_deref())
        .ok_or_else(|| CommandError::invalid("unknown folder"))?;
    blocking(move || {
        match path.filter(|p| !p.is_empty()) {
            Some(inside) => {
                let target = checked_inside(&root, &inside)?;
                crate::platform::reveal(&target, true)?;
            }
            None => crate::platform::reveal(&std::fs::canonicalize(&root)?, false)?,
        }
        Ok(())
    })
    .await
}

/// "Edit ignore list": opens the folder's ignore file in the person's text editor, made with
/// the defaults when it is missing ([`crate::ignore_list`]). Only the folder is named; the path
/// is always the one file at its root. The engine names the place and refuses the notes root,
/// so nothing is ever written into Hangar's folder; the window does not offer it there either.
#[tauri::command]
pub async fn edit_ignore_file(shell: State<'_, Shell>, folder_id: String) -> Answer<()> {
    let root = shell
        .engine(move |core| core.ignore_file_root(&folder_id))
        .await
        .map(std::path::PathBuf::from)?;
    blocking(move || {
        let file = crate::ignore_list::prepare(&root)?;
        crate::platform::open_text_file(&file, crate::ignore_list::recheck)?;
        Ok(())
    })
    .await
}

/// "Ignore list for all folders" in the settings: opens the app's global list in the person's
/// text editor, made with the defaults when it is missing ([`crate::ignore_list`]). The window
/// names nothing; the path is always the one file in the app's configuration folder, which the
/// engine reads again as soon as it is saved.
#[tauri::command]
pub async fn edit_global_ignore_file(shell: State<'_, Shell>) -> Answer<()> {
    let dir = crate::settings::config_dir()
        .ok_or_else(|| CommandError::invalid("no configuration folder"))?;
    let content = crate::ignore_list::global_content(shell.language());
    blocking(move || {
        let file = crate::ignore_list::prepare_global(&dir, &content)?;
        crate::platform::open_text_file(&file, crate::ignore_list::recheck)?;
        Ok(())
    })
    .await
}

/// How `resolveIgnoreChange` ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum IgnoreAnswer {
    /// The new ignore list holds here.
    Accepted,
    /// The list in effect was written back into the file, for every device.
    Kept,
    /// "Take over" was declined in the native dialog; the change still waits.
    Declined,
    /// The change moved on since the window showed it; nothing changed.
    Stale,
}

/// The decision on a change of a folder's ignore file that another device made and that waits
/// here (security review M1). "Take over" asks once more in a native dialog with the folder and
/// the number of files the backend counted, and applies exactly the change that number was read
/// from; "keep the old list" writes the rules in effect back into the file and asks nothing,
/// since it only undoes a change nobody here made.
#[tauri::command]
pub async fn resolve_ignore_change(
    app: AppHandle,
    shell: State<'_, Shell>,
    warning_id: String,
    accept: bool,
) -> Answer<IgnoreAnswer> {
    decide_ignore_change(&shell, &Native(&app), warning_id, accept).await
}

async fn decide_ignore_change(
    shell: &Shell,
    asker: &impl Ask,
    warning_id: String,
    accept: bool,
) -> Answer<IgnoreAnswer> {
    let probe = warning_id.clone();
    let (folder, folder_name, count, everything, revision) = shell
        .engine(move |core| {
            let snapshot = core.snapshot();
            let (folder, name, count, everything) = snapshot
                .warnings
                .iter()
                .find_map(|w| match w {
                    Warning::IgnoreHeld {
                        id,
                        folder_id,
                        folder_name,
                        count,
                        everything,
                        ..
                    } if *id == probe => {
                        Some((folder_id.clone(), folder_name.clone(), *count, *everything))
                    }
                    _ => None,
                })
                .ok_or(SyncError::Invalid("unknown warning"))?;
            let revision = core
                .ignore_held_revision(&folder)?
                .ok_or(SyncError::Invalid("unknown warning"))?;
            Ok((folder, name, count, everything, revision))
        })
        .await?;
    if accept {
        let confirm =
            crate::confirm::ignore_held(shell.language(), &folder_name, count, everything);
        if !asker.ask(shell, confirm).await? {
            return Ok(IgnoreAnswer::Declined);
        }
    }
    let applied = shell
        .engine(move |core| core.resolve_ignore_change(&folder, accept, revision))
        .await?;
    Ok(match (applied, accept) {
        (false, _) => IgnoreAnswer::Stale,
        (true, true) => IgnoreAnswer::Accepted,
        (true, false) => IgnoreAnswer::Kept,
    })
}

/// Runs file system and shell work (canonicalizing, the file manager, writing a file) on a
/// blocking thread, so it never holds an async worker that other commands need.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Answer<T> + Send + 'static,
) -> Answer<T> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| CommandError::unexpected(e.to_string()))?
}

#[tauri::command]
pub async fn pause(shell: State<'_, Shell>, duration: PauseDuration) -> Answer<()> {
    let until = (duration == PauseDuration::Tomorrow)
        .then(|| crate::platform::next_morning(crate::events::now_ms(), shell.tz_offset_minutes));
    shell.engine(move |core| core.pause(duration, until)).await
}

#[tauri::command]
pub async fn resume(shell: State<'_, Shell>) -> Answer<()> {
    shell.engine(|core| core.resume()).await
}

/// Runs a round now and lets the large files go that a metered network or the energy saver
/// holds back, until a pass ends with nothing left to do. Returns at once; the outcome arrives
/// as snapshots ([`Shell::sync_now`]).
#[tauri::command]
pub async fn sync_now(shell: State<'_, Shell>) -> Answer<()> {
    shell.sync_now()
}

#[tauri::command]
pub async fn retry_connection(shell: State<'_, Shell>) -> Answer<()> {
    shell.nudge()
}

#[tauri::command]
pub async fn pause_folder(shell: State<'_, Shell>, folder_id: String) -> Answer<()> {
    shell
        .engine(move |core| core.set_folder_paused(&folder_id, true))
        .await
}

#[tauri::command]
pub async fn resume_folder(shell: State<'_, Shell>, folder_id: String) -> Answer<()> {
    shell
        .engine(move |core| core.set_folder_paused(&folder_id, false))
        .await
}

/// `token` names a folder the person picked in the folder dialog for another folder of this
/// device (security review L2, `PickPurpose::New`); the place is checked before it is created
/// (L4). A place the app proposed and a folder picked in the setup are refused here: the first
/// folder of a new account goes only through `finish_setup`, which asks before it uploads what
/// the place holds already; a place picked for an account folder only joins that folder.
#[tauri::command]
pub async fn add_folder(shell: State<'_, Shell>, token: String) -> Answer<()> {
    add_picked_folder(&shell, &token).await
}

async fn add_picked_folder(shell: &Shell, token: &str) -> Answer<()> {
    let Place::Picked {
        path: place,
        purpose: PickPurpose::New,
    } = shell.places.place(token)?
    else {
        return Err(CommandError::invalid(
            "only a folder picked as a new folder is added here",
        ));
    };
    check_then_create(shell, &place, None)
        .await?
        .map_err(refused)?;
    shell.places.take(token)?;
    let path = path_text(&place);
    let name = folder_name_of(&path);
    shell
        .engine(move |core| core.add_folder(&path, &name).map(drop))
        .await
}

/// A folder another program proposed through `hangar-drive://add-folder` (ADR 0004), once its
/// link passed `handover::parse`. Not a command: the path never comes from the window. The
/// proposal is checked like a picked folder on its canonical path and added only after a native
/// question; a device without an account, a folder that syncs already and a refused folder end
/// in a notice for the window instead. An error of the engine ends in [`Notice::Failed`].
pub async fn hand_over_folder(shell: &Shell, asker: &impl Ask, proposed: PathBuf) -> Outcome {
    hand_over_guarded(shell, asker, proposed, guarded_here).await
}

/// [`hand_over_folder`] with the rule for folders no other program may propose (`guard`); the
/// tests' folders lie below `tests/.tmp`, which the real rule refuses for its dot.
async fn hand_over_guarded(
    shell: &Shell,
    asker: &impl Ask,
    proposed: PathBuf,
    guard: fn(&Path) -> bool,
) -> Outcome {
    match hand_over(shell, asker, proposed, guard).await {
        Ok(outcome) => outcome,
        Err(error) => {
            eprintln!("hangar-drive: a proposed folder was not added: {error:?}");
            Outcome::Notice(Notice::Failed)
        }
    }
}

async fn hand_over(
    shell: &Shell,
    asker: &impl Ask,
    proposed: PathBuf,
    guard: fn(&Path) -> bool,
) -> Answer<Outcome> {
    let snapshot = fresh_snapshot(shell).await?;
    // With the account there and the setup's folder step open (`SetupState::Folder`) the
    // proposal is taken like on a set-up device: it is added only after its own native
    // question, and as the first folder it ends the setup.
    if snapshot.setup == SetupState::Needed {
        return Ok(Outcome::Notice(Notice::NotSetUp));
    }
    let folders = snapshot.clone();
    let resolved = blocking(move || {
        Ok(resolve_proposed(&proposed, guard).map(|path| {
            let synced = synced_folder_holding(&path, &folders);
            (path, synced)
        }))
    })
    .await?;
    let path = match resolved {
        Ok((_, Some(folder))) => return Ok(Outcome::Notice(Notice::AlreadySynced { folder })),
        Ok((path, None)) => path,
        Err(notice) => return Ok(Outcome::Notice(notice)),
    };
    let text = path_text(&path);
    let probe = text.clone();
    let refusal = shell
        .engine(move |core| Ok(core.check_folder(&probe, None)))
        .await?;
    if let Some(view) = refusal {
        return Ok(Outcome::Notice(Notice::Refused {
            reason: view.reason,
            folder: view.folder,
        }));
    }
    let host = snapshot
        .account
        .as_ref()
        .map(|a| a.host.clone())
        .unwrap_or_default();
    let confirm = crate::confirm::hand_over_folder(shell.language(), &text, &host);
    // A dialog that cannot be shown (another one is open) is a "no": never an add unasked.
    let yes = asker.ask(shell, confirm).await.unwrap_or_else(|error| {
        eprintln!("hangar-drive: the question about a proposed folder was not shown: {error:?}");
        false
    });
    if !yes {
        return Ok(Outcome::Declined);
    }
    let name = folder_name_of(&text);
    // The engine checks the root once more as it adds it, so a folder changed since the
    // question is refused there.
    shell
        .engine(move |core| core.add_folder(&text, &name).map(drop))
        .await?;
    Ok(Outcome::Added)
}

/// The canonical, local form of a proposed folder (`handover::local_form`), which must exist and
/// be a directory: a path that does not resolve or names a file is [`Notice::Missing`], one this
/// user may not read is refused as `noAccess`, one that resolves to a network share as
/// `network`, and a hidden folder or a main folder of the home folder is not offered at all
/// (`handover::guarded`, security review M1).
fn resolve_proposed(proposed: &Path, guard: fn(&Path) -> bool) -> Result<PathBuf, Notice> {
    let refused = |reason| Notice::Refused {
        reason,
        folder: None,
    };
    let canonical = std::fs::canonicalize(proposed).map_err(|error| {
        if error.kind() == std::io::ErrorKind::PermissionDenied {
            refused(FolderRefusal::NoAccess)
        } else {
            Notice::Missing
        }
    })?;
    let local =
        crate::handover::local_form(&canonical).ok_or_else(|| refused(FolderRefusal::Network))?;
    if !local.is_dir() {
        return Err(Notice::Missing);
    }
    if guard(&local) {
        return Err(Notice::Guarded);
    }
    Ok(local)
}

/// `handover::guarded` against this user's home folder and the file attributes of this system.
fn guarded_here(path: &Path) -> bool {
    let home = dirs::home_dir()
        .and_then(|home| std::fs::canonicalize(home).ok())
        .and_then(|home| crate::handover::local_form(&home));
    crate::handover::guarded(path, home.as_deref(), crate::handover::hidden_or_system)
}

/// The name of the synced folder that is `path` or holds it.
fn synced_folder_holding(path: &Path, snapshot: &Snapshot) -> Option<String> {
    use hangar_drive_sync::roots::{key, within};
    let target = key(path);
    snapshot
        .folders
        .iter()
        .find(|f| {
            let root = std::fs::canonicalize(&f.path).unwrap_or_else(|_| PathBuf::from(&f.path));
            within(&target, &key(&root))
        })
        .map(|f| f.name.clone())
}

#[tauri::command]
pub async fn add_account_folder(
    app: AppHandle,
    shell: State<'_, Shell>,
    folder_id: String,
    token: String,
) -> Answer<JoinOutcome> {
    join_account_folder(&shell, &Native(&app), &folder_id, &token).await
}

/// Joins the account folder `folder_id` at the place behind `token`. A place that already holds
/// files is merged with the folder and uploaded to the server, so the device joins it only after
/// a native question that names the place, the folder and the server (security review H1); the
/// window asks nothing before it (ux-concept 6.5). A proposed place is a new, empty folder
/// ([`ready_place`]), so only a folder from the dialog leads to the question.
async fn join_account_folder(
    shell: &Shell,
    asker: &impl Ask,
    folder_id: &str,
    token: &str,
) -> Answer<JoinOutcome> {
    let place = place_for(
        shell,
        token,
        |purpose| matches!(purpose, PickPurpose::Account { folder_id: f } if f == folder_id),
    )?;
    // Refused before the place is created (the notes folder is joined only at its own path).
    let probe = folder_id.to_owned();
    shell.engine(move |core| core.check_join(&probe)).await?;
    let created = ready_place(shell, place).await?;
    // Every way out below but the joined folder takes a folder made just now away again (L3).
    let fresh = FreshFolder::of(&created);
    let files = files_at(&created.path).await?;
    if files > 0 {
        let snapshot = fresh_snapshot(shell).await?;
        let name = snapshot
            .remote_folders
            .iter()
            .find(|f| f.id == folder_id)
            .map_or_else(|| folder_id.to_owned(), |f| f.name.clone());
        let host = snapshot
            .account
            .as_ref()
            .map(|a| a.host.clone())
            .unwrap_or_default();
        let confirm = crate::confirm::join_folder(
            shell.language(),
            &path_text(&created.path),
            &name,
            files,
            &host,
        );
        if !asker.ask(shell, confirm).await? {
            return Ok(JoinOutcome::Declined);
        }
    }
    shell.places.take(token)?;
    let path = path_text(&created.path);
    let folder = folder_id.to_owned();
    shell
        .engine(move |core| core.add_account_folder(&folder, &path))
        .await?;
    fresh.keep();
    Ok(JoinOutcome::Joined)
}

/// The files at `place` as the sync would see them (the built-in ignore list skips the rest);
/// 0 for a place that does not exist yet.
async fn files_at(place: &Path) -> Answer<u64> {
    let place = place.to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        if !place.exists() {
            return 0;
        }
        hangar_drive_sync::roots::count_files(&place, COUNT_LIMIT)
    })
    .await
    .map_err(|e| CommandError::unexpected(e.to_string()))
}

#[tauri::command]
pub async fn stop_folder(app: AppHandle, shell: State<'_, Shell>, folder_id: String) -> Answer<()> {
    let was_notes = is_notes_folder(&app, &folder_id);
    let id = folder_id.clone();
    shell.engine(move |core| core.stop_folder(&id)).await?;
    if was_notes {
        notes_folder_gone(&app).await;
    }
    Ok(())
}

/// Whether `folder_id` is the notes folder this device syncs at Hangar's notes path.
fn is_notes_folder(app: &AppHandle, folder_id: &str) -> bool {
    app.state::<crate::notes::Runtime>()
        .notes_folder_id()
        .is_some_and(|id| id == folder_id)
}

/// The notes folder was stopped or deleted for all devices through the general commands: the
/// engine has already dropped its notes root and its consent, and the service now says
/// `declined` (ADR 0003, section 4, "Revocation"), so the switch in the settings shows it and
/// Hangar Note learns it.
async fn notes_folder_gone(app: &AppHandle) {
    let app = app.clone();
    let _ = tauri::async_runtime::spawn_blocking(move || {
        if let Some(service) = app.state::<crate::notes::Runtime>().service() {
            let _ = service.retired();
        }
    })
    .await;
}

/// Asks once more in a native dialog that names the folder (security review L2); "no" changes
/// nothing and is not an error.
#[tauri::command]
pub async fn delete_folder_everywhere(
    app: AppHandle,
    shell: State<'_, Shell>,
    folder_id: String,
) -> Answer<DeleteOutcome> {
    let snapshot = fresh_snapshot(&shell).await?;
    let name = snapshot
        .folders
        .iter()
        .find(|f| f.id == folder_id)
        .map(|f| f.name.clone())
        .or_else(|| {
            snapshot
                .remote_folders
                .iter()
                .find(|f| f.id == folder_id)
                .map(|f| f.name.clone())
        })
        .ok_or_else(|| CommandError::invalid("unknown folder"))?;
    let days = snapshot
        .account
        .as_ref()
        .map_or(DEFAULT_RETENTION_DAYS, |a| a.retention_days);
    let confirm = crate::confirm::delete_everywhere(shell.language(), &name, days);
    if !native_confirm(&app, &shell, confirm).await? {
        return Ok(DeleteOutcome::Kept);
    }
    let was_notes = is_notes_folder(&app, &folder_id);
    shell
        .engine(move |core| core.delete_folder_everywhere(&folder_id))
        .await?;
    if was_notes {
        notes_folder_gone(&app).await;
    }
    Ok(DeleteOutcome::Deleted)
}

/// Brings a folder deleted everywhere back within the retention window (ADR 0001, section 3).
#[tauri::command]
pub async fn restore_deleted_folder(shell: State<'_, Shell>, folder_id: String) -> Answer<()> {
    shell
        .engine(move |core| core.restore_deleted_folder(&folder_id))
        .await
}

/// Brings back the files another device deleted, from their activity entry (UX 8.1); answers
/// how many came back.
#[tauri::command]
pub async fn restore_remote_deleted(shell: State<'_, Shell>, activity_id: String) -> Answer<u64> {
    shell
        .engine(move |core| core.restore_remote_deleted(&activity_id))
        .await
}

/// The retention window the server keeps a deleted folder for, when no account says (ADR 0001,
/// section 5: 30 days by default).
const DEFAULT_RETENTION_DAYS: u32 = 30;

/// Shows a native confirmation off the async runtime, one dialog at a time.
async fn native_confirm(
    app: &AppHandle,
    shell: &Shell,
    confirm: crate::confirm::Confirm,
) -> Answer<bool> {
    let _dialog = DialogGuard::enter(&shell.dialog_open)?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || crate::confirm::ask(&app, confirm))
        .await
        .map_err(|e| CommandError::unexpected(e.to_string()))
}

#[tauri::command]
pub async fn list_not_synced(
    shell: State<'_, Shell>,
    folder_id: String,
) -> Answer<Vec<NotSyncedEntry>> {
    shell
        .engine(move |core| core.list_not_synced(&folder_id))
        .await
}

/// The directories this device excludes from a folder (generated directories, ADR 0001).
#[tauri::command]
pub async fn list_exclusions(
    shell: State<'_, Shell>,
    folder_id: String,
) -> Answer<Vec<GeneratedEntry>> {
    shell
        .engine(move |core| core.list_exclusions(&folder_id))
        .await
}

/// The files below each of a folder's open generated directories, for the dialog that decides
/// them one by one. The dialog lists the directories from the warning at once; the counts come
/// after.
#[tauri::command]
pub async fn count_generated(
    shell: State<'_, Shell>,
    folder_id: String,
) -> Answer<Vec<GeneratedFiles>> {
    count_generated_with(&shell, folder_id).await
}

/// The engine hands out what to count in one short call; the walk of the disk runs on a
/// blocking thread of its own, so it neither waits for a busy engine thread (which answers only
/// between slices of work) nor holds it up. Walks run one at a time: a second waits for the
/// first instead of being refused, so a window that opens the list again still gets its numbers.
async fn count_generated_with(shell: &Shell, folder_id: String) -> Answer<Vec<GeneratedFiles>> {
    let job = shell
        .engine(move |core| core.generated_count(&folder_id))
        .await?;
    let _turn = shell.counting.lock().await;
    tauri::async_runtime::spawn_blocking(move || job.run())
        .await
        .map_err(|e| CommandError::unexpected(e.to_string()))
}

/// The answer to a folder's `generated` warning: exclude the listed directories on this device
/// or keep syncing them. Only directories the engine found can be named; more ids than it ever
/// holds open are refused.
#[tauri::command]
pub async fn answer_generated(
    shell: State<'_, Shell>,
    folder_id: String,
    entry_ids: Vec<String>,
    exclude: bool,
) -> Answer<GeneratedAnswer> {
    if entry_ids.len() > hangar_drive_sync::exclusions::MAX_OPEN {
        return Err(SyncError::Invalid("too many entries").into());
    }
    shell
        .engine(move |core| core.answer_generated(&folder_id, &entry_ids, exclude))
        .await
}

/// Syncs an excluded directory again, without a question. Where files there differ from the
/// server's, both versions stay and the local one becomes a conflict copy: nothing is lost, so
/// nothing is asked (the copies show in the folder's conflicts like any other). The answer is the
/// number of entries both sides hold below the directory, the most copies that can come of it;
/// the window names it in its calm line afterwards (review N3).
#[tauri::command]
pub async fn include_excluded(
    shell: State<'_, Shell>,
    folder_id: String,
    entry_id: String,
) -> Answer<u64> {
    let (folder, entry) = (folder_id.clone(), entry_id.clone());
    // Bound to what the engine saw a moment ago: it refuses when the directory changed since.
    let preview = shell
        .engine(move |core| core.include_preview(&folder, &entry))
        .await?;
    let preview_copies = preview.copies;
    shell
        .engine(move |core| core.include_excluded(&folder_id, &entry_id, &preview))
        .await?;
    Ok(preview_copies)
}

/// Removes the `.git` data devices of version 0.1.0 left in a folder on the server, after a
/// native question that names the folder and the size (ADR 0001, amendment "removing old Git
/// data"); `false`: the person said no. With nothing to remove it asks nothing.
#[tauri::command]
pub async fn remove_old_git(
    app: AppHandle,
    shell: State<'_, Shell>,
    folder_id: String,
) -> Answer<bool> {
    remove_old_git_with(&shell, &Native(&app), folder_id).await
}

async fn remove_old_git_with(shell: &Shell, asker: &impl Ask, folder_id: String) -> Answer<bool> {
    let folder = folder_id.clone();
    let preview = shell
        .engine(move |core| core.old_git_preview(&folder))
        .await?;
    if preview.files == 0 && preview.bytes == 0 {
        return Ok(true);
    }
    let confirm =
        crate::confirm::remove_old_git(shell.language(), &preview.folder_name, preview.bytes);
    if !asker.ask(shell, confirm).await? {
        return Ok(false);
    }
    // Bound to what the person was asked about: the engine refuses when it grew since.
    shell
        .engine(move |core| core.remove_old_git(&folder_id, &preview))
        .await?;
    Ok(true)
}

#[tauri::command]
pub async fn get_folder_number(shell: State<'_, Shell>, folder_id: String) -> Answer<FolderNumber> {
    let number = shell
        .engine(move |core| core.get_folder_number(&folder_id))
        .await?;
    Ok(match number {
        Some(number) => FolderNumber::Number { number },
        None => FolderNumber::Offline,
    })
}

// ---------------------------------------------------------------------------------------------
// Problems

#[tauri::command]
pub async fn list_mass_delete(shell: State<'_, Shell>, warning_id: String) -> Answer<Vec<String>> {
    shell
        .engine(move |core| {
            let folder = folder_of_warning(&core.snapshot(), &warning_id)
                .ok_or(SyncError::Invalid("unknown warning"))?;
            core.list_mass_delete(&folder)
        })
        .await
}

/// "Restore" runs at once; "delete" asks once more in a native dialog with the folder and the
/// number of files (security review M4), and "no" there leaves the deletions waiting.
#[tauri::command]
pub async fn resolve_mass_delete(
    app: AppHandle,
    shell: State<'_, Shell>,
    warning_id: String,
    decision: MassDeleteDecision,
) -> Answer<MassDeleteOutcome> {
    resolve_deletes(&shell, &Native(&app), warning_id, decision).await
}

async fn resolve_deletes(
    shell: &Shell,
    asker: &impl Ask,
    warning_id: String,
    decision: MassDeleteDecision,
) -> Answer<MassDeleteOutcome> {
    if decision == MassDeleteDecision::Delete {
        let snapshot = fresh_snapshot(shell).await?;
        let (folder, count) = snapshot
            .warnings
            .iter()
            .find_map(|w| match w {
                Warning::MassDelete {
                    id,
                    folder_name,
                    count,
                    ..
                } if *id == warning_id => Some((folder_name.clone(), *count)),
                _ => None,
            })
            .ok_or_else(|| CommandError::invalid("unknown warning"))?;
        let confirm = crate::confirm::mass_delete(shell.language(), &folder, count);
        if !asker.ask(shell, confirm).await? {
            return Ok(MassDeleteOutcome::Declined);
        }
    }
    let count = shell
        .engine(move |core| {
            let folder = folder_of_warning(&core.snapshot(), &warning_id)
                .ok_or(SyncError::Invalid("unknown warning"))?;
            core.resolve_mass_delete(&folder, decision == MassDeleteDecision::Restore)
        })
        .await?;
    Ok(MassDeleteOutcome::Resolved { count })
}

/// The paths of the files another device deleted that wait here (`listIncomingDelete`).
#[tauri::command]
pub async fn list_incoming_delete(
    shell: State<'_, Shell>,
    warning_id: String,
) -> Answer<Vec<String>> {
    shell
        .engine(move |core| {
            let folder = folder_of_incoming(&core.snapshot(), &warning_id)
                .ok_or(SyncError::Invalid("unknown warning"))?;
            core.list_incoming_delete(&folder)
        })
        .await
}

/// "Restore" brings the files back on every device at once; "delete here" asks once more in a
/// native dialog with the folder and the number of files, and approves exactly the state that
/// number was read from: deletes that arrived since ask again (ADR 0001, amendment "incoming
/// mass deletes").
#[tauri::command]
pub async fn resolve_incoming_delete(
    app: AppHandle,
    shell: State<'_, Shell>,
    warning_id: String,
    decision: MassDeleteDecision,
) -> Answer<MassDeleteOutcome> {
    resolve_incoming(&shell, &Native(&app), warning_id, decision).await
}

async fn resolve_incoming(
    shell: &Shell,
    asker: &impl Ask,
    warning_id: String,
    decision: MassDeleteDecision,
) -> Answer<MassDeleteOutcome> {
    let probe = warning_id.clone();
    let (folder, folder_name, count, revision) = shell
        .engine(move |core| {
            let snapshot = core.snapshot();
            let (folder, name, count) = snapshot
                .warnings
                .iter()
                .find_map(|w| match w {
                    Warning::IncomingDelete {
                        id,
                        folder_id,
                        folder_name,
                        count,
                        ..
                    } if *id == probe => Some((folder_id.clone(), folder_name.clone(), *count)),
                    _ => None,
                })
                .ok_or(SyncError::Invalid("unknown warning"))?;
            let revision = core.incoming_delete_revision(&folder)?;
            Ok((folder, name, count, revision))
        })
        .await?;
    let restore = decision == MassDeleteDecision::Restore;
    if !restore {
        let confirm = crate::confirm::incoming_delete(shell.language(), &folder_name, count);
        if !asker.ask(shell, confirm).await? {
            return Ok(MassDeleteOutcome::Declined);
        }
    }
    let count = shell
        .engine(move |core| core.resolve_incoming_delete(&folder, restore, revision))
        .await?;
    Ok(MassDeleteOutcome::Resolved { count })
}

/// The decision after a folder stopped for changes that look encrypted (ADR 0001, amendment
/// "suspicious local changes"). Either answer asks once more in a native dialog with the folder
/// and the number of files, and lets go exactly the stop that number was read from: "That was
/// me" sends files that may be encrypted to every device, and "get the server's state back"
/// puts the changed files on this disk in the recycle bin (security review before 0.2.2).
#[tauri::command]
pub async fn resolve_suspicious(
    app: AppHandle,
    shell: State<'_, Shell>,
    warning_id: String,
    decision: SuspiciousDecision,
) -> Answer<MassDeleteOutcome> {
    decide_suspicious(&shell, &Native(&app), warning_id, decision).await
}

async fn decide_suspicious(
    shell: &Shell,
    asker: &impl Ask,
    warning_id: String,
    decision: SuspiciousDecision,
) -> Answer<MassDeleteOutcome> {
    let probe = warning_id.clone();
    let (folder, folder_name, count, revision) = shell
        .engine(move |core| {
            let snapshot = core.snapshot();
            let (folder, name, count) = snapshot
                .warnings
                .iter()
                .find_map(|w| match w {
                    Warning::SuspiciousChanges {
                        id,
                        folder_id,
                        folder_name,
                        count,
                    } if *id == probe => Some((folder_id.clone(), folder_name.clone(), *count)),
                    _ => None,
                })
                .ok_or(SyncError::Invalid("unknown warning"))?;
            let revision = core.suspicious_revision(&folder)?;
            Ok((folder, name, count, revision))
        })
        .await?;
    let revert = decision == SuspiciousDecision::Revert;
    let confirm = if revert {
        crate::confirm::suspicious_revert(shell.language(), &folder_name, count)
    } else {
        crate::confirm::suspicious_continue(shell.language(), &folder_name, count)
    };
    if !asker.ask(shell, confirm).await? {
        return Ok(MassDeleteOutcome::Declined);
    }
    let count = shell
        .engine(move |core| core.resolve_suspicious(&folder, revert, revision))
        .await?;
    Ok(MassDeleteOutcome::Resolved { count })
}

#[tauri::command]
pub async fn find_missing_folder(
    app: AppHandle,
    shell: State<'_, Shell>,
    folder_id: String,
) -> Answer<PickResult> {
    let Some(path) = pick_directory(&app, &shell).await? else {
        return Ok(PickResult::Cancelled);
    };
    let text = path_text(&path);
    let probe = text.clone();
    shell
        .engine(move |core| {
            if let Some(refusal) = core.check_folder(&probe, Some(&folder_id)) {
                return Ok(refusal.into());
            }
            Ok(if core.relocate_folder(&folder_id, &probe)? {
                PickResult::Picked {
                    name: folder_name_of(&text),
                    path: text,
                    // The folder is relocated already; the token names nothing to do.
                    token: String::new(),
                }
            } else {
                PickResult::Refused {
                    reason: FolderRefusal::WrongFolder,
                    folder: None,
                }
            })
        })
        .await
}

/// "Download again" (UX 8.2): the engine refuses a folder it is not for (the notes folder among
/// them) before anything is created; otherwise the folder's old place is checked as a sync root
/// and created again (security review L4), then the engine fills it from the server.
#[tauri::command]
pub async fn redownload_folder(shell: State<'_, Shell>, folder_id: String) -> Answer<()> {
    let probe = folder_id.clone();
    let path = shell
        .engine(move |core| core.redownload_path(&probe))
        .await?;
    check_then_create(&shell, Path::new(&path), Some(folder_id.clone()))
        .await?
        .map_err(refused)?;
    shell
        .engine(move |core| core.redownload_folder(&folder_id))
        .await
}

/// The server number of the key the server presents now, and the server CLI command to compare
/// it with (ADR 0001, section 6, "Pin rotation").
#[tauri::command]
pub async fn get_server_number(shell: State<'_, Shell>) -> Answer<ServerNumberView> {
    shell.engine(|core| core.server_number()).await
}

/// Trusts the key whose server number the window showed, after one more question in a native
/// dialog that shows the number (security review L2); "no" there changes nothing.
#[tauri::command]
pub async fn confirm_server_number(
    app: AppHandle,
    shell: State<'_, Shell>,
) -> Answer<ServerConfirm> {
    trust_server_number(&shell, &Native(&app)).await
}

/// The pin of the number in the dialog is taken before the dialog opens and handed back as it
/// is (security review N7): should another number be shown meanwhile, the engine refuses
/// instead of trusting a key the person never compared.
async fn trust_server_number(shell: &Shell, asker: &impl Ask) -> Answer<ServerConfirm> {
    let shown = shell.engine(|core| core.server_number()).await?;
    let pin = shown.pin;
    let confirm = crate::confirm::server_number(shell.language(), &shown.number.groups);
    if !asker.ask(shell, confirm).await? {
        return Ok(ServerConfirm::Declined);
    }
    shell
        .engine(move |core| core.confirm_server_number(&pin))
        .await?;
    Ok(ServerConfirm::Confirmed)
}

/// The server's new address and pin from a pairing offer of a device that still connects
/// (ADR 0001, section 6); this device does not pair again.
#[tauri::command]
pub async fn fix_server_with_offer(
    shell: State<'_, Shell>,
    link: String,
) -> Answer<ApiResult<(), FixServerError>> {
    shell
        .engine(move |core| core.fix_server_with_offer(&link))
        .await
}

#[tauri::command]
pub async fn check_older_state(shell: State<'_, Shell>, folder_id: String) -> Answer<&'static str> {
    let older = shell
        .engine(move |core| core.check_older_state(&folder_id))
        .await?;
    Ok(if older { "stillOlder" } else { "resolved" })
}

/// Continues a folder with the server's older state after a native question that names the
/// folder and what is lost (security review M4); `compared` picks the words of the path with or
/// without the folder number comparison. The engine's re-anchor is the same either way.
#[tauri::command]
pub async fn reanchor(
    app: AppHandle,
    shell: State<'_, Shell>,
    folder_id: String,
    compared: bool,
) -> Answer<ReanchorAnswer> {
    continue_older(&shell, &Native(&app), folder_id, compared).await
}

async fn continue_older(
    shell: &Shell,
    asker: &impl Ask,
    folder_id: String,
    compared: bool,
) -> Answer<ReanchorAnswer> {
    let snapshot = fresh_snapshot(shell).await?;
    let name = snapshot
        .folders
        .iter()
        .find(|f| f.id == folder_id)
        .map(|f| f.name.clone())
        .ok_or_else(|| CommandError::invalid("unknown folder"))?;
    let confirm = crate::confirm::reanchor(shell.language(), &name, compared);
    if !asker.ask(shell, confirm).await? {
        return Ok(ReanchorAnswer::Declined);
    }
    let outcome = shell.engine(move |core| core.reanchor(&folder_id)).await?;
    Ok(outcome.into())
}

#[tauri::command]
pub async fn dismiss_suspect(shell: State<'_, Shell>, warning_id: String) -> Answer<()> {
    shell
        .engine(move |core| core.dismiss_warning(&warning_id))
        .await
}

/// Security review H1: the person takes the heads of a removed device in; the window then
/// offers "Undo a device" from the entry before them.
///
/// Asks once more in a native dialog that names the folder and the removed devices (security
/// review M4); "no" there leaves the folder stopped.
#[tauri::command]
pub async fn accept_removed_heads(
    app: AppHandle,
    shell: State<'_, Shell>,
    folder_id: String,
) -> Answer<HeadsAnswer> {
    take_removed_heads(&shell, &Native(&app), folder_id).await
}

async fn take_removed_heads(
    shell: &Shell,
    asker: &impl Ask,
    folder_id: String,
) -> Answer<HeadsAnswer> {
    let snapshot = fresh_snapshot(shell).await?;
    let (folder, devices) = snapshot
        .warnings
        .iter()
        .find_map(|w| match w {
            Warning::RemovedHeads {
                folder_id: id,
                folder_name,
                devices,
                ..
            } if *id == folder_id => Some((folder_name.clone(), devices.clone())),
            _ => None,
        })
        .ok_or_else(|| CommandError::invalid("no changes of a removed device wait here"))?;
    let confirm = crate::confirm::accept_heads(shell.language(), &folder, &devices);
    if !asker.ask(shell, confirm).await? {
        return Ok(HeadsAnswer::Declined);
    }
    let accepted = shell
        .engine(move |core| core.accept_removed_heads(&folder_id))
        .await?;
    Ok(HeadsAnswer::Accepted(accepted))
}

#[tauri::command]
pub async fn open_storage_settings() -> Answer<()> {
    crate::platform::open_storage_settings().map_err(CommandError::from)
}

/// The report reads the snapshot the window shows: a report is wanted most when the engine is
/// stuck in a long round, and asking it would wait for that round.
async fn report(shell: &Shell) -> String {
    let snapshot = window_snapshot(shell).await.ok();
    crate::documents::error_report(
        env!("CARGO_PKG_VERSION"),
        snapshot.as_ref(),
        shell.engine_error().as_deref(),
    )
}

#[tauri::command]
pub async fn copy_error_report(app: AppHandle, shell: State<'_, Shell>) -> Answer<()> {
    let text = report(&shell).await;
    app.clipboard()
        .write_text(text)
        .map_err(|e| CommandError::unexpected(e.to_string()))
}

#[tauri::command]
pub async fn preview_error_report(shell: State<'_, Shell>) -> Answer<String> {
    Ok(report(&shell).await)
}

#[tauri::command]
pub async fn save_error_report(app: AppHandle, shell: State<'_, Shell>) -> Answer<SaveResult> {
    let text = report(&shell).await;
    let Some(path) = save_dialog(
        &app,
        &shell,
        dirs::document_dir(),
        "Hangar Drive report.txt".to_owned(),
    )
    .await?
    else {
        return Ok(SaveResult::Cancelled);
    };
    let shown = path_text(&path);
    blocking(move || std::fs::write(&path, text).map_err(CommandError::from)).await?;
    Ok(SaveResult::Saved { path: shown })
}

// ---------------------------------------------------------------------------------------------
// Conflicts and names

#[tauri::command]
pub async fn list_conflicts(shell: State<'_, Shell>) -> Answer<Vec<ConflictGroup>> {
    shell.engine(|core| Ok(core.list_conflicts())).await
}

/// Shows the original of a conflict group selected in the file manager, its copies next to it.
#[tauri::command]
pub async fn open_conflict(shell: State<'_, Shell>, group_id: String) -> Answer<()> {
    let snapshot = window_snapshot(&shell).await?;
    // Only the path: the list would read the first bytes of every conflict's versions.
    let (folder_id, path) = shell
        .engine(move |core| core.conflict_location(&group_id))
        .await?;
    let root = folder_path(&snapshot, Some(&folder_id))
        .ok_or_else(|| CommandError::invalid("unknown folder"))?;
    blocking(move || {
        let target = checked_inside(&root, &path)?;
        crate::platform::reveal(&target, true).map_err(CommandError::from)
    })
    .await
}

/// "Keep this one"; from the comparison with `expected`, what it showed (stamps and the copies it
/// listed), so a version changed since is refused with `changed` instead of kept blind.
#[tauri::command]
pub async fn keep_conflict_version(
    shell: State<'_, Shell>,
    group_id: String,
    version_id: String,
    expected: Option<hangar_drive_sync::compare::ShownVersions>,
) -> Answer<ApiResult<UndoToken, hangar_drive_sync::compare::KeepRefused>> {
    let kept = shell
        .engine(move |core| core.keep_conflict_version(&group_id, &version_id, expected.as_ref()))
        .await?;
    Ok(match kept {
        ApiResult::Ok(token) => ApiResult::Ok(UndoToken { undo_token: token }),
        ApiResult::Err(refused) => ApiResult::Err(refused),
    })
}

#[tauri::command]
pub async fn keep_both_conflict(shell: State<'_, Shell>, group_id: String) -> Answer<()> {
    shell
        .engine(move |core| core.keep_both_conflict(&group_id))
        .await
}

/// One answer for every conflict; the window calls again while some are left and it got on.
#[tauri::command]
pub async fn settle_conflicts(
    shell: State<'_, Shell>,
    choice: hangar_drive_sync::api::ConflictChoice,
    shown: u64,
) -> Answer<hangar_drive_sync::api::ConflictsSettled> {
    shell
        .engine(move |core| core.settle_conflicts(choice, shown))
        .await
}

/// Both versions of a conflict side by side: the original of `group_id` and its copy
/// `version_id`, read by the engine within its limits; never a path the window names.
#[tauri::command]
pub async fn compare_conflict(
    shell: State<'_, Shell>,
    group_id: String,
    version_id: String,
) -> Answer<crate::compare::ComparedVersions> {
    compare_conflict_with(&shell, group_id, version_id).await
}

async fn compare_conflict_with(
    shell: &Shell,
    group_id: String,
    version_id: String,
) -> Answer<crate::compare::ComparedVersions> {
    let compared = shell
        .engine(move |core| core.compare_conflict(&group_id, &version_id))
        .await?;
    // Up to two images of 20 MiB become base64: off the async workers, and off the engine.
    blocking(move || Ok(compared.into())).await
}

/// Undoes a restore, a folder reset or a "keep this" by its token: a new commit with the state
/// before the action.
#[tauri::command]
pub async fn undo(shell: State<'_, Shell>, token: String) -> Answer<()> {
    shell.engine(move |core| core.undo(&token)).await
}

#[tauri::command]
pub async fn list_name_issues(shell: State<'_, Shell>) -> Answer<Vec<NameIssue>> {
    shell.engine(|core| Ok(core.list_name_issues())).await
}

#[tauri::command]
pub async fn rename_name_issue(
    shell: State<'_, Shell>,
    issue_id: String,
    name: String,
) -> Answer<ApiResult<(), RenameError>> {
    shell
        .engine(move |core| core.rename_name_issue(&issue_id, &name))
        .await
}

#[tauri::command]
pub async fn ignore_name_issue(shell: State<'_, Shell>, issue_id: String) -> Answer<()> {
    shell
        .engine(move |core| core.ignore_name_issue(&issue_id))
        .await
}

// ---------------------------------------------------------------------------------------------
// Restore

/// The folder's history, or with `path` only the entries that hold a version of that file.
#[tauri::command]
pub async fn get_timeline(
    shell: State<'_, Shell>,
    folder_id: String,
    path: Option<String>,
) -> Answer<Timeline> {
    timeline_of(&shell, folder_id, path).await
}

async fn timeline_of(shell: &Shell, folder_id: String, path: Option<String>) -> Answer<Timeline> {
    shell
        .engine(move |core| match path {
            Some(path) => core.get_file_timeline(&folder_id, &path, TIMELINE_LIMIT),
            None => core.get_timeline(&folder_id, TIMELINE_LIMIT),
        })
        .await
}

#[tauri::command]
pub async fn get_tree_at(
    shell: State<'_, Shell>,
    folder_id: String,
    entry_id: String,
) -> Answer<VersionTree> {
    shell
        .engine(move |core| core.get_tree_at(&folder_id, &entry_id))
        .await
}

/// The engine restores in place, and under another name when the name is taken; `mode` is
/// read once the engine offers "as a copy" (see the report).
#[tauri::command]
pub async fn restore_file(
    shell: State<'_, Shell>,
    folder_id: String,
    entry_id: String,
    path: String,
    mode: String,
) -> Answer<RestoreOutcome> {
    let _ = mode;
    shell
        .engine(move |core| core.restore_file(&folder_id, &entry_id, &path))
        .await
}

/// Resetting a folder changes it on every device, so it asks natively every time, with the
/// folder's name and the number of files that disappear, which the engine counts first
/// (follow-up check N-1); the window asks nothing before it. `None`: the person said no.
#[tauri::command]
pub async fn reset_folder(
    app: AppHandle,
    shell: State<'_, Shell>,
    folder_id: String,
    entry_id: String,
) -> Answer<Option<RestoreOutcome>> {
    reset_to_entry(&shell, &Native(&app), folder_id, entry_id).await
}

async fn reset_to_entry(
    shell: &Shell,
    asker: &impl Ask,
    folder_id: String,
    entry_id: String,
) -> Answer<Option<RestoreOutcome>> {
    let (folder, entry) = (folder_id.clone(), entry_id.clone());
    let preview = shell
        .engine(move |core| core.reset_folder_preview(&folder, &entry))
        .await?;
    let confirm =
        crate::confirm::reset_folder(shell.language(), &preview.folder_name, preview.vanishing);
    if !asker.ask(shell, confirm).await? {
        return Ok(None);
    }
    let outcome = shell
        .engine(move |core| core.reset_folder(&folder_id, &entry_id))
        .await?;
    Ok(Some(outcome))
}

/// Stops a restore that waits for the upload budget (UX 9.1).
#[tauri::command]
pub async fn cancel_restore(shell: State<'_, Shell>, job_id: String) -> Answer<()> {
    shell.engine(move |core| core.cancel_restore(&job_id)).await
}

#[tauri::command]
pub async fn find_before_device(
    shell: State<'_, Shell>,
    folder_id: String,
    device_id: String,
    from: i64,
) -> Answer<Option<String>> {
    shell
        .engine(move |core| core.find_before_device(&folder_id, &device_id, from))
        .await
}

#[tauri::command]
pub async fn get_trash(shell: State<'_, Shell>, folder_id: String) -> Answer<Vec<TrashItem>> {
    shell
        .engine(move |core| core.get_trash(&folder_id, TRASH_DEPTH))
        .await
}

/// A page of the folder's recent changes (UX 9.5); `cursor` is the `next` of the page before.
#[tauri::command]
pub async fn get_changes(
    shell: State<'_, Shell>,
    folder_id: String,
    cursor: Option<String>,
) -> Answer<ChangePage> {
    shell
        .engine(move |core| {
            core.get_changes(
                &folder_id,
                cursor.as_deref(),
                hangar_drive_sync::changes::PAGE,
            )
        })
        .await
}

#[tauri::command]
pub async fn restore_trash(
    shell: State<'_, Shell>,
    folder_id: String,
    item_ids: Vec<String>,
) -> Answer<RestoreOutcome> {
    shell
        .engine(move |core| core.restore_trash(&folder_id, &item_ids))
        .await
}

// ---------------------------------------------------------------------------------------------
// Storage

/// What takes space on the server and on this device; reads only (ADR 0001, amendment
/// "storage overview": no device frees older versions early).
#[tauri::command]
pub async fn get_storage_overview(shell: State<'_, Shell>) -> Answer<StorageOverview> {
    shell.engine(|core| core.storage_overview()).await
}

// ---------------------------------------------------------------------------------------------
// Devices

#[tauri::command]
pub async fn list_devices(shell: State<'_, Shell>) -> Answer<DeviceList> {
    shell.engine(|core| core.list_devices()).await
}

/// A name that looks like another device's is taken only after a native question that names
/// that device (skeleton check of device names); "no" answers `looksLike`.
#[tauri::command]
pub async fn rename_device(
    app: AppHandle,
    shell: State<'_, Shell>,
    device_id: String,
    name: String,
) -> Answer<ApiResult<(), DeviceNameError>> {
    rename_checked(&shell, &Native(&app), device_id, name).await
}

async fn rename_checked(
    shell: &Shell,
    asker: &impl Ask,
    device_id: String,
    name: String,
) -> Answer<ApiResult<(), DeviceNameError>> {
    let (device, probe) = (device_id.clone(), name.clone());
    let first = shell
        .engine(move |core| core.rename_device(&device, &probe, false))
        .await?;
    if first != ApiResult::Err(DeviceNameError::LooksLike) {
        return Ok(first);
    }
    let (device, probe) = (device_id.clone(), name.clone());
    let other = shell
        .engine(move |core| Ok(core.similar_device_name(&probe, Some(&device))))
        .await?
        .unwrap_or_default();
    let confirm = crate::confirm::look_alike_name(shell.language(), &name, &other);
    if !asker.ask(shell, confirm).await? {
        return Ok(first);
    }
    shell
        .engine(move |core| core.rename_device(&device_id, &name, true))
        .await
}

#[tauri::command]
pub async fn get_safety_number(shell: State<'_, Shell>, device_id: String) -> Answer<NumberRows> {
    shell
        .engine(move |core| core.get_safety_number(&device_id))
        .await
}

/// Asks in a native dialog that names the device (security review M4); the window asks nothing
/// before it. "No" there keeps the device.
#[tauri::command]
pub async fn remove_device(
    app: AppHandle,
    shell: State<'_, Shell>,
    device_id: String,
) -> Answer<Confirmation> {
    remove_one_device(&shell, &Native(&app), device_id).await
}

async fn remove_one_device(
    shell: &Shell,
    asker: &impl Ask,
    device_id: String,
) -> Answer<Confirmation> {
    let devices = shell.engine(|core| core.device_list()).await?;
    let name = devices
        .devices
        .iter()
        .find(|d| d.id == device_id && !d.is_this)
        .map(|d| d.name.clone())
        .ok_or_else(|| CommandError::invalid("unknown device"))?;
    let confirm = crate::confirm::remove_device(shell.language(), &name);
    if !asker.ask(shell, confirm).await? {
        return Ok(Confirmation::Declined);
    }
    shell
        .engine(move |core| core.remove_device(&device_id).map(drop))
        .await?;
    Ok(Confirmation::Confirmed)
}

#[tauri::command]
pub async fn create_pairing_offer(shell: State<'_, Shell>) -> Answer<PairingOffer> {
    let offer = shell.engine(|core| core.create_pairing_offer()).await?;
    let (qr, qr_svg) =
        crate::qr::encode(&offer.link).map_err(|e| CommandError::unexpected(e.to_string()))?;
    shell.remember_offer(offer.id.clone(), offer.link.clone());
    Ok(PairingOffer {
        id: offer.id,
        link: offer.link,
        code: offer.code,
        host: offer.host,
        account: offer.account,
        qr,
        qr_svg,
        expires_at: offer.expires_at,
    })
}

#[tauri::command]
pub async fn copy_pairing_link(
    app: AppHandle,
    shell: State<'_, Shell>,
    offer_id: String,
) -> Answer<()> {
    let link = shell
        .offer_link(&offer_id)
        .ok_or_else(|| CommandError::invalid("unknown offer"))?;
    copy_and_clear(&app, &shell, Zeroizing::new(link))
}

/// Accepting asks once more in a native dialog that names the new device and its safety number
/// (security review L2); "no" there declines the request.
#[tauri::command]
pub async fn answer_pair_request(
    app: AppHandle,
    shell: State<'_, Shell>,
    offer_id: String,
    accept: bool,
) -> Answer<PairAnswer> {
    let mut accept = accept;
    if accept {
        let probe = offer_id.clone();
        let request = shell
            .engine(move |core| Ok(core.pair_request(&probe)))
            .await?
            .ok_or_else(|| CommandError::invalid("no device is waiting for this offer"))?;
        let confirm = crate::confirm::pairing(
            shell.language(),
            &request.device_name,
            &request.safety.groups,
            request.similar_to.as_deref(),
        );
        accept = native_confirm(&app, &shell, confirm).await?;
    }
    shell
        .engine(move |core| core.answer_pair_request(&offer_id, accept))
        .await?;
    Ok(if accept {
        PairAnswer::Added
    } else {
        PairAnswer::Declined
    })
}

/// The server reported this device as removed, which this device cannot check (security review
/// H2): the account is forgotten here only after a native question; "no" keeps it, and the
/// engine keeps sync stopped while the server says so.
#[tauri::command]
pub async fn confirm_device_removed(
    app: AppHandle,
    shell: State<'_, Shell>,
) -> Answer<Confirmation> {
    forget_removed(&shell, &Native(&app)).await
}

async fn forget_removed(shell: &Shell, asker: &impl Ask) -> Answer<Confirmation> {
    let reported = fresh_snapshot(shell)
        .await?
        .warnings
        .iter()
        .any(|w| matches!(w, Warning::RemovalReported { .. }));
    if !reported {
        return Err(CommandError::invalid("the server did not report a removal"));
    }
    let confirm = crate::confirm::removal_reported(shell.language());
    if !asker.ask(shell, confirm).await? {
        return Ok(Confirmation::Declined);
    }
    shell.engine(|core| core.confirm_device_removed()).await?;
    *lock(&shell.shown) = None;
    *lock(&shell.device_name) = None;
    Ok(Confirmation::Confirmed)
}

/// Forgets the account on this device (security review L1): secrets, stored account and the
/// folders' sync state; the files stay. For "pair again" after a removal and for starting over.
///
/// Asks in a native dialog first (security review M4); the window asks nothing before it. While
/// a recovery is pending it asks nothing and answers [`ResetOutcome::RecoveryPending`]; the
/// engine refuses the plain reset then as well.
#[tauri::command]
pub async fn reset_device(app: AppHandle, shell: State<'_, Shell>) -> Answer<ResetOutcome> {
    reset(&shell, &Native(&app)).await
}

async fn reset(shell: &Shell, asker: &impl Ask) -> Answer<ResetOutcome> {
    if recovery_pending(&fresh_snapshot(shell).await?) {
        return Ok(ResetOutcome::RecoveryPending);
    }
    if !asker
        .ask(shell, crate::confirm::reset(shell.language()))
        .await?
    {
        return Ok(ResetOutcome::Declined);
    }
    let reset = shell.engine(|core| Ok(core.reset_device())).await?;
    let outcome = reset_outcome(reset)?;
    if outcome == ResetOutcome::Confirmed {
        forget_shown(shell);
    }
    Ok(outcome)
}

/// Whether the snapshot shows a recovery that is not finished (warning `recoveryPending`).
fn recovery_pending(snapshot: &Snapshot) -> bool {
    snapshot
        .warnings
        .iter()
        .any(|w| matches!(w, Warning::RecoveryPending { .. }))
}

/// The engine's answer to a plain reset: its refusal during a pending recovery is an outcome the
/// window explains (a recovery can become pending between the check and the reset), every other
/// error stays an error.
fn reset_outcome(result: Result<(), SyncError>) -> Answer<ResetOutcome> {
    match result {
        Ok(()) => Ok(ResetOutcome::Confirmed),
        Err(SyncError::RecoveryPending) => Ok(ResetOutcome::RecoveryPending),
        Err(error) => Err(error.into()),
    }
}

fn forget_shown(shell: &Shell) {
    *lock(&shell.shown) = None;
    *lock(&shell.device_name) = None;
}

/// Resets this device although a recovery is pending (follow-up review LOW 7): the pending
/// recovery's key leaves with every other secret, so the account may be lost for good. Only
/// after a native question that says so, "no" as its default; the window explains first.
#[tauri::command]
pub async fn reset_device_discarding_recovery(
    app: AppHandle,
    shell: State<'_, Shell>,
) -> Answer<Confirmation> {
    reset_discarding(&shell, &Native(&app)).await
}

async fn reset_discarding(shell: &Shell, asker: &impl Ask) -> Answer<Confirmation> {
    if !asker
        .ask(
            shell,
            crate::confirm::reset_discarding_recovery(shell.language()),
        )
        .await?
    {
        return Ok(Confirmation::Declined);
    }
    shell
        .engine(|core| core.reset_device_discarding_recovery())
        .await?;
    forget_shown(shell);
    Ok(Confirmation::Confirmed)
}

/// Disconnects this device from its account (N2 "these are not my devices", and the device
/// list): the engine forgets the account here at once, as a reset does. The device stays in the
/// account's log until a device of that account removes it; it has no keys left to use it.
/// Asks in a native dialog first, with the warning for the account's last device (security
/// review M4, ux-concept 10.2); the window asks nothing before it.
#[tauri::command]
pub async fn disconnect_this_device(
    app: AppHandle,
    shell: State<'_, Shell>,
) -> Answer<Confirmation> {
    disconnect(&shell, &Native(&app)).await
}

async fn disconnect(shell: &Shell, asker: &impl Ask) -> Answer<Confirmation> {
    // The last device unless the list names another regular one; a list that cannot be read
    // (no connection) asks the plain question.
    let last_one = shell
        .engine(|core| core.device_list())
        .await
        .is_ok_and(|list| list.devices.iter().all(|d| d.is_this));
    let confirm = crate::confirm::disconnect(shell.language(), last_one);
    if !asker.ask(shell, confirm).await? {
        return Ok(Confirmation::Declined);
    }
    shell.engine(|core| core.disconnect_this_device()).await?;
    *lock(&shell.shown) = None;
    *lock(&shell.device_name) = None;
    Ok(Confirmation::Confirmed)
}

/// The newer version the update endpoint announces (tauri.conf.json, `plugins.updater`), if
/// any; a clear error while tauri.conf.json carries no updater public key.
async fn find_update(
    app: &AppHandle,
    updates: crate::updater::Updates,
) -> Answer<Option<tauri_plugin_updater::Update>> {
    use tauri_plugin_updater::UpdaterExt as _;
    if !updates.enabled {
        return Err(CommandError::unexpected(crate::updater::OFF));
    }
    app.updater()
        .map_err(|e| CommandError::unexpected(e.to_string()))?
        .check()
        .await
        .map_err(|e| CommandError::unexpected(e.to_string()))
}

/// Looks for a newer version and downloads nothing; the window says what it found.
#[tauri::command]
pub async fn check_update(
    app: AppHandle,
    updates: State<'_, crate::updater::Updates>,
) -> Answer<crate::updater::UpdateCheck> {
    Ok(match find_update(&app, *updates).await? {
        Some(update) => crate::updater::UpdateCheck::Available {
            version: update.version,
        },
        None => crate::updater::UpdateCheck::UpToDate,
    })
}

/// Installs a signed update (`tauri-plugin-updater`, [`crate::updater`]); a clear error while
/// tauri.conf.json carries no updater public key.
///
/// A found update is installed only after a native question that names its version (security
/// review, information finding); "no" there installs nothing. The download goes to the window
/// as `updateProgress` events, once per new percent.
#[tauri::command]
pub async fn install_update(
    app: AppHandle,
    shell: State<'_, Shell>,
    updates: State<'_, crate::updater::Updates>,
) -> Answer<crate::updater::UpdateOutcome> {
    let Some(update) = find_update(&app, *updates).await? else {
        return Ok(crate::updater::UpdateOutcome::UpToDate);
    };
    let version = update.version.clone();
    let confirm = crate::confirm::install_update(shell.language(), &version);
    if !Native(&app).ask(&shell, confirm).await? {
        return Ok(crate::updater::UpdateOutcome::Declined);
    }
    clear_copied_secret(&app);
    let mut progress = crate::updater::Progress::default();
    let events = app.clone();
    update
        .download_and_install(
            move |chunk, total| {
                if let Some(percent) = progress.add(chunk, total) {
                    crate::events::emit_update_progress(&events, percent);
                }
            },
            || {},
        )
        .await
        .map_err(|e| CommandError::unexpected(e.to_string()))?;
    // Windows never gets here: the installer took over and ended the app, and it starts the
    // new version itself. On macOS and Linux the new version is in place now and starts once
    // this one has exited.
    app.request_restart();
    Ok(crate::updater::UpdateOutcome::Installed { version })
}

#[tauri::command]
pub async fn renew_recovery_code(shell: State<'_, Shell>) -> Answer<RecoveryCodeView> {
    let view = shell.engine(|core| core.renew_recovery_code()).await?;
    remember_code(&shell, &view, true);
    Ok(view)
}

/// Whether the window reminds the person of the recovery sheet (UX 10.3). "Print again" is
/// `renew_recovery_code`; the new code ends the reminder.
#[tauri::command]
pub async fn get_recovery_reminder(shell: State<'_, Shell>) -> Answer<RecoveryReminder> {
    recovery_reminder_of(&shell).await
}

async fn recovery_reminder_of(shell: &Shell) -> Answer<RecoveryReminder> {
    let last = lock(&shell.settings).recovery_reminded_ms;
    shell
        .engine(move |core| Ok(core.recovery_reminder(last)))
        .await
}

/// "I still have it": the reminder counts from now.
#[tauri::command]
pub async fn confirm_recovery_reminder(shell: State<'_, Shell>) -> Answer<()> {
    confirm_reminder(&shell).await
}

async fn confirm_reminder(shell: &Shell) -> Answer<()> {
    lock(&shell.settings).recovery_reminded_ms = Some(crate::events::now_ms());
    shell.save_settings_off_thread().await
}

// ---------------------------------------------------------------------------------------------
// Settings

#[tauri::command]
pub async fn get_settings(app: AppHandle, shell: State<'_, Shell>) -> Answer<SettingsView> {
    let autostart = app.autolaunch().is_enabled().unwrap_or(false);
    Ok(settings_view(&shell, autostart))
}

/// One lock for both fields: two `lock(..)` temporaries in one struct literal both live until
/// the end of the expression, so the second waited for the first on the same thread and the
/// settings stayed locked for good. The event thread then hung on the language of its next
/// notification, no snapshot reached the window and every snapshot waited for the engine
/// (installed build, 2026-11-28).
fn settings_view(shell: &Shell, autostart: bool) -> SettingsView {
    let settings = lock(&shell.settings);
    SettingsView {
        autostart,
        language: settings.language.clone(),
        folder_view: settings.folder_view.clone(),
        show_traffic: settings.show_traffic,
        folder_groups: settings.folder_groups.clone(),
        auto_update_check: settings.auto_update_check,
        auto_exclude_generated: settings.auto_exclude_generated,
    }
}

// ---------------------------------------------------------------------------------------------
// Hangar's notes folder (ADR 0003): the card, the switch in the settings

/// What the window renders for the notes folder (`crate::notes`).
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotesViewOut {
    /// The notes service is up (the engine has opened).
    available: bool,
    /// `none`, `requested`, `granted` or `declined`.
    consent: &'static str,
    /// `ok`, `missing`, `refused` or `hangarTooOld`.
    folder: &'static str,
    /// The card, while a request waits for the person.
    card: Option<NotesCardOut>,
    /// Why the folder is refused, with the folder that caused it.
    refusal: Option<NotesRefusalOut>,
    /// The folder ID of the notes folder this device syncs, whose "move folder" the window
    /// leaves out.
    notes_folder_id: Option<String>,
    /// Why the last action did not apply: `serverAdmitsOldApps`, `folderNotUsable`,
    /// `syncedElsewhere` (the account's notes folder syncs at another place on this device),
    /// `inProgress` (a second "Synchronisieren" while the first still attaches; the window passes
    /// over it) or `failed`.
    problem: Option<&'static str>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotesCardOut {
    path: String,
    joins_existing: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotesRefusalOut {
    /// `openToOthers`, `foreignOwner`, `link` or `other`.
    kind: &'static str,
    /// The folder on the way that caused it.
    level: Option<String>,
}

fn notes_view_out(
    view: &hangar_drive_local::notes::NotesView,
    notes_folder_id: Option<String>,
    problem: Option<&'static str>,
) -> NotesViewOut {
    use hangar_drive_local::consent::FolderState;
    use hangar_drive_local::notes::{ConsentView, RefusalKind};
    NotesViewOut {
        available: true,
        consent: match view.consent {
            ConsentView::None => "none",
            ConsentView::Requested => "requested",
            ConsentView::Granted => "granted",
            ConsentView::Declined => "declined",
        },
        folder: match view.folder {
            FolderState::Ok => "ok",
            FolderState::Missing => "missing",
            FolderState::Refused => "refused",
            FolderState::HangarTooOld => "hangarTooOld",
        },
        card: view.card.as_ref().map(|card| NotesCardOut {
            path: card.path.clone(),
            joins_existing: card.joins_existing,
        }),
        refusal: view.refusal.as_ref().map(|refusal| NotesRefusalOut {
            kind: match refusal.kind {
                RefusalKind::OpenToOthers => "openToOthers",
                RefusalKind::ForeignOwner => "foreignOwner",
                RefusalKind::Link => "link",
                RefusalKind::Other => "other",
            },
            level: refusal.level.clone(),
        }),
        notes_folder_id,
        problem,
    }
}

fn notes_problem(error: &hangar_drive_local::notes::NotesError) -> &'static str {
    use hangar_drive_local::notes::{AttachError, NotesError};
    match error {
        NotesError::Attach(AttachError::ServerAdmitsOldApps | AttachError::MinimumUnknown) => {
            "serverAdmitsOldApps"
        }
        NotesError::Attach(AttachError::FolderNotUsable)
        | NotesError::Refused(hangar_drive_local::consent::Refused::FolderNotOk) => {
            "folderNotUsable"
        }
        NotesError::Attach(AttachError::SyncedElsewhere) => "syncedElsewhere",
        NotesError::InProgress => "inProgress",
        _ => "failed",
    }
}

/// Runs `action` on the notes service off the async threads (it talks to the engine) and
/// returns the view after it, with the problem when it did not apply.
async fn notes_action(
    app: AppHandle,
    action: impl FnOnce(
            &hangar_drive_local::notes::NotesService,
        ) -> Result<
            hangar_drive_local::notes::NotesView,
            hangar_drive_local::notes::NotesError,
        > + Send
        + 'static,
) -> Answer<NotesViewOut> {
    tauri::async_runtime::spawn_blocking(move || {
        let runtime = app.state::<crate::notes::Runtime>();
        let Some(service) = runtime.service() else {
            return Ok(NotesViewOut {
                available: false,
                consent: "none",
                folder: "missing",
                card: None,
                refusal: None,
                notes_folder_id: None,
                problem: None,
            });
        };
        let (view, problem) = match action(&service) {
            Ok(view) => (view, None),
            Err(error) => (service.view(), Some(notes_problem(&error))),
        };
        let notes_folder_id = runtime.notes_folder_id();
        Ok(notes_view_out(&view, notes_folder_id, problem))
    })
    .await
    .map_err(|error| CommandError::unexpected(error.to_string()))?
}

/// The notes folder as the window shows it.
#[tauri::command]
pub async fn get_notes(app: AppHandle) -> Answer<NotesViewOut> {
    notes_action(app, |service| Ok(service.view())).await
}

/// The switch in the settings was turned on: a request of the person's own, which shows the card.
#[tauri::command]
pub async fn notes_enable(app: AppHandle) -> Answer<NotesViewOut> {
    notes_action(app, |service| service.enable()).await
}

/// "Synchronisieren" on the card. The window's input rules (no default button, a delay, a
/// focused window) are the window's; the backend checks the state again and creates or joins the
/// folder only from `requested` with the folder `ok`.
#[tauri::command]
pub async fn notes_grant(app: AppHandle, shell: State<'_, Shell>) -> Answer<NotesViewOut> {
    let path = notes_card_path(&app).await?;
    let step = NotesStep::Grant { path };
    // The native question borrows its own handle; the step takes `app`.
    let asker = app.clone();
    notes_step(&Native(&asker), &shell, step, |yes| async move {
        if yes {
            notes_action(app, |service| service.grant()).await
        } else {
            notes_action(app, |service| Ok(service.view())).await
        }
    })
    .await
}

/// The folder path the card shows now, `None` while no card is shown (no request, the folder not
/// `ok`, the account not ready).
async fn notes_card_path(app: &AppHandle) -> Answer<Option<String>> {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<crate::notes::Runtime>()
            .service()
            .and_then(|service| service.view().card.map(|card| card.path))
    })
    .await
    .map_err(|error| CommandError::unexpected(error.to_string()))
}

/// "Nicht jetzt" on the card.
#[tauri::command]
pub async fn notes_decline(app: AppHandle) -> Answer<NotesViewOut> {
    notes_action(app, |service| service.decline()).await
}

/// "Synchronisierung beenden": the folder stops on this device, its files stay.
#[tauri::command]
pub async fn notes_end(app: AppHandle, shell: State<'_, Shell>) -> Answer<NotesViewOut> {
    let asker = app.clone();
    notes_step(&Native(&asker), &shell, NotesStep::End, |yes| async move {
        if yes {
            notes_action(app, |service| service.end()).await
        } else {
            notes_action(app, |service| Ok(service.view())).await
        }
    })
    .await
}

/// The steps of the notes folder a native question guards, as the join of a folder with files
/// is (security review M-A): a page that was taken over must not start or end the sync
/// unnoticed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NotesStep {
    /// "Synchronisieren" on the card, with the folder path the card shows (`None`: no card).
    Grant { path: Option<String> },
    /// "Synchronisierung beenden".
    End,
}

/// Asks natively before `step` ([`confirm_notes_step`]) and hands the answer to `run`: `true`
/// runs the step, `false` only reads the view again, so a "no" changes nothing.
async fn notes_step<F>(
    asker: &impl Ask,
    shell: &Shell,
    step: NotesStep,
    run: impl FnOnce(bool) -> F,
) -> Answer<NotesViewOut>
where
    F: std::future::Future<Output = Answer<NotesViewOut>>,
{
    let yes = confirm_notes_step(asker, shell, step).await?;
    run(yes).await
}

/// The native question before a step of the notes folder, as in [`join_account_folder`]: for
/// "Synchronisieren" it names the folder path, the account folder "Hangar Note" and the server;
/// for the end it asks whether to stop. A grant without a card asks nothing and is not run:
/// there is nothing the person could have agreed to.
async fn confirm_notes_step(asker: &impl Ask, shell: &Shell, step: NotesStep) -> Answer<bool> {
    let confirm = match step {
        NotesStep::Grant { path: None } => return Ok(false),
        NotesStep::Grant { path: Some(path) } => {
            let host = fresh_snapshot(shell)
                .await?
                .account
                .map(|account| account.host)
                .unwrap_or_default();
            crate::confirm::notes_grant(shell.language(), &path, &host)
        }
        NotesStep::End => crate::confirm::notes_end(shell.language()),
    };
    asker.ask(shell, confirm).await
}

/// Turning autostart off asks in a native dialog first (security review M4): a page that was
/// taken over must not stop the sync from starting unnoticed. Turning it on asks nothing.
#[tauri::command]
pub async fn set_autostart(
    app: AppHandle,
    shell: State<'_, Shell>,
    on: bool,
) -> Answer<Confirmation> {
    let launcher = app.autolaunch();
    if on {
        crate::enable_autostart(&app).map_err(CommandError::unexpected)?;
        return Ok(Confirmation::Confirmed);
    }
    let confirm = crate::confirm::autostart_off(shell.language());
    if !Native(&app).ask(&shell, confirm).await? {
        return Ok(Confirmation::Declined);
    }
    launcher
        .disable()
        .map_err(|e| CommandError::unexpected(e.to_string()))?;
    Ok(Confirmation::Confirmed)
}

/// The backend's texts (notifications, the recovery file, the Explorer's menu) follow at once;
/// the engine's conflict and restore words with the next start.
#[tauri::command]
pub async fn set_language(app: AppHandle, shell: State<'_, Shell>, language: String) -> Answer<()> {
    if !crate::settings::is_language_choice(&language) {
        return Err(CommandError::invalid("unknown language"));
    }
    lock(&shell.settings).language = language;
    let snapshot = lock(&shell.snapshot).clone();
    if let Some(snapshot) = snapshot {
        // Hands the menu's worker the new language; it returns at once.
        app.state::<crate::explorer::MenuSync>()
            .sync(&snapshot, shell.language());
    }
    shell.save_settings_off_thread().await
}

/// How the main window lists the folders, kept across restarts.
#[tauri::command]
pub async fn set_folder_view(shell: State<'_, Shell>, view: String) -> Answer<()> {
    if !crate::settings::is_folder_view(&view) {
        return Err(CommandError::invalid("unknown folder view"));
    }
    lock(&shell.settings).folder_view = view;
    shell.save_settings_off_thread().await
}

/// The folder groups of the main window's tabs, kept across restarts. The window sends them whole;
/// what breaks a rule is dropped (`settings::sanitize_groups`), so a bad list never lands in the
/// file.
#[tauri::command]
pub async fn set_folder_groups(
    shell: State<'_, Shell>,
    groups: Vec<crate::settings::FolderGroup>,
) -> Answer<()> {
    lock(&shell.settings).folder_groups = crate::settings::sanitize_groups(groups);
    shell.save_settings_off_thread().await
}

/// Whether the main window shows the network tiles in its header, kept across restarts.
#[tauri::command]
pub async fn set_show_traffic(shell: State<'_, Shell>, on: bool) -> Answer<()> {
    lock(&shell.settings).show_traffic = on;
    shell.save_settings_off_thread().await
}

/// Whether the window looks for a new version on its own, kept across restarts. Either way it
/// only looks: installing asks natively first (`install_update`).
#[tauri::command]
pub async fn set_auto_update_check(shell: State<'_, Shell>, on: bool) -> Answer<()> {
    lock(&shell.settings).auto_update_check = on;
    shell.save_settings_off_thread().await
}

/// Whether generated directories are excluded on this device without a question, kept across
/// restarts. Nothing is deleted either way: an excluded directory stays on this disk and on the
/// server, and the notice offers "sync again".
#[tauri::command]
pub async fn set_auto_exclude_generated(shell: State<'_, Shell>, on: bool) -> Answer<()> {
    shell
        .engine(move |core| core.set_auto_exclude_generated(on))
        .await?;
    lock(&shell.settings).auto_exclude_generated = on;
    shell.save_settings_off_thread().await
}

/// Where new folders go now (`folder_location`); a chosen place that is not there falls back to
/// the default for now.
#[tauri::command]
pub async fn get_folder_location(shell: State<'_, Shell>) -> Answer<FolderLocationView> {
    Ok((&folder_location(&shell).await?).into())
}

/// "Change …" of the setting: the place comes from the native folder dialog only, never as text
/// from the window, and is kept once it passes the checks of `folder_location::check`. Folders
/// that already sync stay where they are.
#[tauri::command]
pub async fn choose_folder_location(
    app: AppHandle,
    shell: State<'_, Shell>,
) -> Answer<LocationChoice> {
    let Some(path) = pick_directory(&app, &shell).await? else {
        return Ok(LocationChoice::Cancelled);
    };
    take_folder_location(&shell, path).await
}

/// "Reset" of the setting: new folders go to the default place again.
#[tauri::command]
pub async fn reset_folder_location(shell: State<'_, Shell>) -> Answer<FolderLocationView> {
    forget_folder_location(&shell).await
}

async fn forget_folder_location(shell: &Shell) -> Answer<FolderLocationView> {
    lock(&shell.settings).folder_location = None;
    shell.save_settings_off_thread().await?;
    Ok((&folder_location(shell).await?).into())
}

/// The place for new folders as it is now: the chosen one, checked again against the folders
/// that sync now, or the default.
async fn folder_location(shell: &Shell) -> Answer<crate::folder_location::FolderLocation> {
    let standard = crate::platform::default_folder()
        .ok_or_else(|| CommandError::unexpected("no home folder"))?;
    let chosen = lock(&shell.settings).folder_location.clone();
    let synced = match chosen {
        Some(_) => synced_folders(shell).await?,
        None => Vec::new(),
    };
    blocking(move || {
        Ok(crate::folder_location::FolderLocation::resolve(
            chosen.as_deref(),
            standard,
            &synced,
        ))
    })
    .await
}

/// The name and path of every synced folder, from the newest snapshot the engine sent
/// (`window_snapshot`): during a long round the engine answers only between slices of work, and
/// the settings row must not wait that long. A folder added since is in the next snapshot, which
/// the event thread keeps at once.
async fn synced_folders(shell: &Shell) -> Answer<Vec<(String, PathBuf)>> {
    Ok(window_snapshot(shell)
        .await?
        .folders
        .into_iter()
        .map(|f| (f.name, PathBuf::from(f.path)))
        .collect())
}

/// Keeps `path` from the folder dialog as the place for new folders if it passes the checks, in
/// its resolved form. The settings change through the shell's numbered writes
/// (`Shell::save_settings_off_thread`), so a quicker later change is never written over.
async fn take_folder_location(shell: &Shell, path: PathBuf) -> Answer<LocationChoice> {
    let synced = synced_folders(shell).await?;
    let checked = blocking(move || Ok(crate::folder_location::check(&path, &synced))).await?;
    let place = match checked {
        Ok(place) => place,
        Err(refused) => {
            return Ok(LocationChoice::Refused {
                reason: refused.reason,
                folder: refused.folder,
            })
        }
    };
    lock(&shell.settings).folder_location = Some(place);
    shell.save_settings_off_thread().await?;
    Ok(LocationChoice::Chosen {
        location: (&folder_location(shell).await?).into(),
    })
}

/// Version and build: the build is the `+B` of the version (ADR 0002), absent in a plain
/// `X.Y.Z`.
#[tauri::command]
pub async fn get_about(updates: State<'_, crate::updater::Updates>) -> Answer<About> {
    Ok(about(env!("CARGO_PKG_VERSION"), *updates))
}

/// The bundle resource (tauri.conf.json `bundle.resources`) with the third-party notices.
pub const NOTICES_RESOURCE: &str = "THIRD_PARTY_NOTICES.md";

/// The third-party notices, read from the installed app only when the window shows them: the
/// text (several hundred kilobytes) stays out of the window's code and out of memory until then.
#[tauri::command]
pub async fn get_licenses(app: AppHandle) -> Answer<String> {
    let path = app
        .path()
        .resolve(NOTICES_RESOURCE, tauri::path::BaseDirectory::Resource)?;
    blocking(move || std::fs::read_to_string(&path).map_err(CommandError::from)).await
}

pub fn about(version: &str, updates: crate::updater::Updates) -> About {
    let (base, build) = match version.split_once('+') {
        Some((base, build)) => (base, build.parse::<u64>().ok()),
        None => (version, None),
    };
    About {
        version: base.to_owned(),
        build,
        updates: updates.enabled,
    }
}

// ---------------------------------------------------------------------------------------------
// Hangar family (family.rs): the window names a sister, never a path or an address.

/// The synced folders, which no sister's program may lie in (security review MEDIUM); `None`
/// while the engine cannot tell, and then no sister counts as installed.
async fn synced_roots(shell: &Shell) -> Option<Vec<PathBuf>> {
    let snapshot = window_snapshot(shell).await.ok()?;
    Some(
        snapshot
            .folders
            .iter()
            .map(|f| PathBuf::from(&f.path))
            .collect(),
    )
}

/// Whether Hangar and Hangar Note are installed for this user, looked at anew on every call.
#[tauri::command]
pub async fn get_family(shell: State<'_, Shell>) -> Answer<Vec<crate::family::SiblingView>> {
    let roots = synced_roots(&shell).await;
    tauri::async_runtime::spawn_blocking(move || match roots {
        Some(roots) => crate::family::views(
            dirs::data_local_dir().as_deref(),
            &roots,
            crate::family_os::checked_program,
        ),
        None => crate::family::Sibling::ALL
            .iter()
            .map(|&app| crate::family::SiblingView {
                app,
                installed: false,
            })
            .collect(),
    })
    .await
    .map_err(|e| CommandError::unexpected(e.to_string()))
}

/// Starts the sister `app` from its checked `install.json`; a running one comes to the front.
#[tauri::command]
pub async fn open_sibling(shell: State<'_, Shell>, app: crate::family::Sibling) -> Answer<()> {
    let roots = synced_roots(&shell)
        .await
        .ok_or_else(|| CommandError::unexpected("the synced folders are not known"))?;
    tauri::async_runtime::spawn_blocking(move || {
        crate::family::start(
            app,
            dirs::data_local_dir().as_deref(),
            &roots,
            crate::family_os::checked_program,
        )
    })
    .await
    .map_err(|e| CommandError::unexpected(e.to_string()))?
    .map_err(|error| {
        eprintln!("hangar-drive: {app:?} not opened: {error}");
        CommandError::unexpected(error.to_string())
    })
}

/// Opens the fixed product page of the sister `app` in the browser.
#[tauri::command]
pub async fn open_sibling_page(app: crate::family::Sibling) -> Answer<()> {
    tauri::async_runtime::spawn_blocking(move || crate::family::open_page(app))
        .await
        .map_err(|e| CommandError::unexpected(e.to_string()))?
        .map_err(|error| CommandError::unexpected(error.to_string()))
}

// ---------------------------------------------------------------------------------------------
// Tray, window, links

#[tauri::command]
pub async fn update_tray(app: AppHandle, model: crate::tray::TrayModel) -> Answer<()> {
    let (model, ids) = model
        .checked()
        .map_err(|e| CommandError::invalid(e.to_string()))?;
    let Some(seq) = app.state::<crate::tray::TrayState>().changes(&model) else {
        return Ok(());
    };
    crate::tray::apply(&app, seq, model, ids).map_err(CommandError::from)
}

#[tauri::command]
pub async fn show_window(app: AppHandle) -> Answer<()> {
    crate::tray::show_main_window(&app);
    Ok(())
}

#[tauri::command]
pub async fn quit(app: AppHandle) -> Answer<()> {
    app.exit(0);
    Ok(())
}

/// Every command, for the invoke handler (the same list as build.rs `COMMANDS`).
#[macro_export]
macro_rules! command_handler {
    () => {
        tauri::generate_handler![
            $crate::commands::get_snapshot,
            $crate::commands::get_traffic,
            $crate::commands::read_clipboard_text,
            $crate::commands::check_invite,
            $crate::commands::inspect_link,
            $crate::commands::default_device_name,
            $crate::commands::begin_account,
            $crate::commands::print_recovery_sheet,
            $crate::commands::save_recovery_file,
            $crate::commands::copy_recovery_code,
            $crate::commands::confirm_recovery_group,
            $crate::commands::default_folder_place,
            $crate::commands::pick_folder,
            $crate::commands::count_local_files,
            $crate::commands::finish_setup,
            $crate::commands::scan_with_camera,
            $crate::commands::start_pairing,
            $crate::commands::cancel_pairing,
            $crate::commands::list_account_folders,
            $crate::commands::join_folders,
            $crate::commands::recover_account,
            $crate::commands::recover_with_key,
            $crate::commands::set_device_name,
            $crate::commands::recovery_devices,
            $crate::commands::finish_recovery_cleanup,
            $crate::commands::open_folder,
            $crate::commands::pause,
            $crate::commands::resume,
            $crate::commands::sync_now,
            $crate::commands::retry_connection,
            $crate::commands::pause_folder,
            $crate::commands::resume_folder,
            $crate::commands::add_folder,
            $crate::commands::add_account_folder,
            $crate::commands::stop_folder,
            $crate::commands::delete_folder_everywhere,
            $crate::commands::list_not_synced,
            $crate::commands::list_exclusions,
            $crate::commands::count_generated,
            $crate::commands::answer_generated,
            $crate::commands::include_excluded,
            $crate::commands::remove_old_git,
            $crate::commands::get_folder_number,
            $crate::commands::list_mass_delete,
            $crate::commands::resolve_mass_delete,
            $crate::commands::list_incoming_delete,
            $crate::commands::resolve_incoming_delete,
            $crate::commands::resolve_suspicious,
            $crate::commands::find_missing_folder,
            $crate::commands::check_older_state,
            $crate::commands::reanchor,
            $crate::commands::dismiss_suspect,
            $crate::commands::accept_removed_heads,
            $crate::commands::open_storage_settings,
            $crate::commands::copy_error_report,
            $crate::commands::preview_error_report,
            $crate::commands::save_error_report,
            $crate::commands::list_conflicts,
            $crate::commands::open_conflict,
            $crate::commands::keep_conflict_version,
            $crate::commands::keep_both_conflict,
            $crate::commands::settle_conflicts,
            $crate::commands::compare_conflict,
            $crate::commands::list_name_issues,
            $crate::commands::rename_name_issue,
            $crate::commands::ignore_name_issue,
            $crate::commands::get_timeline,
            $crate::commands::get_tree_at,
            $crate::commands::restore_file,
            $crate::commands::reset_folder,
            $crate::commands::find_before_device,
            $crate::commands::get_trash,
            $crate::commands::get_changes,
            $crate::commands::restore_trash,
            $crate::commands::get_storage_overview,
            $crate::commands::list_devices,
            $crate::commands::rename_device,
            $crate::commands::get_safety_number,
            $crate::commands::remove_device,
            $crate::commands::create_pairing_offer,
            $crate::commands::copy_pairing_link,
            $crate::commands::answer_pair_request,
            $crate::commands::renew_recovery_code,
            $crate::commands::get_recovery_reminder,
            $crate::commands::confirm_recovery_reminder,
            $crate::commands::reset_device,
            $crate::commands::reset_device_discarding_recovery,
            $crate::commands::disconnect_this_device,
            $crate::commands::undo,
            $crate::commands::restore_deleted_folder,
            $crate::commands::cancel_restore,
            $crate::commands::redownload_folder,
            $crate::commands::get_server_number,
            $crate::commands::confirm_server_number,
            $crate::commands::fix_server_with_offer,
            $crate::commands::restore_remote_deleted,
            $crate::commands::confirm_device_removed,
            $crate::commands::check_update,
            $crate::commands::install_update,
            $crate::commands::get_settings,
            $crate::commands::set_autostart,
            $crate::commands::set_language,
            $crate::commands::set_folder_view,
            $crate::commands::set_show_traffic,
            $crate::commands::set_auto_update_check,
            $crate::commands::set_auto_exclude_generated,
            $crate::commands::get_notes,
            $crate::commands::notes_enable,
            $crate::commands::notes_grant,
            $crate::commands::notes_decline,
            $crate::commands::notes_end,
            $crate::commands::edit_ignore_file,
            $crate::commands::edit_global_ignore_file,
            $crate::commands::resolve_ignore_change,
            $crate::commands::set_folder_groups,
            $crate::commands::get_folder_location,
            $crate::commands::choose_folder_location,
            $crate::commands::reset_folder_location,
            $crate::commands::get_about,
            $crate::commands::get_licenses,
            $crate::commands::get_family,
            $crate::commands::open_sibling,
            $crate::commands::open_sibling_page,
            $crate::commands::update_tray,
            $crate::commands::show_window,
            $crate::commands::quit,
        ]
    };
}

/// The command names of the handler, for the test against build.rs and the capability file.
#[cfg(test)]
pub const COMMAND_NAMES: &[&str] = &[
    "get_snapshot",
    "get_traffic",
    "read_clipboard_text",
    "check_invite",
    "inspect_link",
    "default_device_name",
    "begin_account",
    "print_recovery_sheet",
    "save_recovery_file",
    "copy_recovery_code",
    "confirm_recovery_group",
    "default_folder_place",
    "pick_folder",
    "count_local_files",
    "finish_setup",
    "scan_with_camera",
    "start_pairing",
    "cancel_pairing",
    "list_account_folders",
    "join_folders",
    "recover_account",
    "recover_with_key",
    "set_device_name",
    "recovery_devices",
    "finish_recovery_cleanup",
    "open_folder",
    "pause",
    "resume",
    "sync_now",
    "retry_connection",
    "pause_folder",
    "resume_folder",
    "add_folder",
    "add_account_folder",
    "stop_folder",
    "delete_folder_everywhere",
    "list_not_synced",
    "list_exclusions",
    "count_generated",
    "answer_generated",
    "include_excluded",
    "remove_old_git",
    "get_folder_number",
    "list_mass_delete",
    "resolve_mass_delete",
    "list_incoming_delete",
    "resolve_incoming_delete",
    "resolve_suspicious",
    "find_missing_folder",
    "check_older_state",
    "reanchor",
    "dismiss_suspect",
    "accept_removed_heads",
    "open_storage_settings",
    "copy_error_report",
    "preview_error_report",
    "save_error_report",
    "list_conflicts",
    "open_conflict",
    "keep_conflict_version",
    "keep_both_conflict",
    "settle_conflicts",
    "compare_conflict",
    "list_name_issues",
    "rename_name_issue",
    "ignore_name_issue",
    "get_timeline",
    "get_tree_at",
    "restore_file",
    "reset_folder",
    "find_before_device",
    "get_trash",
    "get_changes",
    "restore_trash",
    "get_storage_overview",
    "list_devices",
    "rename_device",
    "get_safety_number",
    "remove_device",
    "create_pairing_offer",
    "copy_pairing_link",
    "answer_pair_request",
    "renew_recovery_code",
    "get_recovery_reminder",
    "confirm_recovery_reminder",
    "reset_device",
    "reset_device_discarding_recovery",
    "disconnect_this_device",
    "undo",
    "restore_deleted_folder",
    "cancel_restore",
    "redownload_folder",
    "get_server_number",
    "confirm_server_number",
    "fix_server_with_offer",
    "restore_remote_deleted",
    "confirm_device_removed",
    "check_update",
    "install_update",
    "get_settings",
    "set_autostart",
    "set_language",
    "set_folder_view",
    "set_show_traffic",
    "set_auto_update_check",
    "set_auto_exclude_generated",
    "get_notes",
    "notes_enable",
    "notes_grant",
    "notes_decline",
    "notes_end",
    "edit_ignore_file",
    "edit_global_ignore_file",
    "resolve_ignore_change",
    "set_folder_groups",
    "get_folder_location",
    "choose_folder_location",
    "reset_folder_location",
    "get_about",
    "get_licenses",
    "get_family",
    "open_sibling",
    "open_sibling_page",
    "update_tray",
    "show_window",
    "quit",
];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_notes_folder_synced_elsewhere_is_its_own_problem() {
        use hangar_drive_local::notes::{AttachError, NotesError};
        assert_eq!(
            notes_problem(&NotesError::Attach(AttachError::SyncedElsewhere)),
            "syncedElsewhere"
        );
        assert_eq!(
            notes_problem(&NotesError::Attach(AttachError::FolderNotUsable)),
            "folderNotUsable"
        );
        assert_eq!(
            notes_problem(&NotesError::Attach(AttachError::Engine("x".into()))),
            "failed"
        );
    }

    #[test]
    fn reading_the_settings_leaves_them_unlocked() {
        let shell = Arc::new(Shell::new(
            Err("not started".into()),
            0,
            None,
            crate::settings::Stored::default(),
        ));
        let (done, finished) = std::sync::mpsc::channel();
        let reader = Arc::clone(&shell);
        std::thread::spawn(move || {
            let view = settings_view(&reader, true);
            // The event thread takes the same lock for the language of a notification.
            let _ = reader.language();
            let _ = done.send(view.folder_view);
        });
        let answer = finished.recv_timeout(Duration::from_secs(5));
        assert!(
            answer.is_ok(),
            "reading the settings must not lock them for good"
        );
    }

    #[test]
    fn the_settings_view_says_whether_the_traffic_tiles_show() {
        let stored = crate::settings::Stored {
            show_traffic: false,
            ..crate::settings::Stored::default()
        };
        let shell = Shell::new(Err("not started".into()), 0, None, stored);
        let view = serde_json::to_value(settings_view(&shell, true)).unwrap();
        assert_eq!(view["showTraffic"], json!(false));
        assert_eq!(view["folderView"], json!("list"));
        assert_eq!(view["folderGroups"], json!([]));
        assert_eq!(view["autoUpdateCheck"], json!(true));
    }

    #[test]
    fn arguments_read_as_the_window_sends_them() {
        let p: PickPurpose =
            serde_json::from_value(json!({ "kind": "find", "folderId": "ab" })).unwrap();
        assert!(matches!(p, PickPurpose::Find { folder_id } if folder_id == "ab"));
        let p: PickPurpose = serde_json::from_value(json!({ "kind": "new" })).unwrap();
        assert!(matches!(p, PickPurpose::New));
        let i: PairInput =
            serde_json::from_value(json!({ "kind": "typed", "server": "s", "code": "c" })).unwrap();
        assert!(matches!(i, PairInput::Typed { .. }));
        let c: FolderChoice =
            serde_json::from_value(json!({ "folderId": "f", "token": "t0k" })).unwrap();
        assert_eq!((c.folder_id.as_str(), c.token.as_str()), ("f", "t0k"));
        // A path where a token belongs is refused.
        assert!(serde_json::from_value::<FolderChoice>(
            json!({ "folderId": "f", "path": "C:\\x" })
        )
        .is_err());
        let d: MassDeleteDecision = serde_json::from_value(json!("restore")).unwrap();
        assert_eq!(d, MassDeleteDecision::Restore);
        let d: PauseDuration = serde_json::from_value(json!("manual")).unwrap();
        assert_eq!(d, PauseDuration::Manual);
    }

    #[test]
    fn answers_have_the_shape_the_decoders_read() {
        assert_eq!(
            serde_json::to_value(PickResult::Refused {
                reason: FolderRefusal::Nested,
                folder: Some("Docs".into())
            })
            .unwrap(),
            json!({ "kind": "refused", "reason": "nested", "folder": "Docs" })
        );
        assert_eq!(
            serde_json::to_value(SaveResult::InSyncFolder).unwrap(),
            json!({ "kind": "inSyncFolder" })
        );
        assert_eq!(
            serde_json::to_value(SaveResult::InCloudFolder).unwrap(),
            json!({ "kind": "inCloudFolder" })
        );
        assert_eq!(
            serde_json::to_value(PickResult::Picked {
                path: "C:\\Docs".into(),
                name: "Docs".into(),
                token: "t".into()
            })
            .unwrap(),
            json!({ "kind": "picked", "path": "C:\\Docs", "name": "Docs", "token": "t" })
        );
        let r: ApiResult<(), PairStartError> = ApiResult::Err(NameError::EdgeWhitespace.into());
        assert_eq!(
            serde_json::to_value(r).unwrap(),
            json!({ "ok": false, "error": "edgeWhitespace" })
        );
        for (error, code) in [
            (PairError::NotALink, "notALink"),
            (PairError::OtherAccount, "otherAccount"),
            (PairError::TooMany, "tooMany"),
        ] {
            assert_eq!(
                serde_json::to_value(PairStartError::from(error)).unwrap(),
                json!(code)
            );
        }
        assert_eq!(
            serde_json::to_value(FolderNumber::Offline).unwrap(),
            json!({ "kind": "offline" })
        );
        assert_eq!(
            serde_json::to_value(UndoToken {
                undo_token: "t".into()
            })
            .unwrap(),
            json!({ "undoToken": "t" })
        );
        let r: ApiResult<(), NameError> = ApiResult::Ok(());
        assert_eq!(
            serde_json::to_value(r).unwrap(),
            json!({ "ok": true, "value": null })
        );
        let on = crate::updater::Updates { enabled: true };
        let off = crate::updater::Updates { enabled: false };
        assert_eq!(
            serde_json::to_value(about("0.2.0+48", on)).unwrap(),
            json!({ "version": "0.2.0", "build": 48, "updates": true })
        );
        assert_eq!(
            serde_json::to_value(about("0.1.0", off)).unwrap(),
            json!({ "version": "0.1.0", "build": null, "updates": false })
        );
        // A folder row with its size and its number of files, null before the first scan.
        let folder = |bytes: Option<u64>| hangar_drive_sync::api::Folder {
            id: "f".into(),
            name: "Docs".into(),
            path: "C:\\Docs".into(),
            status: hangar_drive_sync::api::FolderStatus::UpToDate,
            phase: hangar_drive_sync::api::FolderPhase::Idle,
            freeze_days: None,
            not_synced_count: 0,
            held_count: 0,
            bytes,
            file_count: bytes.map(|_| 12),
            excluded_count: 2,
            old_git_bytes: 3_000,
        };
        assert_eq!(
            serde_json::to_value(folder(Some(2_400))).unwrap(),
            json!({
                "id": "f",
                "name": "Docs",
                "path": "C:\\Docs",
                "status": { "kind": "upToDate" },
                "phase": { "kind": "idle" },
                "freezeDays": null,
                "notSyncedCount": 0,
                "heldCount": 0,
                "bytes": 2400,
                "fileCount": 12,
                "excludedCount": 2,
                "oldGitBytes": 3000
            })
        );
        // A preparation, as the row and the header read it.
        assert_eq!(
            serde_json::to_value(hangar_drive_sync::api::FolderPhase::Preparing {
                files_done: 1,
                files_total: 4,
                bytes_done: 380,
                bytes_total: 1_000,
            })
            .unwrap(),
            json!({
                "kind": "preparing",
                "filesDone": 1,
                "filesTotal": 4,
                "bytesDone": 380,
                "bytesTotal": 1000
            })
        );
        assert_eq!(
            serde_json::to_value(hangar_drive_sync::api::FolderPhase::Scanning).unwrap(),
            json!({ "kind": "scanning" })
        );
        assert_eq!(
            serde_json::to_value(hangar_drive_sync::api::FolderPhase::Waiting {
                reason: hangar_drive_sync::ports::HoldReason::EnergySaver,
            })
            .unwrap(),
            json!({ "kind": "waiting", "reason": "energySaver" })
        );
        // The generated directories of a folder, as the banner and the list read them.
        assert_eq!(
            serde_json::to_value(hangar_drive_sync::api::Warning::Generated {
                id: "g".into(),
                folder_id: "f".into(),
                folder_name: "Docs".into(),
                entries: vec![hangar_drive_sync::api::GeneratedEntry {
                    id: "e".into(),
                    path: "web/node_modules".into(),
                    kind: hangar_drive_sync::exclusions::GeneratedKind::NodeModules,
                    files: None,
                }],
            })
            .unwrap(),
            json!({
                "kind": "generated",
                "id": "g",
                "folderId": "f",
                "folderName": "Docs",
                "entries": [{
                    "id": "e",
                    "path": "web/node_modules",
                    "kind": "nodeModules",
                    "files": null
                }]
            })
        );
        let unscanned = serde_json::to_value(folder(None)).unwrap();
        assert_eq!(unscanned["bytes"], json!(null));
        assert_eq!(unscanned["fileCount"], json!(null));
        // A file held back for looking encrypted, with the time it goes out by itself.
        assert_eq!(
            serde_json::to_value(NotSyncedEntry {
                path: "a/b.docx".into(),
                reason: "suspicious".into(),
                until: Some(5),
            })
            .unwrap(),
            json!({ "path": "a/b.docx", "reason": "suspicious", "until": 5 })
        );
        // The suspect warning and the server notices, as src/backend/tauri/decoders.ts reads
        // them (ADR 0001, section 5).
        let suspect = hangar_drive_sync::api::Warning::Suspect {
            id: "s".into(),
            device_id: "d".into(),
            device_name: "Laptop".into(),
            folder_id: "f".into(),
            folder_name: "Docs".into(),
            entry_id: "e".into(),
            days: 30,
            until: 5,
            lapsed: true,
        };
        assert_eq!(
            serde_json::to_value(suspect).unwrap(),
            json!({ "kind": "suspect", "id": "s", "deviceId": "d", "deviceName": "Laptop",
                "folderId": "f", "folderName": "Docs", "entryId": "e", "days": 30, "until": 5,
                "lapsed": true })
        );
        use hangar_drive_sync::api::ServerNotice;
        for (notice, kind) in [
            (ServerNotice::Quota, "quota"),
            (ServerNotice::BudgetAccount, "budgetAccount"),
            (ServerNotice::ServerDisk, "serverDisk"),
        ] {
            assert_eq!(
                serde_json::to_value(notice).unwrap(),
                json!({ "kind": kind })
            );
        }
        // The outcomes of the two native confirmations, as the window's decoder reads them.
        assert_eq!(
            serde_json::to_value(DeleteOutcome::Deleted).unwrap(),
            json!("deleted")
        );
        assert_eq!(
            serde_json::to_value(DeleteOutcome::Kept).unwrap(),
            json!("kept")
        );
        assert_eq!(
            serde_json::to_value(PairAnswer::Added).unwrap(),
            json!("added")
        );
        assert_eq!(
            serde_json::to_value(PairAnswer::Declined).unwrap(),
            json!("declined")
        );
        let w = PairWaiting {
            path: "link",
            safety: NumberRows {
                groups: vec!["00001".into()],
            },
        };
        assert_eq!(
            serde_json::to_value(w).unwrap(),
            json!({ "path": "link", "safety": { "groups": ["00001"] } })
        );
    }

    /// A shell over a real engine thread with the in-memory ports of the sync crate, and the
    /// engine's event receiver, which keeps the thread running while it lives.
    fn engine_shell() -> (
        Shell,
        std::sync::mpsc::Receiver<hangar_drive_sync::api::BackendEvent>,
    ) {
        engine_shell_on(None)
    }

    /// [`engine_shell`] whose every sync root is `disk` when one is given, so a test can put
    /// files into a folder.
    fn engine_shell_on(
        disk: Option<std::sync::Arc<hangar_drive_sync::memory::MemFs>>,
    ) -> (
        Shell,
        std::sync::mpsc::Receiver<hangar_drive_sync::api::BackendEvent>,
    ) {
        use hangar_drive_sync::engine::{Engine, EngineCore, EnginePorts, EngineSettings};
        use hangar_drive_sync::memory::{
            ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom,
        };
        let (handle, events) = Engine::spawn(
            || {
                let shared = MemServer::new_shared();
                let ports = EnginePorts {
                    store: Box::new(MemStore::new()),
                    keychain: Box::new(MemKeychain::default()),
                    clock: Box::new(ManualClock::at(1_795_651_200_000)),
                    entropy: Box::new(SeededRandom::new(5)),
                    fs: Box::new(move |_path: &Path| {
                        let fs = disk
                            .clone()
                            .unwrap_or_else(|| std::sync::Arc::new(MemFs::new(true)));
                        Ok((
                            Box::new(fs) as Box<dyn hangar_drive_sync::ports::FileSystem>,
                            None,
                        ))
                    }),
                    server: Box::new(move |_config, identity| {
                        let device = identity.map_or(
                            hangar_drive_protocol::ids::DeviceId::from_bytes([0; 16]),
                            |i| i.device,
                        );
                        Ok(Box::new(MemServer::connect(&shared, device)) as Box<_>)
                    }),
                    roots: Box::new(|path: &Path, _existing: &[PathBuf]| Ok(path.to_path_buf())),
                };
                EngineCore::open(ports, EngineSettings::default())
            },
            Duration::from_millis(5),
        )
        .unwrap();
        (
            Shell::new(Ok(handle), 0, None, crate::settings::Stored::default()),
            events,
        )
    }

    // The reminder of the recovery sheet: "I still have it" notes the time in the settings file,
    // which the next question hands to the engine's rule.
    #[test]
    fn confirming_the_recovery_reminder_keeps_its_time_in_the_settings() {
        let (running, _events) = engine_shell();
        let handle = running.engine_slot().wait().unwrap();
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join("reminder");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(crate::settings::FILE_NAME);
        let shell = Shell::new(
            Ok(handle),
            0,
            Some(path.clone()),
            crate::settings::Stored::default(),
        );
        let before = crate::events::now_ms();
        let quiet = tauri::async_runtime::block_on(recovery_reminder_of(&shell)).unwrap();
        assert!(!quiet.due, "no account, nothing to remind of");
        tauri::async_runtime::block_on(confirm_reminder(&shell)).unwrap();
        let noted = lock(&shell.settings).recovery_reminded_ms.expect("noted");
        assert!(noted >= before);
        assert_eq!(
            crate::settings::Stored::load(&path).recovery_reminded_ms,
            Some(noted),
            "kept across restarts"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // "Sync now" lets held large files go (ADR 0001, amendment 2026-11-29): the release reaches
    // the engine in a call of its own, also when the click came while a nudge still waited.
    #[test]
    fn sync_now_hands_the_release_to_the_engine_also_behind_a_waiting_nudge() {
        let (running, _events) = engine_shell();
        let handle = running.engine_slot().wait().unwrap();
        let shell = Shell::starting(0, None, crate::settings::Stored::default());
        shell.nudge().unwrap();
        assert!(shell.nudge_pending());
        shell.sync_now().unwrap();
        assert!(shell.release_pending(), "waits with the nudge");
        shell.engine_slot().set(Ok(handle));
        let started = std::time::Instant::now();
        while (shell.nudge_pending() || shell.release_pending())
            && started.elapsed() < Duration::from_secs(5)
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!shell.release_pending(), "the engine took the release");
        assert!(!shell.nudge_pending());
        // Once more with the engine there.
        shell.sync_now().unwrap();
        let started = std::time::Instant::now();
        while shell.release_pending() && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!shell.release_pending());
    }

    // A blank window waited minutes for its first snapshot while the engine uploaded
    // (2026-11-28): with a snapshot already sent, opening the window never waits on the engine.
    #[test]
    fn an_open_window_gets_the_sent_snapshot_while_the_engine_is_busy() {
        let (shell, _events) = engine_shell();
        let sent = tauri::async_runtime::block_on(fresh_snapshot(&shell)).unwrap();
        *lock(&shell.snapshot) = Some(sent.clone());
        std::thread::scope(|scope| {
            scope.spawn(|| {
                tauri::async_runtime::block_on(shell.engine(|_| {
                    std::thread::sleep(Duration::from_secs(2));
                    Ok(())
                }))
            });
            std::thread::sleep(Duration::from_millis(100));
            let started = std::time::Instant::now();
            let shown = tauri::async_runtime::block_on(window_snapshot(&shell)).unwrap();
            assert!(started.elapsed() < Duration::from_millis(500));
            assert_eq!(shown, sent);
        });
    }

    // The settings show where new folders go while the engine works through a long round: the
    // kept place is checked against the folders of the snapshot the engine already sent, so the
    // row never waits minutes for the engine, as the window's first snapshot never does.
    #[test]
    fn the_place_for_new_folders_does_not_wait_on_a_busy_engine() {
        let (shell, _events) = engine_shell();
        let sent = tauri::async_runtime::block_on(fresh_snapshot(&shell)).unwrap();
        *lock(&shell.snapshot) = Some(sent);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join("folder-location-busy");
        let _ = std::fs::remove_dir_all(&dir);
        let chosen = dir.join("Sync");
        std::fs::create_dir_all(&chosen).unwrap();
        lock(&shell.settings).folder_location = Some(chosen.clone());
        std::thread::scope(|scope| {
            scope.spawn(|| {
                tauri::async_runtime::block_on(shell.engine(|_| {
                    std::thread::sleep(Duration::from_secs(2));
                    Ok(())
                }))
            });
            std::thread::sleep(Duration::from_millis(100));
            let started = std::time::Instant::now();
            let location = tauri::async_runtime::block_on(folder_location(&shell)).unwrap();
            assert!(
                started.elapsed() < Duration::from_millis(500),
                "{:?}",
                started.elapsed()
            );
            assert_eq!(
                location,
                crate::folder_location::FolderLocation::Chosen(chosen.clone())
            );
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_command_layer_carries_a_setup_through_the_engine_thread() {
        let (shell, _events) = engine_shell();
        let link = format!(
            "http://localhost:8080/join#{}",
            hangar_drive_protocol::ids::base64url(&[9; 16])
        );
        let probe = link.clone();
        let check =
            tauri::async_runtime::block_on(shell.engine(move |core| Ok(core.check_invite(&probe))))
                .unwrap();
        assert_eq!(
            serde_json::to_value(check).unwrap(),
            json!({ "ok": true, "value": { "host": "localhost:8080", "pinned": false, "punycode": false } })
        );
        let begun = tauri::async_runtime::block_on(
            shell.engine(move |core| core.begin_account(&link, "Laptop")),
        )
        .unwrap();
        let ApiResult::Ok(view) = begun else {
            panic!("begin");
        };
        remember_code(&shell, &view, false);
        assert!(lock(&shell.shown).is_some());
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["groups"].as_array().unwrap().len(), 8);
        assert_eq!(json["sheet"]["genesisAnchor"].as_str().unwrap().len(), 64);
        assert_eq!(json["sheet"]["pin"], serde_json::Value::Null);
        assert!(json["sheet"]["link"]
            .as_str()
            .unwrap()
            .starts_with("hangar-drive://recover#"));
        let group = view.groups[view.check_group as usize - 1].clone();
        assert!(tauri::async_runtime::block_on(
            shell.engine(move |core| core.confirm_recovery_group(&group))
        )
        .unwrap());
        // A warning the window names by its ID leads to its folder; an unknown one is refused.
        let error = tauri::async_runtime::block_on(shell.engine(|core| {
            folder_of_warning(&core.snapshot(), "massDelete-x")
                .ok_or(SyncError::Invalid("unknown warning"))
        }))
        .unwrap_err();
        assert_eq!(error.kind, hangar_drive_sync::error::ErrorKind::Invalid);
        // The incoming question takes only its own warnings: a made-up ID and one of the local
        // question are refused, before anything is asked.
        for id in ["incomingDelete-x", "massDelete-x"] {
            let asked = std::sync::Mutex::new(Vec::new());
            let error = tauri::async_runtime::block_on(resolve_incoming(
                &shell,
                &Fixed(true, &asked),
                id.to_owned(),
                MassDeleteDecision::Delete,
            ))
            .unwrap_err();
            assert_eq!(error.kind, hangar_drive_sync::error::ErrorKind::Invalid);
            assert!(lock(&asked).is_empty(), "{id}");
        }
        // So does the question after suspicious changes, with either answer.
        for decision in [SuspiciousDecision::Continue, SuspiciousDecision::Revert] {
            let asked = std::sync::Mutex::new(Vec::new());
            let error = tauri::async_runtime::block_on(decide_suspicious(
                &shell,
                &Fixed(true, &asked),
                "massDelete-x".to_owned(),
                decision,
            ))
            .unwrap_err();
            assert_eq!(error.kind, hangar_drive_sync::error::ErrorKind::Invalid);
            assert!(lock(&asked).is_empty(), "{decision:?}");
        }
        let snapshot = tauri::async_runtime::block_on(fresh_snapshot(&shell)).unwrap();
        assert_eq!(
            serde_json::to_value(&snapshot).unwrap()["setup"],
            json!("folder")
        );
        // An engine error reaches the window as a code, not as a panic.
        let error =
            tauri::async_runtime::block_on(shell.engine(|core| core.stop_folder("not hex")))
                .unwrap_err();
        assert_eq!(error.code, "unexpected");
    }

    // N2: "these are not my devices" disconnects for real: the engine forgets the account, and
    // the shell the code it showed and the name it kept.
    #[test]
    fn disconnecting_this_device_forgets_the_account() {
        let (shell, _events) = engine_shell();
        let link = format!(
            "http://localhost:8080/join#{}",
            hangar_drive_protocol::ids::base64url(&[9; 16])
        );
        let ApiResult::Ok(view) = tauri::async_runtime::block_on(
            shell.engine(move |core| core.begin_account(&link, "Laptop")),
        )
        .unwrap() else {
            panic!("begin");
        };
        let group = view.groups[view.check_group as usize - 1].clone();
        assert!(tauri::async_runtime::block_on(
            shell.engine(move |core| core.confirm_recovery_group(&group))
        )
        .unwrap());
        remember_code(&shell, &view, false);
        *lock(&shell.device_name) = Some("Laptop".into());
        let snapshot = tauri::async_runtime::block_on(fresh_snapshot(&shell)).unwrap();
        assert_eq!(
            serde_json::to_value(&snapshot).unwrap()["setup"],
            json!("folder")
        );

        let asked = std::sync::Mutex::new(Vec::new());
        assert_eq!(
            tauri::async_runtime::block_on(disconnect(&shell, &Fixed(true, &asked))).unwrap(),
            Confirmation::Confirmed
        );

        let snapshot = tauri::async_runtime::block_on(fresh_snapshot(&shell)).unwrap();
        assert_eq!(
            serde_json::to_value(&snapshot).unwrap()["setup"],
            json!("needed")
        );
        assert!(snapshot.warnings.is_empty(), "{:?}", snapshot.warnings);
        assert!(lock(&shell.shown).is_none());
        assert!(lock(&shell.device_name).is_none());
        // Nothing of the account answers any more.
        let devices = tauri::async_runtime::block_on(shell.engine(|core| core.list_devices()));
        assert!(devices.is_err());
    }

    // Security review L5: a path inside a folder is canonicalized and must stay inside.
    #[test]
    fn a_revealed_path_stays_in_its_folder() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join("reveal");
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("Docs");
        std::fs::create_dir_all(root.join("a b")).unwrap();
        std::fs::create_dir_all(base.join("outside")).unwrap();
        std::fs::write(root.join("a b").join("plan, final.txt"), b"x").unwrap();
        let target = checked_inside(&root, "a b/plan, final.txt").unwrap();
        assert!(target.ends_with(Path::new("a b").join("plan, final.txt")));
        assert!(checked_inside(&root, "../outside").is_err());
        assert!(checked_inside(&root, "missing.txt").is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    // The side by side view names a conflict, never a path: a group the engine does not list is
    // refused before anything is read, through the shell as through the engine
    // (crates/hangar-drive-sync/tests/conflict_compare.rs has the listed ones).
    #[test]
    fn a_comparison_reads_only_a_listed_conflict() {
        let disk = std::sync::Arc::new(hangar_drive_sync::memory::MemFs::new(true));
        let (shell, _events) = set_up_shell_on(Some(std::sync::Arc::clone(&disk)));
        assert!(disk.user_write(&["plan.txt".to_owned()], b"secret"));
        let folder = tauri::async_runtime::block_on(shell.engine(|core| {
            let folder = core.add_folder("mem:/Docs", "Docs")?;
            core.tick();
            Ok(folder)
        }))
        .unwrap();
        for (group, version) in [
            (format!("{folder}:{}", "ab".repeat(16)), "cd".repeat(16)),
            ("plan.txt".to_owned(), "plan.txt".to_owned()),
            (
                format!("{}:{}", "ef".repeat(16), "ab".repeat(16)),
                "cd".repeat(16),
            ),
        ] {
            let error = tauri::async_runtime::block_on(compare_conflict_with(
                &shell,
                group.clone(),
                version,
            ))
            .unwrap_err();
            assert_eq!(
                error.kind,
                hangar_drive_sync::error::ErrorKind::Invalid,
                "{group}"
            );
        }
    }

    /// A shell whose device has an account, its recovery code confirmed.
    fn set_up_shell() -> (
        Shell,
        std::sync::mpsc::Receiver<hangar_drive_sync::api::BackendEvent>,
    ) {
        set_up_shell_on(None)
    }

    fn set_up_shell_on(
        disk: Option<std::sync::Arc<hangar_drive_sync::memory::MemFs>>,
    ) -> (
        Shell,
        std::sync::mpsc::Receiver<hangar_drive_sync::api::BackendEvent>,
    ) {
        let (shell, events) = engine_shell_on(disk);
        let link = format!(
            "http://localhost:8080/join#{}",
            hangar_drive_protocol::ids::base64url(&[9; 16])
        );
        let ApiResult::Ok(view) = tauri::async_runtime::block_on(
            shell.engine(move |core| core.begin_account(&link, "Laptop")),
        )
        .unwrap() else {
            panic!("begin");
        };
        let group = view.groups[view.check_group as usize - 1].clone();
        assert!(tauri::async_runtime::block_on(
            shell.engine(move |core| core.confirm_recovery_group(&group))
        )
        .unwrap());
        (shell, events)
    }

    // The dialog of generated directories gets its counts from a walk on a blocking thread, not
    // on the engine thread; a second count while one runs waits for it.
    #[test]
    fn generated_directories_are_counted_off_the_engine_thread() {
        let disk = std::sync::Arc::new(hangar_drive_sync::memory::MemFs::new(true));
        let (shell, _events) = set_up_shell_on(Some(std::sync::Arc::clone(&disk)));
        let p = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert!(disk.user_mkdir(&p(&["web"])));
        assert!(disk.user_write(&p(&["web", "package.json"]), b"{}"));
        assert!(disk.user_mkdir(&p(&["web", "node_modules"])));
        assert!(disk.user_mkdir(&p(&["web", "node_modules", "a"])));
        assert!(disk.user_write(&p(&["web", "node_modules", "a", "index.js"]), b"1"));
        assert!(disk.user_write(&p(&["web", "node_modules", "a", "package.json"]), b"{}"));
        let folder = tauri::async_runtime::block_on(shell.engine(|core| {
            let folder = core.add_folder("mem:/Docs", "Docs")?;
            core.tick();
            core.tick();
            Ok(folder)
        }))
        .unwrap();

        // A walk runs already: two more counts wait for it instead of being refused, and both
        // get their numbers once it is done.
        let running = shell.counting.try_lock().expect("no count runs yet");
        let (first, second) = std::thread::scope(|scope| {
            let count = || {
                let folder = folder.clone();
                let shell = &shell;
                scope.spawn(move || {
                    tauri::async_runtime::block_on(count_generated_with(shell, folder))
                })
            };
            let (first, second) = (count(), count());
            std::thread::sleep(Duration::from_millis(200));
            assert!(!first.is_finished() && !second.is_finished(), "they wait");
            drop(running);
            (first.join().unwrap(), second.join().unwrap())
        });
        for counts in [first.unwrap(), second.unwrap()] {
            assert_eq!(counts.len(), 1);
            let shown = serde_json::to_value(&counts[0]).unwrap();
            assert_eq!(shown["files"], json!(2));
            assert!(shown["id"].is_string());
        }
        assert!(shell.counting.try_lock().is_ok(), "free again");
    }

    fn setup_state(shell: &Shell) -> serde_json::Value {
        let snapshot = tauri::async_runtime::block_on(fresh_snapshot(shell)).unwrap();
        serde_json::to_value(&snapshot).unwrap()["setup"].clone()
    }

    // Removing old Git data asks natively only when there is some (ADR 0001, amendment
    // "removing old Git data"); a folder the engine does not know is an error, not a question.
    #[test]
    fn removing_old_git_data_asks_nothing_when_there_is_none() {
        let (shell, _events) = set_up_shell();
        let folder = tauri::async_runtime::block_on(shell.engine(|core| {
            let folder = core.add_folder("mem:/Docs", "Docs")?;
            core.tick();
            Ok(folder)
        }))
        .unwrap();
        let asked = std::sync::Mutex::new(Vec::new());
        assert!(tauri::async_runtime::block_on(remove_old_git_with(
            &shell,
            &Fixed(false, &asked),
            folder
        ))
        .unwrap());
        assert!(lock(&asked).is_empty(), "nothing to ask about");
        assert!(tauri::async_runtime::block_on(remove_old_git_with(
            &shell,
            &Fixed(true, &asked),
            "00".repeat(16)
        ))
        .is_err());
        assert!(lock(&asked).is_empty());
    }

    // Security review M-A: "Synchronisieren" on the notes card and "Synchronisierung beenden" ask
    // natively; after a "no" the step does not run, so nothing changes. The grant's question names
    // the folder path, the account folder "Hangar Note" and the server; a grant without a card
    // asks nothing and does not run either.
    #[test]
    fn the_notes_steps_run_only_after_a_native_yes() {
        let (shell, _events) = set_up_shell();
        let host = tauri::async_runtime::block_on(fresh_snapshot(&shell))
            .unwrap()
            .account
            .map(|account| account.host)
            .unwrap();
        let path = r"C:\Users\marker\AppData\Local\com.feoren.hangar\notes";
        let grant = || NotesStep::Grant {
            path: Some(path.to_owned()),
        };
        let asked = std::sync::Mutex::new(Vec::new());
        let ran = std::sync::Mutex::new(Vec::new());
        let step = |asker: &Fixed<'_>, step: NotesStep| {
            tauri::async_runtime::block_on(notes_step(asker, &shell, step, |yes| {
                lock(&ran).push(yes);
                async {
                    Ok(NotesViewOut {
                        available: true,
                        consent: "requested",
                        folder: "ok",
                        card: None,
                        refusal: None,
                        notes_folder_id: None,
                        problem: None,
                    })
                }
            }))
            .unwrap()
        };

        let no = Fixed(false, &asked);
        step(&no, grant());
        step(&no, NotesStep::End);
        assert_eq!(*lock(&ran), [false, false], "a no runs no step");
        {
            let asked = lock(&asked);
            assert_eq!(
                *asked,
                [
                    crate::confirm::notes_grant(shell.language(), path, &host),
                    crate::confirm::notes_end(shell.language()),
                ]
            );
            assert!(asked[0].message.contains(path), "{}", asked[0].message);
            assert!(
                asked[0].message.contains("Hangar Note"),
                "{}",
                asked[0].message
            );
            assert!(asked[0].message.contains(&host), "{}", asked[0].message);
            assert!(asked[0].hold_yes);
        }

        let yes = Fixed(true, &asked);
        step(&yes, grant());
        step(&yes, NotesStep::End);
        assert_eq!(*lock(&ran), [false, false, true, true]);

        // No card, nothing agreed to: no question and no grant, even with a "yes" at hand.
        lock(&asked).clear();
        step(&yes, NotesStep::Grant { path: None });
        assert!(lock(&asked).is_empty());
        assert_eq!(lock(&ran).last(), Some(&false));
    }

    // Security review M4: resetting and disconnecting ask natively; "no" changes nothing and is
    // not an error, and the question carries the warning for the last device.
    #[test]
    fn reset_and_disconnect_run_only_after_a_yes() {
        let (shell, _events) = set_up_shell();
        let asked = std::sync::Mutex::new(Vec::new());
        let no = Fixed(false, &asked);
        assert_eq!(
            tauri::async_runtime::block_on(reset(&shell, &no)).unwrap(),
            ResetOutcome::Declined
        );
        assert_eq!(
            tauri::async_runtime::block_on(disconnect(&shell, &no)).unwrap(),
            Confirmation::Declined
        );
        assert_eq!(setup_state(&shell), json!("folder"));
        {
            let asked = lock(&asked);
            assert_eq!(asked.len(), 2);
            assert_eq!(asked[0], crate::confirm::reset(shell.language()));
            // The only device of the account: the question warns about it.
            assert_eq!(asked[1], crate::confirm::disconnect(shell.language(), true));
        }
        let yes = Fixed(true, &asked);
        assert_eq!(
            tauri::async_runtime::block_on(reset(&shell, &yes)).unwrap(),
            ResetOutcome::Confirmed
        );
        assert_eq!(setup_state(&shell), json!("needed"));
    }

    // Follow-up review LOW 7: during a pending recovery the plain reset asks nothing and tells
    // the window; the engine's own refusal (a recovery that became pending in between) is the
    // same outcome, and every other error stays an error.
    #[test]
    fn a_reset_during_a_pending_recovery_is_an_outcome() {
        let pending = |warnings: Vec<Warning>| {
            let (shell, _events) = engine_shell();
            let mut snapshot = tauri::async_runtime::block_on(fresh_snapshot(&shell)).unwrap();
            snapshot.warnings = warnings;
            recovery_pending(&snapshot)
        };
        assert!(pending(vec![Warning::RecoveryPending {
            id: "recoveryPending".into()
        }]));
        assert!(!pending(vec![Warning::NoRecoveryCode {
            id: "noRecoveryCode".into()
        }]));
        assert!(!pending(vec![]));
        assert_eq!(reset_outcome(Ok(())).unwrap(), ResetOutcome::Confirmed);
        assert_eq!(
            reset_outcome(Err(SyncError::RecoveryPending)).unwrap(),
            ResetOutcome::RecoveryPending
        );
        assert_eq!(
            reset_outcome(Err(SyncError::Invalid("device")))
                .unwrap_err()
                .kind,
            hangar_drive_sync::error::ErrorKind::Invalid
        );
        assert_eq!(
            serde_json::to_value(ResetOutcome::RecoveryPending).unwrap(),
            json!("recoveryPending")
        );
    }

    // Security review S1 of the re-anchor: a re-anchor that stopped for files that look
    // encrypted reaches the window as "held", never as "confirmed" ("running again").
    #[test]
    fn a_reanchor_that_stopped_answers_held() {
        assert_eq!(
            ReanchorAnswer::from(ReanchorOutcome::StoppedSuspicious),
            ReanchorAnswer::Held
        );
        assert_eq!(
            ReanchorAnswer::from(ReanchorOutcome::Reanchored),
            ReanchorAnswer::Confirmed
        );
        for (answer, wire) in [
            (ReanchorAnswer::Confirmed, "confirmed"),
            (ReanchorAnswer::Declined, "declined"),
            (ReanchorAnswer::Held, "held"),
        ] {
            assert_eq!(serde_json::to_value(answer).unwrap(), json!(wire));
        }
        // The command passes the engine's outcome on instead of answering "confirmed" itself.
        let source = include_str!("commands.rs");
        let at = source.find("async fn continue_older(").unwrap();
        let body = &source[at..at + source[at..].find("\n}\n").unwrap()];
        assert!(body.contains("Ok(outcome.into())"), "{body}");
        assert!(!body.contains("Confirmed"), "{body}");
    }

    // Follow-up review LOW 7: the forced reset runs only after its own native question, which
    // says the account may be lost; "no" changes nothing.
    #[test]
    fn the_forced_reset_runs_only_after_its_own_yes() {
        let (shell, _events) = set_up_shell();
        let asked = std::sync::Mutex::new(Vec::new());
        assert_eq!(
            tauri::async_runtime::block_on(reset_discarding(&shell, &Fixed(false, &asked)))
                .unwrap(),
            Confirmation::Declined
        );
        assert_eq!(setup_state(&shell), json!("folder"));
        assert_eq!(
            lock(&asked).as_slice(),
            &[crate::confirm::reset_discarding_recovery(shell.language())]
        );
        assert_eq!(
            tauri::async_runtime::block_on(reset_discarding(&shell, &Fixed(true, &asked))).unwrap(),
            Confirmation::Confirmed
        );
        assert_eq!(setup_state(&shell), json!("needed"));
    }

    // Security review M4: a renewed code replaces the old one only after a native yes, asked
    // once the typed group matched; a wrong group asks nothing.
    #[test]
    fn a_renewed_code_takes_over_only_after_a_yes() {
        let (shell, _events) = set_up_shell();
        let view = tauri::async_runtime::block_on(shell.engine(|core| core.renew_recovery_code()))
            .unwrap();
        remember_code(&shell, &view, true);
        let group = view.groups[view.check_group as usize - 1].clone();
        let asked = std::sync::Mutex::new(Vec::new());
        let no = Fixed(false, &asked);
        let check = |asker: &Fixed<'_>, typed: &str| {
            tauri::async_runtime::block_on(check_recovery_group(&shell, asker, typed.to_owned()))
                .unwrap()
        };
        assert_eq!(check(&no, "ZZZZ"), RecoveryCheck::Wrong);
        assert!(lock(&asked).is_empty());
        assert_eq!(
            check(&no, &group.to_ascii_lowercase()),
            RecoveryCheck::Declined
        );
        assert_eq!(lock(&asked).len(), 1);
        // The renewal still waits: the same group confirms it after a yes.
        assert!(lock(&shell.shown).is_some());
        let yes = Fixed(true, &asked);
        assert_eq!(check(&yes, &group), RecoveryCheck::Confirmed);
        assert!(lock(&shell.shown).is_none());
        assert_eq!(
            serde_json::to_value(RecoveryCheck::Declined).unwrap(),
            json!("declined")
        );
    }

    // Security review H1: a device that belongs to an account does not pair, so a window call
    // cannot move it into a stranger's account. The shell refuses before the engine.
    // Security review H2: the account is forgotten on a server's "removed" only after it said
    // so and the person confirmed; without a report nothing is asked and nothing forgotten.
    #[test]
    fn a_removal_nobody_reported_forgets_nothing() {
        let (shell, _events) = set_up_shell();
        let asked = std::sync::Mutex::new(Vec::new());
        let error = tauri::async_runtime::block_on(forget_removed(&shell, &Fixed(true, &asked)))
            .unwrap_err();
        assert_eq!(error.kind, hangar_drive_sync::error::ErrorKind::Invalid);
        assert!(lock(&asked).is_empty());
        assert_eq!(setup_state(&shell), json!("folder"));
    }

    // Follow-up check N-1: a folder reset asks every time, with the folder and the number of
    // files that disappear; "no" resets nothing and is no error.
    #[test]
    fn a_folder_reset_runs_only_after_a_yes() {
        let disk = std::sync::Arc::new(hangar_drive_sync::memory::MemFs::new(true));
        let (shell, _events) = set_up_shell_on(Some(std::sync::Arc::clone(&disk)));
        // Before the folder is added, so its first scan sees the file whenever it runs.
        disk.user_write(&["first.txt".to_owned()], b"1");
        let folder = tauri::async_runtime::block_on(
            shell.engine(|core| core.add_folder("mem:/Docs", "Docs")),
        )
        .unwrap();
        let probe = folder.clone();
        let entry = tauri::async_runtime::block_on(shell.engine(move |core| {
            core.tick();
            core.get_timeline(&probe, 10)
        }))
        .unwrap()
        .entries
        .last()
        .map(|e| e.id.clone())
        .expect("a first entry");
        // Two files the folder's first entry does not hold; the clock of the test
        // engine stands still, so the same place again asks for the full scan.
        disk.user_write(&["new.txt".to_owned()], b"n");
        disk.user_write(&["more.txt".to_owned()], b"m");
        let probe = folder.clone();
        tauri::async_runtime::block_on(shell.engine(move |core| {
            assert!(core.relocate_folder(&probe, "mem:/Docs")?);
            core.tick();
            Ok(())
        }))
        .unwrap();
        let asked = std::sync::Mutex::new(Vec::new());
        let outcome = tauri::async_runtime::block_on(reset_to_entry(
            &shell,
            &Fixed(false, &asked),
            folder.clone(),
            entry.clone(),
        ))
        .unwrap();
        assert_eq!(outcome, None);
        {
            let asked = lock(&asked);
            assert_eq!(asked.len(), 1);
            assert_eq!(
                asked[0],
                crate::confirm::reset_folder(shell.language(), "Docs", 2)
            );
        }
        assert!(
            disk.read_all(&["new.txt".to_owned()]).is_some(),
            "nothing was reset"
        );
        let outcome = tauri::async_runtime::block_on(reset_to_entry(
            &shell,
            &Fixed(true, &asked),
            folder,
            entry,
        ))
        .unwrap();
        assert!(
            matches!(outcome, Some(RestoreOutcome::Done { .. })),
            "{outcome:?}"
        );
        assert_eq!(lock(&asked).len(), 2);
    }

    // Security review before 0.2.2: "get the state from the server" after changes that look
    // encrypted asks natively too, with the folder and the number of files; "no" leaves the
    // files and the stop as they are.
    #[test]
    fn getting_the_server_state_back_runs_only_after_a_yes() {
        // Bytes that look random: harmless "encrypted" content.
        fn noise(seed: u64, len: usize) -> Vec<u8> {
            let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ seed.wrapping_mul(0x2545_F491_4F6C_DD1D);
            (0..len)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    (x >> 24) as u8
                })
                .collect()
        }
        let doc = |i: u64| {
            let mut bytes = b"PK\x03\x04".to_vec();
            bytes.extend(format!("document {i} ").repeat(300).bytes());
            bytes
        };
        let name = |i: u64| vec![format!("d{i:02}.docx")];
        let disk = std::sync::Arc::new(hangar_drive_sync::memory::MemFs::new(true));
        let (shell, _events) = set_up_shell_on(Some(std::sync::Arc::clone(&disk)));
        for i in 0..30 {
            disk.user_write(&name(i), &doc(i));
        }
        let folder = tauri::async_runtime::block_on(
            shell.engine(|core| core.add_folder("mem:/Docs", "Docs")),
        )
        .unwrap();
        tauri::async_runtime::block_on(shell.engine(|core| {
            core.tick();
            Ok(())
        }))
        .unwrap();
        for i in 0..25 {
            disk.user_write(&name(i), &noise(i, 8192));
        }
        // The clock of the test engine stands still: the same place again asks for the full
        // scan that finds the changes.
        let probe = folder.clone();
        let warning = tauri::async_runtime::block_on(shell.engine(move |core| {
            assert!(core.relocate_folder(&probe, "mem:/Docs")?);
            core.tick();
            Ok(core.snapshot().warnings.into_iter().find_map(|w| match w {
                Warning::SuspiciousChanges { id, count, .. } => Some((id, count)),
                _ => None,
            }))
        }))
        .unwrap();
        let (warning, count) = warning.expect("the question after suspicious changes");
        assert_eq!(count, 25);

        let asked = std::sync::Mutex::new(Vec::new());
        let outcome = tauri::async_runtime::block_on(decide_suspicious(
            &shell,
            &Fixed(false, &asked),
            warning.clone(),
            SuspiciousDecision::Revert,
        ))
        .unwrap();
        assert_eq!(outcome, MassDeleteOutcome::Declined);
        assert_eq!(
            *lock(&asked),
            vec![crate::confirm::suspicious_revert(
                shell.language(),
                "Docs",
                25
            )]
        );
        let probe = warning.clone();
        let still_asked = tauri::async_runtime::block_on(shell.engine(move |core| {
            core.tick();
            Ok(core
                .snapshot()
                .warnings
                .iter()
                .any(|w| matches!(w, Warning::SuspiciousChanges { id, .. } if *id == probe)))
        }))
        .unwrap();
        assert!(still_asked, "the folder stays stopped");
        assert!(
            disk.read_all(&name(0)) == Some(noise(0, 8192)),
            "nothing was taken back"
        );

        let outcome = tauri::async_runtime::block_on(decide_suspicious(
            &shell,
            &Fixed(true, &asked),
            warning,
            SuspiciousDecision::Revert,
        ))
        .unwrap();
        assert_eq!(outcome, MassDeleteOutcome::Resolved { count: 25 });
        assert_eq!(lock(&asked).len(), 2);
        // The folder's next round writes the server's versions back.
        tauri::async_runtime::block_on(shell.engine(|core| {
            core.tick();
            Ok(())
        }))
        .unwrap();
        assert!(
            disk.read_all(&name(0)) == Some(doc(0)),
            "the server's state is back"
        );
    }

    // "All versions of this file": the window's `path` reaches the engine. The command once
    // dropped it, and the filtered view listed every entry of the folder.
    #[test]
    fn the_timeline_of_one_file_lists_only_its_entries() {
        let disk = std::sync::Arc::new(hangar_drive_sync::memory::MemFs::new(true));
        let (shell, _events) = set_up_shell_on(Some(std::sync::Arc::clone(&disk)));
        disk.user_write(&["plan.txt".to_owned()], b"1");
        let folder = tauri::async_runtime::block_on(
            shell.engine(|core| core.add_folder("mem:/Docs", "Docs")),
        )
        .unwrap();
        tauri::async_runtime::block_on(shell.engine(|core| {
            core.tick();
            Ok(())
        }))
        .unwrap();
        // The clock of the test engine stands still: the same place again asks for the full
        // scan that finds the new file.
        disk.user_write(&["other.txt".to_owned()], b"o");
        let probe = folder.clone();
        tauri::async_runtime::block_on(shell.engine(move |core| {
            assert!(core.relocate_folder(&probe, "mem:/Docs")?);
            core.tick();
            Ok(())
        }))
        .unwrap();

        let all = tauri::async_runtime::block_on(timeline_of(&shell, folder.clone(), None))
            .unwrap()
            .entries;
        let plan = tauri::async_runtime::block_on(timeline_of(
            &shell,
            folder,
            Some("plan.txt".to_owned()),
        ))
        .unwrap()
        .entries;
        assert!(all.len() >= 2, "{all:?}");
        assert_eq!(plan.len(), 1, "{plan:?}");
        assert_ne!(
            plan[0].id, all[0].id,
            "the newest entry only added other.txt"
        );
    }

    // Follow-up check N-2: without a regular device to remove nothing is asked, and a device ID
    // the engine did not offer is never passed on.
    #[test]
    fn the_recovery_cleanup_passes_on_only_offered_devices() {
        let (shell, _events) = set_up_shell();
        let asked = std::sync::Mutex::new(Vec::new());
        let error = tauri::async_runtime::block_on(cleanup_after_recovery(
            &shell,
            &Fixed(true, &asked),
            vec!["00112233445566778899aabbccddeeff".to_owned()],
        ))
        .unwrap_err();
        // No recovery runs on this device; the engine refuses, and nothing was asked.
        assert_eq!(error.kind, hangar_drive_sync::error::ErrorKind::Invalid);
        assert!(lock(&asked).is_empty());
        assert_eq!(setup_state(&shell), json!("folder"));
    }

    // ADR 0001, "the engine on the recovery in one piece": the devices come without names
    // before the join, the native question names them by the day they were added, a "no" there
    // changes nothing, and the account comes into being only with the cleanup.
    #[test]
    fn a_recovery_joins_only_with_the_cleanup() {
        let (shell, _events) = engine_shell();
        let link = format!(
            "http://localhost:8080/join#{}",
            hangar_drive_protocol::ids::base64url(&[9; 16])
        );
        let ApiResult::Ok(view) = tauri::async_runtime::block_on(
            shell.engine(move |core| core.begin_account(&link, "Laptop")),
        )
        .unwrap() else {
            panic!("begin");
        };
        let group = view.groups[view.check_group as usize - 1].clone();
        assert!(tauri::async_runtime::block_on(
            shell.engine(move |core| core.confirm_recovery_group(&group))
        )
        .unwrap());
        let asked = std::sync::Mutex::new(Vec::new());
        assert_eq!(
            tauri::async_runtime::block_on(reset(&shell, &Fixed(true, &asked))).unwrap(),
            ResetOutcome::Confirmed
        );
        lock(&asked).clear();

        // The lost laptop's sheet, on a fresh installation (the same server).
        let sheet = view.sheet.link.clone();
        let code = view.groups.join("-");
        let recovered = tauri::async_runtime::block_on(
            shell.engine(move |core| core.recover_account(&sheet, &code, "Neu")),
        )
        .unwrap();
        assert_eq!(recovered, ApiResult::Ok(()));
        assert_eq!(setup_state(&shell), json!("needed"));
        let devices =
            tauri::async_runtime::block_on(shell.engine(|core| core.recovery_devices())).unwrap();
        assert_eq!(devices.len(), 1);
        assert!(devices[0].name.is_empty());
        let label = crate::confirm::recovery_device_label(
            shell.language(),
            "",
            devices[0].added,
            shell.tz_offset_minutes,
        );
        let lost = vec![devices[0].id.clone()];

        let declined = tauri::async_runtime::block_on(cleanup_after_recovery(
            &shell,
            &Fixed(false, &asked),
            lost.clone(),
        ))
        .unwrap();
        assert_eq!(declined, ApiResult::Ok(None));
        assert_eq!(setup_state(&shell), json!("needed"));
        assert_eq!(
            lock(&asked).as_slice(),
            &[crate::confirm::recovery_cleanup(
                shell.language(),
                std::slice::from_ref(&label)
            )]
        );

        let done = tauri::async_runtime::block_on(cleanup_after_recovery(
            &shell,
            &Fixed(true, &asked),
            lost,
        ))
        .unwrap();
        let ApiResult::Ok(Some(renewed)) = done else {
            panic!("the cleanup did not finish: {done:?}");
        };
        assert_ne!(renewed.groups, view.groups);
        assert_eq!(setup_state(&shell), json!("done"));
        assert!(lock(&shell.shown).is_some());
        let list =
            tauri::async_runtime::block_on(shell.engine(|core| core.list_devices())).unwrap();
        assert_eq!(list.devices.len(), 1);
        assert!(list.devices[0].is_this);
        // Once joined, an error is no end of the recovery: the window may try again.
        let again = tauri::async_runtime::block_on(cleanup_after_recovery(
            &shell,
            &Fixed(true, &asked),
            vec![],
        ))
        .unwrap_err();
        assert_eq!(again.kind, hangar_drive_sync::error::ErrorKind::Invalid);
    }

    #[test]
    fn a_recovery_cleanup_names_the_engine_refusal() {
        use hangar_drive_protocol::api::{ErrorBody, ErrorCode};
        use hangar_drive_sync::ports::NetError;
        let named = [
            (
                SyncError::RecoveryListChanged,
                RecoveryCleanupError::ListChanged,
            ),
            (SyncError::RecoveryCodeUsed, RecoveryCleanupError::Used),
            (
                SyncError::RecoveryCodeUnknown,
                RecoveryCleanupError::Unknown,
            ),
            (
                SyncError::Net(NetError::PinMismatch),
                RecoveryCleanupError::Insecure,
            ),
            (
                SyncError::Net(NetError::Unreachable),
                RecoveryCleanupError::Unreachable,
            ),
            (
                SyncError::Net(NetError::Server(ErrorBody::new(ErrorCode::RateLimited))),
                RecoveryCleanupError::Unreachable,
            ),
            (
                SyncError::Net(NetError::Tls("certificate".into())),
                RecoveryCleanupError::Insecure,
            ),
        ];
        for (error, reason) in named {
            assert_eq!(RecoveryCleanupError::of(&error), Some(reason), "{error}");
        }
        // A general error: the engine keeps the choice or the pending recovery.
        for error in [
            SyncError::Net(NetError::Server(ErrorBody::new(ErrorCode::LogEntryRefused))),
            SyncError::Invalid("device"),
            SyncError::Invalid("no recovery in progress"),
            // The engine's former texts of the two refusals: a text never names a reason.
            SyncError::Invalid("the recovery code was used before"),
            SyncError::Invalid("the code does not belong to this account"),
        ] {
            assert_eq!(RecoveryCleanupError::of(&error), None, "{error}");
        }
        for (reason, wire) in [
            (RecoveryCleanupError::ListChanged, "listChanged"),
            (RecoveryCleanupError::Used, "used"),
            (RecoveryCleanupError::Unknown, "unknown"),
            (RecoveryCleanupError::Unreachable, "unreachable"),
            (RecoveryCleanupError::Insecure, "insecure"),
        ] {
            assert_eq!(
                serde_json::to_value(ApiResult::<(), _>::Err(reason)).unwrap(),
                json!({ "ok": false, "error": wire })
            );
        }
    }

    #[test]
    fn a_set_up_device_does_not_pair() {
        let (shell, _events) = set_up_shell();
        let input = PairInput::Link {
            link: "hangar-drive://pair#AQID".to_owned(),
        };
        let error =
            tauri::async_runtime::block_on(pair(&shell, input, "Laptop".to_owned())).unwrap_err();
        assert_eq!(error.kind, hangar_drive_sync::error::ErrorKind::Invalid);
        assert_eq!(error.message, SyncError::AlreadySetUp.to_string());
        assert_eq!(setup_state(&shell), json!("folder"));
    }

    // Security review H1: a place that holds files is joined only after a native question that
    // names the place, the number of files and the server; "no" joins nothing and keeps the
    // place's token for another try.
    #[test]
    fn a_folder_with_files_is_joined_only_after_a_yes() {
        let (shell, _events) = set_up_shell();
        let place = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join("join")
            .join("Documents");
        let _ = std::fs::remove_dir_all(&place);
        std::fs::create_dir_all(&place).unwrap();
        std::fs::write(place.join("letter.txt"), b"x").unwrap();
        std::fs::write(place.join("notes.txt"), b"y").unwrap();
        let token = shell
            .places
            .issue(
                place.clone(),
                PickPurpose::Account {
                    folder_id: "00112233445566778899aabbccddeeff".into(),
                },
            )
            .unwrap();
        let asked = std::sync::Mutex::new(Vec::new());
        let outcome = tauri::async_runtime::block_on(join_account_folder(
            &shell,
            &Fixed(false, &asked),
            "00112233445566778899aabbccddeeff",
            &token,
        ))
        .unwrap();
        assert_eq!(outcome, JoinOutcome::Declined);
        let asked = lock(&asked);
        assert_eq!(asked.len(), 1);
        assert!(
            asked[0].message.contains(&path_text(&place)),
            "{}",
            asked[0].message
        );
        assert!(asked[0].message.contains('2'), "{}", asked[0].message);
        assert!(
            asked[0].message.contains("localhost:8080"),
            "{}",
            asked[0].message
        );
        assert!(shell.places.path(&token).is_ok(), "the token stays");
        assert!(place.join("letter.txt").exists());
        let _ = std::fs::remove_dir_all(place.parent().unwrap());
    }

    /// A fresh directory below tests/.tmp/new-folders.
    fn new_folders_dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join("new-folders")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn folders_of(shell: &Shell) -> Vec<hangar_drive_sync::api::Folder> {
        tauri::async_runtime::block_on(fresh_snapshot(shell))
            .unwrap()
            .folders
    }

    // Security review 2026-12-03: the first folder of a new account that holds files already,
    // the default place after "Reset this device", is added only after a native question that
    // names the place, the number of files and the server; "no" changes nothing and keeps the
    // token for another try.
    #[test]
    fn a_first_folder_with_files_is_added_only_after_a_yes() {
        let (shell, _events) = set_up_shell();
        let dir = new_folders_dir("first-with-files");
        let place = dir.join("Hangar Drive");
        std::fs::create_dir_all(place.join("Photos")).unwrap();
        std::fs::write(place.join("notes.txt"), b"marker").unwrap();
        std::fs::write(place.join("Photos").join("a.jpg"), b"marker").unwrap();
        let token = shell
            .places
            .issue_proposal(Proposal::Default(place.clone()))
            .unwrap();
        let asked = std::sync::Mutex::new(Vec::new());
        let outcome = tauri::async_runtime::block_on(set_up_first_folder(
            &shell,
            &Fixed(false, &asked),
            &token,
        ))
        .unwrap();
        assert_eq!(outcome, Confirmation::Declined);
        assert_eq!(
            lock(&asked).as_slice(),
            [crate::confirm::first_folder(
                shell.language(),
                &path_text(&place),
                2,
                "localhost:8080"
            )]
        );
        assert!(folders_of(&shell).is_empty(), "a no adds nothing");
        // The window stays in the setup's folder step.
        assert_eq!(setup_state(&shell), json!("folder"));
        assert!(shell.places.path(&token).is_ok(), "the token stays");
        assert!(place.join("notes.txt").exists());

        let outcome = tauri::async_runtime::block_on(set_up_first_folder(
            &shell,
            &Fixed(true, &asked),
            &token,
        ))
        .unwrap();
        assert_eq!(outcome, Confirmation::Confirmed);
        let added = folders_of(&shell);
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].path, path_text(&place));
        assert!(shell.places.path(&token).is_err(), "used up");
        assert_eq!(setup_state(&shell), json!("done"), "the setup is finished");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // A first folder with nothing in it asks nothing; a proposed new folder whose name another
    // account took meanwhile is not taken over, the next free number is (security review
    // 2026-12-03).
    #[test]
    fn a_proposed_first_folder_is_a_new_folder_and_asks_nothing() {
        let (shell, _events) = set_up_shell();
        let dir = new_folders_dir("first-new");
        let chosen = dir.join("Sync");
        std::fs::create_dir_all(&chosen).unwrap();
        let token = shell
            .places
            .issue_proposal(Proposal::New {
                base: chosen.clone(),
                name: "Hangar Drive".into(),
                path: chosen.join("Hangar Drive"),
            })
            .unwrap();
        // Another account is quicker and puts a folder with a file under the proposed name.
        let theirs = chosen.join("Hangar Drive");
        std::fs::create_dir(&theirs).unwrap();
        std::fs::write(theirs.join("planted.txt"), b"marker").unwrap();
        let asked = std::sync::Mutex::new(Vec::new());
        let outcome = tauri::async_runtime::block_on(set_up_first_folder(
            &shell,
            &Fixed(true, &asked),
            &token,
        ))
        .unwrap();
        assert_eq!(outcome, Confirmation::Confirmed);
        assert!(
            lock(&asked).is_empty(),
            "a new folder holds nothing to ask about"
        );
        let added = folders_of(&shell);
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].path, path_text(&chosen.join("Hangar Drive (2)")));
        assert!(theirs.join("planted.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // A proposed account folder is joined in a new folder; a link another account put under the
    // proposed name is never followed, and nothing is asked (security review 2026-12-03).
    #[test]
    fn an_account_folder_is_joined_in_a_new_folder_never_through_a_link() {
        use crate::folder_location::test_links::{link_to, unlink};
        let (shell, _events) = set_up_shell();
        let id = tauri::async_runtime::block_on(shell.engine(|core| {
            let id = core.add_folder("mem:/Docs", "Docs")?;
            core.stop_folder(&id)?;
            Ok(id)
        }))
        .unwrap();
        let dir = new_folders_dir("join-link");
        let base = dir.join("Hangar Drive");
        let theirs = dir.join("Theirs");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&theirs).unwrap();
        let token = shell
            .places
            .issue_proposal(Proposal::New {
                base: base.clone(),
                name: "Docs".into(),
                path: base.join("Docs"),
            })
            .unwrap();
        link_to(&theirs, &base.join("Docs"));
        let asked = std::sync::Mutex::new(Vec::new());
        let outcome = tauri::async_runtime::block_on(join_account_folder(
            &shell,
            &Fixed(true, &asked),
            &id,
            &token,
        ))
        .unwrap();
        assert_eq!(outcome, JoinOutcome::Joined);
        assert!(lock(&asked).is_empty());
        let joined = folders_of(&shell);
        assert_eq!(joined.len(), 1);
        assert_eq!(joined[0].path, path_text(&base.join("Docs (2)")));
        assert!(std::fs::read_dir(&theirs).unwrap().next().is_none());
        unlink(&base.join("Docs"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // A proposed folder that does not sync after all (the engine refused the join) is removed
    // again, so the next proposal finds its name free; and a proposal never goes through
    // `addFolder`, which takes folders from the dialog only.
    #[test]
    fn a_proposed_folder_that_does_not_sync_leaves_nothing_behind() {
        let (shell, _events) = set_up_shell();
        let dir = new_folders_dir("not-synced");
        let base = dir.join("Hangar Drive");
        let token = shell
            .places
            .issue_proposal(Proposal::New {
                base: base.clone(),
                name: "Docs".into(),
                path: base.join("Docs"),
            })
            .unwrap();
        let asked = std::sync::Mutex::new(Vec::new());
        let joined = tauri::async_runtime::block_on(join_account_folder(
            &shell,
            &Fixed(true, &asked),
            "not hex",
            &token,
        ));
        assert!(joined.is_err());
        assert!(!base.join("Docs").exists(), "the new folder is gone again");

        let default = dir.join("Default");
        let token = shell
            .places
            .issue_proposal(Proposal::Default(default.clone()))
            .unwrap();
        let error = tauri::async_runtime::block_on(add_picked_folder(&shell, &token)).unwrap_err();
        assert_eq!(error.kind, hangar_drive_sync::error::ErrorKind::Invalid);
        assert!(!default.exists());
        assert!(folders_of(&shell).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Security review 2026-12-03, L3: a first folder made just now goes again when the setup
    // fails after it (here the engine, on a device without an account), so no empty folder stays
    // and the next try gets the same name.
    #[test]
    fn a_first_folder_that_cannot_be_added_leaves_nothing_behind() {
        let (shell, _events) = engine_shell();
        let dir = new_folders_dir("first-fails");
        let chosen = dir.join("Sync");
        let token = shell
            .places
            .issue_proposal(Proposal::New {
                base: chosen.clone(),
                name: "Hangar Drive".into(),
                path: chosen.join("Hangar Drive"),
            })
            .unwrap();
        let asked = std::sync::Mutex::new(Vec::new());
        let result = tauri::async_runtime::block_on(set_up_first_folder(
            &shell,
            &Fixed(true, &asked),
            &token,
        ));
        assert!(result.is_err());
        assert!(lock(&asked).is_empty());
        assert!(
            !chosen.join("Hangar Drive").exists(),
            "no empty folder stays"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Security review 2026-12-03, L2: a folder from the dialog keeps what it was picked for. A
    // place picked in the setup or for an account folder is never added through `add_folder`,
    // and the setup and the join take no place picked for something else. Nothing is created
    // for a refused token, and the token stays for its own step.
    #[test]
    fn a_picked_folder_is_used_only_for_what_it_was_picked_for() {
        let (shell, _events) = set_up_shell();
        let dir = new_folders_dir("purpose");
        let account = "00112233445566778899aabbccddeeff";
        let for_account = |folder_id: &str| PickPurpose::Account {
            folder_id: folder_id.into(),
        };
        let invalid = |result: Answer<()>| {
            let error = result.unwrap_err();
            assert_eq!(error.kind, hangar_drive_sync::error::ErrorKind::Invalid);
        };

        let setup = dir.join("Setup");
        let setup_token = shell
            .places
            .issue(setup.clone(), PickPurpose::Setup)
            .unwrap();
        let account_token = shell
            .places
            .issue(dir.join("Account"), for_account(account))
            .unwrap();
        for token in [&setup_token, &account_token] {
            invalid(tauri::async_runtime::block_on(add_picked_folder(
                &shell, token,
            )));
        }
        let new = dir.join("New");
        let new_token = shell.places.issue(new.clone(), PickPurpose::New).unwrap();
        let asked = std::sync::Mutex::new(Vec::new());
        invalid(
            tauri::async_runtime::block_on(set_up_first_folder(
                &shell,
                &Fixed(true, &asked),
                &new_token,
            ))
            .map(drop),
        );
        for token in [&new_token, &setup_token] {
            invalid(
                tauri::async_runtime::block_on(join_account_folder(
                    &shell,
                    &Fixed(true, &asked),
                    account,
                    token,
                ))
                .map(drop),
            );
        }
        // A place picked for one account folder is no place for another.
        invalid(
            tauri::async_runtime::block_on(join_account_folder(
                &shell,
                &Fixed(true, &asked),
                "ffeeddccbbaa99887766554433221100",
                &account_token,
            ))
            .map(drop),
        );
        assert!(lock(&asked).is_empty());
        assert_eq!(entries_of(&dir), Vec::<String>::new(), "nothing created");
        assert!(folders_of(&shell).is_empty());

        // Each token still works for its own step.
        let outcome = tauri::async_runtime::block_on(set_up_first_folder(
            &shell,
            &Fixed(true, &asked),
            &setup_token,
        ))
        .unwrap();
        assert_eq!(outcome, Confirmation::Confirmed);
        tauri::async_runtime::block_on(add_picked_folder(&shell, &new_token)).unwrap();
        let mut added: Vec<String> = folders_of(&shell).into_iter().map(|f| f.path).collect();
        added.sort();
        assert_eq!(added, [path_text(&new), path_text(&setup)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn entries_of(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    /// A fresh directory below tests/.tmp/handover.
    fn handover_dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join("handover")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Project").join("src")).unwrap();
        dir
    }

    fn hand_over_now(
        shell: &Shell,
        yes: bool,
        asked: &std::sync::Mutex<Vec<crate::confirm::Confirm>>,
        path: PathBuf,
    ) -> Outcome {
        // The test folders lie below `tests/.tmp`, which the real guard refuses for its dot;
        // `a_hidden_or_main_folder_is_never_offered` covers the guard itself.
        tauri::async_runtime::block_on(hand_over_guarded(shell, &Fixed(yes, asked), path, |_| {
            false
        }))
    }

    // ADR 0004: a device without an account asks nothing and tells the window to set up first.
    #[test]
    fn a_proposed_folder_on_a_device_without_an_account_is_only_a_notice() {
        let dir = handover_dir("not-set-up");
        let (shell, _events) = engine_shell();
        let asked = std::sync::Mutex::new(Vec::new());
        assert_eq!(
            hand_over_now(&shell, true, &asked, dir.join("Project")),
            Outcome::Notice(Notice::NotSetUp)
        );
        assert!(lock(&asked).is_empty(), "nothing was asked");
        assert_eq!(setup_state(&shell), json!("needed"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ADR 0004: the question names the canonical path; "no" adds nothing, "yes" adds the folder,
    // and a folder that syncs already (or lies in one) is a notice, not a second question.
    #[test]
    fn a_proposed_folder_is_added_only_after_a_yes() {
        let dir = handover_dir("yes-no");
        let (shell, _events) = set_up_shell();
        let asked = std::sync::Mutex::new(Vec::new());
        let canonical =
            crate::handover::local_form(&std::fs::canonicalize(dir.join("Project")).unwrap())
                .unwrap();
        // Proposed with a trailing separator: asked about with the canonical form.
        let mut proposed = dir.join("Project").into_os_string();
        proposed.push(std::path::MAIN_SEPARATOR_STR);
        assert_eq!(
            hand_over_now(&shell, false, &asked, PathBuf::from(proposed)),
            Outcome::Declined
        );
        {
            let asked = lock(&asked);
            assert_eq!(asked.len(), 1);
            assert_eq!(
                asked[0],
                crate::confirm::hand_over_folder(
                    shell.language(),
                    &path_text(&canonical),
                    "localhost:8080"
                )
            );
        }
        let folders = |shell: &Shell| {
            tauri::async_runtime::block_on(fresh_snapshot(shell))
                .unwrap()
                .folders
        };
        assert!(folders(&shell).is_empty(), "a no adds nothing");
        // The account exists and the setup's folder step is open: the proposal is asked about
        // like on a set-up device, and as the first folder it ends the setup.
        assert_eq!(setup_state(&shell), json!("folder"));

        assert_eq!(
            hand_over_now(&shell, true, &asked, dir.join("Project")),
            Outcome::Added
        );
        let added = folders(&shell);
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].path, path_text(&canonical));
        assert_eq!(added[0].name, "Project");
        assert_eq!(setup_state(&shell), json!("done"));

        for again in [dir.join("Project"), dir.join("Project").join("src")] {
            assert_eq!(
                hand_over_now(&shell, true, &asked, again),
                Outcome::Notice(Notice::AlreadySynced {
                    folder: "Project".into()
                })
            );
        }
        assert_eq!(lock(&asked).len(), 2, "no question for a synced folder");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ADR 0004: a path where no folder exists (nothing at all, or a file) is a notice that says
    // so, not "no access", and nothing is asked.
    #[test]
    fn a_proposed_folder_that_cannot_be_synced_is_refused_without_a_question() {
        let dir = handover_dir("refused");
        std::fs::write(dir.join("notes.txt"), b"marker").unwrap();
        let (shell, _events) = set_up_shell();
        let asked = std::sync::Mutex::new(Vec::new());
        for missing in [
            dir.join("Missing"),
            dir.join("Missing").join("Deeper"),
            dir.join("notes.txt"),
        ] {
            assert_eq!(
                hand_over_now(&shell, true, &asked, missing.clone()),
                Outcome::Notice(Notice::Missing),
                "{missing:?}"
            );
        }
        assert!(lock(&asked).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Security review M1: a folder the guard refuses is a notice, not a question, and the real
    // guard refuses a folder below a dotted one (the test folder itself lies in `tests/.tmp`).
    #[test]
    fn a_hidden_or_main_folder_is_never_offered() {
        let dir = handover_dir("guarded");
        let (shell, _events) = set_up_shell();
        let asked = std::sync::Mutex::new(Vec::new());
        let outcome = tauri::async_runtime::block_on(hand_over_guarded(
            &shell,
            &Fixed(true, &asked),
            dir.join("Project"),
            |_| true,
        ));
        assert_eq!(outcome, Outcome::Notice(Notice::Guarded));
        assert_eq!(
            hand_over_folder_real(&shell, &asked, dir.join("Project")),
            Outcome::Notice(Notice::Guarded)
        );
        assert!(lock(&asked).is_empty(), "nothing was asked");
        let folders = tauri::async_runtime::block_on(fresh_snapshot(&shell))
            .unwrap()
            .folders;
        assert!(folders.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn hand_over_folder_real(
        shell: &Shell,
        asked: &std::sync::Mutex<Vec<crate::confirm::Confirm>>,
        path: PathBuf,
    ) -> Outcome {
        tauri::async_runtime::block_on(hand_over_folder(shell, &Fixed(true, asked), path))
    }

    // Security review H1, N8: proposals are new folders below ~/Hangar Drive, never an existing
    // place and never a direct child of the home folder; a leading dot is replaced.
    #[test]
    fn proposed_places_are_new_folders_below_the_app_folder() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join("proposals")
            .join("Hangar Drive");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("Documents")).unwrap();
        std::fs::create_dir_all(base.join("Documents (2)")).unwrap();
        let place = proposed_place(&base, "Documents", |p| p.exists()).unwrap();
        assert_eq!(place, base.join("Documents (3)"));
        assert_eq!(
            proposed_place(&base, ".ssh", |p| p.exists()).unwrap(),
            base.join("_ssh")
        );
        assert_eq!(
            proposed_place(&base, "..", |p| p.exists()).unwrap(),
            base.join("Hangar Drive")
        );
        assert_eq!(proposed_place(&base, "x", |_| true), None);
        // The app folder itself is the default place, not the home folder.
        let default = crate::platform::default_folder().unwrap();
        assert!(default.ends_with("Hangar Drive"));
        assert!(proposed_place(&default, "Documents", |_| false)
            .unwrap()
            .starts_with(&default));
        let source = include_str!("commands.rs");
        let at = source.find("async fn account_folders").unwrap();
        let body = &source[at..at + source[at..].find("\n}\n").unwrap()];
        assert!(body.contains("folder_location(shell)"), "{body}");
        assert!(!body.contains("home_dir()"), "{body}");
        let _ = std::fs::remove_dir_all(base.parent().unwrap());
    }

    // The place for new folders (ux-concept 11): a place from the folder dialog is kept in the
    // settings file, in its resolved form, and holds the first folder and the account folders;
    // while it is gone the default takes over without failing, and "Reset" brings the default
    // back.
    #[test]
    fn a_chosen_place_for_new_folders_is_kept_falls_back_and_resets() {
        let (running, _events) = engine_shell();
        let handle = running.engine_slot().wait().unwrap();
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join("folder-location");
        let _ = std::fs::remove_dir_all(&dir);
        let chosen = dir.join("Sync");
        std::fs::create_dir_all(&chosen).unwrap();
        let file = dir.join(crate::settings::FILE_NAME);
        let shell = Shell::new(
            Ok(handle),
            0,
            Some(file.clone()),
            crate::settings::Stored::default(),
        );
        fn run<T>(future: impl std::future::Future<Output = T>) -> T {
            tauri::async_runtime::block_on(future)
        }
        let standard = path_text(&crate::platform::default_folder().unwrap());
        let shown = |shell: &Shell| {
            let location = run(folder_location(shell)).unwrap();
            FolderLocationView::from(&location)
        };
        assert_eq!(
            shown(&shell),
            FolderLocationView::Standard {
                path: standard.clone()
            }
        );

        let answer = run(take_folder_location(&shell, chosen.clone())).unwrap();
        let expected = FolderLocationView::Chosen {
            path: path_text(&chosen),
        };
        assert_eq!(answer, LocationChoice::Chosen { location: expected });
        assert_eq!(
            crate::settings::Stored::load(&file).folder_location,
            Some(chosen.clone()),
            "kept across restarts"
        );
        // The chosen place holds folders: the first folder of a new account is a new folder in
        // it, never the place itself with everything already there (security review 0.3.0).
        std::fs::write(chosen.join("notes.txt"), b"marker").unwrap();
        std::fs::create_dir_all(chosen.join("Hangar Drive")).unwrap();
        let first = run(first_folder_place(&shell)).unwrap();
        let below = chosen.join("Hangar Drive (2)");
        assert_eq!(first.path, path_text(&below));
        assert_eq!(first.name, "Hangar Drive (2)");
        assert!(!below.exists());
        assert_eq!(shell.places.path(&first.token).unwrap(), below);

        // A place the checks refuse changes nothing.
        let refused = run(take_folder_location(&shell, dir.join("missing"))).unwrap();
        assert_eq!(
            refused,
            LocationChoice::Refused {
                reason: crate::folder_location::Refusal::NoAccess,
                folder: None
            }
        );
        assert_eq!(lock(&shell.settings).folder_location, Some(chosen.clone()));

        // The drive is gone: the default is proposed, the choice stays.
        std::fs::remove_dir_all(&chosen).unwrap();
        assert_eq!(
            shown(&shell),
            FolderLocationView::Unreachable {
                path: path_text(&chosen),
                fallback: standard.clone()
            }
        );
        assert_eq!(run(first_folder_place(&shell)).unwrap().path, standard);
        assert_eq!(lock(&shell.settings).folder_location, Some(chosen.clone()));

        // "Reset" brings the default back, also in the file.
        let reset = run(forget_folder_location(&shell)).unwrap();
        assert_eq!(
            reset,
            FolderLocationView::Standard {
                path: standard.clone()
            }
        );
        assert_eq!(crate::settings::Stored::load(&file).folder_location, None);
        assert_eq!(
            shown(&shell),
            FolderLocationView::Standard { path: standard }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // The settings file is checked at every use, not only at the choice (security review 0.3.0):
    // a place it names that the checks refuse now (a whole drive, a folder's `.hangar-drive`, a
    // place inside a folder that syncs since) is not used, and the row says so.
    #[test]
    fn a_kept_place_that_the_checks_refuse_now_falls_back_to_the_default() {
        let (shell, _events) = set_up_shell();
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join("folder-location-refused");
        let _ = std::fs::remove_dir_all(&dir);
        let synced = dir.join("Docs");
        let inside = synced.join("Projects");
        let reserved = dir.join("Old").join(".hangar-drive");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&reserved).unwrap();
        let drive = dir.ancestors().last().unwrap().to_path_buf();
        let standard = crate::platform::default_folder().unwrap();
        fn run<T>(future: impl std::future::Future<Output = T>) -> T {
            tauri::async_runtime::block_on(future)
        }
        let used = |place: &Path| {
            lock(&shell.settings).folder_location = Some(place.to_path_buf());
            let location = run(folder_location(&shell)).unwrap();
            let view = FolderLocationView::from(&location);
            if matches!(view, FolderLocationView::Refused { .. }) {
                assert_eq!(location.base(), standard, "{}", place.display());
            }
            view
        };
        for place in [&drive, &reserved] {
            assert_eq!(
                used(place),
                FolderLocationView::Refused {
                    path: path_text(place),
                    fallback: path_text(&standard)
                }
            );
        }

        // Fine while nothing syncs there; refused once its folder syncs.
        assert_eq!(
            used(&inside),
            FolderLocationView::Chosen {
                path: path_text(&inside)
            }
        );
        let root = path_text(&synced);
        run(shell.engine(move |core| core.add_folder(&root, "Docs").map(drop))).unwrap();
        assert!(matches!(used(&inside), FolderLocationView::Refused { .. }));
        assert_eq!(
            run(first_folder_place(&shell)).unwrap().path,
            path_text(&standard)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Security review MEDIUM 1: a folder name from the account (chosen on another device) never
    // becomes a root name the Windows shell reads as a namespace junction, a reserved or short
    // name, or a macOS bundle that `open` would run, on any platform.
    #[test]
    fn account_folder_names_become_plain_root_names() {
        let base = PathBuf::from("base");
        let place = |name: &str| proposed_place(&base, name, |_| false).unwrap();
        assert_eq!(
            place("Photos.{0AFACED1-E828-11D1-9187-B532F1E9575D}"),
            base.join("Photos_{0AFACED1-E828-11D1-9187-B532F1E9575D}")
        );
        assert_eq!(place("Photos.app"), base.join("Photos_app"));
        assert_eq!(place("Notes.APP"), base.join("Notes_APP"));
        for bundle in [
            "a.bundle",
            "a.plugin",
            "a.prefPane",
            "a.saver",
            "a.workflow",
            "a.framework",
            "a.kext",
            "a.appex",
        ] {
            assert_eq!(root_dir_name(bundle), bundle.replace('.', "_"), "{bundle}");
        }
        assert_eq!(root_dir_name("CON"), "_CON");
        assert_eq!(root_dir_name("nul.txt"), "_nul.txt");
        assert_eq!(root_dir_name("HANGAR~1"), "HANGAR_1");
        assert_eq!(root_dir_name("AB~1"), "AB_1");
        assert_eq!(root_dir_name(".config"), "_config");
        assert_eq!(root_dir_name("a/b:c"), "a_b_c");
        // Ordinary names stay as they are, a dot inside included.
        for plain in ["Photos", "Report 2026.final", "app", "x.apps", "Taxes.2026"] {
            assert_eq!(root_dir_name(plain), plain);
        }
        let long = "x".repeat(300);
        let cut = root_dir_name(&long);
        assert!(
            cut.encode_utf16().count() <= ROOT_NAME_UNITS,
            "{}",
            cut.len()
        );
        assert_eq!(
            hangar_drive_protocol::name::windows_problem(&format!("{cut} (99)")),
            None
        );
        for name in [
            "Photos.{0AFACED1-E828-11D1-9187-B532F1E9575D}",
            "CON",
            "a~1.b",
            "Photos.app",
        ] {
            let dir = root_dir_name(name);
            assert_eq!(
                hangar_drive_protocol::name::windows_problem(&dir),
                None,
                "{dir}"
            );
            assert!(!crate::platform::is_bundle_name(&dir), "{dir}");
        }
    }

    // Security review N8: a leading dot never reaches the file system.
    #[test]
    fn folder_names_lose_a_leading_dot() {
        assert_eq!(safe_dir_name(".config"), "_config");
        assert_eq!(safe_dir_name("..hidden"), "_.hidden");
        assert_eq!(safe_dir_name(" .x "), "_x");
        assert_eq!(safe_dir_name("a.b"), "a.b");
    }

    // Security review N11: the recovery file is readable by its owner only.
    #[test]
    fn the_recovery_file_is_private() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join("private");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Recovery sheet.txt");
        std::fs::write(&path, b"old and longer").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        write_private(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let fresh = dir.join("fresh.txt");
            write_private(&fresh, b"x").unwrap();
            let mode = std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let source = include_str!("commands.rs");
        let at = source.find("pub async fn save_recovery_file").unwrap();
        let body = &source[at..at + source[at..].find("\n}\n").unwrap()];
        assert!(body.contains("write_private(&path"), "{body}");
        assert!(!body.contains("std::fs::write"), "{body}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The body of `pub async fn {name}(` or `async fn {name}(` up to its closing line.
    fn body_of<'a>(source: &'a str, name: &str) -> &'a str {
        let at = source
            .find(&format!("pub async fn {name}("))
            .or_else(|| source.find(&format!("async fn {name}(")))
            .unwrap_or_else(|| panic!("no function {name}"));
        let end = source[at..].find("\n}\n").unwrap();
        &source[at..at + end]
    }

    // Security review M4 and N7: every destructive command asks natively before the engine
    // acts, and the server number confirms exactly the pin taken before the dialog.
    #[test]
    fn destructive_commands_ask_natively_first() {
        let source = include_str!("commands.rs");
        for (command, helper, acts) in [
            ("remove_device", "remove_one_device", "core.remove_device("),
            ("reset_device", "reset", "core.reset_device()"),
            (
                "reset_device_discarding_recovery",
                "reset_discarding",
                "core.reset_device_discarding_recovery()",
            ),
            (
                "disconnect_this_device",
                "disconnect",
                "core.disconnect_this_device()",
            ),
            (
                "confirm_recovery_group",
                "check_recovery_group",
                "core.confirm_recovery_group(",
            ),
            ("reanchor", "continue_older", "core.reanchor("),
            (
                "accept_removed_heads",
                "take_removed_heads",
                "core.accept_removed_heads(",
            ),
            (
                "resolve_mass_delete",
                "resolve_deletes",
                "core.resolve_mass_delete(",
            ),
            (
                "resolve_incoming_delete",
                "resolve_incoming",
                "core.resolve_incoming_delete(",
            ),
            (
                "resolve_suspicious",
                "decide_suspicious",
                "core.resolve_suspicious(",
            ),
            (
                "resolve_ignore_change",
                "decide_ignore_change",
                "core.resolve_ignore_change(",
            ),
            (
                "add_account_folder",
                "join_account_folder",
                "core.add_account_folder(",
            ),
            (
                "join_folders",
                "join_account_folder",
                "core.add_account_folder(",
            ),
            (
                "confirm_server_number",
                "trust_server_number",
                "core.confirm_server_number(",
            ),
            ("set_autostart", "set_autostart", ".disable()"),
            ("install_update", "install_update", ".download_and_install("),
            (
                "confirm_device_removed",
                "forget_removed",
                "core.confirm_device_removed()",
            ),
            // Follow-up check N-1 and N-2.
            ("reset_folder", "reset_to_entry", "core.reset_folder("),
            (
                "finish_recovery_cleanup",
                "cleanup_after_recovery",
                "core.finish_recovery_cleanup(",
            ),
        ] {
            let outer = body_of(source, command);
            assert!(outer.contains("Native(&app)"), "{command}");
            let inner = body_of(source, helper);
            let asks = inner
                .find(".ask(")
                .unwrap_or_else(|| panic!("{helper} asks nothing"));
            let acts = inner
                .find(acts)
                .unwrap_or_else(|| panic!("{helper} does not act"));
            assert!(asks < acts, "{helper} acts before it asks");
        }
        // Skeleton check: a look-alike name is taken (`true`) only after the question.
        for command in ["rename_device", "set_device_name"] {
            assert!(
                body_of(source, command).contains("Native(&app)"),
                "{command}"
            );
        }
        let rename = body_of(source, "rename_checked");
        let asks = rename.find(".ask(").unwrap();
        let takes = rename
            .find("core.rename_device(&device_id, &name, true)")
            .unwrap();
        assert!(asks < takes);
        assert!(!rename[..asks].contains(", true)"));
        let trust = body_of(source, "trust_server_number");
        let pin = trust.find("let pin = shown.pin;").unwrap();
        let asks = trust.find(".ask(").unwrap();
        assert!(pin < asks);
        assert!(trust.contains("core.confirm_server_number(&pin)"));
        // "No" is an answer, not an error.
        assert_eq!(
            serde_json::to_value(Confirmation::Declined).unwrap(),
            json!("declined")
        );
        assert_eq!(
            serde_json::to_value(MassDeleteOutcome::Resolved { count: 3 }).unwrap(),
            json!({ "kind": "resolved", "count": 3 })
        );
        assert_eq!(
            serde_json::to_value(HeadsAnswer::Accepted(AcceptedHeads {
                count: 2,
                before_entry_id: None
            }))
            .unwrap(),
            json!({ "kind": "accepted", "count": 2, "beforeEntryId": null })
        );
        assert_eq!(
            serde_json::to_value(JoinOutcome::Declined).unwrap(),
            json!("declined")
        );
        assert_eq!(
            serde_json::to_value(crate::updater::UpdateOutcome::Declined).unwrap(),
            json!({ "kind": "declined" })
        );
    }

    #[test]
    fn paths_never_leave_their_folder() {
        let root = PathBuf::from("root");
        assert_eq!(
            path_inside(&root, "a/b.txt"),
            Some(root.join("a").join("b.txt"))
        );
        for bad in ["../x", "a/../../x", "C:/x", "a\\..\\x", "./x"] {
            assert_eq!(path_inside(&root, bad), None, "{bad}");
        }
        assert_eq!(safe_dir_name("Fotos"), "Fotos");
        assert_eq!(safe_dir_name("a/b:c"), "a_b_c");
        assert_eq!(safe_dir_name(".."), "Hangar Drive");
        assert_eq!(safe_dir_name("  "), "Hangar Drive");
        // The folder path is one of this platform, so the separator is its own.
        #[cfg(windows)]
        assert_eq!(folder_name_of("C:\\Users\\x\\Hangar Drive"), "Hangar Drive");
        #[cfg(not(windows))]
        assert_eq!(folder_name_of("/home/x/Hangar Drive"), "Hangar Drive");
    }

    #[test]
    fn the_command_list_matches_the_build_script_and_the_capability() {
        let build = include_str!("../build.rs");
        let capability: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/default.json")).unwrap();
        let granted: Vec<&str> = capability["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p.as_str())
            .collect();
        for name in COMMAND_NAMES {
            assert!(
                build.contains(&format!("\"{name}\",")),
                "build.rs lacks {name}"
            );
            let permission = format!("allow-{}", name.replace('_', "-"));
            assert!(
                granted.contains(&permission.as_str()),
                "capability lacks {permission}"
            );
        }
        let own = granted.iter().filter(|p| p.starts_with("allow-")).count();
        assert_eq!(
            own,
            COMMAND_NAMES.len(),
            "the capability grants exactly the commands"
        );
        // Nothing of a plugin is granted to the window: dialogs, clipboard, notifications,
        // autostart and links run in the backend only.
        for p in &granted {
            assert!(
                p.starts_with("allow-") || p.starts_with("core:event:"),
                "unexpected permission {p}"
            );
        }
        let handler = include_str!("commands.rs");
        for name in COMMAND_NAMES {
            assert!(
                handler.contains(&format!("$crate::commands::{name},")),
                "handler lacks {name}"
            );
        }
    }

    /// `getSnapshot` -> `get_snapshot`, as the bridge names commands (`commandName`).
    fn snake_case(name: &str) -> String {
        let mut out = String::new();
        for c in name.chars() {
            if c.is_ascii_uppercase() {
                out.push('_');
                out.push(c.to_ascii_lowercase());
            } else {
                out.push(c);
            }
        }
        out
    }

    /// `folder_id` -> `folderId`, as Tauri reads a command's arguments.
    fn camel_case(name: &str) -> String {
        let mut out = String::new();
        let mut upper = false;
        for c in name.chars() {
            if c == '_' {
                upper = true;
            } else if upper {
                out.push(c.to_ascii_uppercase());
                upper = false;
            } else {
                out.push(c);
            }
        }
        out
    }

    /// `text` from its start up to the bracket that closes the one before it, at depth zero.
    fn until_closed(text: &str, open: char, close: char) -> &str {
        let mut depth = 0usize;
        for (i, c) in text.char_indices() {
            if c == open {
                depth += 1;
            } else if c == close {
                if depth == 0 {
                    return &text[..i];
                }
                depth -= 1;
            }
        }
        panic!("unclosed {open} in {text:.80}");
    }

    /// `text` split at the commas outside of any bracket.
    fn top_level_items(text: &str) -> Vec<&str> {
        let mut items = Vec::new();
        let (mut depth, mut start) = (0i32, 0usize);
        for (i, c) in text.char_indices() {
            match c {
                '(' | '{' | '[' | '<' => depth += 1,
                ')' | '}' | ']' | '>' => depth -= 1,
                ',' if depth == 0 => {
                    items.push(text[start..i].trim());
                    start = i + 1;
                }
                _ => {}
            }
        }
        items.push(text[start..].trim());
        items.into_iter().filter(|i| !i.is_empty()).collect()
    }

    /// Every `this.call("method", { args })` and `this.run("method", { args })` of the bridge,
    /// with the argument names it sends.
    fn bridge_calls(bridge: &str) -> Vec<(String, Vec<String>)> {
        let mut calls = Vec::new();
        for start in ["this.call(", "this.run("] {
            for (at, _) in bridge.match_indices(start) {
                let rest = bridge[at + start.len()..].trim_start();
                let Some(rest) = rest.strip_prefix('"') else {
                    // `run` passing its own `method` on.
                    continue;
                };
                let end = rest.find('"').expect("closing quote");
                let method = rest[..end].to_owned();
                let after = rest[end + 1..].trim_start();
                let args = match after.strip_prefix(',').map(str::trim_start) {
                    Some(object) if object.starts_with('{') => {
                        top_level_items(until_closed(&object[1..], '{', '}'))
                            .into_iter()
                            .map(|item| item.split(':').next().unwrap_or(item).trim().to_owned())
                            .collect()
                    }
                    _ => Vec::new(),
                };
                calls.push((method, args));
            }
        }
        calls
    }

    /// The parameters the window fills of a command of this file (not the app handle and the
    /// managed state Tauri passes).
    fn command_params(source: &str, command: &str) -> Option<Vec<String>> {
        let head = format!("pub async fn {command}(");
        let at = source.find(&head)?;
        let list = until_closed(&source[at + head.len()..], '(', ')');
        Some(
            top_level_items(list)
                .into_iter()
                .filter_map(|param| {
                    let (name, ty) = param.split_once(':')?;
                    let ty = ty.trim();
                    let passed_by_tauri = ty.starts_with("AppHandle")
                        || ty.starts_with("State<")
                        || ty.starts_with("tauri::");
                    (!passed_by_tauri).then(|| name.trim().to_owned())
                })
                .collect(),
        )
    }

    /// The window's bridge calls only commands the shell has, with the argument names their
    /// Rust parameters read (camelCase against snake_case), so no button of the window ends in
    /// "this version cannot do that yet".
    #[test]
    fn every_command_the_window_calls_exists_with_its_arguments() {
        let bridge = include_str!("../../src/backend/tauri/tauriBackend.ts");
        let source = include_str!("commands.rs");
        let calls = bridge_calls(bridge);
        assert!(calls.len() > 80, "the bridge's calls were not found");
        for (method, args) in &calls {
            let command = snake_case(method);
            assert!(
                COMMAND_NAMES.contains(&command.as_str()),
                "the window calls {command}, which the shell does not have"
            );
            let params = command_params(source, &command)
                .unwrap_or_else(|| panic!("no command function {command}"));
            let mut want: Vec<String> = params.iter().map(|p| camel_case(p)).collect();
            want.sort();
            let mut sent = args.clone();
            sent.sort();
            assert_eq!(sent, want, "the arguments of {command}");
        }
        // The parser itself: a command the shell lacks and a wrong argument name are caught.
        let fake = r#"this.run("notThere", { folderId }); this.call("undo", { tokn: t }, d.x)"#;
        let calls = bridge_calls(fake);
        let sent = |name: &str| calls.iter().find(|(m, _)| m == name).unwrap().1.clone();
        assert_eq!(sent("notThere"), vec!["folderId".to_owned()]);
        assert!(!COMMAND_NAMES.contains(&snake_case("notThere").as_str()));
        let undo = command_params(source, "undo").unwrap();
        assert_eq!(undo, vec!["token".to_owned()]);
        assert_ne!(sent("undo"), vec![camel_case(&undo[0])]);
    }
}
