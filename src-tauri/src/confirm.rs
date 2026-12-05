//! Native confirmations for the actions a compromised page must not trigger on its own
//! (security review L2, M4, H1): accepting a pairing request, which adds a device with every key
//! of the account, deleting a folder everywhere, trusting a new server key after the server
//! number comparison (ADR 0001, section 6, "Pin rotation"), removing a device, resetting or
//! disconnecting this device, taking a renewed recovery code, continuing a folder with an older
//! state, taking in the changes of a removed device, deleting many files, sending or taking back
//! files that look encrypted, turning autostart off,
//! installing an update, joining a place that already holds files, uploading what the first
//! folder of a new account holds already, syncing a folder another
//! program proposed (ADR 0004), resetting a folder to an
//! earlier state, removing old devices after a recovery and naming a device like another one
//! of the account (follow-up check N-1, N-2, skeleton check). The backend asks in a
//! dialog of the operating system that names what the action changes, with what the backend
//! itself knows (the device, the folder, the number of files, the place and the server), so a
//! click the person never made changes nothing. Where the window's own step would only ask the
//! same question again, the window asks nothing before it. The words come from src/i18n.ts
//! (build.rs, `texts`).

use crate::texts;

/// A confirmation in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirm {
    pub title: String,
    pub message: String,
    pub yes: String,
    pub no: String,
    /// The "yes" button is disabled for the first [`HOLD_YES_MS`] (Windows); only for a question
    /// something outside the app can raise.
    pub hold_yes: bool,
}

/// How long a held "yes" stays disabled.
#[cfg_attr(not(windows), allow(dead_code))]
pub const HOLD_YES_MS: usize = 1000;

fn word(language: &str, key: &str, fallback: &str) -> String {
    let text = texts::text(language, key).unwrap_or(fallback);
    texts::fill(language, text, &Default::default())
}

/// "Add this device?" with its name and the safety number the new device shows; when its name
/// looks like the name of a device of the account (`similar_to`), the question says so first.
pub fn pairing(
    language: &str,
    device_name: &str,
    safety: &[String],
    similar_to: Option<&str>,
) -> Confirm {
    let params = std::collections::BTreeMap::from([("device", device_name.to_owned())]);
    let title = texts::text(language, "pair.confirm.title").unwrap_or("{device}");
    let body = word(language, "pair.confirm.body", "");
    let look_alike = similar_to
        .map(|other| {
            let params = Params::from([("device", other.to_owned())]);
            format!(
                "{}\n\n",
                filled(language, "pair.request.lookAlike", &params)
            )
        })
        .unwrap_or_default();
    // The rows as the window shows them: groups of five digits, four to a line.
    let rows: Vec<String> = safety.chunks(4).map(|row| row.join("  ")).collect();
    Confirm {
        title: word(language, "app.name", "Hangar Drive"),
        message: format!(
            "{}\n\n{look_alike}{}\n\n{}",
            texts::fill(language, title, &params),
            body,
            rows.join("\n")
        ),
        yes: word(language, "pair.confirm.yes", "Add"),
        no: word(language, "pair.confirm.no", "Cancel"),
        hold_yes: false,
    }
}

/// "Same numbers as the operator's?" with the server number of the key the server presents now,
/// in the words of the window's comparison dialog.
pub fn server_number(language: &str, number: &[String]) -> Confirm {
    let rows: Vec<String> = number.chunks(3).map(|row| row.join("  ")).collect();
    Confirm {
        title: word(language, "app.name", "Hangar Drive"),
        message: format!(
            "{}\n\n{}\n{}",
            word(
                language,
                "server.fix.compareTitle",
                "Compare the server number"
            ),
            word(language, "server.number.label", "Server number"),
            rows.join("\n")
        ),
        yes: word(language, "server.fix.yes", "Connect"),
        no: word(language, "server.fix.no", "Cancel"),
        hold_yes: false,
    }
}

/// "Delete this folder on every device?" with its name, and how many days it can be brought
/// back (`folder.delete.body`, the window's own sentence).
pub fn delete_everywhere(language: &str, folder_name: &str, days: u32) -> Confirm {
    let params = std::collections::BTreeMap::from([
        ("folder", folder_name.to_owned()),
        ("days", days.to_string()),
    ]);
    let title = texts::text(language, "folder.delete.title").unwrap_or("{folder}");
    let body = texts::plural(language, "folder.delete.body", u64::from(days)).unwrap_or("");
    Confirm {
        title: word(language, "app.name", "Hangar Drive"),
        message: format!(
            "{}\n\n{}",
            texts::fill(language, title, &params),
            texts::fill(language, body, &params)
        ),
        yes: word(language, "folder.delete.confirm", "Delete"),
        no: word(language, "common.cancel", "Cancel"),
        hold_yes: false,
    }
}

/// `key` filled with `params`, or `""` when no language has it.
fn filled(language: &str, key: &str, params: &Params) -> String {
    texts::text(language, key)
        .map(|text| texts::fill(language, text, params))
        .unwrap_or_default()
}

/// The plural text of `key` for `n`, filled with `params`.
fn counted(language: &str, key: &str, n: u64, params: &Params) -> String {
    texts::plural(language, key, n)
        .map(|text| texts::fill(language, text, params))
        .unwrap_or_default()
}

type Params = std::collections::BTreeMap<&'static str, String>;

/// The paragraphs of a question, the empty ones left out.
fn paragraphs(parts: &[String]) -> String {
    parts
        .iter()
        .filter(|p| !p.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// A question with the product name as its title.
fn question(language: &str, parts: &[String], yes: &str, no: &str) -> Confirm {
    Confirm {
        title: word(language, "app.name", "Hangar Drive"),
        message: paragraphs(parts),
        yes: word(language, yes, "OK"),
        no: word(language, no, "Cancel"),
        hold_yes: false,
    }
}

/// "Remove this device?" with its name and what the removal does (ux-concept 10.2), in the
/// window's words; the window asks nothing before it.
pub fn remove_device(language: &str, device_name: &str) -> Confirm {
    let params = Params::from([("device", device_name.to_owned())]);
    question(
        language,
        &[
            filled(language, "devices.remove.title", &params),
            filled(language, "devices.remove.body", &params),
            filled(language, "devices.remove.lost", &params),
        ],
        "devices.remove",
        "common.cancel",
    )
}

/// "Disconnect this device", with the warning for the last device of the account (ux-concept
/// 10.2) in the same question.
pub fn disconnect(language: &str, last_one: bool) -> Confirm {
    let none = Params::new();
    question(
        language,
        &[
            filled(language, "devices.disconnect", &none),
            filled(language, "devices.disconnect.body", &none),
            if last_one {
                filled(language, "devices.lastOne", &none)
            } else {
                String::new()
            },
        ],
        if last_one {
            "devices.lastOne.confirm"
        } else {
            "devices.disconnect"
        },
        "common.cancel",
    )
}

/// "Really reset this device?" (ux-concept 11, security review L1).
pub fn reset(language: &str) -> Confirm {
    let none = Params::new();
    question(
        language,
        &[
            filled(language, "reset.question", &none),
            filled(language, "reset.body", &none),
        ],
        "reset.confirm",
        "common.cancel",
    )
}

/// "Discard the recovery and reset?" while a recovery is pending (follow-up review LOW 7): this
/// device's new key may be the account's only one, so the account may be lost for good.
pub fn reset_discarding_recovery(language: &str) -> Confirm {
    let none = Params::new();
    question(
        language,
        &[
            filled(language, "reset.pending.question", &none),
            filled(language, "reset.pending.body", &none),
        ],
        "reset.pending.anyway",
        "common.cancel",
    )
}

/// "Take the new recovery code?" once its group was typed back (ux-concept 10.3): the old code
/// stops working. Without a valid code (`has_code` false, warning `noRecoveryCode`) there is no
/// old one, so the question says what the new one is for instead.
pub fn renew_code(language: &str, has_code: bool) -> Confirm {
    let none = Params::new();
    question(
        language,
        &[
            filled(language, "devices.recovery.renewConfirm", &none),
            filled(
                language,
                if has_code {
                    "devices.recovery.renewBody"
                } else {
                    "noRecoveryCode.confirmBody"
                },
                &none,
            ),
        ],
        "devices.recovery.renewYes",
        "common.cancel",
    )
}

/// "Continue this folder with the server's state?" (ux-concept 8.6), with the warning of the
/// path without a comparison when the person did not compare.
pub fn reanchor(language: &str, folder_name: &str, compared: bool) -> Confirm {
    let params = Params::from([("folder", folder_name.to_owned())]);
    let (title, blind) = if compared {
        (
            filled(language, "older.confirm.title", &params),
            String::new(),
        )
    } else {
        (
            filled(language, "older.blind.title", &params),
            filled(language, "older.blind.body", &params),
        )
    };
    question(
        language,
        &[
            title,
            blind,
            filled(language, "older.confirm.merge", &params),
            filled(language, "older.confirm.loss", &params),
        ],
        if compared {
            "older.confirm.go"
        } else {
            "older.blind.go"
        },
        "common.cancel",
    )
}

/// "Take in the changes of a removed device?" (ux-concept 8.9) with the folder and the devices,
/// in the window's sentence (`headsBody` of src/problems/RemovedHeadsDialog.tsx).
pub fn accept_heads(language: &str, folder_name: &str, devices: &[String]) -> Confirm {
    let only = match devices {
        [one] if !one.is_empty() => Some(one.clone()),
        _ => None,
    };
    let mut params = Params::from([("folder", folder_name.to_owned())]);
    let body = match only {
        Some(device) => {
            params.insert("device", device);
            filled(language, "heads.body", &params)
        }
        None => {
            let count = devices.len().max(1) as u64;
            params.insert("count", count.to_string());
            counted(language, "heads.bodyMany", count, &params)
        }
    };
    question(
        language,
        &[
            filled(language, "heads.title", &params),
            body,
            filled(language, "heads.confirm", &params),
        ],
        "heads.accept",
        "common.cancel",
    )
}

/// "Delete these files on the other devices too?" with the folder and the number (ux-concept
/// 8.1).
pub fn mass_delete(language: &str, folder_name: &str, count: u64) -> Confirm {
    let params = Params::from([
        ("folder", folder_name.to_owned()),
        ("count", count.to_string()),
    ]);
    question(
        language,
        &[
            counted(language, "deletes.title", count, &params),
            counted(language, "deletes.body", count, &params),
        ],
        "deletes.confirm",
        "common.cancel",
    )
}

/// "Delete these files here too?" for deletes another device made, with the folder and the
/// number (ux-concept 8.1, incoming deletes).
pub fn incoming_delete(language: &str, folder_name: &str, count: u64) -> Confirm {
    let params = Params::from([
        ("folder", folder_name.to_owned()),
        ("count", count.to_string()),
    ]);
    question(
        language,
        &[
            counted(language, "incoming.ask", count, &params),
            filled(language, "incoming.askBody", &params),
        ],
        "incoming.confirm",
        "common.cancel",
    )
}

/// "Send these files to your other devices?" after a folder stopped for changes that look
/// encrypted, with the folder and the number (ux-concept 9.6).
pub fn suspicious_continue(language: &str, folder_name: &str, count: u64) -> Confirm {
    let params = Params::from([
        ("folder", folder_name.to_owned()),
        ("count", count.to_string()),
    ]);
    question(
        language,
        &[
            counted(language, "suspicious.ask", count, &params),
            filled(language, "suspicious.askBody", &params),
        ],
        "suspicious.confirm",
        "common.cancel",
    )
}

/// "Bring these files back from the server?" after a folder stopped for changes that look
/// encrypted, with the folder and the number: the changed files go to the recycle bin.
pub fn suspicious_revert(language: &str, folder_name: &str, count: u64) -> Confirm {
    let params = Params::from([
        ("folder", folder_name.to_owned()),
        ("count", count.to_string()),
    ]);
    question(
        language,
        &[
            counted(language, "suspicious.revertAsk", count, &params),
            filled(language, "suspicious.revertAskBody", &params),
        ],
        "suspicious.revertConfirm",
        "common.cancel",
    )
}

/// "Stop starting at sign-in?" (ux-concept 11).
pub fn autostart_off(language: &str) -> Confirm {
    let none = Params::new();
    question(
        language,
        &[
            filled(language, "settings.autostart.offTitle", &none),
            filled(language, "settings.autostart.offBody", &none),
        ],
        "settings.autostart.offConfirm",
        "common.cancel",
    )
}

/// "Was this device removed from your account?" after the server said so (security review H2).
pub fn removal_reported(language: &str) -> Confirm {
    let none = Params::new();
    question(
        language,
        &[
            filled(language, "removalReported.question", &none),
            filled(language, "removalReported.questionBody", &none),
        ],
        "removalReported.yes",
        "common.cancel",
    )
}

/// "Install version X?" for a signed update the updater found.
pub fn install_update(language: &str, version: &str) -> Confirm {
    let params = Params::from([("version", version.to_owned())]);
    question(
        language,
        &[filled(language, "update.confirm.title", &params)],
        "update.confirm.yes",
        "common.cancel",
    )
}

/// "This folder already holds files" (ux-concept 6.5) with the place, the account folder, the
/// number of files and the server they are uploaded to (security review H1). "No" means
/// "choose another folder".
pub fn join_folder(
    language: &str,
    path: &str,
    folder_name: &str,
    count: u64,
    host: &str,
) -> Confirm {
    let params = Params::from([
        ("folder", folder_name.to_owned()),
        ("count", count.to_string()),
        ("host", host.to_owned()),
    ]);
    question(
        language,
        &[
            counted(language, "merge.title", count, &params),
            counted(language, "merge.body", count, &params),
            texts::isolate_name(path),
            filled(language, "merge.host", &params),
        ],
        "merge.confirm",
        "merge.chooseOther",
    )
}

/// "This folder already holds files" for the first folder of a new account (the default place
/// after "Reset this device", or a folder from the dialog), with the place, the number of files
/// and the server they are uploaded to. "No" keeps the setup in its step.
pub fn first_folder(language: &str, path: &str, count: u64, host: &str) -> Confirm {
    let params = Params::from([("count", count.to_string()), ("host", host.to_owned())]);
    question(
        language,
        &[
            counted(language, "merge.title", count, &params),
            texts::isolate_name(path),
            filled(language, "setup.folderAsk.body", &params),
        ],
        "setup.folderAsk.confirm",
        "common.cancel",
    )
}

/// "Sync this folder?" for a folder another program proposed through a
/// `hangar-drive://add-folder` link (ADR 0004): the folder's name on a line of its own above the
/// full canonical path (security review I1), what syncing it does and on which server, and that
/// the request came from outside the app, since any web page can fire the link. Its "yes" is held
/// back for a moment ([`HOLD_YES_MS`]), so a click or key press meant for something else when
/// the dialog appears cannot answer it.
pub fn hand_over_folder(language: &str, path: &str, host: &str) -> Confirm {
    let params = Params::from([("host", host.to_owned())]);
    let name = std::path::Path::new(path)
        .file_name()
        .map(|n| texts::isolate_name(&n.to_string_lossy()));
    let place = match name {
        Some(name) => format!("{name}\n{}", texts::isolate_name(path)),
        None => texts::isolate_name(path),
    };
    Confirm {
        hold_yes: true,
        ..question(
            language,
            &[
                filled(language, "handover.confirm.title", &params),
                place,
                filled(language, "handover.confirm.body", &params),
                filled(language, "handover.confirm.origin", &params),
            ],
            "handover.confirm.yes",
            "handover.confirm.no",
        )
    }
}

/// "Reset this folder on all devices?" with its name and how many files disappear (follow-up
/// check N-1), asked before every reset, since it changes the folder on every device.
pub fn reset_folder(language: &str, folder_name: &str, vanishing: u64) -> Confirm {
    let params = Params::from([
        ("folder", folder_name.to_owned()),
        ("count", vanishing.to_string()),
    ]);
    let gone = if vanishing == 0 {
        filled(language, "restore.folder.askNoneGone", &params)
    } else {
        counted(language, "restore.folder.askGone", vanishing, &params)
    };
    question(
        language,
        &[
            filled(language, "restore.folder.ask", &params),
            gone,
            filled(language, "restore.folder.askBody", &params),
        ],
        "restore.folder.confirm",
        "common.cancel",
    )
}

/// "Take over the new ignore list?" for a change another device made that waits here (security
/// review M1), with the folder and the number of files it takes off the sync, or that it takes
/// practically everything.
pub fn ignore_held(language: &str, folder_name: &str, count: u64, everything: bool) -> Confirm {
    let params = Params::from([
        ("folder", folder_name.to_owned()),
        ("count", count.to_string()),
    ]);
    let body = if everything {
        filled(language, "ignoreHeld.askEverything", &params)
    } else {
        counted(language, "ignoreHeld.askBody", count, &params)
    };
    question(
        language,
        &[filled(language, "ignoreHeld.ask", &params), body],
        "ignoreHeld.confirm",
        "common.cancel",
    )
}

/// "Sync {path} again?" when at least `copies` files there differ from the server's: they
/// stay twice, as conflict copies (ADR 0001, amendment "generated directories excluded per
/// device"). Asked only when there are such files.
pub fn include_excluded(language: &str, path: &str, copies: u64) -> Confirm {
    // `fill` isolates every value itself; isolating here as well would turn the marks of the
    // first pass into replacement characters in a right-to-left name.
    let params = Params::from([("path", path.to_owned()), ("count", copies.to_string())]);
    question(
        language,
        &[
            filled(language, "excluded.includeAsk", &params),
            counted(language, "excluded.includeCopies", copies, &params),
        ],
        "excluded.include",
        "common.cancel",
    )
}

/// "Remove old Git data of this folder from the server?" with its size, that the Git folders on
/// the disks stay, and that a device still on version 0.1.0 deletes its own (ADR 0001,
/// amendment "removing old Git data"); the window asks nothing before it.
pub fn remove_old_git(language: &str, folder: &str, bytes: u64) -> Confirm {
    let params = Params::from([
        ("folder", folder.to_owned()),
        ("size", size_text(language, bytes)),
    ]);
    question(
        language,
        &[
            filled(language, "oldGit.ask", &params),
            filled(language, "oldGit.askBody", &params),
            filled(language, "oldGit.askOld", &params),
        ],
        "oldGit.confirm",
        "common.cancel",
    )
}

/// A size as the window's `formatSize` writes it: decimal units, one decimal below 100 and none
/// when it is whole, the language's unit symbols and decimal mark, and a no-break space before
/// the unit.
pub fn size_text(language: &str, bytes: u64) -> String {
    let units: Vec<&str> = texts::text(language, "size.units")
        .unwrap_or("B|kB|MB|GB|TB")
        .split('|')
        .collect();
    let decimal = texts::text(language, "size.decimal").unwrap_or(".");
    let mut unit = 0;
    let mut div: u64 = 1;
    while bytes / div >= 1000 && unit + 1 < units.len() {
        div *= 1000;
        unit += 1;
    }
    let symbol = units.get(unit).copied().unwrap_or("B");
    let (bytes, div) = (u128::from(bytes), u128::from(div));
    let tenths = (bytes * 10 + div / 2) / div;
    let number = if unit == 0 || tenths >= 1000 {
        ((bytes + div / 2) / div).to_string()
    } else if tenths % 10 == 0 {
        (tenths / 10).to_string()
    } else {
        format!("{}{decimal}{}", tenths / 10, tenths % 10)
    };
    format!("{number}\u{a0}{symbol}")
}

/// "Remove these devices from your account?" with their labels
/// ([`recovery_device_label`]), at the end of a recovery (follow-up check N-2).
pub fn recovery_cleanup(language: &str, devices: &[String]) -> Confirm {
    let count = devices.len() as u64;
    let params = Params::from([("count", count.to_string())]);
    let names: Vec<String> = devices
        .iter()
        .map(|name| texts::isolate_name(name))
        .collect();
    question(
        language,
        &[
            counted(language, "recover.cleanup.ask", count, &params),
            names.join("\n"),
            filled(language, "recover.cleanup.askBody", &params),
        ],
        "devices.remove",
        "common.cancel",
    )
}

/// How [`recovery_cleanup`] names a device: its name, or, before the new device joined (the
/// recovery session cannot open the sealed names), "Device, added on {date}" with the local
/// day its add entry was issued.
pub fn recovery_device_label(
    language: &str,
    name: &str,
    added_ms: i64,
    tz_offset_minutes: i32,
) -> String {
    if !name.trim().is_empty() {
        return name.to_owned();
    }
    let params = Params::from([("date", local_date(added_ms, tz_offset_minutes))]);
    filled(language, "recover.cleanup.device", &params)
}

/// The local day of `ms` as `YYYY-MM-DD`: the backend has no locale date format, and this one
/// reads the same in every language.
fn local_date(ms: i64, tz_offset_minutes: i32) -> String {
    const DAY: i64 = 86_400_000;
    let local = ms.saturating_add(i64::from(tz_offset_minutes) * 60_000);
    let (year, month, day) = civil_from_days(local.div_euclid(DAY));
    format!("{year:04}-{month:02}-{day:02}")
}

/// The proleptic Gregorian date of a day count since 1970-01-01 (Howard Hinnant's
/// `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    // Both are in range by construction (1..=31, 1..=12).
    (year, month as u32, day as u32)
}

/// "This name looks like another device's; use it anyway?" when a device is named or renamed
/// (skeleton check of device names).
pub fn look_alike_name(language: &str, name: &str, other: &str) -> Confirm {
    let params = Params::from([("name", name.to_owned()), ("device", other.to_owned())]);
    question(
        language,
        &[filled(language, "devices.lookAlike.question", &params)],
        "devices.lookAlike.yes",
        "common.cancel",
    )
}

/// The button a native question starts on, the one Enter and Space press.
// Only the Windows dialog names both buttons; elsewhere the plugin's dialog decides.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultButton {
    Yes,
    No,
}

/// Every question of this module guards a change a page must not make on its own, most of them
/// destructive (a device removed, a folder deleted everywhere, files deleted, a new server key
/// trusted, a device added). A key press meant for the window, Enter in a field or Space on a
/// button, must never answer one with "yes", so each starts on "no" (security review LOW 1): the
/// person confirms with a click, or with Tab and then Enter.
// Only the Windows dialog sets a default button; macOS and Linux place theirs by slot.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn default_button() -> DefaultButton {
    DefaultButton::No
}

/// The IDs of the two buttons of the Windows question; from 100 on, clear of the common IDs
/// (`IDOK` 1, `IDCANCEL` 2 ...).
#[cfg(any(windows, test))]
const YES_ID: i32 = 100;
#[cfg(any(windows, test))]
const NO_ID: i32 = 101;

/// The Windows ID of `button`.
#[cfg(any(windows, test))]
fn button_id(button: DefaultButton) -> i32 {
    match button {
        DefaultButton::Yes => YES_ID,
        DefaultButton::No => NO_ID,
    }
}

/// Whether the Windows question's answer `button` is "yes"; Escape and the title bar's close
/// button answer `IDCANCEL`, which is "no" like every other value.
#[cfg(any(windows, test))]
fn answered_yes(button: i32) -> bool {
    button == button_id(DefaultButton::Yes)
}

/// Asks `confirm` in a native dialog and waits for the answer; `false` for "no" and for a
/// dialog that could not be shown.
///
/// Windows: a task dialog of its own, so "no" is the default button ([`default_button`]) and a
/// held "yes" stays disabled for a moment; a task dialog that cannot be shown is a "no" (security
/// review N1), never the plugin's dialog, whose first button would be the default. macOS and
/// Linux: the plugin's dialog with the buttons in [`plugin_slots`]; only its own "yes" answers
/// yes ([`plugin_said_yes`]).
pub fn ask(app: &tauri::AppHandle, confirm: Confirm) -> bool {
    let window = tauri::Manager::get_webview_window(app, crate::tray::MAIN_WINDOW);
    #[cfg(windows)]
    {
        let parent = window.as_ref().and_then(|w| w.hwnd().ok()).map(|h| h.0);
        windows_dialog::ask(parent, &confirm).unwrap_or_else(|| {
            eprintln!("hangar-drive: a native question could not be shown; taken as no");
            false
        })
    }
    #[cfg(not(windows))]
    {
        plugin_ask(app, window.as_ref(), confirm)
    }
}

/// The question in the dialog plugin's message box (macOS, Linux).
#[cfg(not(windows))]
fn plugin_ask(
    app: &tauri::AppHandle,
    window: Option<&tauri::WebviewWindow>,
    confirm: Confirm,
) -> bool {
    use tauri_plugin_dialog::{DialogExt as _, MessageDialogButtons, MessageDialogKind};
    let yes = confirm.yes.clone();
    let (ok, cancel) = plugin_slots(&confirm, cfg!(target_os = "macos"));
    let mut dialog = app
        .dialog()
        .message(confirm.message)
        .title(confirm.title)
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(ok, cancel));
    if let Some(window) = window {
        dialog = dialog.parent(window);
    }
    plugin_said_yes(&dialog.blocking_show_with_result(), &yes)
}

/// The labels of the plugin's two slots, (OK, Cancel).
///
/// macOS (`first_is_no`): "no" in the OK slot, so it is the first button of the `NSAlert`, which
/// takes Return, and "yes" stands left of it [UNVERIFIED on a running macOS].
///
/// Linux: "yes" in the OK slot and "no" in the Cancel slot. The reverse order, as on macOS, would
/// turn Escape and closing the window into a "yes": GTK answers both with its delete response,
/// which rfd 0.17 reports as Cancel and tauri-plugin-dialog 2.8 then maps to the label of the
/// Cancel slot (code reading of `rfd/src/backend/gtk3/message_dialog.rs` and the plugin's
/// `desktop.rs`). So Escape and closing say "no" here; which button GTK focuses first, and so
/// what Return answers, the plugin cannot set [UNVERIFIED on a running desktop, security review
/// M2 left open until the Linux build gets a dialog of its own].
#[cfg(any(not(windows), test))]
fn plugin_slots(confirm: &Confirm, first_is_no: bool) -> (String, String) {
    if first_is_no {
        (confirm.no.clone(), confirm.yes.clone())
    } else {
        (confirm.yes.clone(), confirm.no.clone())
    }
}

/// Whether the plugin's answer is the "yes" button itself; every other answer (the "no" button,
/// Escape, a closed or failed dialog) is "no".
#[cfg(any(not(windows), test))]
fn plugin_said_yes(result: &tauri_plugin_dialog::MessageDialogResult, yes: &str) -> bool {
    matches!(result, tauri_plugin_dialog::MessageDialogResult::Custom(chosen) if chosen == yes)
}

/// Whether a held "yes" may be pressed `elapsed_ms` after the dialog appeared.
#[cfg(any(windows, test))]
fn yes_released(elapsed_ms: usize) -> bool {
    elapsed_ms >= HOLD_YES_MS
}

/// The Windows question through `TaskDialogIndirect` (comctl32 6, which the app manifest and
/// the dialog plugin already require), with "no" as its default button.
#[cfg(windows)]
mod windows_dialog {
    use super::{answered_yes, button_id, default_button, yes_released, Confirm, NO_ID, YES_ID};
    use windows_sys::core::HRESULT;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows_sys::Win32::UI::Controls::{
        TaskDialogIndirect, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0, TASKDIALOG_BUTTON,
        TDF_ALLOW_DIALOG_CANCELLATION, TDF_CALLBACK_TIMER, TDF_POSITION_RELATIVE_TO_WINDOW,
        TDF_SIZE_TO_CONTENT, TDM_ENABLE_BUTTON, TDN_CREATED, TDN_TIMER, TD_WARNING_ICON,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    fn enable_yes(hwnd: HWND, enabled: bool) {
        // SAFETY: `hwnd` is the task dialog that called the callback, alive for the call;
        // TDM_ENABLE_BUTTON takes the button ID and a BOOL and touches no memory of ours.
        unsafe {
            SendMessageW(
                hwnd,
                TDM_ENABLE_BUTTON as u32,
                YES_ID as WPARAM,
                LPARAM::from(enabled),
            );
        }
    }

    /// Holds "yes" back: disabled once the dialog exists, enabled by the timer (which ticks about
    /// every 200 ms with the time since the dialog appeared) once [`yes_released`].
    unsafe extern "system" fn hold_yes(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        _lparam: LPARAM,
        _data: isize,
    ) -> HRESULT {
        match message as i32 {
            TDN_CREATED => enable_yes(hwnd, false),
            TDN_TIMER if yes_released(wparam) => enable_yes(hwnd, true),
            _ => {}
        }
        0
    }

    /// The answer, or `None` when the dialog could not be shown.
    pub(super) fn ask(parent: Option<*mut core::ffi::c_void>, confirm: &Confirm) -> Option<bool> {
        let title = wide(&confirm.title);
        let message = wide(&confirm.message);
        let yes = wide(&confirm.yes);
        let no = wide(&confirm.no);
        let buttons = [
            TASKDIALOG_BUTTON {
                nButtonID: YES_ID,
                pszButtonText: yes.as_ptr(),
            },
            TASKDIALOG_BUTTON {
                nButtonID: NO_ID,
                pszButtonText: no.as_ptr(),
            },
        ];
        let mut flags =
            TDF_ALLOW_DIALOG_CANCELLATION | TDF_SIZE_TO_CONTENT | TDF_POSITION_RELATIVE_TO_WINDOW;
        if confirm.hold_yes {
            flags |= TDF_CALLBACK_TIMER;
        }
        let config = TASKDIALOGCONFIG {
            cbSize: core::mem::size_of::<TASKDIALOGCONFIG>() as u32,
            hwndParent: parent.unwrap_or(core::ptr::null_mut()),
            dwFlags: flags,
            pszWindowTitle: title.as_ptr(),
            Anonymous1: TASKDIALOGCONFIG_0 {
                pszMainIcon: TD_WARNING_ICON,
            },
            pszContent: message.as_ptr(),
            cButtons: buttons.len() as u32,
            pButtons: buttons.as_ptr(),
            nDefaultButton: button_id(default_button()),
            pfCallback: if confirm.hold_yes {
                Some(hold_yes)
            } else {
                None
            },
            ..Default::default()
        };
        let mut pressed = 0i32;
        // SAFETY: `config` is fully initialized with its own size; every string it points to
        // (`title`, `message`, `yes`, `no`) and the `buttons` array are NUL-terminated or
        // counted and outlive the call, which returns only when the dialog closed. The callback
        // is a plain function that uses no callback data. The radio button and verification out
        // pointers may be null as the API documents. The parent is the main window's handle or
        // null; the call is modal to it.
        let hr = unsafe {
            TaskDialogIndirect(
                &config,
                &mut pressed,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            )
        };
        (hr >= 0).then(|| answered_yes(pressed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pairing_question_names_the_device_and_the_safety_number() {
        let safety: Vec<String> = (1..=8).map(|i| format!("{i:05}")).collect();
        let c = pairing("de", "Feos Laptop", &safety, None);
        assert!(c.message.contains("„Feos Laptop“"), "{}", c.message);
        assert!(
            c.message.contains("00001  00002  00003  00004\n00005"),
            "{}",
            c.message
        );
        assert_eq!(c.yes, "Ja, gleiche Zahlen, hinzufügen");
        assert_eq!(c.no, "Nein, abbrechen");
        // A spoofing name is isolated (security review L7).
        let c = pairing("en", "x\u{202E}gpj", &safety, None);
        assert!(c.message.contains("\u{2068}x\u{FFFD}gpj\u{2069}"));
        assert!(!c.message.contains("already a device"));
        // A name that looks like one of the account's: the question names that device.
        let c = pairing("de", "L\u{0430}ptop", &safety, Some("Laptop"));
        assert!(
            c.message
                .contains("Es gibt schon ein Gerät, das so heißt: „Laptop“"),
            "{}",
            c.message
        );
    }

    // ADR 0004: a folder another program proposed is asked about with its full path, the
    // server, what syncing keeps and where the request came from.
    #[test]
    fn the_handover_question_names_the_path_the_server_and_the_origin() {
        let path = r"C:\Users\marker\My Project";
        let c = hand_over_folder("de", path, "drive.example");
        assert_eq!(c.title, "Hangar Drive");
        let parts: Vec<&str> = c.message.split("\n\n").collect();
        assert_eq!(parts.len(), 4, "{}", c.message);
        assert_eq!(parts[0], "Diesen Ordner mit Hangar Drive synchronisieren?");
        // The folder's name on its own line, then the full path (security review I1).
        if cfg!(windows) {
            assert_eq!(parts[1], format!("My Project\n{path}"));
        } else {
            assert_eq!(parts[1], format!("C:\\Users\\marker\\My Project\n{path}"));
        }
        assert!(parts[2].contains("drive.example"), "{}", parts[2]);
        assert!(parts[2].contains("Versionen"), "{}", parts[2]);
        assert!(parts[3].contains("außerhalb"), "{}", parts[3]);
        assert_eq!(
            (c.yes.as_str(), c.no.as_str()),
            ("Synchronisieren", "Nicht hinzufügen")
        );
        let c = hand_over_folder("en", "/home/marker/Project", "drive.example");
        assert!(c.message.starts_with(
            "Sync this folder with Hangar Drive?\n\nProject\n/home/marker/Project\n\n"
        ));
        assert_eq!((c.yes.as_str(), c.no.as_str()), ("Sync", "Do not add"));
        // A path cannot reorder the question (security review L7).
        let c = hand_over_folder("en", "/home/x\u{202E}gpj", "drive.example");
        assert!(
            c.message.contains("\u{2068}/home/x\u{FFFD}gpj\u{2069}"),
            "{}",
            c.message
        );
    }

    // Follow-up check N-1, N-2 and the skeleton check: the questions name what they change.
    #[test]
    fn the_follow_up_questions_name_what_they_change() {
        let c = reset_folder("de", "Fotos", 3);
        assert!(
            c.message
                .starts_with("„Fotos“ auf allen Geräten auf diesen Stand zurücksetzen?"),
            "{}",
            c.message
        );
        assert!(
            c.message.contains("verschwinden 3 Dateien"),
            "{}",
            c.message
        );
        assert_eq!(
            (c.yes.as_str(), c.no.as_str()),
            ("Zurücksetzen", "Abbrechen")
        );
        let c = reset_folder("de", "Fotos", 1);
        assert!(c.message.contains("verschwindet 1 Datei,"), "{}", c.message);
        let c = reset_folder("de", "Fotos", 0);
        assert!(c.message.contains("keine Datei"), "{}", c.message);

        let c = recovery_cleanup("de", &["Alter Laptop".to_owned(), "PC".to_owned()]);
        assert!(
            c.message
                .starts_with("2 Geräte aus deinem Konto entfernen?"),
            "{}",
            c.message
        );
        assert!(c.message.contains("Alter Laptop\nPC"), "{}", c.message);
        assert_eq!(c.yes, "Entfernen");
        // A name is isolated, so it cannot reorder the question (security review L7).
        let c = recovery_cleanup("en", &["x\u{202E}gpj".to_owned()]);
        assert!(c.message.starts_with("Remove 1 device"), "{}", c.message);
        assert!(c.message.contains("\u{2068}x\u{FFFD}gpj\u{2069}"));

        // Before the join a device has no name: it is named by the local day it was added.
        // 2026-11-24 23:30 UTC is already the 25th in UTC+1.
        let added = 1_795_563_000_000;
        assert_eq!(
            recovery_device_label("de", "", added, 0),
            "Gerät, hinzugefügt am 2026-11-24"
        );
        assert_eq!(
            recovery_device_label("de", "  ", added, 60),
            "Gerät, hinzugefügt am 2026-11-25"
        );
        assert_eq!(recovery_device_label("de", "PC", added, 0), "PC");
        let c = recovery_cleanup(
            "de",
            &[
                recovery_device_label("de", "", added, 0),
                recovery_device_label("de", "", 0, 0),
            ],
        );
        assert!(
            c.message
                .contains("Gerät, hinzugefügt am 2026-11-24\nGerät, hinzugefügt am 1970-01-01"),
            "{}",
            c.message
        );

        let c = look_alike_name("de", "LAPT0P", "Laptop");
        assert!(
            c.message.contains("„LAPT0P“ sieht aus wie „Laptop“"),
            "{}",
            c.message
        );
        assert_eq!(c.yes, "Trotzdem so nennen");

        for lang in texts::LANGUAGES {
            for c in [
                reset_folder(lang, "F", 0),
                reset_folder(lang, "F", 1),
                reset_folder(lang, "F", 5),
                reset_folder(lang, "F", 22),
                recovery_cleanup(lang, &["A".to_owned()]),
                recovery_cleanup(lang, &["A".to_owned(), "B".to_owned(), "C".to_owned()]),
                recovery_cleanup(lang, &[recovery_device_label(lang, "", 0, 0)]),
                look_alike_name(lang, "N", "D"),
                pairing(lang, "N", &[], Some("D")),
            ] {
                assert!(complete(&c), "{lang}: {c:?}");
            }
        }
    }

    // ADR 0001, generated directories: syncing an excluded directory again names it and how
    // many entries meet on both sides, in every language and plural form.
    #[test]
    fn the_include_question_names_the_directory_and_the_entries_on_both_sides() {
        let c = include_excluded("de", "web/node_modules", 3);
        assert!(
            c.message
                .starts_with("„web/node_modules“ wieder synchronisieren?"),
            "{}",
            c.message
        );
        assert!(
            c.message
                .contains("3 Einträge liegen hier und auf dem Server."),
            "{}",
            c.message
        );
        assert_eq!(
            (c.yes.as_str(), c.no.as_str()),
            ("Wieder synchronisieren", "Abbrechen")
        );
        let c = include_excluded("de", "target", 1);
        assert!(
            c.message
                .contains("1 Eintrag liegt hier und auf dem Server."),
            "{}",
            c.message
        );
        // A name is isolated, so it cannot reorder the question (security review L7), and
        // only once: a right-to-left name shows as written, without replacement characters.
        let c = include_excluded("en", "x\u{202E}gpj", 2);
        assert!(
            c.message.contains("\u{2068}x\u{FFFD}gpj\u{2069}"),
            "{}",
            c.message
        );
        let c = include_excluded("en", "\u{5E4}\u{5E8}\u{5D5}\u{5D9}\u{5E7}\u{5D8}", 2);
        assert!(
            c.message
                .contains("\u{2068}\u{5E4}\u{5E8}\u{5D5}\u{5D9}\u{5E7}\u{5D8}\u{2069}"),
            "{}",
            c.message
        );
        assert!(!c.message.contains('\u{FFFD}'), "{}", c.message);
        for lang in texts::LANGUAGES {
            for copies in [1, 2, 5, 22] {
                let c = include_excluded(lang, "target", copies);
                assert!(complete(&c), "{lang}: {c:?}");
            }
        }
    }

    #[test]
    fn removing_old_git_data_names_the_folder_the_size_and_the_old_devices() {
        let c = remove_old_git("de", "Projekte", 1_480_000_000);
        assert!(
            c.message
                .starts_with("Alte Git-Daten von „Projekte“ vom Server entfernen?"),
            "{}",
            c.message
        );
        assert!(
            c.message.contains(
                "Hangar Drive 0.1.0 hat die versteckten .git-Ordner dieses Ordners mit auf den \
                 Server geladen, zusammen bis zu 1,5\u{a0}GB."
            ),
            "{}",
            c.message
        );
        assert!(
            c.message.contains(
                "Deine Dateien bleiben überall, wie sie sind, und auf Geräten mit Version 0.2 \
                 oder neuer auch die .git-Ordner."
            ),
            "{}",
            c.message
        );
        assert!(
            c.message.contains(
                "Ein Gerät, auf dem noch Hangar Drive 0.1.0 läuft, verschiebt dabei seine \
                 .git-Ordner in den Papierkorb."
            ),
            "{}",
            c.message
        );
        assert!(
            c.message.contains("die Mindestversion 0.2.0 setzen"),
            "{}",
            c.message
        );
        assert_eq!(
            (c.yes.as_str(), c.no.as_str()),
            ("Vom Server entfernen", "Abbrechen")
        );
        let c = remove_old_git("en", "x\u{202E}gpj", 12_000);
        assert!(
            c.message.contains("\u{2068}x\u{FFFD}gpj\u{2069}"),
            "{}",
            c.message
        );
        assert!(
            c.message.contains("up to 12\u{a0}kB in all"),
            "{}",
            c.message
        );
        // Every language names the product, both versions and the minimum the operator can set.
        for lang in texts::LANGUAGES {
            let c = remove_old_git(lang, "Docs", 3_400_000);
            assert!(complete(&c), "{lang}: {c:?}");
            for version in ["Hangar Drive 0.1.0", "0.2", "0.2.0", ".git"] {
                assert!(c.message.contains(version), "{lang}: {}", c.message);
            }
        }
        // Japanese writes its parentheses full width, as everywhere else in its texts.
        let c = remove_old_git("ja", "Docs", 3_400_000);
        assert!(
            c.message.contains("（合計で最大 3.4\u{a0}MB）"),
            "{}",
            c.message
        );
    }

    #[test]
    fn sizes_read_as_in_the_window() {
        assert_eq!(size_text("en", 0), "0\u{a0}B");
        assert_eq!(size_text("en", 999), "999\u{a0}B");
        assert_eq!(size_text("en", 1_000), "1\u{a0}kB");
        assert_eq!(size_text("en", 1_250), "1.3\u{a0}kB");
        assert_eq!(size_text("de", 1_250), "1,3\u{a0}kB");
        assert_eq!(size_text("en", 99_940), "99.9\u{a0}kB");
        assert_eq!(size_text("en", 123_456_789), "123\u{a0}MB");
        assert_eq!(size_text("fr", 2_500_000_000), "2,5\u{a0}Go");
        assert_eq!(size_text("ru", 7_000_000_000_000), "7\u{a0}ТБ");
        assert_eq!(size_text("en", u64::MAX), "18446744\u{a0}TB");
    }

    #[test]
    fn local_dates_follow_the_gregorian_calendar() {
        assert_eq!(local_date(0, 0), "1970-01-01");
        assert_eq!(local_date(951_825_600_000, 0), "2000-02-29");
        assert_eq!(local_date(-3_600_000, 0), "1969-12-31");
        assert_eq!(local_date(-3_600_000, 120), "1970-01-01");
        assert_eq!(local_date(1_795_651_200_000, -1), "2026-11-25");
    }

    #[test]
    fn the_delete_question_names_the_folder_and_the_days_to_bring_it_back() {
        let c = delete_everywhere("en", "Photos", 30);
        assert!(c.message.contains("Photos"), "{}", c.message);
        assert!(c.message.contains("For 30 days"), "{}", c.message);
        assert!(!c.message.contains('{'));
        assert!(!c.yes.is_empty() && !c.no.is_empty());
        let c = delete_everywhere("de", "Fotos", 1);
        assert!(c.message.contains("1 Tag lang"), "{}", c.message);
        for lang in texts::LANGUAGES {
            let c = delete_everywhere(lang, "Photos", 30);
            assert!(
                c.message.contains("30") && !c.message.contains('{'),
                "{lang}: {}",
                c.message
            );
        }
    }

    #[test]
    fn the_server_question_shows_the_server_number() {
        let number: Vec<String> = (1..=6).map(|i| format!("{i:05}")).collect();
        let c = server_number("de", &number);
        assert!(
            c.message.starts_with("Servernummer vergleichen"),
            "{}",
            c.message
        );
        assert!(
            c.message
                .contains("00001  00002  00003\n00004  00005  00006"),
            "{}",
            c.message
        );
        assert_eq!(c.yes, "Ja, gleiche Zahlen, verbinden");
        assert_eq!(c.no, "Nein, nicht verbinden");
    }

    /// Whether a question is complete: no placeholder left, both buttons named.
    fn complete(c: &Confirm) -> bool {
        !c.message.contains('{') && !c.yes.is_empty() && !c.no.is_empty() && c.yes != "OK"
    }

    // Security review M4: every destructive action asks natively, with what the backend knows.
    #[test]
    fn the_new_questions_name_what_they_change() {
        let c = remove_device("de", "Alter Laptop");
        assert!(
            c.message.starts_with("„Alter Laptop“ entfernen?"),
            "{}",
            c.message
        );
        assert!(c.message.contains("Verloren oder gestohlen?"));
        assert_eq!((c.yes.as_str(), c.no.as_str()), ("Entfernen", "Abbrechen"));

        let c = disconnect("de", true);
        assert!(
            c.message.contains("Das ist dein einziges Gerät."),
            "{}",
            c.message
        );
        assert_eq!(c.yes, "Trotzdem trennen");
        let c = disconnect("de", false);
        assert!(!c.message.contains("einziges"));
        assert_eq!(c.yes, "Dieses Gerät trennen");

        let c = reset("de");
        assert!(c.message.starts_with("Dieses Gerät wirklich zurücksetzen?"));
        assert!(
            c.message.contains("Hangar Drive hört hier auf"),
            "{}",
            c.message
        );
        assert_eq!(c.yes, "Zurücksetzen");

        let c = renew_code("en", true);
        assert!(
            c.message.contains("The old one stops working"),
            "{}",
            c.message
        );
        // Without a valid code there is no old one to speak of.
        let c = renew_code("de", false);
        assert!(!c.message.contains("ersetzt den alten"), "{}", c.message);
        assert!(
            c.message
                .contains("Für dein Konto gilt gerade kein Wiederherstellungscode."),
            "{}",
            c.message
        );
        assert_eq!(c.yes, "Neuen Code übernehmen");

        let c = reset_discarding_recovery("de");
        assert!(
            c.message
                .starts_with("Wiederherstellung verwerfen und zurücksetzen?"),
            "{}",
            c.message
        );
        assert!(
            c.message.contains("nie mehr an dein Konto"),
            "{}",
            c.message
        );
        assert_eq!(c.yes, "Trotzdem zurücksetzen");
        assert_eq!(c.no, "Abbrechen");

        let c = reanchor("de", "Fotos", true);
        assert!(
            c.message.starts_with("„Fotos“ fortsetzen?"),
            "{}",
            c.message
        );
        assert_eq!(c.yes, "Fortsetzen");
        let c = reanchor("de", "Fotos", false);
        assert!(c.message.contains("Ohne zweites Gerät"), "{}", c.message);
        assert_eq!(c.yes, "Ohne Vergleich fortsetzen");

        let c = accept_heads("de", "Fotos", &["Alter Laptop".to_owned()]);
        assert!(c.message.contains("von „Alter Laptop“"), "{}", c.message);
        assert_eq!(c.yes, "Übernehmen");
        let c = accept_heads("en", "Photos", &["A".to_owned(), "B".to_owned()]);
        assert!(c.message.contains("from 2 devices"), "{}", c.message);

        let c = mass_delete("de", "Fotos", 342);
        assert!(
            c.message.starts_with("342 Dateien gelöscht"),
            "{}",
            c.message
        );
        assert!(c.message.contains("In „Fotos“ wurden 342 Dateien"));
        assert_eq!(c.yes, "Ja, löschen");

        let c = incoming_delete("de", "Fotos", 342);
        assert!(
            c.message
                .starts_with("342 Dateien in „Fotos“ auch hier löschen?"),
            "{}",
            c.message
        );
        assert!(c.message.contains("Papierkorb"), "{}", c.message);
        assert_eq!(c.yes, "Ja, hier löschen");
        assert_eq!(c.no, "Abbrechen");
        let c = incoming_delete("ru", "F", 102);
        assert!(c.message.contains("102 файла"), "{}", c.message);

        let c = suspicious_continue("de", "Fotos", 25);
        assert!(
            c.message
                .starts_with("25 Dateien aus „Fotos“ an deine anderen Geräte senden?"),
            "{}",
            c.message
        );
        assert_eq!(c.yes, "Ja, senden");
        assert_eq!(c.no, "Abbrechen");
        let c = suspicious_revert("de", "Fotos", 25);
        assert!(
            c.message
                .starts_with("25 Dateien in „Fotos“ vom Server zurückholen?"),
            "{}",
            c.message
        );
        assert!(c.message.contains("Papierkorb"), "{}", c.message);
        assert_eq!(c.yes, "Ja, zurückholen");
        assert_eq!(c.no, "Abbrechen");
        let c = suspicious_revert("pl", "F", 3);
        assert!(c.message.contains("3 pliki"), "{}", c.message);

        let c = autostart_off("de");
        assert!(c.message.contains("Hangar Drive"), "{}", c.message);

        let c = install_update("en", "0.2.0");
        assert!(c.message.contains("0.2.0"), "{}", c.message);

        let c = join_folder("de", "C:\\Users\\x\\Fotos", "Fotos", 214, "drive.example");
        assert!(c.message.contains("214 Dateien"), "{}", c.message);
        assert!(c.message.contains("C:\\Users\\x\\Fotos"));
        assert!(c.message.contains("drive.example"));
        assert_eq!(c.yes, "Zusammenführen");
        assert_eq!(c.no, "Anderen Ordner wählen");

        // The first folder of a new account: the place, the number in its plural form and the
        // server; "no" only cancels.
        let c = first_folder("de", "C:\\Users\\x\\Hangar Drive", 1, "drive.example");
        assert!(c.message.contains("1 Datei"), "{}", c.message);
        assert!(c.message.contains("C:\\Users\\x\\Hangar Drive"));
        assert!(c.message.contains("drive.example"));
        assert_eq!(c.yes, "Hochladen");
        assert_eq!(c.no, "Abbrechen");
        let c = first_folder("ru", "/home/x/Hangar Drive", 5, "h");
        assert!(c.message.contains("5 файлов"), "{}", c.message);

        for lang in texts::LANGUAGES {
            for c in [
                remove_device(lang, "X"),
                disconnect(lang, true),
                disconnect(lang, false),
                reset(lang),
                renew_code(lang, true),
                renew_code(lang, false),
                reset_discarding_recovery(lang),
                reanchor(lang, "F", true),
                reanchor(lang, "F", false),
                accept_heads(lang, "F", &["X".to_owned()]),
                accept_heads(lang, "F", &[]),
                mass_delete(lang, "F", 3),
                incoming_delete(lang, "F", 1),
                incoming_delete(lang, "F", 120),
                suspicious_continue(lang, "F", 1),
                suspicious_continue(lang, "F", 25),
                suspicious_revert(lang, "F", 1),
                suspicious_revert(lang, "F", 25),
                autostart_off(lang),
                install_update(lang, "1.0.0"),
                removal_reported(lang),
                join_folder(lang, "/home/x/F", "F", 2, "h"),
                first_folder(lang, "/home/x/F", 1, "h"),
                first_folder(lang, "/home/x/F", 2, "h"),
            ] {
                assert!(complete(&c), "{lang}: {c:?}");
            }
        }
    }

    #[test]
    fn every_language_has_the_confirmation_texts() {
        for lang in texts::LANGUAGES {
            for key in [
                "pair.confirm.title",
                "pair.confirm.body",
                "pair.confirm.yes",
                "pair.confirm.no",
                "folder.delete.title",
                "folder.delete.confirm",
                "common.cancel",
                "heads.title",
                "server.fix.compareTitle",
                "server.number.label",
                "server.fix.yes",
                "server.fix.no",
                "handover.confirm.title",
                "handover.confirm.body",
                "handover.confirm.origin",
                "handover.confirm.yes",
                "handover.confirm.no",
            ] {
                assert!(
                    texts::TEXTS.iter().any(|(l, k, _)| *l == lang && *k == key),
                    "{lang} {key}"
                );
            }
            assert!(
                texts::plural(lang, "folder.delete.body", 30).is_some(),
                "{lang} folder.delete.body"
            );
        }
    }
}

#[cfg(test)]
mod default_button_tests {
    use super::*;

    // Security review LOW 1: Enter or Space on a native question answers "no"; only the "yes"
    // button itself says yes, Escape and closing the dialog say no.
    #[test]
    fn a_key_press_never_confirms() {
        assert_eq!(default_button(), DefaultButton::No);
        assert_eq!(button_id(default_button()), NO_ID);
        assert_ne!(button_id(DefaultButton::Yes), button_id(DefaultButton::No));
        assert!(answered_yes(button_id(DefaultButton::Yes)));
        assert!(!answered_yes(button_id(default_button())));
        // IDCANCEL (Escape, the close button) and a failed dialog's 0.
        for other in [0, 1, 2, 6, 7] {
            assert!(!answered_yes(other), "{other}");
        }
    }

    // The Windows question is the app's own task dialog, not the plugin's, whose first button
    // ("yes") would be the default; a task dialog that cannot be shown is a "no" and never falls
    // back to the plugin's (security review N1).
    #[test]
    fn windows_asks_in_its_own_task_dialog_and_fails_closed() {
        let source = include_str!("confirm.rs");
        let ask = &source[source.find("pub fn ask(").unwrap()..];
        let ask = &ask[..ask.find("\n}\n").unwrap()];
        let windows =
            &ask[ask.find("#[cfg(windows)]").unwrap()..ask.find("#[cfg(not(windows))]").unwrap()];
        assert!(windows.contains("windows_dialog::ask(parent, &confirm).unwrap_or_else("));
        assert!(windows.contains("false"));
        assert!(!windows.contains("plugin_ask"), "{windows}");
        assert!(source.contains("nDefaultButton: button_id(default_button())"));
    }

    // Security review M2: only the plugin's own "yes" answers yes; Escape, closing and a failed
    // dialog say no. macOS puts "no" first; Linux keeps "no" in the Cancel slot, which Escape and
    // closing the window report.
    #[test]
    fn the_plugin_dialog_says_yes_only_for_its_yes_button() {
        use tauri_plugin_dialog::MessageDialogResult;
        let c = reset("en");
        assert_eq!(plugin_slots(&c, true), (c.no.clone(), c.yes.clone()));
        assert_eq!(plugin_slots(&c, false), (c.yes.clone(), c.no.clone()));
        assert!(plugin_said_yes(
            &MessageDialogResult::Custom(c.yes.clone()),
            &c.yes
        ));
        for other in [
            MessageDialogResult::Custom(c.no.clone()),
            MessageDialogResult::Ok,
            MessageDialogResult::Yes,
            MessageDialogResult::Cancel,
            MessageDialogResult::No,
        ] {
            assert!(!plugin_said_yes(&other, &c.yes), "{other:?}");
        }
        // On Linux the Cancel slot, where Escape and closing land, holds "no".
        let (_, cancel) = plugin_slots(&c, false);
        assert_eq!(cancel, c.no);
    }

    // Security review N3: only the question something outside the app can raise holds its "yes"
    // back, for one second.
    #[test]
    fn only_the_handover_question_holds_its_yes_back() {
        assert!(hand_over_folder("en", "/home/marker/Project", "drive.example").hold_yes);
        assert!(!reset("en").hold_yes);
        assert!(!delete_everywhere("en", "Docs", 30).hold_yes);
        assert!(!pairing("en", "Laptop", &[], None).hold_yes);
        assert!(!server_number("en", &[]).hold_yes);
        assert!(!yes_released(0));
        assert!(!yes_released(HOLD_YES_MS - 1));
        assert!(yes_released(HOLD_YES_MS));
        assert!(yes_released(HOLD_YES_MS * 5));
    }
}
