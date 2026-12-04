//! Which apps the server serves: the operator's minimum app version
//! (`HANGAR_DRIVE_MIN_CLIENT_VERSION`, ADR 0001, amendment "minimum app version").
//!
//! An app names its version in its `User-Agent` ([`hangar_drive_protocol::version`]); every app
//! since 0.1.0 does. One below the minimum is refused with `client_outdated` on every route but
//! the health check, before its session, its rate limits or its body are looked at: nothing of
//! the call takes effect, and the refusal costs the server no database read however often an
//! old app tries again. A request that names no version (another client, a script) is served:
//! the check keeps honest old apps away and is no access control, since any client can name any
//! version.

use hangar_drive_protocol::api::ErrorCode;
use hangar_drive_protocol::version::AppVersion;

use crate::app::AppState;
use crate::error::ApiError;

/// Whether an app that names `client` may call a server whose minimum is `minimum`.
pub fn admitted(minimum: Option<AppVersion>, client: Option<AppVersion>) -> bool {
    match (minimum, client) {
        (Some(minimum), Some(client)) => client >= minimum,
        _ => true,
    }
}

/// Refuses a call of an app below the server's minimum, and tells the operator now and then.
pub fn check(app: &AppState, client: Option<AppVersion>) -> Result<(), ApiError> {
    if admitted(app.min_client_version, client) {
        return Ok(());
    }
    if app.outdated_warning.due(app.now_ms()) {
        tracing::warn!(
            client_version = %client.map(|v| v.to_string()).unwrap_or_default(),
            minimum = %app.min_client_version.map(|v| v.to_string()).unwrap_or_default(),
            "operator warning: refused an app below HANGAR_DRIVE_MIN_CLIENT_VERSION; it stops \
             syncing until it is updated (logged at most once a minute)"
        );
    }
    Err(ApiError::new(ErrorCode::ClientOutdated))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_named_version_below_the_minimum_is_refused() {
        let v = AppVersion::new;
        let min = Some(v(0, 2, 0));
        assert!(!admitted(min, Some(v(0, 1, 0))));
        assert!(!admitted(min, Some(v(0, 1, 99))));
        assert!(admitted(min, Some(v(0, 2, 0))));
        assert!(admitted(min, Some(v(0, 10, 0))));
        assert!(admitted(min, Some(v(1, 0, 0))));
        assert!(admitted(min, None), "a request without a version is served");
        assert!(
            admitted(None, Some(v(0, 1, 0))),
            "no minimum: every version"
        );
    }
}
