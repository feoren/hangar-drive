---
title: Overview
type: overview
tags: []
sources: ["[[llm-wiki-pattern]]", "[[sync-prior-art-research]]", "[[threat-model-and-crypto-design]]", "[[version-number-wikipedia]]", "[[tauri-version-handling-code-reading]]", "[[tauri-nsis-uninstall-code-reading]]", "[[transfer-responsiveness-measurement]]", "[[sync-throughput-measurement]]", "[[sync-throughput-follow-up-measurement]]", "[[upload-group-commit-measurement]]", "[[intake-log-measurement]]", "[[upload-width-measurement]]", "[[shell-verb-appliesto-docs]]", "[[cfapi-explorer-research]]", "[[webcrypto-browser-docs]]", "[[webcrypto-share-vectors-measurement]]", "[[staged-upload-latency-measurement]]"]
created: 2026-11-25
updated: 2026-12-25
---

# Overview

Hangar Drive keeps folders in sync across devices through a self-hosted server that also keeps
every version as a backup, end-to-end encrypted. The foundation is decided in [[0001-foundation]]:
central server, plain folders, fixed 4 MiB chunks with keyed IDs, an encrypted tree, a signed
commit DAG per folder with one head on the server and merge commits made by devices, retention
that only the operator sets, and an account quota that counts only live data.

## State of knowledge
- Prior art, change detection, placeholders, storage, transport and Windows pitfalls:
  [[sync-prior-art-research]].
- Threat model, key hierarchy, formats, backup rules and reuse of the sister app's crypto:
  [[threat-model-and-crypto-design]].
- Version scheme X.Y.Z-B and how Tauri treats build metadata: [[0002-version-scheme]],
  [[version-number-wikipedia]], [[tauri-version-handling-code-reading]].
- Windows installer on upgrade and uninstall: the device keys go only with the ticked "delete app
  data" box, [[tauri-nsis-uninstall-code-reading]] and the amendment in [[0001-foundation]].
- Responsiveness under load: transfers on detached lanes, commands that interrupt a pass,
  parallel downloads in parts with a check before they land, live progress, the HTTP client's
  limits and the server's writer queue: amendment "transfers that never hold the engine thread"
  in [[0001-foundation]], measured in [[transfer-responsiveness-measurement]]. An intermediate
  commit of a first upload that a command cuts is kept and gone on with (2026-12-25, longest
  wait 4.4 s to 454 ms at 40,000 files, [[staged-upload-latency-measurement]]).
- Throughput of a first sync: hashing through one open file on up to eight workers, waiting
  files carried over between passes, hashing time in proportion to the walk; the server's
  upload rate limit and its flush per stored object decide a whole first sync, not the number
  of client engines: amendment "sync throughput and several engines" in [[0001-foundation]],
  measured in [[sync-throughput-measurement]] and [[sync-throughput-follow-up-measurement]].
  Since then the server commits the rows of uploads that arrive together in one transaction
  (1.4 to 1.5 times the uploads a second at 8 and 16 at once on Windows, a quarter more at 16
  on WSL2, a single upload unchanged): amendment "uploads committed together", measured in
  [[upload-group-commit-measurement]]. Small uploads also share the flush of a log: on a disk
  with 40 ms per flush, 4 uploads at once store 31 objects a second instead of 11 on ext4 and 16
  instead of 9 on btrfs: amendment "small uploads share a log", measured in
  [[intake-log-measurement]].
  Since 2026-12-25 the app sends up to 16 small objects at once (4 large ones): a first sync
  of 600 small files takes 23.6 instead of 72.3 s on btrfs with 40 ms per flush: amendment
  "more small uploads at once", measured in [[upload-width-measurement]].
- Share links for single files: format and protocol are fixed, server, page and app are not built.
  The browser's own AES-GCM opens them ([[webcrypto-browser-docs]], checked with Node 26 only in
  [[webcrypto-share-vectors-measurement]]): amendment "share links, format and protocol" in
  [[0001-foundation]].
- Explorer integration on Windows: step 0 is built, classic per-user context menu verbs ("Show
  in Hangar Drive", "Earlier versions") limited to the synced folders by `AppliesTo`, with
  the arguments Explorer passes treated as untrusted ([[windows-explorer-integration]],
  [[shell-verb-appliesto-docs]]). Status icons and files on demand need a Cloud Files sync root;
  a spike and the owner's decisions come first (amendment of 2026-12-03 in [[0001-foundation]],
  [[cfapi-explorer-research]]). Whether the verbs show at all is checked only by hand in Explorer.

## Open risks
- The protocol is built by hand and not reviewed externally; the review blocks the first release.
- One compromised device can read everything and lock out the others (inherent).
- A server can freeze a folder's state without being detected unless devices compare state.
- The single head per folder, its merge rules, the kept commit bodies, the change feed and the
  quota rules are conclusions of [[0001-foundation]], not taken from the sources; they need the
  external review.
- The installer flow (upgrade, downgrade, uninstall with and without the tick) is verified only
  in a makensis harness, not with a real installer; it is a manual check of the release checklist
  in [[0002-version-scheme]].
- Transfer speed is measured against the in-memory server with simulated delays and, for
  uploads, against the real server on `localhost` ([[sync-throughput-measurement]]); downloads,
  and any transfer over a real network, a reverse proxy or a NAS disk, are not measured yet.
- Recovery sheets of version 3 are accepted with no end planned and bind no server, and the
  recovery screen does not set them apart from version 4; the detection of files that look
  encrypted is a heuristic with known gaps. Both are listed in [[0001-foundation]] (amendments
  "recovery sheet version 4" and "suspicious local changes").

## Open questions
> [!question] Unverified
> - `notify` on Windows under bulk copies of 100k files (buffer overflow, rename pairing).
> - Minimum Rust version of the dependency set (raised to 1.91 with `notify` 9, unmeasured).
> - nginx defaults that affect 4 MiB uploads and long-lived SSE connections.
