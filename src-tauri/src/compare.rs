//! The two versions of a conflict as the window gets them (`compareConflict`, UX 7.1). The engine
//! reads and checks them ([`hangar_drive_sync::compare`]); this is only their wire form: texts as
//! they are, images as data URLs, which the window shows in an `<img>` under the CSP's
//! `img-src 'self' data:` without any file access of its own.

use base64::Engine as _;
use hangar_drive_sync::compare::{Comparison, Image, Stamps, Unavailable};
use serde::Serialize;

/// `ConflictComparison` of `src/backend/types.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ComparedVersions {
    /// Both versions are text, the original's first.
    Text {
        /// The original's text.
        original: String,
        /// The copy's text.
        other: String,
        /// What was read.
        stamps: ShownStamps,
    },
    /// Both versions are images, as data URLs.
    Image {
        /// The original's image.
        original: String,
        /// The copy's image.
        other: String,
        /// What was read.
        stamps: ShownStamps,
    },
    /// They cannot be shown side by side.
    Unavailable {
        /// Why not.
        reason: Unavailable,
    },
}

/// The stamps of both versions as hex: what "Keep this one" sends back (`keepConflictVersion`'s
/// `expected`), so the engine keeps only what the window showed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShownStamps {
    /// The original's.
    pub original: String,
    /// The copy's.
    pub other: String,
}

impl From<Stamps> for ShownStamps {
    fn from(stamps: Stamps) -> Self {
        Self {
            original: stamps.original.to_hex(),
            other: stamps.other.to_hex(),
        }
    }
}

/// `data:<media type>;base64,<bytes>`; the media type comes from the image's first bytes.
fn data_url(image: &Image) -> String {
    format!(
        "data:{};base64,{}",
        image.format.mime(),
        base64::engine::general_purpose::STANDARD.encode(&image.bytes)
    )
}

impl From<Comparison> for ComparedVersions {
    fn from(comparison: Comparison) -> Self {
        match comparison {
            Comparison::Text {
                original,
                other,
                stamps,
            } => Self::Text {
                original,
                other,
                stamps: stamps.into(),
            },
            Comparison::Image {
                original,
                other,
                stamps,
            } => Self::Image {
                original: data_url(&original),
                other: data_url(&other),
                stamps: stamps.into(),
            },
            Comparison::Unavailable(reason) => Self::Unavailable { reason },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hangar_drive_sync::compare::{ImageFormat, Stamp};
    use serde_json::json;

    #[test]
    fn texts_stay_text_and_images_become_data_urls() {
        let stamps = Stamps {
            original: Stamp::of(b"abc"),
            other: Stamp::of(b""),
        };
        let wire = json!({
            "original": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "other": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        });
        let text: ComparedVersions = Comparison::Text {
            original: "<b>one</b>".into(),
            other: "two".into(),
            stamps,
        }
        .into();
        assert_eq!(
            serde_json::to_value(text).unwrap(),
            json!({ "kind": "text", "original": "<b>one</b>", "other": "two", "stamps": wire })
        );

        let image: ComparedVersions = Comparison::Image {
            original: Image {
                format: ImageFormat::Png,
                bytes: b"\x89PNG\r\n\x1a\n".to_vec(),
            },
            other: Image {
                format: ImageFormat::Webp,
                bytes: b"RIFF\0\0\0\0WEBP".to_vec(),
            },
            stamps,
        }
        .into();
        assert_eq!(
            serde_json::to_value(image).unwrap(),
            json!({
                "kind": "image",
                "original": "data:image/png;base64,iVBORw0KGgo=",
                "other": "data:image/webp;base64,UklGRgAAAABXRUJQ",
                "stamps": wire,
            })
        );

        for (reason, wire) in [
            (Unavailable::Gone, "gone"),
            (Unavailable::TooLarge, "tooLarge"),
            (Unavailable::Unsupported, "unsupported"),
        ] {
            let shown: ComparedVersions = Comparison::Unavailable(reason).into();
            assert_eq!(
                serde_json::to_value(shown).unwrap(),
                json!({ "kind": "unavailable", "reason": wire })
            );
        }
    }
}
