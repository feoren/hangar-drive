//! The sync engine of Hangar Drive (ADR 0001, sections 3 to 5 and 7), after Dropbox Nucleus:
//! three trees with stable item IDs, moves as their own operations, one deterministic control
//! loop with every effect behind a trait, and a seeded simulation of several devices and a
//! server (`tests/simulation.rs`).
//!
//! # Layers
//!
//! | Layer | Modules |
//! | --- | --- |
//! | Pure core | [`tree`] (the three trees), [`merge`] (ADR 3 merge and the join), [`names`] (conflict and restore labels, N6), [`planner`] (one round), [`apply`] (the disk in a working order), [`changes`] (a folder's recent changes, file by file, in pages), [`storage`] (the storage overview) |
//! | Folder loop | [`folder`] (scan, pull and verify, merge, publish with compare-and-swap and side commit, apply, re-anchor, restore, barrier), [`plan_job`] (a round's plan on a thread of its own), [`identify`] (a scan's items identified on a thread of its own), [`rebuild`] (a scan's new local tree built on a thread of its own) |
//! | Account | [`account`] (log, epochs, rings, records, counter), [`removal`] (removal as a resumable job, N1, N2 and H1), [`recovery`] (the recovery device's one append) |
//! | Rules | [`item_status`] (the state of each note for the local contract, ADR 0003, section 8), [`content_mac`] (the content MACs it compares with), [`exclusions`] (generated directories one device leaves out), [`old_git`] (the `.git` entries version 0.1.0 left on the server), [`paging`] (every paged list, M1), [`roots`] (which folders may be sync roots, M4), [`links`] (invite, pairing and recovery links), [`reminder`] (when to remind of the recovery sheet), [`shape`] (whether a changed file looks encrypted), [`compare`] (which conflict versions the window may show side by side) |
//! | Objects | [`codec`] (trees to objects and back), [`chunker`] (4 MiB chunks, parallel hashing with backpressure), [`upload`] (parallel object uploads) |
//! | Ports | [`ports`] (file system, server API, store, clock, randomness, keychain) |
//! | Real ports | [`localfs`] (`\\?\` paths, name checks, directories on the way, atomic writes without replacing, locked files, 8.3), [`trash`] (recycle bin and quarantine for incoming deletes), [`watch`] (`notify` 9), [`index`] (SQLite), [`http`] (reqwest, rustls, SPKI pin, SSE), [`traffic`] (byte counts of the connection) |
//! | Test ports | [`memory`] |
//! | App API | [`engine`] (thread, commands, events), [`api`] (the window's types), [`error`] |
//!
//! # The app's contract
//!
//! The window's `Backend` (`src/backend/types.ts`) calls Tauri commands in snake case; each
//! maps onto one [`engine::EngineCore`] method run through [`engine::EngineHandle::call`], and
//! every event is an [`api::BackendEvent`].
//!
//! | `Backend` method | Engine |
//! | --- | --- |
//! | `getSnapshot`, `subscribe` | `snapshot`, the event receiver of `Engine::spawn` |
//! | `checkInvite`, `beginAccount`, `confirmRecoveryGroup` | same names; `checkInvite` reports the pin and a punycode host (N3), `confirmRecoveryGroup` also confirms a renewed code |
//! | `inspectLink` | same name: host and account of an invite, offer or sheet, offline (N2) |
//! | `startPairing`, `cancelPairing` | same names; the outcome arrives as `pairResult`, `joined` with the account's devices (N2) |
//! | `listAccountFolders`, `joinFolders`, `addAccountFolder` | `snapshot().remote_folders`, `add_account_folder` |
//! | `finishSetup`, `addFolder` | `add_folder` |
//! | `recoverAccount`, `recoveryDevices`, `finishRecoveryCleanup` | same names; `recover_account` takes the sheet's link (`hangar-drive://recover#...`), the code and the device name; `finish_recovery_cleanup` answers `RecoveryListChanged` when the devices changed (list again), and a recovery pending after its append shows the `recoveryPending` warning |
//! | `recoverWithKey` | `recover_with_key` with the typed server address, the code and the device name; then as `recoverAccount` |
//! | `acceptRemovedHeads` | `accept_removed_heads`, after the `removedHeads` event or warning |
//! | `pause`, `resume`, `pauseFolder`, `resumeFolder` | `pause`, `resume`, `set_folder_paused` |
//! | `stopFolder`, `deleteFolderEverywhere`, `restoreDeletedFolder` | same names; deleted folders are `snapshot().deleted_folders` |
//! | `restoreRemoteDeleted` | same name, for a `remoteDeleted` activity entry |
//! | `redownloadFolder` | `redownload_path` (refuses the notes folder and every folder that is not missing), the app creates the place, then `redownload_folder` |
//! | `getServerNumber`, `confirmServerNumber`, `fixServerWithOffer` | `server_number`, `confirm_server_number` (after the app's native confirmation), `fix_server_with_offer` |
//! | `undo`, `cancelRestore` | same names; the tokens come with "keep this" and every restore, the job IDs with `waitBudget` |
//! | `disconnectThisDevice` | `disconnect_this_device` |
//! | `resetDevice`, `resetDeviceDiscardingRecovery` | `reset_device` (refused with `RecoveryPending` while a recovery is pending), `reset_device_discarding_recovery` |
//! | `listNotSynced`, `getFolderNumber` | same names |
//! | `listExclusions`, `answerGenerated`, `includeExcluded` | same names, after the `generated` warning ([`exclusions`]) |
//! | `countGenerated` | `generated_count`, whose job the app runs off the engine thread ([`exclusions::FileCountJob`]) |
//! | `removeOldGit` | `old_git_preview` before the app's native confirmation, then `remove_old_git` bound to it ([`old_git`]) |
//! | `setAutoExcludeGenerated` | `set_auto_exclude_generated`; the `generatedExcluded` warning names what was excluded without a question, `dismissSuspect` acknowledges it |
//! | `editIgnoreFile` | `ignore_file_root` (refused for the notes root), then the app opens the folder's [`ignore_file::IGNORE_FILE`] (made with [`ignore_file::folder_default_content`] when missing) |
//! | `editGlobalIgnoreFile` | the app opens its global list (`global_ignore::GLOBAL_FILE` in its configuration folder, made with [`ignore_file::global_default_content`] when missing); the engine reads it through [`global_ignore::GlobalIgnore`] |
//! | `resolveIgnoreChange` | `ignore_held_revision`, `resolve_ignore_change`; the `ignoreHeld` warning names a change of another device that waits, `ignoreChanged` one in effect (`dismissSuspect` acknowledges it) |
//! | `listMassDelete`, `resolveMassDelete` | same names (folder ID from the warning) |
//! | `listIncomingDelete`, `resolveIncomingDelete` | same names, with `incoming_delete_revision` read before the app's native confirmation |
//! | `resolveSuspicious` | `resolve_suspicious`, with `suspicious_revision` read before the app's native confirmation (folder ID from the warning) |
//! | `findMissingFolder` | the app's folder picker, then `check_folder` and `relocate_folder` |
//! | `checkOlderState`, `reanchor` | same names |
//! | `dismissSuspect` | `dismiss_warning` |
//! | `listConflicts`, `keepBothConflict` | same names |
//! | `settleConflicts` | `settle_conflicts`: one answer for every conflict, called again while it says some are left |
//! | `keepConflictVersion` | `keep_conflict_version`; `expected` ([`compare::ShownVersions`]) names the copies shown, which alone are deleted, and from the comparison the stamps, answering `changed` when a shown version differs on the disk |
//! | `compareConflict` | `compare_conflict`: both versions' contents within the limits of [`compare`], with their stamps |
//! | `openConflict` | `conflict_location`: the original's place only, no contents read |
//! | `listNameIssues`, `renameNameIssue`, `ignoreNameIssue` | same names |
//! | `getTimeline`, `getTreeAt`, `restoreFile`, `resetFolder`, `findBeforeDevice`, `getTrash`, `restoreTrash` | same names |
//! | `getChanges` | `get_changes` with [`changes::PAGE`]; a deleted row's `trashId` goes to `restoreTrash` |
//! | `getStorageOverview` | `storage_overview` (reads the server's report at most once a minute; the largest files come from the current trees, walked once per change, [`storage`]) |
//! | `listDevices`, `renameDevice`, `setDeviceName`, `getSafetyNumber`, `removeDevice` | `list_devices` (reads the server's last seen times at most once an hour; `device_list` without a call), `rename_device`, `get_safety_number`, `remove_device` |
//! | `createPairingOffer`, `answerPairRequest` | same names; requests arrive as `pairRequest` |
//! | `renewRecoveryCode` | same name; the new code replaces the old one at `confirmRecoveryGroup`; also offered by the `noRecoveryCode` warning |
//! | `getRecoveryReminder`, `confirmRecoveryReminder` | `recovery_reminder` with the time of the last confirmation, which the app shell keeps in its settings ([`reminder`]) |
//! | `syncNow` | `release_held_transfers`, then a pass |
//! | `pickFolder` | the app's folder picker, then `check_folder` |
//! | `countLocalFiles` | [`roots::count_files`] |
//! | clipboard, camera, printing, saving files, file dialogs, tray, window, autostart, language, updates, error report, QR drawing | the app shell, not the engine |

#![warn(missing_docs)]

pub mod account;
pub mod api;
pub mod apply;
pub mod changes;
pub mod chunker;
pub mod codec;
pub mod compare;
pub mod content_mac;
pub mod download;
pub mod engine;
pub mod error;
pub mod exclusions;
pub mod folder;
pub mod global_ignore;
pub mod http;
pub mod identify;
pub mod ignore_file;
pub mod ignored;
pub mod index;
pub mod interrupt;
pub mod item_status;
mod leftovers;
pub mod links;
pub mod localfs;
// Test doubles for the tests and the seeded simulation; never part of a release build.
#[cfg(any(test, feature = "test-support"))]
pub mod memory;
pub mod merge;
pub mod names;
pub mod old_git;
pub mod paging;
pub mod plan_job;
pub mod planner;
pub mod ports;
pub mod profiled;
pub mod progress;
pub mod rebuild;
pub mod recovery;
pub mod reminder;
pub mod removal;
pub mod roots;
pub mod scope_lock;
// Test directories below the repository's `tests/.tmp/`, removed also when a test fails.
#[cfg(any(test, feature = "test-support"))]
pub mod scratch;
pub mod shape;
pub mod space;
pub mod storage;
pub mod traffic;
pub mod trash;
pub mod tree;
pub mod upload;
pub mod watch;
