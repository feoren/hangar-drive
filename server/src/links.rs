//! The invite link the admin CLI prints and the static `/join` page a browser shows for it.
//!
//! The link is `<public URL>join#<token>.<server ID>[.<pin>]`, the form the app's link parser
//! reads (`crates/hangar-drive-sync/src/links.rs`): the 16 byte token in base64url (22
//! characters), the server ID in lowercase hex (32), and for a self-signed setup the SHA-256 of
//! the server's SubjectPublicKeyInfo in base64url (43). Everything after `#` stays in the
//! browser: a fragment is never sent to a server or a proxy, so the token lands in no access
//! log, and the `/join` page reads it with its own script only to build the app's deep link
//! `hangar-drive://join#<invite>@<public URL>`.

use hangar_drive_protocol::ids::{base64url, InviteToken, ServerId};

/// The full invite link; it carries the token, so the caller prints it once and keeps no copy.
/// `public_url` is [`crate::config::Config::public_url`] (the client's
/// serialization, ending in `/`).
pub fn invite_link(
    public_url: &str,
    token: &InviteToken,
    server: &ServerId,
    pin: Option<&[u8; 32]>,
) -> String {
    let base = public_url.trim_end_matches('/');
    let mut link = format!(
        "{base}/join#{}.{}",
        token.expose_base64url().as_str(),
        server.to_hex()
    );
    if let Some(pin) = pin {
        link.push('.');
        link.push_str(&base64url(pin));
    }
    link
}

/// The page under `/join`: no inline script or style, no third-party resource. English; the
/// script words it in the browser's language.
pub const JOIN_HTML: &str = include_str!("join/join.html");

/// The page's script: the texts per language, and the deep link built from the fragment in the
/// browser. It only reads `location`, checks the fragment's characters and length, and sets
/// text, `href` and `hidden`; nothing is written as markup.
pub const JOIN_JS: &str = include_str!("join/join.js");

/// The page's style sheet.
pub const JOIN_CSS: &str = include_str!("join/join.css");

/// The CSP of the three `/join` replies: the page's own script and style, nothing else.
pub const JOIN_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_link_has_the_form_the_app_reads() {
        let token = InviteToken::from_bytes([9; 16]);
        let server = ServerId::from_bytes([0x5e; 16]);
        let plain = invite_link("https://drive.example.org/", &token, &server, None);
        assert_eq!(
            plain.as_str(),
            "https://drive.example.org/join#CQkJCQkJCQkJCQkJCQkJCQ.5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e"
        );
        let pinned = invite_link(
            "https://example.org/drive/",
            &token,
            &server,
            Some(&[7; 32]),
        );
        assert_eq!(
            pinned.as_str(),
            "https://example.org/drive/join#CQkJCQkJCQkJCQkJCQkJCQ.5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e\
             .BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc"
        );
        let fragment = pinned.split_once('#').map(|(_, f)| f).unwrap_or("");
        let parts: Vec<&str> = fragment.split('.').collect();
        assert_eq!(
            parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
            [22, 32, 43]
        );
    }

    #[test]
    fn the_page_has_no_inline_script_or_style() {
        assert!(!JOIN_HTML.contains("<script>") && !JOIN_HTML.contains("<style"));
        assert!(!JOIN_HTML.contains(" style=") && !JOIN_HTML.contains("onclick"));
        assert!(!JOIN_JS.contains("innerHTML") && !JOIN_JS.contains("document.write"));
        // The download is a link the person follows, never something the page loads.
        assert!(!JOIN_HTML.contains("http://") && !JOIN_HTML.contains("src=\"https://"));
        assert_eq!(JOIN_HTML.matches("https://").count(), 1);
    }

    #[test]
    fn the_page_is_worded_in_every_language_of_the_app() {
        for language in [
            "de", "el", "es", "fr", "it", "ja", "pl", "pt", "ru", "tr", "zh",
        ] {
            assert!(
                JOIN_JS.contains(&format!("\n  {language}: {{")),
                "{language}"
            );
        }
        for id in JOIN_HTML.split("data-text=\"").skip(1) {
            let id = id.split('"').next().unwrap_or_default();
            assert_eq!(JOIN_JS.matches(&format!("\n    {id}:")).count(), 11, "{id}");
        }
    }
}
