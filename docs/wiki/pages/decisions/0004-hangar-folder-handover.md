---
title: "ADR 0004: Folder handover from Hangar (add-folder link and public folder list)"
type: decision
status: accepted
superseded_by:
tags: [hangar, deep-link, security, contract, windows, macos, linux]
sources: []
created: 2026-11-28
updated: 2026-11-28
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
  decoded path is UTF-8 of at most 4096 bytes, with no control characters and no invisible
  formatting characters (bidi controls, zero width characters, the byte order mark, line
  separators).
- **Local and absolute**: on Windows a drive path `X:\...` (or `X:/...`) only, so no UNC share,
  no `\\?\` or `\\.\` path, no drive-relative or root-relative path, no colon after the drive
  (alternate data streams), none of `<>"|?*`, no reserved device name, no empty part and no part
  that Windows would rewrite (`.`, `..`, a trailing dot or space). On macOS and Linux a path with
  one leading `/` and no `.`, `..` or empty part. A malformed link is dropped and logged; the
  person sees nothing, since there is nothing to decide.
- **Same checks as the picker**: the path is canonicalized; it must exist and be a directory, a
  canonical path on a network share is refused as `network`, and the engine's `check_folder`
  (root, system folders, other clouds, nesting, no access) runs on the canonical path. The
  canonical path, without the Windows verbatim prefix, is what the question shows and what is
  stored.
- **Always a native question** (`confirm::hand_over_folder`): the product name as title, then
  "Sync this folder with Hangar Drive?", the full canonical path, what syncing does (encrypted to
  the person's server, named by its host, earlier versions kept) and that the request came from
  outside the app. Default button "no" like every question there. A dialog that cannot be shown
  counts as "no". Nothing is ever added without a "yes", and the engine checks the root once more
  as it adds it.
- **Notices instead of questions** (event `folderHandover` to the window, shown over the setup as
  over the main window): `notSetUp` when the device has no account (no yes or no, "set up Hangar
  Drive first"), `alreadySynced` when the folder is a synced folder or lies in one, `refused`
  with the picker's reasons and texts, `failed` when adding failed after a yes. A notice that comes
  before the window listens (a start through the link) waits for the window's first snapshot.
- **No storm**: at most one proposal is open at a time; others are dropped while it is checked
  or asked about. After a proposal that added nothing (a "no", a notice, an early end) further
  proposals are dropped for 30 seconds (`handover::COOLDOWN`).
- **Start through the link**: the same flow runs once the engine is ready.

The link cannot add a folder without the person, cannot name a folder the picker would refuse,
cannot reach the window or any command, and carries nothing back to the sender. It can show the
person a question (at most one at a time, and one per 30 seconds after a refusal) and bring the
window to the front.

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
- Written atomically (a temporary file in the same folder, then a rename), at start and on every
  change of the folder list or a state, but only when the content without `updated` changed; the
  content of the file found at start counts, so a start with the same folders writes nothing. A
  failed write is logged and tried again with the next snapshot; it never disturbs the app.
- Readable by the owner only: on Unix the folder is 0700 and the file 0600. On Windows the
  folder inherits the profile's ACL in `%LOCALAPPDATA%` (the user, SYSTEM, administrators).

**Deliberate decision of the owner:** the file makes the list of synced paths readable for every
process of the same user. A process of the same user can read the folders themselves anyway, and
the threat model does not defend against malware running as the user; the paths and names were
already in the index next to it. Other users of the computer cannot read the file.

## Consequences
- Hangar proposes a folder with one link and reads one file; neither side needs a listener.
- A malicious page can make the window come forward and ask once per 30 seconds; the person has to
  say yes to a question that names the folder and says the request came from outside.
- The path between the question and the add can change (a folder replaced by a link); the
  engine's root check at the add refuses what the rules refuse, and a folder that still passes is
  one the picker would accept too (residual risk, as for the picker).
- Network shares reached through a mapped drive letter are refused only if `canonicalize` reports
  them as a UNC path.

> [!question] Unverified
> That `std::fs::canonicalize` on a mapped network drive letter returns `\\?\UNC\server\share\...`
> on Windows 10 and 11 is not measured here. If it returns the drive letter, such a folder reaches
> the engine's checks like a picked one.

## Evidence
- Code: `src-tauri/src/handover.rs` (parsing, gate, notices), `src-tauri/src/commands.rs`
  (`hand_over_folder`), `src-tauri/src/confirm.rs` (`hand_over_folder`),
  `src-tauri/src/public_folders.rs` (file), `src-tauri/src/lib.rs` (`propose_folder`),
  `src/main/HandoverNoticeDialog.tsx` (notices).
- Tests: `handover::tests` (many malformed links, one open proposal, the pause, held notices),
  `commands::tests::a_proposed_folder_*` (not set up, yes and no, already synced, refused),
  `public_folders::tests` (format, atomic replacement, only on change, failed write),
  `src/App.test.tsx` ("a proposed folder"), `src/backend/tauri/tauriBackend.test.ts`.
