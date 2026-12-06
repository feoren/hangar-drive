//! The server side of the local app contract "drive-local 1" (ADR 0003, sections 1 to 3, the
//! answer mapping and the request checks of section 8, and section 9).
//!
//! Hangar Note asks Hangar Drive over loopback HTTP for its status, asks it once to sync Hangar's
//! notes folder, asks per note whether it is synced, and waits for changes. This crate holds
//! everything of that contract that needs no sync engine and no Tauri:
//!
//! - [`files`]: Drive's `install.json` and the owner-only `endpoint.json` with the token, and
//!   whether Hangar Note is installed.
//! - [`proof`]: the token, the proof key `SHA-256("hangar-drive-local-server" || token)` and the
//!   answer proof `HMAC-SHA256(key, nonce || path || status || body)`.
//! - `http` and `slots`: the HTTP subset of Hangar Note's channel (one hello and one request per
//!   connection, `Content-Length` everywhere), with head and request slots and deadlines.
//! - [`wire`]: the path rule, the error codes and the bodies of requests and answers.
//! - [`state`]: [`DriveState`], the interface to the sync engine, with the states of section 3
//!   and 8 as enums.
//! - [`consent`] and [`notes`]: consent and folder state as two enums with their transition table,
//!   and the service behind [`DriveState`] that combines them with the app's folder check.
//! - [`events`]: the event buffer of the `events` long poll, filled through [`EventSink`].
//! - [`server`]: [`LocalServer`], which ties them together.
//!
//! The engine computes every state; this crate only checks requests, maps the states onto the
//! wire and proves its answers. It never logs a token, a nonce or a body.

#![warn(missing_docs)]
#![deny(unsafe_code)]

pub mod consent;
pub mod events;
pub mod files;
mod http;
mod limit;
pub mod notes;
mod platform;
pub mod proof;
pub mod server;
mod slots;
pub mod state;
pub mod wire;

#[cfg(any(test, feature = "test-support"))]
pub mod fake;
#[cfg(any(test, feature = "test-support"))]
pub mod scratch;

pub use events::{EventLog, EventSink};
pub use server::{LocalServer, ServerConfig, StartError};
pub use state::{
    AccountState, Connection, Direction, DriveState, FolderReason, ItemQuery, ItemState, NotActive,
    NotSyncedReason, OutsideState, PauseReason, StatusView,
};
pub use wire::{PathError, RelPath};

/// Locks a mutex even if another thread panicked while holding it. Every value guarded in this
/// crate is replaced as a whole or only counted, so it stays consistent.
pub(crate) fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
