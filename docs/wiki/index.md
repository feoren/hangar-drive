# Index

Catalog of all wiki pages. Updated on every ingest.

## Overview
- [[overview]]: state of knowledge, open risks and questions (sources: 17, updated: 2026-12-25)

## Decisions
- [[0001-foundation]]: scope, non-goals, sync model (one head per folder, merge commits, conflict rules, change feed), server, end-to-end encryption, backup, restore and quota rules, name policy and synced file types of version 1, performance under load, share links (sources: 20, updated: 2026-12-25)
- [[0002-version-scheme]]: version scheme X.Y.Z-B of the Hangar family, internal X.Y.Z+B, build number from the commit count, the code carries the upcoming version, changelog and version tests, signed updates and their delivery through the public GitHub release, the manual release checklist (sources: 3, updated: 2026-12-25)
- [[0004-hangar-folder-handover]]: folder handover from Hangar: the `hangar-drive://add-folder` link (strict parsing, same checks as the picker, always a native question, one open proposal and a pause), the public folder list `public/folders.json` (contract `drive-folders 1`, written atomically and only on change, readable by the same user by the owner's decision); Hangar's side read against it, two mismatches (place of the list on Linux, invisible characters) (sources: 0, updated: 2026-11-29)

## Syntheses
- [[ux-concept]]: UX concept of the desktop app: setup in three steps, pairing, tray states, main window, problems, restore, devices, settings, accessibility and the full UI copy in German and English (sources: 3, updated: 2026-12-17)

## Platforms
- [[windows-explorer-integration]]: Explorer context menu (classic verbs with `AppliesTo`, the modern menu with a sparse package and signing) and status icons (overlay slots, Cloud Files); step 0 built (sources: 3, updated: 2026-12-03)
- [[windows-metered-and-power]]: detecting metered networks, battery and energy saver in an unpackaged app, with the chosen APIs and features (sources: 1, updated: 2026-11-29)

## Components
_None yet._

## Sources
- [[cfapi-explorer-research]]: Cloud Files API, Rust support, Explorer integration and engine impact; recommended order 0 to 3 (sources: 0, updated: 2026-12-03)
- [[shell-verb-appliesto-docs]]: static shell verbs, AppliesTo and AQS operators from learn.microsoft.com (sources: 0, updated: 2026-12-03)
- [[command-latency-measurement]]: own measurement of command waits on the engine thread while 184,000 files are prepared, before and after the resumable scan, on Windows 11 (sources: 0, updated: 2026-12-01)
- [[stepwise-planning-measurement]]: own measurement of command waits while 184,000 files are prepared, before and after the plan, identification and new local tree made in steps, and of the index's batch writes, on Windows 11 (sources: 3, updated: 2026-12-04)
- [[stepwise-planning-remeasurement]]: second run of the command latency measurement with the plan made in steps by the acceptance review (184,000 files, longest wait 386 ms), on Windows 11 (sources: 1, updated: 2026-12-04)
- [[staged-upload-latency-measurement]]: own measurement of command waits while a first upload of 40,000 files commits in stages, before and after the stage and the head's reachable set were kept across passes, on Windows 11 (sources: 0, updated: 2026-12-25)
- [[scan-ids-and-job-memory-measurement]]: own measurement of the stored tree's pieces by item ID layout and of the memory a job's tree copies take at 1,000,000 files, on Windows 11 (sources: 1, updated: 2026-12-04)
- [[llm-wiki-pattern]]: Karpathy's LLM Wiki idea file, the pattern this wiki follows (sources: 0, updated: 2026-11-26)
- [[merge-collision-benchmark]]: own measurement of the merge's and the executor's collision handling before and after the linear time fix (unchanged folders, case variants, joins, new files, up to 262,144 entries) on Windows 11 (sources: 0, updated: 2026-11-26)
- [[recycle-bin-measurement]]: own measurement of `IFileOperation` recycling (plain, verbatim and long paths, a subst drive) and of file IDs through `ReplaceFileW` on Windows 11 (sources: 0, updated: 2026-11-26)
- [[sync-prior-art-research]]: prior art (Syncthing, Seafile, Nextcloud, Dropbox Nucleus and others), `notify`, chunking, placeholders, storage and transport, Windows pitfalls, ransomware protection (sources: 0, updated: 2026-11-26)
- [[sync-throughput-follow-up-measurement]]: own follow-up measurement after the review: hashing small files without clearing a 4 MiB buffer per file, reopening every 64 MiB, preparing 20,000 files, on Windows 11 (sources: 0, updated: 2026-11-30)
- [[sync-throughput-measurement]]: own measurement of a first sync against the real server on localhost: hashing, walk, uploads, several folders, 20,000 and 184,000 files, on Windows 11 (sources: 0, updated: 2026-11-30)
- [[tauri-nsis-uninstall-code-reading]]: code reading of the Tauri NSIS template (tauri-cli 2.12.6) on upgrade and uninstall, `/UPDATE`, the "delete app data" box, custom language files, and a makensis harness run of the hook (sources: 0, updated: 2026-11-26)
- [[tauri-version-handling-code-reading]]: code reading of Tauri's NSIS file version and the updater's version comparison with build metadata (sources: 0, updated: 2026-11-26)
- [[upload-group-commit-measurement]]: own measurement of the server's uploads per second with 1, 4, 8 and 16 at once before and after the group commit, on Windows 11 and WSL2 (sources: 1, updated: 2026-12-03)
- [[intake-log-measurement]]: own measurement of the server's uploads per second before and after the log of small uploads, on Windows 11, WSL2 and a disk with 40 ms per flush (ext4, btrfs), with the cost of settling and of a start (sources: 1, updated: 2026-12-24)
- [[threat-model-and-crypto-design]]: threat model per attacker, key hierarchy, object and commit formats, rollback protection, retention, pairing, recovery, reuse options, risks (sources: 0, updated: 2026-11-26)
- [[transfer-responsiveness-measurement]]: own measurement of command latency during hanging uploads, live progress snapshots, parallel against serial downloads and the check of part files on Windows 11, and the Linux run of the sync crate in Docker (sources: 0, updated: 2026-11-28)
- [[unix-inode-reuse-measurement]]: own measurement of inode reuse, birth time and ctime on overlayfs, tmpfs and a 9p bind mount in Docker, and of the replace test with and without the birth time (sources: 0, updated: 2026-11-26)
- [[upload-width-measurement]]: own measurement of a first sync before and after up to 16 small uploads at once, server data on a disk with 40 ms per flush (btrfs, ext4) (sources: 1, updated: 2026-12-25)
- [[version-number-wikipedia]]: German Wikipedia "Versionsnummer": major, minor, revision, build number, reset rules, major version 0 (sources: 0, updated: 2026-11-26)
- [[webcrypto-browser-docs]]: AES-GCM as the only AEAD of the WebCrypto standard, ChaCha20-Poly1305 as a proposal, and the secure context rule, from MDN, W3C and WICG (sources: 0, updated: 2026-12-25)
- [[webcrypto-share-vectors-measurement]]: own measurement: the share link vectors opened with the WebCrypto of Node 26, on Windows 11 (sources: 0, updated: 2026-12-25)
- [[windows-system-state-measurement]]: own measurement of network cost, power state and registered shell extensions in an unpackaged process on Windows 11 build 26300 (sources: 0, updated: 2026-11-29)
