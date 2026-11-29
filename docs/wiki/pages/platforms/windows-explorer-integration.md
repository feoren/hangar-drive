---
title: "Windows: Explorer context menu and status icons"
type: platform
tags: [windows, explorer, context-menu, overlays, cloud-files, signing]
sources: ["[[windows-system-state-measurement]]"]
created: 2026-11-29
updated: 2026-11-29
---

# Windows: Explorer context menu and status icons

For the Explorer integration on the board (ADR 0001, section 2 and amendment 2026-11-29).

## Classic context menu (no signing, no package, no admin rights)

- Static verbs under `HKCU\Software\Classes\*\shell\<verb>`, `Directory\shell\<verb>` and
  optionally `Directory\Background\shell\<verb>`.
- `AppliesTo` takes Advanced Query Syntax on fast properties, in canonical form with `AND`, `OR`
  and `NOT` in capitals (learn.microsoft.com, "Creating Shortcut Menu Handlers", 2025-07). Per
  sync folder: `(System.ItemPathDisplay:~<"C:\...\Folder\" OR System.ItemPathDisplay:="C:\...\Folder")`;
  the trailing backslash keeps "Folder 2" out, quotes inside are doubled.
- Verbs without COM do not show for more than 15 (Document) or 100 (Player) selected items
  (same page).
- Windows 11 shows classic verbs only under "Show more options" (also Shift+F10)
  (Windows developer blog, 2021-07-19).

> [!question] Unverified
> `System.ItemPathDisplay` with the prefix operator `~<` in `AppliesTo`; the longest value; Unicode,
> localised folder names, network drives and `subst`.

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
   Windows 11 shows them under "Show more options".
2. The modern menu only together with real code signing (sparse package and `IExplorerCommand`
   in one step).
3. No overlay handlers; the status stays in the window and the tray.

## Sources

- learn.microsoft.com: "Creating Shortcut Menu Handlers", "Advanced Query Syntax", "Add a File
  Explorer context menu command" (2026-07-16), "Grant package identity manually" (2026-10-03),
  KB3106961 (archived), `CF_CONVERT_FLAGS`, `CfSetInSyncState`
- devblogs.microsoft.com/oldnewthing, 2013-02-07 (AppliesTo) and 2019-03-13 (overlay slots)
- blogs.windows.com/windowsdeveloper, 2021-07-19
