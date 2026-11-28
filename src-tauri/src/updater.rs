//! In-app updates through `tauri-plugin-updater`, which installs an update only when its
//! minisign signature verifies against the public key in tauri.conf.json
//! (`plugins.updater.pubkey`). Until the owner puts a key there, the plugin is not even
//! registered and `check_update` and `install_update` refuse with a clear error: no update ever
//! runs unsigned. How the key is made and kept: docs/wiki/pages/decisions/0002-version-scheme.md,
//! section "Signed updates".
//!
//! The window decides when to look (`check_update`: shortly after the start, then every few
//! hours, and when the person asks) and shows what was found; installing always goes through
//! `install_update`, which asks natively first and reports the download as `updateProgress`
//! events. The window never talks to the plugin itself (capabilities/default.json grants no
//! plugin permission).

use serde::Serialize;
use serde_json::Value;

/// Whether updates are set up: a public key and at least one endpoint in the updater's
/// plugin configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Updates {
    pub enabled: bool,
}

/// The error `check_update` and `install_update` give while updates are off.
pub const OFF: &str =
    "updates are off: tauri.conf.json carries no updater public key (plugins.updater.pubkey) and endpoint";

/// Whether the updater configuration `plugins.updater` names a public key and an endpoint. The
/// plugin decodes the key as it stands (strict base64, no white space), so a key with white space
/// around it would refuse every update; it counts as no key, and updates stay off.
pub fn configured(plugin_config: Option<&Value>) -> bool {
    let Some(config) = plugin_config else {
        return false;
    };
    let key = config
        .get("pubkey")
        .and_then(Value::as_str)
        .is_some_and(|k| !k.is_empty() && k == k.trim());
    let endpoints = config
        .get("endpoints")
        .and_then(Value::as_array)
        .is_some_and(|e| !e.is_empty());
    key && endpoints
}

/// What `check_update` found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum UpdateCheck {
    /// No newer version.
    UpToDate,
    /// A newer version is announced; nothing is downloaded yet.
    Available { version: String },
}

/// What `install_update` did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum UpdateOutcome {
    /// No newer version.
    UpToDate,
    /// The signed update was installed; on Windows the installer ends the app, elsewhere the
    /// app restarts itself.
    Installed { version: String },
    /// An update was found, and the person said no in the native dialog.
    Declined,
}

/// The download of an update, counted from the plugin's chunks, so the window gets one event
/// per new percent instead of one per chunk.
#[derive(Debug, Default)]
pub struct Progress {
    done: u64,
    total: Option<u64>,
    last: Option<Option<u8>>,
}

impl Progress {
    /// Adds a chunk of `chunk` bytes (`total`: the size the server announced, if any) and
    /// returns the percent to report when it changed: `Some(None)` while the size is unknown.
    pub fn add(&mut self, chunk: usize, total: Option<u64>) -> Option<Option<u8>> {
        self.done = self
            .done
            .saturating_add(u64::try_from(chunk).unwrap_or(u64::MAX));
        if total.is_some_and(|t| t > 0) {
            self.total = total;
        }
        let percent = self.total.map(|total| {
            let share = self.done.saturating_mul(100) / total;
            u8::try_from(share.min(100)).unwrap_or(100)
        });
        if self.last == Some(percent) {
            return None;
        }
        self.last = Some(percent);
        Some(percent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn updates_stay_off_without_a_key_and_an_endpoint() {
        assert!(!configured(None));
        assert!(!configured(Some(&json!({}))));
        assert!(!configured(Some(
            &json!({ "pubkey": " ", "endpoints": ["https://x/latest.json"] })
        )));
        assert!(!configured(Some(
            &json!({ "pubkey": "RWQ...", "endpoints": [] })
        )));
        // The plugin would fail to decode a key with white space around it.
        for padded in ["RWQ...\n", " RWQ...", "RWQ...\t"] {
            assert!(
                !configured(Some(
                    &json!({ "pubkey": padded, "endpoints": ["https://x/latest.json"] })
                )),
                "{padded:?}"
            );
        }
        assert!(configured(Some(
            &json!({ "pubkey": "RWQ...", "endpoints": ["https://x/latest.json"] })
        )));
        assert_eq!(
            serde_json::to_value(UpdateOutcome::Installed {
                version: "0.2.0".into()
            })
            .unwrap(),
            json!({ "kind": "installed", "version": "0.2.0" })
        );
    }

    #[test]
    fn a_check_reads_as_the_window_decodes_it() {
        assert_eq!(
            serde_json::to_value(UpdateCheck::UpToDate).unwrap(),
            json!({ "kind": "upToDate" })
        );
        assert_eq!(
            serde_json::to_value(UpdateCheck::Available {
                version: "0.3.0+57".into()
            })
            .unwrap(),
            json!({ "kind": "available", "version": "0.3.0+57" })
        );
    }

    // The shipped configuration: only the public GitHub release of this repository as the
    // endpoint, over https, the installer without questions, and a signature that has to name
    // the announced version (no downgrade to an older signed build). The key is the owner's
    // step; without it updates stay off.
    #[test]
    fn the_shipped_updater_configuration_points_at_the_public_release_only() {
        let conf: Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let updater = &conf["plugins"]["updater"];
        assert_eq!(
            updater["endpoints"],
            json!(["https://github.com/feoren/hangar-drive/releases/latest/download/latest.json"])
        );
        assert_eq!(updater["windows"]["installMode"], json!("passive"));
        assert_eq!(updater["requireSignedVersion"], json!(true));
        let key = updater["pubkey"].as_str().unwrap();
        // Empty until the owner's step, then exactly the one line of the .pub file.
        assert_eq!(key, key.trim(), "the public key carries white space");
        assert_eq!(configured(Some(updater)), !key.is_empty());
        // The installer is signed by the release step on its own, never by `tauri build`.
        assert_ne!(conf["bundle"]["createUpdaterArtifacts"], json!(true));
    }

    #[test]
    fn the_download_reports_each_percent_once() {
        let mut progress = Progress::default();
        assert_eq!(progress.add(10, Some(1000)), Some(Some(1)));
        assert_eq!(progress.add(1, Some(1000)), None);
        assert_eq!(progress.add(489, Some(1000)), Some(Some(50)));
        assert_eq!(progress.add(500, Some(1000)), Some(Some(100)));
        // More bytes than announced stay at 100.
        assert_eq!(progress.add(10, Some(1000)), None);
    }

    #[test]
    fn a_download_without_a_size_reports_unknown_once() {
        let mut progress = Progress::default();
        assert_eq!(progress.add(4096, None), Some(None));
        assert_eq!(progress.add(4096, None), None);
        // A size of 0 says nothing.
        assert_eq!(progress.add(4096, Some(0)), None);
    }
}
