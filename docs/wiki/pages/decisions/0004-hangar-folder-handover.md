---
title: "ADR 0004: Folder handover from Hangar (add-folder link and public folder list)"
type: decision
status: accepted
superseded_by:
tags: [hangar, deep-link, security, contract, windows, macos, linux]
sources: []
created: 2026-11-28
updated: 2026-11-29
---

# ADR 0004: Folder handover from Hangar

## Context
Hangar, the sister app, works on project folders. The owner wants two things from Hangar Drive:
Hangar hands a project folder over to be synced, and Hangar shows which folders Hangar Drive
already syncs. Both apps run as the same user on the same device. Hangar builds against this
contract already, so the names below are fixed.

Constraints from the existing design:
- The window never hands a path to a command; folders come from the backend's own dialog behind a
  token (security review L2), and every sync root passes the root check (ADR 0001, security
  review M4).
- A `hangar-drive://` link can be fired by any web page the person visits; the browser at most
  asks once whether to open the app.
- Changes a page must not make on its own are confirmed in a native dialog whose default button
  is "no" (security review LOW 1, `src-tauri/src/confirm.rs`).

## Options
| Question | Options | Choice |
| --- | --- | --- |
| How Hangar proposes a folder | a local socket or named pipe with its own authentication; a file Hangar writes for Drive to pick up; the existing `hangar-drive://` link scheme | the link: already registered on every platform, no listener to secure, and a proposal is harmless once the person confirms every one natively |
| Who decides | the window (a dialog in the page, a token like the picker's); the backend alone | the backend: the path never enters the WebView, so a compromised page can neither read nor replay it |
| How Hangar learns the synced folders | a command over a local socket; a file | a file: no listener, readable without Drive running, written only on change |

## Decision

### The link (what it can and cannot do)
`hangar-drive://add-folder?path=<percent-encoded absolute path>` proposes one folder. It is only
a proposal:
- **Strict form** (`src-tauri/src/handover.rs`, `parse`): at most 12,320 characters, exactly one
  query parameter `path`, no fragment, no other parameter. The value is percent-encoded printable
  ASCII; a raw `+` is refused (form encoding reads it as a space), so a sender writes `%2B`. The
  decoded path is UTF-8 of at most 4096 bytes, with no control character, no format character
  (Unicode Cf: bidi controls, zero width characters, the soft hyphen, the byte order mark, tag
  characters), no space separator but the plain space (Zs: no-break space, U+2000 to U+200A,
  the ideographic space ...), no line or paragraph separator, no variation selector and no Hangul
  filler.
- **Local and absolute**: on Windows a drive path `X:\...` (or `X:/...`) only, so no UNC share,
  no `\\?\` or `\\.\` path, no drive-relative or root-relative path, no colon after the drive
  (alternate data streams), none of `<>"|?*`, no reserved device name (`CON`, `NUL`, `COM1`,
  `CONIN$`, `CONOUT$` ...), no empty part and no part that Windows would rewrite (`.`, `..`, a
  trailing dot or space). On macOS and Linux a path with one leading `/` and no `.`, `..` or
  empty part. A malformed link is dropped and logged; the person sees nothing, since there is
  nothing to decide.
- **Same checks as the picker**: the path is canonicalized; it must exist and be a directory. A
  path that does not resolve or names a file is the notice `missing` (only a path this user may
  not read is `noAccess`). A
  canonical path on a network share is refused as `network`, and so is a verbatim path whose rest
  is not a drive path `X:\` (a volume GUID path, for example). The engine's `check_folder` (root,
  system folders, other clouds, nesting, no access) runs on the canonical path. The canonical
  path, without the Windows verbatim prefix, is what the question shows and what is stored.
- **Stricter than the picker** (security review M1, `handover::guarded`): a link never offers a
  folder with a name starting with `.` anywhere in its canonical path (`.ssh`, `.aws`, `.gnupg`,
  `~/.config`, `~/.local`), a direct child of the home folder (`Documents`, `Desktop`,
  `Downloads`), or, on Windows, a folder that is hidden or a system folder itself or below such a
  folder inside the profile (`AppData`; a folder whose attributes cannot be read counts as
  marked). The window says so (`guarded`) and that the person can add the folder in the app
  itself, where the picker keeps its own rules.
- **Always a native question** (`confirm::hand_over_folder`): the product name as title, then
  "Sync this folder with Hangar Drive?", the folder's name on a line of its own above the full
  canonical path, what syncing does (encrypted to the person's server, named by its host, earlier
  versions kept) and that the request came from outside the app. Default button "no" like every
  question there. On Windows the "yes" button is disabled for the first second
  (`HOLD_YES_MS`, `TDN_CREATED` disables it, `TDN_TIMER` enables it), so a click or key press
  meant for something else cannot answer it. A dialog that cannot be shown counts as "no"; on
  Windows the app's own task dialog never falls back to the plugin's dialog (security review N1).
  Nothing is ever added without a "yes", and the engine checks the root once more as it adds it.
- **Notices instead of questions** (event `folderHandover` to the window, shown over the setup as
  over the main window): `notSetUp` when the device has no account (no yes or no, "set up Hangar
  Drive first"), `missing` when no folder exists at the path (check in the program that proposed
  it), `alreadySynced` when the folder is a synced folder or lies in one, `refused` with the
  picker's reasons and texts, `guarded` for the folders above, `failed` when adding failed after
  a yes (nothing was added, the files are untouched, add the folder in the app). A notice that
  comes before the window listens (a start through the link) waits for the window's first
  snapshot.
- **Through the deep link plugin**: the plugin hands the link over as a parsed `Url`, and the
  app reads it back with `as_str()`. That round trip keeps percent escapes (`%20`, `%2B`, UTF-8
  escapes) as they are and escapes raw spaces and non-ASCII characters itself, so `parse` finds
  the same path (test `an_add_folder_link_survives_the_url_parser_of_the_plugin` in
  `src-tauri/src/lib.rs`, with tauri 2.12's re-exported `url::Url`).
- **No storm** (`handover::Gate`, security review N2): at most one proposal is open at a time;
  others are dropped while it is checked or asked about. After each proposal in a row that added
  nothing (a "no", a notice, an early end) further proposals are dropped for 30 seconds, then
  2 minutes, then 10 minutes (`handover::PAUSES`); after the fourth, every further proposal is
  dropped until the app starts again. An added folder resets the count.
- **Start through the link**: the same flow runs once the engine is ready.

The link cannot add a folder without the person, cannot name a folder the picker would refuse or
a hidden or main folder of the home folder, cannot reach the window or any command, and carries
nothing back to the sender. It can show the person a question (at most one at a time, at most
four in a row without an added folder until the next start) and bring the window to the front.

> [!warning] Linux question order
> On Linux the plugin's dialog keeps "yes" in its OK slot and "no" in its Cancel slot. Reversing
> them as on macOS would make Escape and closing the dialog answer "yes": GTK reports both as its
> delete response, rfd 0.17 turns that into Cancel and tauri-plugin-dialog 2.8 maps Cancel to the
> label of the Cancel slot (conclusion from reading `rfd/src/backend/gtk3/message_dialog.rs` and
> the plugin's `desktop.rs`). Which button GTK focuses first, and so what Return answers, the
> plugin cannot set; security review M2 stays open for Linux until the Linux build gets a dialog
> of its own with "no" as the default response.

### The public folder list
`<local config>/Hangar Drive/public/folders.json` (the folder of `index.sqlite3`; a development
build uses `dev/public/`), exactly:

```json
{"contract":"drive-folders 1","appVersion":"X.Y.Z","updated":1795651200123,"setUp":true,
 "folders":[{"path":"C:\\Users\\me\\Project","name":"Project","state":"active"}]}
```

- `contract` names the format and its major version. A reader refuses any other value. A change
  that removes, renames or retypes a field is `drive-folders 2`; Hangar Drive does not add fields
  within version 1 either, so a reader may reject unknown fields.
- `appVersion` is X.Y.Z without build metadata, `updated` the write time in milliseconds since
  the epoch, `setUp` whether the device has an account. Without one (never set up, disconnected,
  reset) `setUp` is `false` and `folders` is empty.
- `state` is `active` (up to date, uploading, downloading), `paused` (the folder or all of the
  sync paused) or `stopped` (waiting for the person), from the snapshot model by the pure function
  `public_folders::public_state`.
- No IDs, no server address, no secrets, nothing else.
- Written atomically (a temporary file in the same folder, created anew after any leftover is
  removed, on Unix exclusively with `O_NOFOLLOW`, then a rename), at start and on every
  change of the folder list or a state, but only when the content without `updated` changed; the
  content of the file found at start counts, so a start with the same folders writes nothing. A
  failed write is logged and tried again with the next snapshot; it never disturbs the app.
- Readable by the owner only: on Unix the folder is 0700 and the file 0600. On Windows the
  folder inherits the profile's ACL in `%LOCALAPPDATA%` (the user, SYSTEM, administrators).

**Deliberate decision of the owner:** the file makes the list of synced paths readable for every
process of the same user. A process of the same user can read the folders themselves anyway, and
the threat model does not defend against malware running as the user; the paths and names were
already in the index next to it. Other users of the computer cannot read the file.

**Never a permission:** `folders.json` is information for display, never proof of anything. Any
process of the same user can write or forge it, so no program, Hangar Drive included, may treat
its content as a permission or as a reason to skip a question.

## Consequences
- Hangar proposes a folder with one link and reads one file; neither side needs a listener.
- A malicious page can make the window come forward and ask at most four times in a row (with
  pauses of 30 seconds, 2 and 10 minutes between) before the app drops every further proposal
  until it starts again; the person has to say yes to a question that names the folder and says
  the request came from outside.
- The path between the question and the add can change (a folder replaced by a link); the
  engine's root check at the add refuses what the rules refuse, and a folder that still passes is
  one the picker would accept too (residual risk, as for the picker).
- Network shares reached through a mapped drive letter are refused: on Windows 11 a mapped drive
  `M:\` canonicalizes to `\\?\UNC\<host>\<share>`, which `local_form` refuses as `network`.

> [!question] Unverified
> The mapped drive result was reported by the security review (2026-11-28), but no measurement
> record exists under `raw/` (command, Windows build, output). Until one is filed, treat it as
> unverified; `local_form` refuses `\\?\UNC\` either way, so only the claim about what a mapped
> drive resolves to is open.
- On Linux, Return in the question may answer "yes" (see the warning above); Escape and closing
  answer "no". The one second hold of "yes" exists on Windows only.

## Evidence
- Code: `src-tauri/src/handover.rs` (parsing, gate, notices), `src-tauri/src/commands.rs`
  (`hand_over_folder`), `src-tauri/src/confirm.rs` (`hand_over_folder`),
  `src-tauri/src/public_folders.rs` (file), `src-tauri/src/lib.rs` (`propose_folder`),
  `src/main/HandoverNoticeDialog.tsx` (notices).
- Tests: `handover::tests` (many malformed links, invisible characters, verbatim paths, the
  guarded folders, hidden folders on Windows, one open proposal, the growing pauses, held
  notices), `commands::tests::a_proposed_folder_*` and `a_hidden_or_main_folder_is_never_offered`
  (not set up, yes and no, already synced, refused, guarded), `confirm::tests` and
  `default_button_tests` (the question, the held "yes", the plugin's slots, fail closed),
  `public_folders::tests` (format, atomic replacement, a planted link on Unix, only on change,
  failed write), `src/App.test.tsx` ("a proposed folder"),
  `src/backend/tauri/tauriBackend.test.ts`.
- Security review of the handover, 2026-11-28: findings M1, M2, N1 to N4, I1, I3 and the mapped
  drive measurement, recorded in this page.

## Amendment 2026-11-29: the sender's side and two mismatches
Hangar has built its side (its ADR 0024): "Back up with Hangar Drive ..." in the session menu and
on each project card, the link built in its backend, the marks read from `folders.json` whenever
its window comes back to the front. Reading Hangar's code against this page (read only) showed
that Hangar Drive needs nothing new for the handover, and two places where the sides differ.

- **Nothing to add on this side.** The link handler, the registration, the question, the notices
  and the list are in place. Whether a folder is synced already reaches Hangar twice: through
  `folders.json` (a project folder inside a listed folder counts as in it) and, should a link
  come anyway, through the notice `alreadySynced`. A reply channel to the sender would add a
  listener without a gain, so there is none.
- **Registration.** A release build registers the scheme on every start (`register_all`, Windows
  and Linux). tauri-plugin-deep-link 2.6.3 writes
  `HKCU\Software\Classes\hangar-drive\shell\open\command` as `"<exe>" "%1"`, the form Hangar
  accepts, and on Linux a desktop entry made the default through `xdg-mime` (code reading of the
  plugin's `lib.rs`, `register`). A start with the link reaches the flow only when the link is
  the program's one and only argument (`handle_cli_arguments` skips a start with more): on the
  first start through `get_current`, on a later one through the single instance plugin's
  `deep-link` feature. Hangar hands it over with exactly that one argument: on Windows it starts
  the program with the link alone, on Linux `xdg-open` runs the desktop entry's
  `Exec="<exe>" %u`, which gives one argument as well. On macOS the link comes as an open URL
  event, not as an argument (`on_open_url`), so the rule does not apply there.
- **Mismatch 1, the place of the list on Linux.** `folders.json` lies next to the index, below
  `dirs::config_local_dir()`: `%LOCALAPPDATA%` on Windows, `~/Library/Application Support` on
  macOS, `$XDG_CONFIG_HOME` or `~/.config` on Linux (dirs 7.0.0, `lin.rs`, `mac.rs`). Hangar
  reads it below `dirs::data_local_dir()`, the same folder on Windows and macOS but
  `$XDG_DATA_HOME` or `~/.local/share` on Linux, so on Linux Hangar would never find the list and
  never offer Hangar Drive. The place stays (moving it would move the index of every
  installation); Hangar reads `config_local_dir`. The test
  `the_folder_list_lies_where_the_contract_says` (`src-tauri/src/lib.rs`) pins the place.
- **Mismatch 2, invisible characters.** `parse` refuses a path with a format character, a space
  other than the plain one, a line or paragraph separator, a variation selector, the combining
  grapheme joiner or a Hangul filler (`handover::invisible`, see above), and a malformed link is
  dropped without a word. Hangar checks control characters only, so a project whose canonical
  path holds, say, a no-break space would get the offer and the click would do nothing. Hangar
  mirrors the rule. Hangar Drive stays silent on such a link: a link that does not parse names
  no folder the person could decide on.
- **The sender's encoding.** Hangar escapes every byte outside the RFC 3986 unreserved set as
  upper case `%XX`. The test `a_link_encoded_as_hangar_encodes_it_names_the_same_folder`
  (`src-tauri/src/lib.rs`) runs that encoding with `#`, `&`, `=`, `%` and the other reserved
  characters through the plugin's URL parser and `parse` and gets the same folder back.

Evidence: `src-tauri/src/lib.rs` (the two tests), tauri-plugin-deep-link 2.6.3
(`handle_cli_arguments`, `register`), dirs 7.0.0, Hangar's ADR 0024 and its
`src-tauri/src/hangar_drive.rs` (`folders_file`, `parts`), read on 2026-11-29.
