//! Consent and folder state of the notes folder as two separate enums with their transition
//! table (ADR 0003, section 4, finding H1). Pure functions, no I/O: the service in
//! [`crate::notes`] and the tests drive them.
//!
//! - [`Consent`] is stored on this device: `none`, `requested`, `granted`, `declined`.
//! - [`FolderState`] is computed at every check from the folder on disk: `ok`, `missing`,
//!   `refused`, and `refused` for a Hangar that does not take the scope lock yet.
//! - [`outside_state`] combines them into the state Hangar Note sees.
//!
//! **No transition to `active` without a stored consent of this device.** `granted` is reached
//! only through [`transition`] with [`Event::Grant`], which needs `requested` and a folder that
//! is `ok` at that moment. A folder that appears or comes back later moves nothing.

use serde::{Deserialize, Serialize};

use crate::state::{FolderReason, OutsideState};

/// What the person agreed to, kept in Drive's local settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum Consent {
    /// Nobody asked yet.
    #[default]
    None,
    /// Hangar Note or the settings switch asked; the person has not decided.
    Requested,
    /// The person agreed on the card.
    #[serde(rename_all = "camelCase")]
    Granted(Grant),
    /// The person said no, or ended the sync.
    Declined,
}

/// What a `granted` consent was given for (section 4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    /// When, in milliseconds since the Unix epoch.
    pub at_ms: u64,
    /// The profile number it was given for (1 is `hangar-note-1`).
    pub profile: u16,
    /// The account folder it was given for, 32 lowercase hex digits. After the grant only a
    /// folder at the path whose root marker names this one is taken.
    pub folder: String,
}

impl Consent {
    /// Whether the person agreed.
    pub fn is_granted(&self) -> bool {
        matches!(self, Self::Granted(_))
    }
}

/// The folder as the check of section 5 finds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderState {
    /// It exists, passed every check, and (after a grant) is the folder consent was given for.
    Ok,
    /// It does not exist, or after a grant it is another folder than the granted one.
    Missing,
    /// It failed a check of the root exception.
    Refused,
    /// A refusal for a reason of its own: the Hangar on this device does not take the scope lock.
    HangarTooOld,
}

impl FolderState {
    /// The reason shown outside, `None` while the folder is `ok`.
    pub fn reason(self) -> Option<FolderReason> {
        match self {
            Self::Ok => None,
            Self::Missing => Some(FolderReason::Missing),
            Self::Refused => Some(FolderReason::Refused),
            Self::HangarTooOld => Some(FolderReason::HangarTooOld),
        }
    }
}

/// Something that moves consent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A request from Hangar Note.
    Request,
    /// The person pressed "Synchronisieren" on the card; `grant` is what it was given for.
    Grant(Grant),
    /// The person pressed "Nicht jetzt".
    Decline,
    /// The person ended the sync in Drive ("Synchronisierung beenden").
    End,
    /// The switch in Drive's settings was turned on.
    Enable,
    /// The folder was retired for all devices.
    Retired,
}

/// Why an event does not apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// A grant needs a pending request.
    #[error("there is no pending request")]
    NotRequested,
    /// A grant needs the folder to be `ok` at that moment.
    #[error("the folder is not usable")]
    FolderNotOk,
    /// The event has no meaning in this state.
    #[error("not possible in this state")]
    NotApplicable,
}

/// The table of transitions (section 4). `Ok` carries the consent after the event, which may be
/// the same.
///
/// | Consent | Event | Result |
/// | --- | --- | --- |
/// | `none` | request, enable | `requested` |
/// | `requested` | request, enable | `requested` |
/// | `requested` | grant, folder `ok` | `granted` |
/// | `requested` | decline | `declined` |
/// | `granted` | request | unchanged |
/// | `granted` | end, retired | `declined` |
/// | `declined` | request | unchanged (nothing is shown again) |
/// | `declined` | enable | `requested` |
///
/// Every other pair is [`Refused`].
pub fn transition(
    consent: &Consent,
    event: &Event,
    folder: FolderState,
) -> Result<Consent, Refused> {
    use Consent as C;
    match (consent, event) {
        (C::None | C::Requested, Event::Request | Event::Enable) => Ok(C::Requested),
        (C::Granted(_) | C::Declined, Event::Request) => Ok(consent.clone()),
        (C::Declined, Event::Enable) => Ok(C::Requested),
        (C::Requested, Event::Grant(grant)) => {
            if folder == FolderState::Ok {
                Ok(C::Granted(grant.clone()))
            } else {
                Err(Refused::FolderNotOk)
            }
        }
        (_, Event::Grant(_)) => Err(Refused::NotRequested),
        (C::Requested, Event::Decline) => Ok(C::Declined),
        (C::Granted(_), Event::End | Event::Retired) => Ok(C::Declined),
        (_, Event::Retired) => Ok(consent.clone()),
        _ => Err(Refused::NotApplicable),
    }
}

/// The outside state of consent and folder (section 4, table). `folder_name` and `last_sync_ms`
/// are used with `active` only.
pub fn outside_state(
    consent: &Consent,
    folder: FolderState,
    folder_name: &str,
    last_sync_ms: Option<u64>,
) -> OutsideState {
    match (consent, folder.reason()) {
        (Consent::None, _) => OutsideState::None,
        (Consent::Requested, Some(reason)) => OutsideState::WaitingForFolder(reason),
        (Consent::Requested, None) => OutsideState::Requested,
        (Consent::Granted(_), None) => OutsideState::Active {
            folder_name: folder_name.to_owned(),
            last_sync_ms,
        },
        (Consent::Granted(_), Some(reason)) => OutsideState::Unavailable(reason),
        (Consent::Declined, _) => OutsideState::Declined,
    }
}

/// Whether the card is shown: a request is pending and the folder is `ok`.
pub fn card_shown(consent: &Consent, folder: FolderState) -> bool {
    matches!(consent, Consent::Requested) && folder == FolderState::Ok
}

/// The folder state once consent is known: after a grant, a folder whose root marker does not
/// name the granted account folder counts as missing ([[ux-concept]] 8.2). `marker` is the
/// account folder the marker at the path names, `None` when it has none.
pub fn bind_to_grant(consent: &Consent, found: FolderState, marker: Option<&str>) -> FolderState {
    match (consent, found) {
        (Consent::Granted(grant), FolderState::Ok) if marker != Some(grant.folder.as_str()) => {
            FolderState::Missing
        }
        _ => found,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRANT_FOLDER: &str = "00112233445566778899aabbccddeeff";

    fn grant() -> Grant {
        Grant {
            at_ms: 1,
            profile: 1,
            folder: GRANT_FOLDER.into(),
        }
    }

    fn granted() -> Consent {
        Consent::Granted(grant())
    }

    const ALL_FOLDERS: [FolderState; 4] = [
        FolderState::Ok,
        FolderState::Missing,
        FolderState::Refused,
        FolderState::HangarTooOld,
    ];

    #[test]
    fn the_outside_state_follows_the_table_of_section_4() {
        use FolderReason::{HangarTooOld, Missing, Refused};
        for folder in ALL_FOLDERS {
            assert_eq!(
                outside_state(&Consent::None, folder, "n", None),
                OutsideState::None
            );
            assert_eq!(
                outside_state(&Consent::Declined, folder, "n", None),
                OutsideState::Declined
            );
        }
        let waiting = |f| outside_state(&Consent::Requested, f, "n", None);
        assert_eq!(waiting(FolderState::Ok), OutsideState::Requested);
        assert_eq!(
            waiting(FolderState::Missing),
            OutsideState::WaitingForFolder(Missing)
        );
        assert_eq!(
            waiting(FolderState::Refused),
            OutsideState::WaitingForFolder(Refused)
        );
        assert_eq!(
            waiting(FolderState::HangarTooOld),
            OutsideState::WaitingForFolder(HangarTooOld)
        );
        let after = |f| outside_state(&granted(), f, "Hangar Note", Some(7));
        assert_eq!(
            after(FolderState::Ok),
            OutsideState::Active {
                folder_name: "Hangar Note".into(),
                last_sync_ms: Some(7)
            }
        );
        assert_eq!(
            after(FolderState::Missing),
            OutsideState::Unavailable(Missing)
        );
        assert_eq!(
            after(FolderState::Refused),
            OutsideState::Unavailable(Refused)
        );
    }

    #[test]
    fn active_needs_a_stored_grant_whatever_the_folder_does() {
        // Every consent that is not `granted` stays away from `active` for every folder state.
        for consent in [Consent::None, Consent::Requested, Consent::Declined] {
            for folder in ALL_FOLDERS {
                let state = outside_state(&consent, folder, "n", None);
                assert!(!state.is_active(), "{consent:?} {folder:?}");
            }
        }
    }

    #[test]
    fn a_grant_needs_a_request_and_a_usable_folder() {
        let grant_event = Event::Grant(grant());
        assert_eq!(
            transition(&Consent::Requested, &grant_event, FolderState::Ok),
            Ok(granted())
        );
        for folder in [
            FolderState::Missing,
            FolderState::Refused,
            FolderState::HangarTooOld,
        ] {
            assert_eq!(
                transition(&Consent::Requested, &grant_event, folder),
                Err(Refused::FolderNotOk)
            );
        }
        for consent in [Consent::None, Consent::Declined, granted()] {
            assert_eq!(
                transition(&consent, &grant_event, FolderState::Ok),
                Err(Refused::NotRequested),
                "{consent:?}"
            );
        }
    }

    #[test]
    fn requests_enable_decline_end_and_retire_follow_the_table() {
        let ok = FolderState::Ok;
        let t = |c: &Consent, e: Event| transition(c, &e, ok);
        assert_eq!(t(&Consent::None, Event::Request), Ok(Consent::Requested));
        assert_eq!(t(&Consent::None, Event::Enable), Ok(Consent::Requested));
        assert_eq!(
            t(&Consent::Requested, Event::Request),
            Ok(Consent::Requested)
        );
        // A request never changes a decision.
        assert_eq!(t(&granted(), Event::Request), Ok(granted()));
        assert_eq!(t(&Consent::Declined, Event::Request), Ok(Consent::Declined));
        // Only the switch in Drive brings the card back.
        assert_eq!(t(&Consent::Declined, Event::Enable), Ok(Consent::Requested));
        assert_eq!(t(&granted(), Event::Enable), Err(Refused::NotApplicable));
        assert_eq!(
            t(&Consent::Requested, Event::Decline),
            Ok(Consent::Declined)
        );
        for consent in [Consent::None, Consent::Declined, granted()] {
            assert_eq!(
                t(&consent, Event::Decline),
                Err(Refused::NotApplicable),
                "{consent:?}"
            );
        }
        assert_eq!(t(&granted(), Event::End), Ok(Consent::Declined));
        assert_eq!(t(&granted(), Event::Retired), Ok(Consent::Declined));
        for consent in [Consent::None, Consent::Requested, Consent::Declined] {
            assert_eq!(t(&consent, Event::End), Err(Refused::NotApplicable));
            assert_eq!(t(&consent, Event::Retired), Ok(consent.clone()));
        }
    }

    #[test]
    fn the_card_shows_only_for_a_request_with_a_usable_folder() {
        assert!(card_shown(&Consent::Requested, FolderState::Ok));
        for folder in [
            FolderState::Missing,
            FolderState::Refused,
            FolderState::HangarTooOld,
        ] {
            assert!(!card_shown(&Consent::Requested, folder));
        }
        for consent in [Consent::None, Consent::Declined, granted()] {
            assert!(!card_shown(&consent, FolderState::Ok));
        }
    }

    #[test]
    fn after_a_grant_another_folder_at_the_path_counts_as_missing() {
        assert_eq!(
            bind_to_grant(&granted(), FolderState::Ok, Some(GRANT_FOLDER)),
            FolderState::Ok
        );
        for marker in [None, Some("ffffffffffffffffffffffffffffffff")] {
            assert_eq!(
                bind_to_grant(&granted(), FolderState::Ok, marker),
                FolderState::Missing,
                "{marker:?}"
            );
        }
        // The other states stay as they are, and so does every consent before a grant.
        assert_eq!(
            bind_to_grant(&granted(), FolderState::Refused, None),
            FolderState::Refused
        );
        assert_eq!(
            bind_to_grant(&Consent::Requested, FolderState::Ok, None),
            FolderState::Ok
        );
    }

    #[test]
    fn consent_round_trips_through_json_and_unknown_fields_fail() {
        for consent in [
            Consent::None,
            Consent::Requested,
            granted(),
            Consent::Declined,
        ] {
            let text = serde_json::to_string(&consent).unwrap();
            assert_eq!(serde_json::from_str::<Consent>(&text).unwrap(), consent);
        }
        let text = serde_json::to_string(&granted()).unwrap();
        assert!(text.contains("\"atMs\""), "{text}");
        assert!(serde_json::from_str::<Consent>(r#"{"state":"maybe"}"#).is_err());
    }
}
