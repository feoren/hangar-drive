---
title: Cloud Files API, Rust support and Explorer integration (research)
type: source
tags: [windows, cloud-files, cfapi, placeholders, explorer, context-menu, overlays, rust, research]
sources: []
raw: raw/2026-12-03-cfapi-explorer-research.md
url:
retrieved: 2026-12-03
created: 2026-12-03
updated: 2026-12-03
---

# Cloud Files API, Rust support and Explorer integration (research)

Read-only research for the Explorer integration: what the Windows Cloud Files API (cfapi) needs,
how Rust reaches it, what status icons and context menus cost, what the engine would have to
change, and in which order to build it. Sources are learn.microsoft.com (cfapi reference, "Build
a cloud file sync engine", the Cloud File API FAQ on Microsoft Q&A), Nextcloud Desktop's source,
`cloud-filter-rs` and the project's own code. Statements the research could not back are marked
there as unverified or as an assessment, and stay so here.

## Key points

- **Platform:** cfapi and `Windows.Storage.Provider` exist from Windows 10 1709 on, desktop apps
  only, NTFS only, through the minifilter `cldflt.sys`. Placeholders are reparse points of about
  1 KB.
- **Registration:** `CfRegisterSyncRoot` (Win32) or `StorageProviderSyncRootManager.Register`
  (WinRT); the FAQ calls them alternatives. Unpackaged apps must call `Unregister` on uninstall.
  The shell reads sync roots from HKLM; whether registration works from a non-elevated,
  unpackaged process is unverified and needs a spike. No source says cfapi itself needs package
  identity; manifest features (custom state handler, `desktop3:CloudFiles` menus, the Windows 11
  `IExplorerCommand` menu) do.
- **Hydration:** `FETCH_DATA` callbacks on thread-pool threads, a fixed 60 s timeout per request,
  random offsets under the progressive policy. Content edits and new local files are not
  reported by cfapi; a watcher is still needed. Safe-save by other programs removes the
  placeholder.
- **Known faults:** batch placeholder creation can corrupt metadata (error 363) on some builds;
  `CreateFileMapping` hydrates a whole file; virus scanners can hydrate; a stopped provider makes
  placeholders unopenable (0x8007016A); a crash can leave a sync root registered.
- **Rust:** `cloud-filter` 0.1.0 (MIT, one maintainer, "experimental", breaking releases). The
  `windows` crate the project already uses has the `Win32_Storage_CloudFilters` and
  `Storage_Provider` features; the research recommends it plus `cloud-filter-rs` as reading
  material (an assessment).
- **Status icons:** automatic only for placeholders in a registered sync root; custom states
  (conflict, error) need an in-process COM DLL. Overlay handlers do not run below a sync root and
  need HKLM, which the per-user installer cannot write.
- **Context menu:** the classic HKCU verbs with `AppliesTo` need no admin, no signing and no DLL;
  Windows 11 shows them under "Show more options".
- **Engine impact:** today every reparse point, other providers' placeholders included, is "never
  synced" (`crates/hangar-drive-sync/src/ports.rs`, `localfs/windows.rs`, `folder.rs`). Status
  icons need a per-item local state, a scan that accepts cloud placeholders, hashing that never
  reads a dehydrated file, and a "fetch one file by ID" path for real on-demand files.
- **Recommended order:** 0. classic context menu; 1. a cfapi spike (one to two weeks); 2. a
  "status symbols" mode without dehydration (four to six weeks); 3. real files on demand (three
  to four months), only after step 2 proves stable. macOS and Linux are separate projects.

## Significance for Hangar Drive

Step 0 is built (see [[windows-explorer-integration]] and the amendment of 2026-12-03 in
[[0001-foundation]]). Steps 1 to 3 touch the ADR 0001 non-goal "no placeholders" and the reparse
rule, and need the owner's decisions listed in that amendment before any work starts.
