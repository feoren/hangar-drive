//! When the window reminds the person of the recovery sheet (UX 10.3; ADR 0001, amendment
//! "recovery sheet version 4"): a pure rule over what this device knows of the sheet, when the
//! current code was made, when this device joined the account and when the person last said
//! "I still have it".
//!
//! - Never in the first [`SETUP_GRACE_MS`] after this device joined: the sheet was just made.
//! - A sheet this device printed before version 4 ([`SheetKnown::Old`]) is due: it does not bind
//!   the server address, server ID and pin. "I still have it" quiets it for
//!   [`OLD_SHEET_QUIET_MS`] only, until a new sheet is printed.
//! - Otherwise every [`PERIODIC_MS`] since the later of the code's creation and the last
//!   reminder.

use crate::api::{RecoveryReminder, ReminderReason};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// No reminder this long after this device joined the account.
pub const SETUP_GRACE_MS: i64 = 7 * DAY_MS;
/// The periodic reminder: about six months.
pub const PERIODIC_MS: i64 = 182 * DAY_MS;
/// How long "I still have it" quiets the reminder of an old sheet. Shorter than the periodic
/// one, since the old sheet's gap stays until it is replaced; long enough not to nag.
pub const OLD_SHEET_QUIET_MS: i64 = 30 * DAY_MS;

/// What this device knows of the sheet of the account's current recovery code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SheetKnown {
    /// This device issued the code with a version 4 sheet.
    Current,
    /// This device issued the code before it noted sheet versions: a version 3 sheet.
    Old,
    /// Another device issued the code; it reminds of an old sheet itself.
    Unknown,
}

/// The facts of the rule, from the verified log and the engine's own note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SheetFacts {
    /// What is known of the sheet.
    pub sheet: SheetKnown,
    /// When the current recovery code was made (the clock of its log entry).
    pub code_created_ms: i64,
    /// When this device joined the account (the clock of its log entry).
    pub joined_ms: i64,
}

/// The reminder for `facts` (none: no account or no recovery code) at `now_ms`, with the last
/// "I still have it" of the person. A last reminder in the future (a clock set back) counts as
/// none, so it cannot quiet the reminder for good.
pub fn recovery_reminder(
    facts: Option<SheetFacts>,
    last_reminded_ms: Option<i64>,
    now_ms: i64,
) -> RecoveryReminder {
    let quiet = RecoveryReminder {
        due: false,
        reason: None,
    };
    let Some(facts) = facts else {
        return quiet;
    };
    if now_ms.saturating_sub(facts.joined_ms) < SETUP_GRACE_MS {
        return quiet;
    }
    let last = last_reminded_ms.filter(|at| *at <= now_ms);
    let since = |at: i64| now_ms.saturating_sub(at);
    let due = |reason| RecoveryReminder {
        due: true,
        reason: Some(reason),
    };
    if facts.sheet == SheetKnown::Old {
        return match last {
            Some(at) if since(at) < OLD_SHEET_QUIET_MS => quiet,
            _ => due(ReminderReason::OldSheet),
        };
    }
    let base = last.map_or(facts.code_created_ms, |at| at.max(facts.code_created_ms));
    if since(base) >= PERIODIC_MS {
        due(ReminderReason::Periodic)
    } else {
        quiet
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: i64 = 1_795_651_200_000;

    fn facts(sheet: SheetKnown) -> Option<SheetFacts> {
        Some(SheetFacts {
            sheet,
            code_created_ms: START,
            joined_ms: START,
        })
    }

    fn quiet() -> RecoveryReminder {
        RecoveryReminder {
            due: false,
            reason: None,
        }
    }

    fn due(reason: ReminderReason) -> RecoveryReminder {
        RecoveryReminder {
            due: true,
            reason: Some(reason),
        }
    }

    #[test]
    fn nothing_is_due_without_an_account_or_in_the_first_week() {
        assert_eq!(recovery_reminder(None, None, START + PERIODIC_MS), quiet());
        for sheet in [SheetKnown::Old, SheetKnown::Current, SheetKnown::Unknown] {
            let joined_now = Some(SheetFacts {
                sheet,
                code_created_ms: START - 400 * DAY_MS,
                joined_ms: START,
            });
            assert_eq!(
                recovery_reminder(joined_now, None, START + SETUP_GRACE_MS - 1),
                quiet(),
                "{sheet:?}"
            );
        }
    }

    #[test]
    fn an_old_sheet_is_due_after_the_first_week_and_quiet_for_a_month_after_a_yes() {
        let old = facts(SheetKnown::Old);
        let week = START + SETUP_GRACE_MS;
        assert_eq!(
            recovery_reminder(old, None, week),
            due(ReminderReason::OldSheet)
        );
        assert_eq!(recovery_reminder(old, Some(week), week + DAY_MS), quiet());
        assert_eq!(
            recovery_reminder(old, Some(week), week + OLD_SHEET_QUIET_MS),
            due(ReminderReason::OldSheet),
            "back after a month"
        );
    }

    #[test]
    fn a_current_sheet_is_due_every_six_months_since_the_code_or_the_last_yes() {
        for sheet in [SheetKnown::Current, SheetKnown::Unknown] {
            let known = facts(sheet);
            assert_eq!(
                recovery_reminder(known, None, START + PERIODIC_MS - 1),
                quiet()
            );
            assert_eq!(
                recovery_reminder(known, None, START + PERIODIC_MS),
                due(ReminderReason::Periodic)
            );
            let yes = START + PERIODIC_MS;
            assert_eq!(recovery_reminder(known, Some(yes), yes + DAY_MS), quiet());
            assert_eq!(
                recovery_reminder(known, Some(yes), yes + PERIODIC_MS),
                due(ReminderReason::Periodic)
            );
        }
    }

    #[test]
    fn a_new_code_starts_the_six_months_again() {
        let renewed = Some(SheetFacts {
            sheet: SheetKnown::Current,
            code_created_ms: START + 300 * DAY_MS,
            joined_ms: START,
        });
        // A yes long before the new code does not count against it.
        assert_eq!(
            recovery_reminder(renewed, Some(START), START + 301 * DAY_MS),
            quiet()
        );
    }

    #[test]
    fn a_last_yes_in_the_future_does_not_quiet_the_reminder() {
        let later = START + 10 * PERIODIC_MS;
        assert_eq!(
            recovery_reminder(facts(SheetKnown::Current), Some(later), START + PERIODIC_MS),
            due(ReminderReason::Periodic)
        );
        assert_eq!(
            recovery_reminder(facts(SheetKnown::Old), Some(later), START + SETUP_GRACE_MS),
            due(ReminderReason::OldSheet)
        );
    }
}
