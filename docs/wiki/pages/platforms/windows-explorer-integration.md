---
title: "Windows: Explorer context menu and status icons"
type: platform
tags: [windows, explorer, context-menu, overlays, cloud-files, signing]
sources: ["[[windows-system-state-measurement]]", "[[shell-verb-appliesto-docs]]", "[[cfapi-explorer-research]]"]
created: 2026-11-29
updated: 2026-12-03
---

# Windows: Explorer context menu and status icons

For the Explorer integration on the board (ADR 0001, section 2 and amendment 2026-11-29).

## Classic context menu (no signing, no package, no admin rights)

- Static verbs under `HKCU\Software\Classes\*\shell\<verb>`, `Directory\shell\<verb>` and
  optionally `Directory\Background\shell\<verb>`.
- `AppliesTo` takes Advanced Query Syntax on fast properties, in canonical form with `AND`, `OR`
  and `NOT` in capitals; `AND` and `OR` bind from left to right, values compare without regard
  to case, `:=` is "equal" and `:~<` "starts with" ([[shell-verb-appliesto-docs]]). Per sync
  folder: `(System.ItemPathDisplay:="C:\...\Folder" OR System.ItemPathDisplay:~<"C:\...\Folder\")`;
  the trailing backslash keeps "Folder 2" out. How a quote inside a value is escaped is not
  documented; Windows paths hold none.
- Verbs without COM do not show for more than 15 (Document) or 100 (Player) selected items
  (same page).
- Windows 11 shows classic verbs only under "Show more options" (also Shift+F10)
  (Windows developer blog, 2021-07-19).

> [!question] Unverified
> Whether `System.ItemPathDisplay` is a fast property for the file system folder, so that
> `AppliesTo` sees it at all; the longest value; localised folder names (Explorer may show
> "Dokumente" for `Documents`), network drives and `subst`. Checked only by hand in Explorer
> (steps below).

## Built: step 0 (2026-12-03)

- `src-tauri/src/explorer/`: `menu.rs` turns the folder list into the wanted keys (pure),
  `registry.rs` compares them with what is there and rewrites the three verb keys only on a
  difference, then sends `SHChangeNotify(SHCNE_ASSOCCHANGED)`; `args.rs` checks what Explorer
  passes in.
- Keys below `HKCU\Software\Classes`: `*\shell\HangarDrive.Show`,
  `*\shell\HangarDrive.Versions`, `Directory\shell\HangarDrive.Show`, each with `MUIVerb`
  (text in the app's language, rewritten on a language change), `Icon` (the program),
  `AppliesTo`, `MultiSelectModel=Single` and `command` = `"<program>" --explorer-show "%1"`
  (`--explorer-versions` for the second verb).
- The condition names each folder as the engine keeps it and its canonical form (a mapped drive
  or other letter case still matches). Written at start, on every change of the folder list and
  of the language; removed when no folder is left and by the uninstaller
  (`src-tauri/windows/hooks.nsh`, not on an update). A worker of its own writes, the newest
  input wins, and after a failed write it waits a minute before the next try. A program path
  with `"` or `%` gets no entries (a `%` would become a parameter of the command line). Before a
  verb's tree is removed, every key on the way and below is opened with `REG_OPTION_OPEN_LINK`;
  a registry link stops the removal, since `RegDeleteTreeW` would follow it.
- Debug builds never write the keys: they share the app identifier with the installed app, keep
  their folders apart (`%LOCALAPPDATA%\Hangar Drive\dev\`) and would overwrite the installed
  app's verbs with ones that start the development build and name its test folders.
- The running app gets the arguments through the single-instance plugin (`WM_COPYDATA`), which
  any program of the same user can send, so they are untrusted: exactly one known switch and
  one path, at most 4096 bytes, no control or invisible characters, an absolute drive or UNC
  path without `.`, `..`, device names or wildcard characters, inside a synced folder before and
  after the path is made canonical (a junction out of the folder is refused). "Inside" folds
  only ASCII letters: a Unicode fold would take the Kelvin sign U+212A for `k` (also U+212B,
  U+2126), which NTFS keeps apart, and so touch a sibling folder. Arguments are read without
  assuming Unicode (`args_os`); one that is not Unicode is refused. The window gets only the
  folder's id and the relative path, and while a dialog is open the request waits for it to
  close; nothing is run, opened or changed.

### Checks only possible by hand

Install a release build, then in Explorer: a file and a folder in a synced folder show the
verbs (Windows 11: "Show more options"); a sibling `Folder 2` and a folder outside do not; paths
with spaces and umlauts; several synced folders; a network drive and a `subst` drive; switching
the app's language changes the texts; uninstalling removes them.

## Modern Windows 11 menu

Needs a COM DLL with `IExplorerCommand` (a fast `GetState`, `ECS_HIDDEN` in place of
`AppliesTo`), a manifest with `windows.comServer` and `desktop4:FileExplorerContextMenus`, and for
an unpackaged app a package with external location (sparse package, from 19041), registered with
`Add-AppxPackage -ExternalLocation` (learn.microsoft.com, "Grant package identity manually",
2026-10-03). End user machines need a production certificate. A self-signed one works only after
importing it into `Cert:\CurrentUser\TrustedPeople`, which plants a trust anchor on other people's
machines: rejected on security grounds (a conclusion, not a source).

## Status icons (overlays)

- 15 overlay slots, 4 taken by the system, 11 left; OneDrive registers 5 (KB3106961, archived).
  That slots go by registry order is reported only by secondary sources.
- Overlay handlers do not run below folders bound to the Cloud Files API.
- A handler is an in-process DLL in explorer.exe and in every process with a file dialog;
  `IsMemberOf` runs per icon, so a crash or hang hits Explorer.
- Cloud Files status icons exist only for placeholders in a registered sync root
  (`CfConvertToPlaceholder` converts in place), which brings back the minifilter ADR 0001
  excludes.
- This machine has only the two system overlays ([[windows-system-state-measurement]]).

## Choice for Hangar Drive

1. First the classic HKCU verbs with `AppliesTo` per sync folder, rewritten by the backend when
   the folders change and removed by the NSIS uninstall hook; the app says honestly that
   Windows 11 shows them under "Show more options". Built (see above).
2. The modern menu only together with real code signing (sparse package and `IExplorerCommand`
   in one step).
3. No overlay handlers; the status stays in the window and the tray. Status icons in Explorer
   only through a Cloud Files sync root, planned in steps after a spike
   ([[cfapi-explorer-research]], amendment of 2026-12-03 in [[0001-foundation]]).

## Sources

- learn.microsoft.com: "Creating Shortcut Menu Handlers", "Advanced Query Syntax", "Add a File
  Explorer context menu command" (2026-07-16), "Grant package identity manually" (2026-10-03),
  KB3106961 (archived), `CF_CONVERT_FLAGS`, `CfSetInSyncState`
- devblogs.microsoft.com/oldnewthing, 2013-02-07 (AppliesTo) and 2019-03-13 (overlay slots)
- blogs.windows.com/windowsdeveloper, 2021-07-19
