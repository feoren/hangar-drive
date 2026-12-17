//! The Hangar Drive protocol: the wire types the desktop app and the sync server exchange, and
//! the version of that protocol.
//!
//! No I/O, no async runtime, no network: the app and the server both depend on this crate and
//! bring those themselves.
//!
//! - [`ids`]: account, device, folder and item IDs (16 bytes), object and commit IDs and log
//!   hashes (32 bytes), keys, signatures and tokens, with one canonical text form each.
//! - [`object`]: object types, directory entry kinds and flags, chunk size and limits.
//! - [`name`]: the cross-platform name policy: NFC comparison keys, case and normalization
//!   collisions, names Windows cannot hold, the built-in ignore list.
//! - [`profile`]: folder profiles, the fixed rule sets that narrow what a folder syncs (the
//!   notes folder of Hangar Note).
//! - [`format`](mod@format): the plaintext formats of directory nodes and file manifests.
//! - [`framing`]: the `field(x)` byte framing all formats, hashes and signatures share.
//! - [`api`]: the wire types of the server API and the closed list of error codes.
//! - [`version`]: the app version a client names in its `User-Agent`, for the operator's
//!   minimum.
//!
//! Design: ADR 0001 in `docs/wiki/pages/decisions/0001-foundation.md`.

#![warn(missing_docs)]

pub mod api;
pub mod format;
pub mod framing;
pub mod ids;
pub mod name;
pub mod object;
pub mod profile;
pub mod version;

use serde::{Deserialize, Serialize};

/// The protocol version this crate speaks. A change to the shape of any message or to the
/// meaning of a field needs a new version, so an app can tell whether it understands a server.
pub const PROTOCOL_VERSION: u16 = 1;

/// Path of the health endpoint, answered with [`ServerInfo`] as JSON.
pub const HEALTH_PATH: &str = "/api/v1/health";

/// What a server reports about itself at [`HEALTH_PATH`].
///
/// Unknown fields are ignored when reading, so a newer server can add fields without breaking an
/// older app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    /// Version of the server program (`X.Y.Z`), for display and support only.
    pub version: String,
    /// The [`PROTOCOL_VERSION`] the server speaks.
    pub protocol_version: u16,
    /// The operator's minimum app version (`X.Y.Z`, `HANGAR_DRIVE_MIN_CLIENT_VERSION`), left out
    /// when none is set. An app reads it to know which apps are still admitted before it writes
    /// a record older apps cannot read (the notes folder profile, ADR 0003). Older servers do
    /// not send it, which an app reads as "no minimum".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_client_version: Option<String>,
    /// Whether the server finds an account by its recovery device ([`api::RECOVERY_FIND_PATH`],
    /// ADR 0001, amendment 2026-12-15); left out when it does not. A server without the call
    /// answers its path with the same `not_found` as a server that knows no such device, so an
    /// app reads this field to tell the two apart.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recovery_find: bool,
}

impl ServerInfo {
    /// Server info for a server of the given program version that speaks this crate's
    /// [`PROTOCOL_VERSION`].
    pub fn new(version: impl Into<String>) -> Self {
        Self {
            version: version.into(),
            protocol_version: PROTOCOL_VERSION,
            min_client_version: None,
            recovery_find: false,
        }
    }

    /// The same info with the operator's minimum app version.
    pub fn with_min_client_version(mut self, minimum: Option<version::AppVersion>) -> Self {
        self.min_client_version = minimum.map(|v| v.to_string());
        self
    }

    /// The same info for a server that finds an account by its recovery device.
    pub fn with_recovery_find(mut self) -> Self {
        self.recovery_find = true;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_carries_this_crates_protocol_version() {
        let info = ServerInfo::new("1.2.3");
        assert_eq!(info.version, "1.2.3");
        assert_eq!(info.protocol_version, PROTOCOL_VERSION);
    }

    #[test]
    fn serializes_to_the_documented_field_names() {
        let json = serde_json::to_value(ServerInfo::new("0.1.0")).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "version": "0.1.0", "protocol_version": PROTOCOL_VERSION })
        );
    }

    #[test]
    fn round_trips_through_json() {
        let info = ServerInfo::new("0.1.0");
        let text = serde_json::to_string(&info).unwrap();
        let back: ServerInfo = serde_json::from_str(&text).unwrap();
        assert_eq!(back, info);
    }

    #[test]
    fn ignores_fields_a_newer_server_adds() {
        let info: ServerInfo = serde_json::from_str(
            r#"{ "version": "9.0.0", "protocol_version": 7, "features": ["later"] }"#,
        )
        .unwrap();
        assert_eq!(info.version, "9.0.0");
        assert_eq!(info.protocol_version, 7);
    }

    #[test]
    fn rejects_a_reply_without_protocol_version() {
        let result = serde_json::from_str::<ServerInfo>(r#"{ "version": "0.1.0" }"#);
        assert!(result.is_err());
    }

    #[test]
    fn the_minimum_version_is_optional_on_the_wire() {
        let with = ServerInfo::new("0.2.3")
            .with_min_client_version(Some(version::AppVersion::new(0, 2, 3)));
        let json = serde_json::to_value(&with).unwrap();
        assert_eq!(json["min_client_version"], "0.2.3");
        let old: ServerInfo =
            serde_json::from_str(r#"{ "version": "0.2.2", "protocol_version": 1 }"#).unwrap();
        assert_eq!(old.min_client_version, None);
        let without = serde_json::to_value(ServerInfo::new("0.2.3")).unwrap();
        assert!(without.get("min_client_version").is_none());
    }

    #[test]
    fn finding_by_recovery_device_is_optional_on_the_wire() {
        let with = ServerInfo::new("0.3.2").with_recovery_find();
        let json = serde_json::to_value(&with).unwrap();
        assert_eq!(json["recovery_find"], true);
        assert_eq!(serde_json::from_value::<ServerInfo>(json).unwrap(), with);
        let old: ServerInfo =
            serde_json::from_str(r#"{ "version": "0.3.1", "protocol_version": 1 }"#).unwrap();
        assert!(!old.recovery_find);
    }

    #[test]
    fn health_path_is_versioned() {
        assert_eq!(HEALTH_PATH, "/api/v1/health");
    }
}
