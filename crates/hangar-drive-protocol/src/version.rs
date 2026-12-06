//! The app version a client names, and how the server reads it (ADR 0001, amendment "minimum
//! app version").
//!
//! Every app since version 0.1.0 sends `User-Agent: hangar-drive/X.Y.Z` with each call, so a
//! server can tell an app that is too old for it without any change to the apps already out
//! there. The operator's minimum (`HANGAR_DRIVE_MIN_CLIENT_VERSION`) is compared with that
//! version; an app below it gets [`crate::api::ErrorCode::ClientOutdated`].
//!
//! The version is no proof of anything: any client can send any `User-Agent`. It keeps honest
//! old apps away, which is all it is for (an app of version 0.1.0 applies a `.git` another
//! device synced). A request without a version of this form is served as before.

use std::fmt;

/// The product token of the `User-Agent` every app sends: `hangar-drive/X.Y.Z`.
pub const USER_AGENT_PRODUCT: &str = "hangar-drive";

/// The first release that knows folder profiles (ADR 0003, section 6). Earlier releases stop the
/// whole sync on a folder list of version 2, and a lone old device could replace the account's
/// folder list. An app creates the notes folder only once the operator's minimum app version is
/// at least this (owner's decision of 2026-12-06).
pub const FIRST_FOLDER_PROFILE_VERSION: AppVersion = AppVersion::new(0, 3, 0);

/// A release version `X.Y.Z`, compared part by part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AppVersion {
    /// The major version.
    pub major: u32,
    /// The minor version.
    pub minor: u32,
    /// The revision.
    pub patch: u32,
}

impl AppVersion {
    /// The version `major.minor.patch`.
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Exactly `X.Y.Z`: three decimal numbers, nothing before or after (the operator's
    /// setting, so a typo is an error and not a minimum nobody chose).
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let major = number(parts.next()?)?;
        let minor = number(parts.next()?)?;
        let patch = number(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self::new(major, minor, patch))
    }

    /// The version of a release name: `X.Y.Z`, optionally followed by a build part as the
    /// family's scheme writes it (`0.2.3-133` shown, `0.2.3+133` internal, ADR 0002). The build
    /// part does not count.
    pub fn of_release(text: &str) -> Option<Self> {
        let (core, build) = match text.find(['+', '-']) {
            Some(at) => (&text[..at], Some(&text[at + 1..])),
            None => (text, None),
        };
        let build_ok = build.is_none_or(|b| {
            !b.is_empty()
                && b.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
        });
        if !build_ok {
            return None;
        }
        Self::parse(core)
    }

    /// The version an app names in its `User-Agent` (`hangar-drive/X.Y.Z`, the first product
    /// token); `None` for any other client or form.
    pub fn from_user_agent(user_agent: &str) -> Option<Self> {
        let first = user_agent.split_ascii_whitespace().next()?;
        let (product, version) = first.split_once('/')?;
        if product != USER_AGENT_PRODUCT {
            return None;
        }
        Self::of_release(version)
    }
}

/// A decimal number of at most nine digits (fits `u32`), without a sign.
fn number(text: &str) -> Option<u32> {
    if text.is_empty() || text.len() > 9 || !text.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

impl fmt::Display for AppVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_exactly_three_numbers() {
        assert_eq!(AppVersion::parse("0.2.0"), Some(AppVersion::new(0, 2, 0)));
        assert_eq!(
            AppVersion::parse("12.345.6789"),
            Some(AppVersion::new(12, 345, 6789))
        );
        for bad in [
            "",
            "0.2",
            "0.2.0.1",
            "v0.2.0",
            "0.2.x",
            " 0.2.0",
            "0.2.0 ",
            "-1.0.0",
            "+1.0.0",
            "0..0",
            "0.2.0-1",
            "1234567890.0.0",
        ] {
            assert_eq!(AppVersion::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_release_name_counts_without_its_build() {
        let v = AppVersion::new(0, 2, 3);
        assert_eq!(AppVersion::of_release("0.2.3"), Some(v));
        assert_eq!(AppVersion::of_release("0.2.3-133"), Some(v));
        assert_eq!(AppVersion::of_release("0.2.3+133"), Some(v));
        for bad in ["0.2.3-", "0.2.3+", "0.2.3+a b", "0.2.3+;", "0.2"] {
            assert_eq!(AppVersion::of_release(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn reads_the_version_an_app_names_in_its_user_agent() {
        assert_eq!(
            AppVersion::from_user_agent("hangar-drive/0.1.0"),
            Some(AppVersion::new(0, 1, 0))
        );
        assert_eq!(
            AppVersion::from_user_agent("hangar-drive/0.2.3+133 (Windows)"),
            Some(AppVersion::new(0, 2, 3))
        );
        for other in [
            "",
            "curl/8.5.0",
            "Mozilla/5.0 hangar-drive/0.1.0",
            "HANGAR-DRIVE/0.1.0",
            "hangar-drive",
            "hangar-drive/",
            "hangar-drive/latest",
            "hangar-drive-server/0.2.0",
        ] {
            assert_eq!(AppVersion::from_user_agent(other), None, "{other:?}");
        }
    }

    #[test]
    fn compares_part_by_part() {
        let v = AppVersion::new;
        assert!(v(0, 1, 0) < v(0, 2, 0));
        assert!(v(0, 2, 0) < v(0, 2, 1));
        assert!(v(0, 10, 0) > v(0, 9, 99));
        assert!(v(1, 0, 0) > v(0, 99, 99));
        assert_eq!(v(0, 2, 0).to_string(), "0.2.0");
    }
}
