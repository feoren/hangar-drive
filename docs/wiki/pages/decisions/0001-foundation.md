---
title: "ADR 0001: Foundation: scope, sync model, server and encryption"
type: decision
tags: [scope, sync, server, backup, e2e, crypto, architecture, merge, restore, quota, performance, ignore-file]
sources: ["[[sync-prior-art-research]]", "[[threat-model-and-crypto-design]]", "[[unix-inode-reuse-measurement]]", "[[tauri-nsis-uninstall-code-reading]]", "[[merge-collision-benchmark]]", "[[transfer-responsiveness-measurement]]", "[[sync-throughput-measurement]]", "[[sync-throughput-follow-up-measurement]]", "[[command-latency-measurement]]", "[[upload-group-commit-measurement]]", "[[intake-log-measurement]]", "[[upload-width-measurement]]", "[[cfapi-explorer-research]]", "[[shell-verb-appliesto-docs]]", "[[stepwise-planning-measurement]]", "[[stepwise-planning-remeasurement]]", "[[scan-ids-and-job-memory-measurement]]", "[[webcrypto-browser-docs]]", "[[webcrypto-share-vectors-measurement]]", "[[staged-upload-latency-measurement]]"]
status: accepted
superseded_by:
created: 2026-11-26
updated: 2026-12-25
---

# ADR 0001: Foundation

## Context

Hangar Drive is meant to be a self-hosted alternative to OneDrive or Google Drive. A desktop app
keeps chosen folders in sync across devices through the user's own server. The server runs in
Docker, distributes changes to every connected client and keeps every version as a backup for
a retention window that only the operator sets.
Everything is end-to-end encrypted, so the server stores only data it cannot read.

The repository already holds the skeleton: a Tauri 2 app, the protocol crate
`hangar-drive-protocol` and an axum server that answers `/api/v1/health`, in one Cargo workspace.
This ADR fixes what version 1 is and the architecture every later change builds on. It is based
on two reports from 2026-11-26: [[sync-prior-art-research]] and [[threat-model-and-crypto-design]].

Statements marked "conclusion" are decisions of this ADR that the two reports do not cover; they
are reasoned here and are part of the external review (see Consequences).

## Options

| Area | Options considered | Chosen |
| --- | --- | --- |
| Topology | peer to peer (Syncthing); central server (Seafile, Dropbox) | central server: only it can be the backup ([[sync-prior-art-research]], section 1) |
| Local integration | placeholders / files on demand (cfapi, File Provider, FUSE); plain folders | plain folders: no production-ready Rust crate, cfapi has open OS bugs, File Provider is outside Tauri's build |
| Chunking | FastCDC about 1 MiB average; fixed 4 MiB | fixed 4 MiB (see "Contradiction" below) |
| Dedup across users | convergent encryption; keyed IDs per folder | keyed IDs per folder and key generation: convergent encryption allows confirmation attacks |
| Crypto code | extend the sister app's team crypto crate directly (A); shared core plus `hangar-drive-crypto` (B); age (C); Cryptomator (D); MLS (E) | B ([[threat-model-and-crypto-design]], section 6.3) |
| Heads per folder | several heads on the server, merged later by any device ([[threat-model-and-crypto-design]], section 3.4); exactly one head, compare-and-swap, merge commits made by the device whose swap failed | one head (section 3, "One head per folder") |
| Push channel | WebSocket; SSE; polling | SSE that carries only "the account sequence is now N", polling as fallback |
| Uploads | tus; IETF resumable uploads draft; content-addressed chunks | content-addressed chunks, resumable per chunk for free |

> [!warning] Contradiction
> [[sync-prior-art-research]] proposes FastCDC v2020 (min 256 KiB, average 1 MiB, max 4 MiB) for
> dedup of files edited in the middle. [[threat-model-and-crypto-design]] shows that CDC
> boundaries leak content and that keyed CDC in Borg, restic, Tarsnap, Bupstash and Duplicacy was
> broken (Truong et al. 2025). Version 1 takes fixed 4 MiB chunks; a provably secure keyed CDC can
> follow after its own review, as a new object format version.

## Decision

### 1. Scope of version 1

- **Users:** one person with several own devices. The server operator may be a different person
  (family, small office), so a curious operator is an attacker from day one.
- **Formats are ready for sharing:** every object names its folder and key generation, folder
  keys are independent of account epochs, every write is signed per device. Sharing folders with
  other people is a later version and must not need re-encryption.
- **Platforms:** Windows 10 1809+ and 11 first; macOS 13+ and Linux follow (project profile).
- **License:** MIT for app, protocol crate and server.

### 2. Non-goals of version 1

- Peer-to-peer sync and LAN sync without the server.
- Placeholders or files on demand. Item states and a "fetch one file by ID" API stay reserved
  for later.
- Sharing between people and teams.
- Web or mobile access that decrypts on the server.
- Collaborative editing or automatic merging of file contents.
- Syncing NTFS alternate data streams, extended attributes or ACLs.
- Syncing symbolic links, junctions and other reparse points, hardlink identity, FIFOs, sockets
  and device nodes (section 7).
- Syncing permissions other than the execute flag, owners, and Windows file attributes such as
  hidden, system and read-only (section 7).
- User-defined ignore patterns; the built-in list of section 7 applies.
- Network drives as sync roots (no reliable change events).
- Content-defined chunking.

### 3. Architecture

- **One repository, one Cargo workspace:**
  - `src-tauri` is the app.
  - `crates/hangar-drive-protocol` holds wire types and the protocol version.
  - `crates/hangar-drive-crypto` will hold the file crypto layer.
  - `server` is the sync server with its Docker image.

  App and server share the protocol and are released together.
- **Sync core in the app:** modeled on Dropbox Nucleus. It uses stable item IDs and three trees
  (remote, local, synced), and moves are first-class operations, never delete plus add. A
  single deterministic control loop keeps file system, network and clock behind traits. Seeded
  simulation tests check convergence, termination and the absence of data loss from the first
  line of sync code.
  - **Offline:** the sync core works without the server. Local changes collect in the local tree
    against the synced tree; no commit is made while the server cannot be reached. On
    reconnecting, the device pulls the change feed and the folder deltas, then publishes and
    merges as in "One head per folder" below, however long it was offline (conclusion).
- **Change detection:** `notify` is only the trigger, and a periodic full scan is the truth.
  - The full scan runs hourly, and at once after an overflow or rescan event.
  - A local SQLite index holds size, mtime and file ID, and a file is rehashed only on a
    mismatch.
- **Server:**
  - **Storage:** encrypted objects on the file system behind a storage trait. S3 can come later
    through `object_store`.
  - **Metadata:** SQLite through `sqlx` with `sqlite-bundled` and `migrate`, the same stack as
    the sister relay server.
  - **API:**
    - Objects are stored and addressed per account and folder, because their IDs are keyed per
      folder; every call checks that the session's account owns the folder.
    - `POST /objects/missing` asks which object IDs the server lacks.
    - `PUT /objects/{id}` uploads one object; it is idempotent. The account quota and the
      device upload budget are checked here (section 5, "Quota and retained storage").
    - An atomic commit call names the head it expects and carries the new head, at most one
      side commit and their reference deltas. Its rules are in "One head per folder" below. It
      refuses a commit whose reference delta names an object the server does not hold.
    - A folder delta pull returns every commit after a folder cursor, using a monotonic
      sequence per folder.
      - **Unknown folder** (conclusion, finding E2E-2): a folder the account holds nothing of
        yet (no object, no commit; also one purged for good) has the empty chain, sequence 0
        and no commits, never `NotFound`. A new folder pulls before its first upload, and the
        in-memory server the engine is tested against answers the same. Folder IDs are random
        and looked up per account, so the answer tells nothing about another account's folders
        (no IDOR). Test `objects_and_folders_of_another_account_are_out_of_reach`.
    - An account change feed returns every account level change after an account cursor,
      using a monotonic sequence per account ("Change feed" below).
    - **Pairing slots** (conclusion, server security review M2): `PUT /pairing/{id}` reserves
      a slot under the pairing ID of an offer, with the inviting device's session, at most four
      open slots per account; `POST /pairing/{id}` without a session fills only a reserved,
      empty slot, once; `GET /pairing/{id}` reads it, only from the reserving account. Without
      the reservation anyone could create slots under invented IDs until the server's slot
      limit refused every real pairing (section 4, "Pairing").
      `DELETE /pairing/{id}` (`ApiCall::ClosePairing`, conclusion, finding E2E-6) deletes the
      slot with its request, only of the reserving account and idempotent; the inviting device
      calls it once the person accepted or declined. A slot nobody closes is deleted when it
      expires, by the next reservation and by the housekeeping of the collection job.
    - The commit call checks its reference deltas as sets in one transaction (server security
      review M4), and at most a few commits and record writes, whose bodies are held in
      memory, are worked on at once (`HANGAR_DRIVE_HEAVY_REQUESTS`, default 4). One account
      holds at most half of these slots (at least one) and is refused beyond its share at once,
      so an account that sends its bodies slowly cannot stall every other account's commits
      (conclusion, re-review of the server fixes).
  - **Push:** SSE that carries only "the account sequence is now N", with polling of the change
    feed every 60 s as fallback. One stream per device session covers the account and all its
    folders.

#### One head per folder

The server keeps exactly one head per folder. A device whose compare-and-swap fails merges and
publishes a merge commit.

- **Why one head** (conclusion): [[threat-model-and-crypto-design]] (section 3.4) allows several
  heads on the server that a device merges later. Version 1 narrows this to one head:
  - The server can refuse every new head that does not descend from the current one, so no
    client, honest or compromised, can move the head back to an old commit or set the current
    history aside. A compromised client can still sign a new commit whose tree is an old one, as
    a restore does; that is a new, visible version, not a rollback.
  - The first-parent chain from the head lists every head the folder ever had, in server order.
    Cursor, retention, the restore timeline and the quota then work on one linear sequence.
  - With several heads, two devices can merge the same heads at the same time and create new
    heads again. With compare-and-swap exactly one wins and the other merges once more.
  - Rollback and fork detection keep their strength (section 4, "Versions").
  - The cost: a device publishes only while it reaches the server and wins the swap. For one
    person's devices concurrent commits are rare, and a device that was offline merges when it
    reconnects.
- **Commit kinds:**
  - The first commit of a folder has no parent.
  - A normal commit has one parent: the base, that is the head the device last verified.
  - A side commit is the device's local state as a commit on its base. It is uploaded only
    together with a merge commit and never becomes a head.
  - A merge commit has two parents: first the current server head, second the device's own side
    commit.
  - Version 1 writes and accepts at most two parents. The format's limit of 8
    ([[threat-model-and-crypto-design]], section 8.4) stays reserved.
  - Reference deltas are always relative to the first parent ([[threat-model-and-crypto-design]],
    section 4.1), or full; every commit signs a digest of its delta (amendment "reference deltas
    bound to the tree").
- **Publishing (client):**
  1. The device builds commit C on its base B from its local tree, uploads the missing objects
     and calls commit with expected head B.
  2. If the server's head is still B, C becomes the head.
  3. Otherwise (the swap fails, or the pull before it already showed a newer head H), the
     device pulls the folder delta, verifies that H descends from its frontier (section 4) and
     merges three trees at tree level, matched by item ID: the base is the synced tree (the tree
     of B), compared with the tree of H (remote) and the tree of C (local). Rules: "File
     contents are never merged" below.
  4. It uploads C and the merge commit M (parents H, C) in one call with expected head H. If the
     head moved again, it repeats step 3 with the same C and a new M, with bounded retries and
     backoff.
  5. If the server no longer retains B's tree (the device was offline longer than the retention
     window, section 5), it cannot accept C. The device then uploads M with the single parent H.
     The merged tree is the same; only the side commit is missing from the history.
     The device takes this path only on the server's explicit "base expired" answer, which it
     cannot check. A server that claims it falsely suppresses only the side commit: every local
     change is in M's tree, as itself or as a conflict copy, and only the local moves and deletes
     that lost the merge are no longer restorable. That is less than the server can already do
     by dropping data, which is accepted (conclusion).

  Local changes made while steps 3 and 4 run go into the next round, so a merge is computed on
  fixed inputs.
- **Server checks in the commit call:**
  - The expected head equals the current head (compare-and-swap). Otherwise the call is refused
    and the answer names the current head.
  - The new head's first parent is the current head, so the server refuses every head that does
    not descend from it. Only the first commit of a folder has no parent.
  - A side commit is accepted only in the same call as a merge commit that names it as second
    parent. It is signed by the same device, its counter is above the server's mark for that
    device and below the merge commit's counter, and its own parent is an earlier head of the
    same folder, on the first-parent chain of the current head, whose tree is still retained.
    Its key generation and named log head are at least those of that parent.
  - **Side mark** (conclusion, external review finding L1): bit 1 of the commit `flags`, inside
    the signed body, marks a side commit. Every side commit carries it, and nothing else does: a
    head with the bit is refused, and so is a side commit without it, so the server can present
    neither as the other.
  - Each commit's height is one more than the highest height of its parents.
  - Along the first-parent chain, nothing goes back: a new head names a key generation and an
    account log head at least those its first parent names (conclusion). Without the log rule, a
    removed device whose key leaked could sign commits that name a log head from before its
    removal; without the generation rule, a device could keep writing under a generation the
    removed device holds.
  - As before: signature, signer valid at the named log head, per device counter above the
    server's mark for that device, every object in a reference delta held.
  - **Signer current now** (conclusion, finding H1): the signer of every commit of the call is a
    current device of the server's verified log when the call arrives, whatever log head the
    commit names. A removed device whose key leaked could otherwise sign commits that name a log
    head from before its removal.
  - The call is atomic: both commits and the new head are written in one transaction, or nothing
    is.
- **Folder sequence:** every accepted commit call increments the folder's sequence by one; the
  head and its side commit share that number. The delta pull returns the commits with a sequence
  above the cursor, in order. The cursor a device stores is the sequence of its frontier.
- **Item IDs in directory nodes:** the merge matches items by their stable item ID, so every
  directory node entry carries the item ID: 16 random bytes chosen by the device that first adds
  the item (the new items of a scan since the amendment "large folders planned in steps": 64
  bits stretched from a random seed, a counter of 32 bits and 32 bits stretched from the seed;
  see there). The format outline in [[threat-model-and-crypto-design]] (section 8.4) does not show
  this field yet; adding it is a conclusion of this ADR.

#### File contents are never merged

The device merges trees, never the bytes of a file; with E2EE the server could not merge
anyway. Who keeps a name depends only on server order, never on a clock: **the version that
reached the server first keeps its name, and the local version of the merging device becomes the
conflict copy.**

| Case (base, server head, local) | Result |
| --- | --- |
| Changed on one side only | that side |
| The same change on both sides (equal object ID) | taken once, no conflict |
| A file's content changed differently on both sides | the server version keeps name and item ID; the local version becomes `<name> (conflict <device> <date>).<ext>` with a new item ID |
| Change against delete | the change wins and keeps its name; a deleted directory stays, holding the changed items |
| Both sides add different items under the same comparison key in one directory | the server item keeps the name, the local item becomes a conflict copy; two files with the same manifest ID are taken once; two directories become one under the server's item ID, and their children are merged by these rules |
| The same item moved to different places, or moves that would form a cycle | the server's move wins, the local move is dropped |
| Move on one side, content change on the other | both apply |
| Only metadata (mtime, execute flag) changed differently on both sides | the server version wins, no copy |
| An item changes kind (file to directory or back) | delete plus add with a new item ID |

- A local move or delete that loses stays in the side commit, so it remains restorable for the
  window.
- Conflict copy name: `<device>` is the merging device's name, `<date>` its local date as
  `YYYY-MM-DD` at the merge. `<ext>` is everything after the last dot, unless that dot is the
  first character; without an extension the suffix goes at the end. If the name is taken, ` 2`,
  ` 3` and so on are appended inside the parentheses. The date is only a label; it decides
  nothing. A name longer than 255 UTF-16 units is shortened: the stem first, down to its first
  character, then the extension, and the label last (amendment "collisions in linear time and
  copy names within the limit").
- The word `conflict` is written in the merging device's UI language (for example `Konflikt` in
  German), with English as the fallback; the same holds for `restored` in section 5. The whole
  name is only a label for people: no device parses it, and no rule of this ADR depends on it
  (conclusion, following [[ux-concept]]). Devices recognise a copy by its conflict link below.
- **Joining a non-empty local folder** (conclusion, following [[ux-concept]], section 6.5): when
  a folder of the account comes to a device at a place that already holds files (a new device,
  a recovery, or adding an existing account folder), the sync core treats it as a named case,
  the join. There is no synced tree yet, so it merges three trees by the rules above with the
  empty tree as base, the tree of the server head as remote and the scanned local tree as local.
  - Local items have no item IDs yet, so they are matched by comparison key, directory by
    directory, exactly as in the row "Both sides add different items under the same comparison
    key".
  - Two files with equal content (equal size and chunk IDs, computed with the folder's ID key)
    are taken once under the server's item ID. A difference only in metadata follows the
    metadata row: the server version wins, no copy.
  - A file that differs keeps the server version under its name and item ID; the local file
    becomes a conflict copy with `conflict_of`. On disk the device first renames the local file
    to the copy's name, then writes the server version under the name.
  - A local item without a counterpart is added with a new item ID; a server item without one
    is downloaded. Directories with the same key become one under the server's item ID.
  - Nothing is deleted on either side, because the empty base proves no delete. Entries the
    built-in ignore list skips (section 7) take no part. The result is published as a normal
    commit on the server head. The re-anchor with an empty base (section 4) is the same case.
- **Conflict link `conflict_of`** (conclusion): every conflict copy a merge makes carries the
  item ID of the item that kept the name, so every device pairs original and copy without
  reading the copy's name.
  - **Format:** bit 1 of the directory entry `flags` says that 16 bytes with that item ID follow
    the flags; without the bit nothing follows. Bit 1 belongs to the directory entry only, never
    to a file manifest. A parser refuses the bit without its 16 bytes and an ID equal to the
    entry's own item ID, as it refuses unknown flag bits. Several copies may name the same
    original. Files and directories may carry it, because a copy from a collision of a file with
    a directory can be a directory.
  - **Set:** only by the merging device, only on the copy, in the rows of the table above that
    make a conflict copy and for case-only and normalization-only collisions (section 7). If the
    item that kept the name is itself a copy, the new copy takes over that item's `conflict_of`,
    so a group has one original and never a chain.
  - **Kept:** while either item is edited, and when the original is moved or renamed.
  - **Dropped** by a commit that writes the copy's entry without it, in exactly these cases:
    - the person chooses "keep both" on any device;
    - the person chooses "keep this" on one version: the original's entry, with its name and item
      ID, takes the chosen content, and the copy's entry is deleted, so the field goes with it.
      The other content stays restorable through the history;
    - the person renames or moves the copy;
    - a device writes the copy's directory node while the original is not in the tree it commits
      (dangling, for example after the original was deleted or a partial restore gave it a new
      ID).
  - **Merge:** like other entry metadata, except that a dropped field wins against a kept one on
    the other side, so a pair that was tidied up never comes back. Different values on both sides
    take the server side.
  - **Trust:** only the display depends on it. No sync, retention or restore rule reads it, and a
    wrong or dangling value, which only a device holding the folder key can write, changes only
    how the conflict list groups files.
- [[sync-prior-art-research]] (section 8, item 11) gives "keep both" and "a change beats a
  delete"; which side loses, the directory and move rules and the name details are conclusions.

#### Change feed

The folder sequence covers commits only. Changes to the account reach the devices through one
sequence per account (conclusion; the reports name only the per-folder sequence).

- **Account sequence:** monotonic per account. Every account level change gets the next number
  and one feed entry:

  | Entry | Fields | The client then |
  | --- | --- | --- |
  | `device_log` | new log length | fetches and verifies the new entries from its anchor |
  | `epoch` | epoch number | fetches its wrapped epoch secret and checks it against the log's commitment |
  | `record` | record kind, record ID, version | fetches the sealed record: folder key rings (`folder-keys`), the folder list (`folders`), device names |
  | `folder_head` | folder ID, folder sequence | pulls the folder delta |
  | `folder_created`, `folder_retired` | folder ID | fetches the `folders` record; it never changes its folder list from the entry alone. Undoing a retirement is announced as `folder_created` |
  | `notice` | kind, parameters | shows a notice from a closed list of kinds (anomaly pin, quota, budget or minimum count cap warning) in the app's own i18n text; the server sends no free text, so it cannot put its own words into the app (conclusion) |

- **Coalescing:** the feed may return only the newest entry per kind and key after the cursor.
  The client applies device log, epochs and records before folder heads, so keys are present
  before the commits that need them.
- **SSE and polling:** the SSE event carries only the new account sequence; the client then
  pulls the feed from its account cursor. Polling every 60 s reads the same feed.
- **Trust:** the feed is only an index. Everything it points to is verified as before: the log
  from the pinned anchor, epoch secrets against the commitment, records by signature and the
  record replay guard (an older version is refused), commits by the frontier rule. A server that
  withholds entries performs a freeze (section 4).
- **Record freshness** (conclusion): the replay guard refuses only a version older than one this
  device has already accepted. It cannot tell a device that a newer version exists, so a server
  can serve a device that never saw it an old, validly signed version.
  - `folder-keys`: a device commits to a folder only with a ring sealed under the newest epoch
    of its verified account log, and never under a generation below the newest one on the
    first-parent chain it verified; until it has such a ring, it does not commit to that folder.
    Every device removal rotates the epoch and the removing device re-seals every ring with the
    new generation (section 4), so an old ring is caught as soon as the device knows the log, and
    the log reaches it through the log heads that commits name. Without this rule, a server
    holding a removed device's key could have devices keep writing under a generation that key
    opens. Withholding the log as well is a freeze.
    - **Generation bound to the last removal** (conclusion, finding M1): every generation in a
      ring carries the log head index at which its device made it, and a device commits only
      under a newest generation made at or after the log's last remove device entry. A ring
      re-sealed under the new epoch without a new generation, or with one made before the
      removal, is refused even though it opens.
  - `folders`: an old version only hides a new folder or shows a retired one, whose commits the
    server refuses. That is a loss of availability, like a freeze.
  - **Records of removed devices** (conclusion, finding H1): a record opens only if its sender
    is a current, regular device of the verified log, not only valid at the log head the record
    names. After every removal and its rotation the removing device therefore re-seals every
    account record under the new epoch: each `folder-keys` ring with a new generation, the
    `folders` list and the `device-names` list.
- **Folder list:** the names of synced folders live in a sealed, signed account record of kind
  `folders`, so the server sees only folder IDs (conclusion; [[threat-model-and-crypto-design]],
  section 6.1, lists records for key rings, device names and settings).
  - A new folder: the device writes the folder key ring record, the folder list record and the
    first commit.
  - Removing a folder for all devices: a folder list record without it plus a retire call. The
    server then refuses commits for that folder, and its last head counts as superseded at
    retirement (section 5). Within the window, any device can undo the retirement.

### 4. Encryption

The crypto layer follows [[threat-model-and-crypto-design]] (section 8) and only uses the
primitives the sister app already uses:

| Primitive | Crate |
| --- | --- |
| Signatures | Ed25519 (`ed25519-dalek` 3) |
| Key wrapping | HPKE base mode with X25519 (`hpke` 0.15) |
| Encryption of objects and records | XChaCha20-Poly1305 (`chacha20poly1305` 0.11) |
| Key derivation | HKDF-SHA256 |
| Keyed IDs | HMAC-SHA-256 |
| Hashes | SHA-256 |

- **Account:** a signed, hash-chained device log with one member, plus HPKE-wrapped epoch
  secrets. Folder keys are random, kept in a generational key ring per folder and sealed under the
  account epoch.
- **Separate identities:** device identities are separate per product. Every Drive label starts
  with `hangar-drive/v1/`, so no signature or key of one product is valid in another.
- **Objects:** there are three object types: chunks, file manifests and directory nodes.
  - IDs: `HMAC-SHA-256(K_id, type, plaintext)`. Dedup happens only inside a folder and key
    generation.
  - Padding: every object is padded with Padmé.
  - Opening an object recomputes the ID and refuses a mismatch. This check also commits the
    ciphertext to its key.
- **No visible tree:** names exist only inside encrypted directory nodes, each with an NFC
  comparison key. The server sees no names, paths or exact sizes.
- **Versions:** each folder has a signed commit DAG with one head on the server (section 3).
  - **Frontier (rollback):** every device keeps, per folder, the last head it verified (commit
    ID, height, folder sequence). It accepts a new head only if the first-parent chain from that
    head reaches its frontier through commits it verifies: this account and folder, signature,
    signer valid at the named log head, counter above that device's mark, height, folder
    sequence above the frontier's, and generation and named log head not below the first
    parent's (section 3). A commit that names a log head beyond the device's own makes it fetch
    and verify the log up to that head first. Otherwise, and whenever a body on the chain is
    missing, it refuses and reports "the server shows an older state"; replayed old commits fail
    the same check. It never accepts a head it cannot connect to its frontier. Side commits are
    verified the same way and against the rules of section 3, but are not part of the chain. The
    frontier of [[threat-model-and-crypto-design]] (section 3.4) is a set of heads; with one head
    on the server it has one element, and the guarantee is unchanged: only devices sign commits,
    and every commit whose first-parent chain reaches the frontier was made after it.
    - **Removed signers and the barrier commit** (conclusion, finding H1): a new head signed by
      a device that the verified log has removed since is accepted only if a later head of the
      same verified delta, signed by a current device, names a log head at or after that
      removal. After every removal and its rotation the removing device writes such a barrier
      commit in every folder: a normal commit on the current head with the same tree, naming the
      new log head and the new generation. A backdated commit of the removed device after the
      barrier fails "nothing goes back"; one before it that no barrier follows is never taken in.
      A device verifies the whole delta up to the server's sequence (every page) at once, so a
      barrier on a later page counts. Only the removing device, in its removal flow, verifies
      the delta without this rule to build the barrier on the head it finds; any other device
      does so only after the rule refused its delta and only with the person's consent ("A
      resumable job" below). Residual risk: a backdated commit that a malicious server shows the
      removing device in exactly that moment is covered by its barrier.
    - **Verified chain:** besides the frontier, every device keeps per folder the list of every
      head on the first-parent chain it has verified (commit ID, height, folder sequence), a few
      dozen bytes per head (conclusion). The re-anchor below finds its base in it.
    - **Re-anchor** (conclusion, part of the external review): the only way out of "the server
      shows an older state" for a folder whose chain is complete on the server, for example after
      the operator restored an older backup of the server. It never happens automatically.
      1. **Confirmation:** the folder stays paused until the person confirms on this device.
         The app first asks them to compare the folder safety number with another device: the
         paused device shows the number of the head the server now presents, a device that is
         not paused shows the number of its frontier. Equal numbers mean both devices see the
         same server state; different numbers mean a fork, and the person does not confirm.
         Before a device that is not paused shows its number, it pulls the change feed and the
         folder delta once, so it never shows an outdated frontier; without a connection it
         shows no number.
         Without another device, the person can confirm without comparing. Each device confirms
         for itself; no device re-anchors because another one did.
      2. **Account state first:** if the server's account log is behind the one this device
         verified, the device first publishes the signed log entries it holds beyond the
         server's log head, and then the newest `folder-keys` and `folders` records it holds;
         the server checks them as any new entry or record. Wrapped epoch secrets the server
         lost cannot be rebuilt by this device (open point for the external review).
      3. **Base:** the device verifies the server head H as any commit (signature, signer valid
         at the named log head, the rules of section 3) and its first-parent chain down to the
         newest commit that is in its verified chain; that commit is the base A. Commits on this
         part of the chain may carry counters below this device's marks, because they are older
         than its frontier. The device never lowers a mark, and only its new commit must be
         above them. If H itself is in the verified chain (the plain restore of an older state),
         A is H. If there is no such commit, or A's tree is neither on the server nor on the
         device, the base is the empty tree.
      4. **New commit:** the device merges three trees by the rules of section 3, "File
         contents are never merged": base the tree of A, remote the tree of H, local its local
         tree (the synced tree plus pending local changes). It publishes the result as a normal
         commit with the single parent H and expected head H, uploading missing objects first.
         With A equal to H the result is exactly the local tree. With the empty base every item
         of both sides is kept, equal items once and differing ones as conflict copies, so a
         re-anchor never deletes an item that its base does not prove deleted. The new commit
         becomes the frontier, with its lower height and folder sequence, and the folder cursor
         goes to its sequence. The heads of the old chain after A are kept as discarded (their
         commit IDs; conclusion, finding L2): no later delta and no later re-anchor may present
         one of them as a head again.
      - **Other devices:** a device whose frontier the server's head reaches (it was behind the
        restored state) sees a normal new head. Every other device sees "the server shows an
        older state" as well, because the re-anchored head does not reach its frontier either,
        and follows the same steps after its own confirmation. Its base is then usually H, which
        its verified chain contains, so its local changes and those of the device that
        re-anchored first are merged by the normal rules, and a change both had is taken once.
      - **What the history loses:** the commits after the base on the old chain, with their
        side commits, are no longer on the server's first-parent chain. Their versions cannot be
        restored, and "Undo a device" (section 5) cannot reach into them. The newest content
        each confirming device knew survives in its re-anchor commit; what existed only in
        versions between the base and the old frontier (an edit later overwritten, a file later
        deleted) is lost.
      - **Why the confirmation stops a silent rollback:** a re-anchor is exactly the step a
        malicious server needs to move a device to an older history or to end a fork ("Forks"
        below). Without the person it never happens, and the comparison of the folder safety
        number is the second channel that shows a fork. Content is not rolled back even then:
        from the server side the merge takes only changes that devices signed after the base,
        so an older tree from the server never replaces newer local files.
      - **Residual risk** (medium): a person who confirms without comparing lets a malicious
        server drop the history between base and old frontier, and end a fork, without that
        device detecting it. Its local content survives in its commit, and dropping history is
        no more than the server can already do by deleting data.
      - **Re-anchor mark** (conclusion, part of the external review): the commit body gets a
        `flags` field (u32) directly after the counter, inside the signed body, so the commit ID
        and the signature cover it. Bit 0 marks the commit of step 4 as a re-anchor. Bit 1 is
        the side mark (section 3). Version 1 knows no other bit; server and devices refuse
        unknown bits, and bit 0 on a first commit, a side commit or a merge commit. Every other
        commit writes 0 in bit 0.
        - The timeline shows its marker from this bit ([[ux-concept]], section 9.1). No sync,
          retention, quota or restore rule reads it, so a device that sets it falsely only adds a
          marker line.
        - The bit is in the clear, because a commit has no encrypted part. The server learns
          which commit is a re-anchor and which device wrote it. It already knows that it
          presented an older state (it restored one or chose to), and a re-anchor commit is the
          expected answer, often after the republished account state of step 2. An encrypted
          field was not chosen: it would add an encrypted part to every commit for one bit that
          tells the server little it cannot infer.
  - **Forks:** a server can keep two groups of devices on separate chains from a common commit.
    It cannot join them again without detection: a device refuses every head whose first-parent
    chain does not reach its frontier, and a merge starts only from such a head. A forked device
    therefore never takes in the other group's commits, and the fork shows only when two devices
    compare the folder safety number or when the server tries to end it. This is SUNDR's fork
    consistency. The report's statement that a fork is detected at the first merge
    ([[threat-model-and-crypto-design]], section 3.4) holds for neither model, because with
    several heads the server equally chooses which heads a device sees; the single head
    therefore does not weaken fork consistency (conclusion, part of the external review).
    - **Seen vector:** on a linear chain it is redundant. Every earlier head and its signer are
      on the first-parent chain a device verifies, so the vector would show nothing the chain
      does not, and on a fork it is never shown either. Version 1 writes it empty and refuses a
      non-empty one; the field stays in the format (conclusion).
  - **Long offline:** the bodies of heads are kept for the life of the folder (section 5), so a
    device that was offline longer than the window can still verify the chain to its frontier.
    If a body is missing anyway (after an operator purge), the device pauses the folder. It
    resumes only after the person confirms the current state, by comparing the folder safety
    number with another device or, with no other device, by accepting it explicitly as a new
    frontier (conclusion). A signed checkpoint instead of kept bodies was not chosen: it adds a
    signed object type and the question which device signs it and when, and gives no stronger
    guarantee, since its signer can only vouch for what the hash chain already proves.
  - **Freeze:** a server freeze cannot be detected without a second channel. This is accepted
    and surfaced through a folder safety number and a staleness warning.
- **Pairing:** a new device joins through a QR offer that carries a 128 bit secret and the
  account log head as its trust anchor. Without a camera, the person types the full-entropy code
  or compares safety numbers. Short codes are allowed only once there is a PAKE.
  - **Signed offer** (conclusion, finding M4): the inviting device signs the offer with its
    Ed25519 key over `field("hangar-drive/v1/pairing-offer") || offer`; the signature follows
    the offer bytes. The new device checks it against the inviter's key once it has the log, and
    a device of the account takes server URL and pin from an offer only after this check
    (section 6, "Pin rotation").
  - **Reserved slot** (conclusion, server security review M2): the inviting device reserves
    the slot of the offer's pairing ID with its session before it shows the offer
    (`ApiCall::ReservePairing`); the new device's request is accepted only into that slot
    (section 3, "Pairing slots"). The offer format does not change.
  - **Sealed name** (conclusion, finding E2E-6): the request carries the new device's name
    sealed, never in the clear, since device names are sealed records everywhere else:
    `P_name = HKDF-SHA256(P, field("hangar-drive/v1/pairing-name-key"), 32)`, `sealed_name =
    nonce (24) || XChaCha20-Poly1305(P_name, nonce, padded, aad = field("hangar-drive/v1/pairing-name")
    || field(account) || field(new device))` with `padded = length (u64) || name || zeros` to its
    Padmé length, and the request tag covers `sealed_name` instead of the name. Only who holds P
    opens it; the server checks only its size (the Padmé lengths of one and of 128 bytes of
    name). Key label and associated data differ, and the name is padded, since the overall
    security review (N13 and info, "Crypto and protocol" below). Vectors `pairing.sealed_name` and
    `pairing.tag`, recomputed by `test_vectors.py`. The inviting device closes the slot after
    the answer (section 3, "Pairing slots").
  - **Added device** (conclusion, finding L6): the append call with the add device entry
    carries exactly one wrapped key, the current epoch's secret for the new device, and no
    rotation happens; the server checks that this wrap names the added device. A new device
    needs no older epoch, because records are sealed under the newest one and folder key rings
    hold every generation.
- **Recovery:** a 128 bit recovery code with a printed recovery sheet. There is no password
  recovery.
  - **Sheet** (conclusion, sync engine review, open point A): the sheet prints the server
    address, the server ID and the account ID in the clear next to the code. The recovery
    device's keys and its device ID are derived from the code alone
    (`RecoveryCode::identity`, `RecoveryCode::device_id`, label
    `hangar-drive/v1/recovery-device-id`, vector `recovery.device_id`), so nothing else is
    needed. The sheet's public part is also the link `hangar-drive://recover#<payload>`
    (base64url of the sheet bytes, version 3: account ID, server ID, the genesis anchor, the
    code's anchor tag over account and anchor, the optional SPKI pin and the server URL; see the
    amendments "App shell and the second engine review" and "Recovery link bound to the code");
    the link never carries the code, which is always typed. Since 2026-12-15 the server address
    and the code are enough (the last amendment). The server ID is learnt before the
    code is shown, through the session challenge, which the server answers for any account and
    which writes nothing.
  - **Flow** (conclusion): the new installation signs in as the recovery device at the
    sheet's server (server ID checked at the sign-in), checks that the verified log lists that
    recovery device as current with the derived keys (otherwise the code is unknown or used
    up), unwraps the current epoch, appends one add device entry for itself with the wrap
    (`device_wrap`), joins at the log head that append returned, then removes the lost devices
    the person chose and every recovery device in one removal with its rotation, writes the
    barriers in every folder of the account (also those it does not sync yet), and adds the
    recovery device of a new code.
  - **Recovery session** (conclusion): a session of a recovery device may only fetch the device
    log, fetch its own wrapped keys of every epoch, and make exactly one append with one add
    device entry for a regular device and its wrap. The server refuses every other call. The
    protocol crate's session scope type carries the rule, so the server applies one list.
    "Exactly one append" holds per session, not per recovery device: a recovery device that
    signs in again gets a new session with its own one append (server security review, info).
    That is no gain of rights: the recovery code gives the person holding it full access to the
    account anyway, through the regular device it adds, so counting appends across sessions
    would protect nothing.
  - **Stuck log** (conclusion, finding M5): while a rotation is due, a recovery device may add
    exactly one regular device. The rotation stays due, and the new device removes the lost
    devices and the recovery device and rotates. Without this exception a log whose regular
    devices were all lost with a rotation due could never move again.
- **Removing a device:** triggers an immediate epoch rotation and a new folder key generation.
  Re-encrypting old content is an option and off by default.
  - **Atomic** (conclusion, finding M5): the server admits an append call as one batch of
    exactly one of two shapes: removals followed by their rotation, with a wrap for every device
    that stays, or one added device. The state after the batch must have no rotation due, except
    after the recovery exception above. A removal therefore never reaches the server's log
    without its rotation.
  - **Afterwards** (conclusion, finding H1): the removing device adds a generation to every
    folder key ring, re-seals every account record under the new epoch (section 3, "Record
    freshness") and writes a barrier commit in every folder ("Removed signers and the barrier
    commit" above).
  - **A resumable job, completed by any current device** (conclusion, security review N1): the
    three steps (append, re-seal, barriers) are a job the removing device stores before the
    append and resumes after a crash or a lost connection; an append whose answer was lost is
    recognised in the verified log; the resumed job takes its permit from the log entry it
    signed (`BarrierPermit::of_own_removal`). If the removing device goes away after the
    append, other current regular devices complete what is really open (conclusion, sync
    engine security review H1):
    - **Re-seal:** a removal whose re-seal is missing (a ring's newest generation made before
      the log's last removal) is re-sealed by the next current regular device that sees it.
      Records are compare-and-swap per version, so two devices doing it at once are safe.
    - **Barriers:** no device writes a barrier because its log shows a removal. Only when its
      own delta check (`FolderView::check_delta`) refuses a folder's delta by the removed signer
      rule does it get a refusal, and only from that refusal a permit for that one folder
      (`BarrierPermit::takeover`, bound to the folder ID). With it the device checks the delta
      without the rule (`verify_delta_before_barrier`). If that would let heads of a removed
      device in, it writes no barrier: the folder stops (`StopReason::RemovedHeads`) and the app shows the heads and asks the person. Taking them
      in writes the barrier after them, and the app then offers "Undo a device" for them;
      leaving the folder stopped takes nothing in. A barrier is a normal commit on the head, so
      a device that loses the race takes the winner's result.
    - **Residual risk:** a malicious server can still hide the removing device's barrier from a
      device that was offline and show it a commit of the removed device instead. That device
      no longer takes the commit in on its own, as it did before; it only stops the folder.
      What remains is the person's decision: who takes such heads in without looking adopts
      what the removed device signed, which "Undo a device" then reverts. A folder stopped this
      way is a strong sign of a malicious server or a key that leaked, so the window says that a
      removed device's changes arrived without the removal's confirmation. The removing device
      itself keeps the residual risk of the barrier rule above.
- **Exports:** if there are any, they use the age format with its STREAM payload. Neither age
  nor Cryptomator is the core.
- **Code:** option B.
  - The shared parts of the sister app's team crypto crate (identity, log, epoch, rotation,
    recovery, generic record, key ring) are extracted into a shared core with a label domain
    parameter.
  - Until then, Drive uses a git dependency pinned to a commit of the public repository.
  - The extraction is agreed with the sister project before it starts.

### 5. Backup and protection against a compromised client

- **Retention:**
  - Only the operator sets the retention, in the server config: `HANGAR_DRIVE_RETENTION_DAYS`,
    default 30, plus `HANGAR_DRIVE_RETENTION_MIN_COMMITS`, the minimum number of heads kept per
    folder, default 10 (conclusion; the reports give no default).
  - No client API deletes commits or objects. A client's "empty trash" is only a request.
  - **A commit's tree is kept for the window after the commit is superseded.** A head is
    superseded when the server accepts the next head; a side commit is superseded in the call
    that uploads it; the last head of a retired folder is superseded at retirement.
    - **Side commits** (conclusion, server security review H1): a side commit keeps for the
      window only what it adds to its base, never the base tree itself. The base is a head and
      stays retained by its own rules (its window, a pin, the minimum count); a side commit is
      restorable while its base is. Otherwise a device could send a side commit on an old head
      shortly before each window ends and keep that head's tree stored for ever, outside every
      budget. The newest
    heads of a folder up to the minimum count, the current head included, are kept regardless of
    age, within the byte cap below.
  - **Byte cap for the minimum count** (conclusion): bytes that only trees held by the minimum
    count retain (trees that are not live, whose window has ended and that no admitted pin
    holds) are capped per account, operator-set, default the account quota. These are the bytes
    of class 4 in "Retention classes" below, so a byte that an admitted pin also holds counts
    against the pin cap, never against this cap. The server admits such trees in the order in
    which their windows ended, earliest first, while the bytes that only they retain stay within
    the cap. A tree beyond the cap expires as if there were no minimum count, so the first ones
    win, as with the anomaly pins.
    - Otherwise a compromised device could create a new folder every day, upload up to the quota
      into it, drop the data in the next commit and never write to that folder again: the minimum
      count would keep the dropped tree for ever, one quota per day.
    - An honest folder rarely needs the cap: the minimum count matters only for folders that
      change rarely, and their old trees share most objects with the live tree.
  - **The signed body of a head is kept as long as the folder exists.** It holds no content and
    is a few hundred bytes. A commit whose tree is no longer retained is "expired": it cannot be
    restored or serve as a base for a side commit. [[threat-model-and-crypto-design]] (section
    4.2) keeps commits "for the window after they stop being heads"; splitting tree and body is
    a conclusion, needed for the frontier check after long offline periods (section 4).
  - **Only what the frontier check needs stays** (conclusion, data minimization): when a commit
    expires, the server drops its reference delta and its server time and keeps the body and the
    folder sequence. A side commit's body goes with its tree, because it is not on the
    first-parent chain. A retired folder, with all its bodies, is deleted once the window after
    its retirement has passed; the minimum commit count does not apply to it.
  - Immediate purges go only through a server CLI; a purge also removes the commit bodies.
- **Garbage collection:**
  - Commits carry reference deltas in the clear.
  - An object is deleted only when no retained commit declared it reachable and the newest commit
    that declared it is older than the window. A client that declares nothing cannot shorten the
    window.
  - An object that no commit ever declared (an upload whose commit never came) is kept 24 hours
    after its upload, and beyond that while its uploading device stored an upload in the last
    25 hours, at most M days after its own upload, M operator-set, default 7 (conclusion; the
    reports do not cover it; amendment "uploads longer than a day").
- **Anomaly pinning:** a burst of replaced or dropped objects pins the last commit before the
  burst for 90 days, and all devices are told through a feed `notice`. Upload volume per device is
  one of the signals.
  - **Burst threshold** (conclusion, server security review L4): within the rolling hour, at
    least `min(500, 30 % of the folder's file objects)` file objects, but never fewer than 20,
    that make up at least 30 % of the folder's file data. A fixed 500 alone meant a folder with
    fewer files could never set off a pin. An operator count below 20 is taken as set. The share
    also counts against the file data at the start of the window (amendment "reference deltas
    bound to the tree", LOW 1).
  - **Retirement** (conclusion, server security review M3): retiring a folder counts as
    dropping every live object of it and goes through the same burst signal: a retired folder
    with at least 20 file objects pins its last head and every device is told. A retired
    folder whose window ended is deleted only once no admitted pin holds it any more; the pin
    no longer goes with its folder (no `ON DELETE CASCADE`), so it holds for its 90 days or
    until it lapses under the pin cap or the operator lifts it. Its bytes count against the pin
    cap like any pinned tree. Before, a compromised device could retire a folder, and after the
    window the folder went with its pin: retiring was a burst the signal did not see.
    Bringing back a retired folder whose last head a standing pin holds is a restore of a
    pinned tree: its bytes go through the pin restore allowance before the budgets (conclusion,
    re-review of the server fixes), so undoing a harmful retirement does not wait for a budget.
    That holds once per pinned head (overall review N1): a later bring-back of the same head
    pays the budgets.
  - **Pin cap, a lasting invariant** (conclusion): the bytes that only admitted pins retain
    (class 3 in "Retention classes" below) never exceed the pin cap P of the account: its quota
    plus the headroom, `Q + H`, because one pinned tree was live and can therefore reach that
    size. The cap holds at every time, not only when a pin is made. A new pin holds almost
    nothing alone, since the tree it pins was live a moment ago and the window still holds it;
    its own bytes grow later, when the windows of the trees that share its objects end, and when
    an object it shares with the live tree is dropped and the window of the head that dropped it
    ends.
    - **Admission in creation order:** in every garbage collection step, before anything is
      deleted, the server walks the standing pins of the account from the oldest and admits each
      pin whose additional class 3 bytes keep the total within P. A pin that does not fit lapses
      for good: it holds nothing beyond the normal window, its tree expires once no other rule
      retains it, the server warns the operator, and every device gets an anomaly pin `notice`
      that says the pin lapsed. A lapsed pin never comes back. The first pins win, by the same
      rule as the byte cap for the minimum count. A pin that adds no class 3 bytes always fits,
      so a pin made while the cap is full is admitted until its tree would need the cap.
    - **The attack it stops:** a device makes up to Q of garbage live every day, sets off a small
      burst and then drops the garbage slowly, below the burst signal. Every day yields a pin on
      a garbage tree. Checked only at creation, every pin passed, because its garbage was still
      live or in the window, and after the windows ended 90 pins kept up to Q each. Now the first
      garbage tree whose window ends takes up to Q of P; each later one would exceed P once its
      garbage leaves the window, lapses at that step, and its garbage is collected like any
      dropped data. Class 3 stays at most P. The price: the first garbage pin occupies the cap
      for its 90 days, so a later, honest pin keeps its tree only for the window. Within the
      window it is admitted, because it holds nothing alone yet, and its state can be restored
      ("Restore" below); only after the window does it lapse. The operator, warned when the cap
      is reached, can lift the garbage pin.
  - **Retention classes** (conclusion): every stored object belongs to exactly one class, the
    first that applies, so no byte counts against two caps and none slips past both:
    1. live: reachable from a current head;
    2. window: reachable from a tree whose window is still running, declared by a commit newer
       than the window, or an upload without a commit that is younger than 24 hours, or
       younger than M days while its device stored an upload in the last 25 hours;
    3. pin: reachable from the tree of an admitted pin; at most P;
    4. minimum count: reachable from a tree the minimum count holds within its cap; at most C.

    Everything else is deleted. A garbage collection step settles the pins first and then the
    minimum count, so a byte held by both counts against the pin cap, and when that pin lapses
    it moves to class 4 and is admitted there by the minimum count rules in the same step. While
    each cap counted only bytes "that nothing else retains", a byte held by both a pin and the
    minimum count counted against neither; the order of the classes closes that gap.
  - **No shared dismissal** (conclusion): "that was me" in the app hides the warning about a pin
    only on the device where the person chooses it; version 1 has no flag shared between devices.
    A `notice` comes from the server and cannot carry one, and a sealed record could be written
    by any device of the account, including the suspect device or a device it added to the log,
    which could then silence the one warning about itself on every device. The cost is one click
    per device. The pin itself stays until its 90 days end, it lapses under the pin cap, or the
    operator lifts it.
- **Restore:**
  - **A restore is a commit:** a normal commit on the current head, signed by the restoring
    device; the server has no special path for it.
    - A whole folder: the new commit's root is the root node ID of the chosen old commit.
    - A subtree or a file: the new root is the current tree with the old directory node or file
      manifest placed at the chosen path. Only the new directory nodes on the path to the root
      are uploaded.
    - The reference delta declares the restored objects again; chunks and manifests are not
      uploaded again.
  - **Only while retained:** the server accepts the restore only if it still holds every
    declared object, like any other commit. Otherwise the client shows the version as no longer
    available. The history marks expired commits; commits held by an admitted pin stay
    restorable for the pin period. Bytes a restore makes live again count against the quota and
    the upload budgets ("Quota and retained storage" below), so a restore can also wait for free
    quota or budget; bytes from the tree of an admitted pin are exempt from the budgets within
    the pin restore allowance ("Upload budgets" below).
  - **After a burst** (conclusion): the flow "burst, remove the device, reset the whole folder"
    against the rules of this section.
    1. Device D rewrites folder F. Its uploads pass the upload check and count against its
       device budget and the account budget, so at most B a day. The server pins P0, the last
       commit before the burst, and tells every device; the operator is warned that a budget was
       hit.
    2. The person removes D: its tokens end at once, the epoch rotates, a new folder key
       generation starts. D's uploads still count in the rolling 24 hours of the account budget.
    3. A device commits the root of P0 on the current head (expected head the current head,
       first parent the current head, the new generation and log head, so nothing goes back).
       Nothing is uploaded, so the headroom is not touched.
    4. Held objects: P0's objects that D replaced are in the window, held by the superseded heads,
       or, after the window, in class 3 by the pin. The commit is accepted for the whole 90 days
       unless the pin lapsed.
    5. Budgets: every revived object is in the tree of the admitted pin, so it costs no budget
       while the pin restore allowance has room. P0's tree was live, so it is at most `Q + H`,
       which the full allowance always covers. The restore runs at once, not after up to a day.
       If D used up the allowance before its removal, the rest counts against the budgets and
       waits at most a day, as without the allowance.
    6. Quota at commit: the commit is refused only if it raises the live bytes of chunks and file
       manifests above the quota, or all live bytes above the quota plus the headroom. Its result
       has the live bytes of the account at P0 plus whatever changed in the other folders since.
       The state at P0 passed the same check when it was committed, so with the other folders
       unchanged the restore passes; if D rewrote files in place, it usually does not even raise
       the live bytes. It can be refused only when the other folders grew since the burst. If D
       made them grow, undoing D in those folders first lowers the live bytes and frees the
       room; growth from honest devices is the person's data and
       needs room like any upload. No quota exemption is therefore needed. An exemption for a
       restore "not above the state before the burst" would change nothing, because the state
       before the burst is itself within the quota, except after the operator lowered it.
    7. Afterwards: the pin stays and holds almost nothing alone, because its tree is live again.
       D's commits are superseded and expire after the window. The restore drops D's garbage in
       one step, which can itself look like a burst and pin the garbage tree; that pin then sits
       behind P0 in the order and, since P0 holds almost nothing alone, fits and takes up to
       `Q + H` of the cap once the window ends, for its 90 days unless the operator lifts it.
       Later pins then keep their trees only for the window (open point for the external
       review).
  - **Item IDs** (conclusion): a whole-folder restore takes the old tree with its item IDs. In a
    partial restore, restored items keep their old ID unless that ID still exists in the current
    tree outside the restored path; then they get a new ID. If a different item holds the target
    name, the restored item becomes `<name> (restored <date>).<ext>`. New IDs rewrite only
    directory nodes, never chunks or manifests.
  - **Generations:** restored objects keep their key generation. A tree may mix generations, as
    it does after any device removal.
  - **Restore UI:**
    - A history per folder and per file, with server time, writing device and whether the tree
      has expired. An expired commit keeps only its writing device and its place in the order,
      because its server time is dropped (above).
    - "Undo a device": the person picks the suspect device and a start time (default: the
      server time of the commit the anomaly pin holds, otherwise the oldest retained commit). The app offers, as a
      whole-folder restore, the last head before the first head after that time that contains a
      commit by that device, as head or as side commit ([[threat-model-and-crypto-design]],
      section 4.2). It advises removing that device first, because otherwise it keeps writing.
    - A retired folder can be brought back within the window.
- **Quota and retained storage** (conclusion; [[threat-model-and-crypto-design]], section 4.2,
  says only "quota and rate limits per account and per device"):
  - **Live and retained bytes:** live bytes are the padded sizes of the objects reachable from
    the current heads of the account's folders. Retained bytes are those stored but no longer
    live.
  - **Account quota (operator-set):** limits live bytes only. Retained bytes do not count.
    Otherwise a compromised device could upload garbage, drop it in its next commit and lock
    every honest device out until the window ends.
  - **Checked at upload and at commit:**
    - `PUT /objects/{id}` is refused when the live bytes plus the uploading device's own
      uncommitted uploads plus the new object would exceed the quota. Only the device's own
      uploads count (amendment "One device cannot lock out the others"): counting every
      device's uploads let one compromised device block all the others with uploads it never
      commits. A commit only references objects the server already holds,
      but a delete or a partial restore still uploads the new directory nodes on the path to the
      root. Directory nodes (type 3, visible in the object header) may therefore use a headroom
      above the quota, operator-set, default 1% of the quota and at least 64 MiB (conclusion).
      Deletes then succeed at a full quota as long as the headroom is free, and they are the way
      to free the quota.
    - A restore or a dedup hit makes retained bytes live again without an upload. The commit call
      therefore refuses a commit that raises the live bytes of chunks and file manifests above the
      quota, or all live bytes above the quota plus the headroom (conclusion). A commit that does
      not raise the live bytes is always accepted, so deletes are never blocked by it. Live bytes
      then never exceed the quota plus the headroom.
  - **Upload budgets (operator-set):** bytes made live per rolling 24 hours: new uploads,
    counted at upload, and retained bytes that a commit makes live again (a restore, or a dedup
    hit on a retained object), counted at the commit (conclusion). Bytes that are already live
    cost nothing, so moves, renames and dedup hits on live objects are free. Otherwise a device
    could keep any amount of dropped data stored, by making it live again and dropping it, one
    quota at a time, before each window ends. Both budgets are separate from the account quota.
    - **Per device:** stops only the device that exceeds it. Default: half the account budget
      (amendment "One device cannot lock out the others"), so one device never uses up the
      budget of the others.
    - **Per account:** the sum over all its devices. Default: the account quota, so a first full
      upload fits in one day. It is needed because a compromised device can add devices to the
      account log, each with its own device budget, so device budgets alone bound nothing
      (conclusion).
    - **Side commits count** (conclusion, server security review H1): objects a side commit
      adds that a commit declared before and that are not live are retained again for the
      window, so they count as revived at the commit, like the head's revived objects, and the
      pin restore allowance below applies to them in the same way. Before, a device could
      upload garbage once, declare it in a side commit, and declare it again in a new side
      commit just before each window ended, keeping it stored for ever while paying the budget
      only once; the disk bound under "Disk sizing" did not hold.
    - **Pin restore allowance** (conclusion): retained bytes that a commit makes live again and
      that lie in the tree of an admitted pin cost neither device budget nor account budget, up
      to an allowance of P (the pin cap, `Q + H`) per account in any rolling W days; beyond it
      they count against the budgets as usual. It applies to every commit, because a restore has
      no special path. A restore after ransomware then does not wait for the budget that the
      harmful device used up, and one pinned tree always fits, since it was live and is
      therefore at most `Q + H`.
      - **Not unlimited:** without a bound, a device could keep the garbage of every pinned tree
        stored for the pin's 90 days, outside every budget, by reviving and dropping it before
        each window ends.
      - **Not charged to the pin cap:** charging free revivals against P itself would let a device
        revive the garbage of its own pin and so push an older, honest pin out of the cap. A
        separate allowance never changes which pins are admitted.
      - **Longer retention:** an object revived free and dropped again stays for the window after
        the drop. The latest free revival is at the end of the pin, so the allowance keeps pinned
        bytes at most W days beyond the end of their pin, and at most P of them for any window.
        "Disk sizing" counts it as a term of its own.
      - **Residual:** a device that is not removed yet can use up the allowance by reviving
        pinned objects. The honest restore then counts against the budgets and waits at most a
        day, as without the allowance.
    - Within one window an account can then make at most its account budget times the window,
      plus one day of uploads made just before it, plus the pin restore allowance, live, however
      many devices it has. With the defaults that is 31 times the quota plus `Q + H` (the full
      bound is under Consequences, "Disk sizing"); where several accounts share a disk, the
      operator lowers the account budget (open point for the external review: the default).
  - **Operator warning:** when an account's retained bytes exceed its quota, or a device hits
    its budget, or an account its account budget, or the bytes held only by the minimum count
    reach their cap, or the bytes held only by pins reach the pin cap, or a pin lapses, the
    server warns the operator and sends a
    `notice` to every device of the account. Remedies: remove the device (its tokens end at
    once) and, if needed, an operator purge through the server CLI.
  - **Disk reserve:** below a configured free disk reserve the server refuses all new uploads
    and warns the operator. It is the only limit that blocks honest devices because of
    something outside their account, and it means the disk is too small for the configured
    quotas. Within an account, see the amendment "One device cannot lock out the others" for
    what a compromised device can still block and for how long. Bytes that uploads in flight have
    announced but not written count as used, the reserve is checked again before an upload is
    stored, and each account has at most a few uploads in flight (server security review M5).
  - **Records** (conclusion, server security review L3): the sealed account records of an
    account are capped at R bytes in all (operator-set, default 64 MiB), and the server checks
    each record's signature with the sender's key from the verified log before it stores it,
    so only bytes a current device of the account signed take that room.
- **Client guards:**
  - A root marker file: when it is missing, the folder pauses instead of deleting.
  - A prompt above 100 deletions in one run (Nextcloud's default; OneDrive uses 200).
  - These guards stop accidental deletions before they are propagated. Mass rewrites, such as
    ransomware encrypting files in place, pass them; against those the server's retention and
    anomaly pinning apply.
  - Deletes are propagated after a short delay.
- **Residual risk: withheld log entries** (conclusion, app shell security review): the server
  cannot forge or reorder device log entries, but it can withhold the ones after a point it
  chooses, for one device or for all. A device then keeps working on the log it verified: a
  device removed later still looks current to it, an epoch rotated later is not used, and a
  recovery or pairing joins at an older head. Nothing in version 1 proves to a device that it
  has seen the newest entry; the frontier rule and the safety numbers only show the
  inconsistency once two devices compare or the server lets the entries through (the freeze of
  section 4, "Versions"). The recovery computes the head after its own append itself and
  refuses a server that reports another one (security review I1), which closes the made-up
  anchor, not the withheld tail. Accepted for version 1; a signed log head with a timestamp
  that every device must see refreshed within a bound is the follow-up.

### 6. Transport and access

- **TLS 1.3:** at the server or at a reverse proxy. The client refuses plain HTTP except for
  `localhost`, and self-signed setups use an SPKI pin from the pairing offer. There is no switch
  to accept invalid certificates.
  - **Server URL check** (conclusion, finding M2): the URL is parsed with the WHATWG URL
    Standard parser (`url`, the one reqwest uses), so the host checked is the host the client
    connects to. Allowed are `https`, and `http` only with the host `localhost`, `127.0.0.1` or
    `::1`; a URL with a user name or password is refused (this closes forms such as
    `http://localhost:80@evil.example/`), as is any form other than `scheme://host` and any URL
    with a query or a fragment, since the client joins API paths onto it. Only the parsed URL is
    passed on, and an offer carries it in the parser's serialization.
- **Pin rotation** (conclusion; [[threat-model-and-crypto-design]], section 5, covers the pin
  only at pairing):
  - **Mismatch:** a device whose pin does not match the server's key ends the connection during
    the TLS handshake, before it sends a proof or token. It keeps working locally and tells the
    person that the server identifies itself differently than usual. It never learns a pin from
    the server itself, and there is no button to accept the new key.
  - **Only two sources for a new pin:**
    1. A new pairing offer from a device that already trusts the new key. A device that scans or
       pastes an offer of its own account (the same account ID and server ID, and a log head that
       its verified log contains or that it then verifies as an extension) takes only the server
       URL and the pin from it and does not pair, and only if the offer's signature verifies
       against the inviter's key in its verified log and the inviter is a current, regular device
       there (section 4, "Signed offer").
    2. A confirmed comparison with the server CLI. The device shows the server key number of the
       key it now sees, the operator runs a server CLI command that prints the number of the
       server's own key, and the person confirms that both rows match. The confirm button is
       disarmed for a moment, as for the safety number ([[threat-model-and-crypto-design]], R8).
       The first device after a key change can only take this path.
  - **Server key number:** 30 digits in six groups of five, the layout of the safety number,
    so the UI shows it as a row of numbers to compare and never calls it a fingerprint. Each
    group is five bytes of `SHA-256(field("hangar-drive/v1/server-key-number") || field(server
    id) || field(SHA-256 of the SPKI))`, read as a big-endian integer modulo 100000. Binding the
    server ID means a number from another server never matches.
  - **Never silent:** no trust on first use after a change, no automatic acceptance of any key.
    A certificate renewed with the same key keeps its SPKI and needs no rotation; the
    self-hosting guide tells operators to keep the key.
  - **Public CA:** a server with a certificate from a public CA, for example Let's Encrypt, needs
    no pin: the offer carries none, the device uses the platform verifier, and renewals change
    nothing. A pinned device moves to the platform verifier only through an offer without a pin
    from a device of its account, never because a certificate from a public CA appears.
  - **Not chosen:** a rotation message signed with the old key. It needs the old key to survive,
    which a broken or expired self-signed setup often lacks, and it would add a server signing
    role for transport only.
- **Accounts:** an account needs a single-use, expiring invite that the operator creates on the
  server.
- **Device sign-in:** an Ed25519 challenge proof bound to the server ID, the server URL, the
  account and the protocol version. Sessions use short-lived bearer tokens that the server stores
  only as hashes.
  - **Server URL** (conclusion, app shell security review, open point "session binding"): the
    server ID is public, so a recovery sheet or link with the real server ID and a foreign URL
    would let that host relay a device's sign-in to the real server and hold the session. The
    statement therefore carries the base URL the device connects to
    (`hangar_drive_crypto::session::base_url`, the parser's serialization ending in `/`), the
    proof request names it, and the server refuses a proof for any other address than
    `HANGAR_DRIVE_PUBLIC_URL`. That setting is required (conclusion after the end-to-end test):
    `serve` does not start without it and says how to set it, so the binding cannot be off by
    an omission; the admin commands run without it, and a proof is then refused. Test
    `the_server_does_not_start_without_its_public_url`. The SPKI is not bound: TLS ends at the
    reverse proxy, so the server does not
    know the key its clients see. Vector `session.proof`, test
    `a_proof_for_another_address_is_refused_by_a_server_with_a_public_url`.
  - **Stateless challenge** (conclusion, server security review M1): the 32 challenge bytes
    are `expiry (u64, ms) || nonce (8) || the first 16 bytes of HMAC-SHA-256(server secret,
    label || server || account || device || expiry || nonce)`. The server secret is 32 random
    bytes made at the first start in the data folder (`server.secret`). A challenge request
    writes nothing; the proof checks the tag and the expiry, and only a challenge whose proof
    verified is remembered until it expires, so it is accepted once. The device signs the 32
    bytes as before; the wire format is unchanged.
- **Sessions:** a token lives about one hour, is renewed by a new proof and is revoked at once
  when the device log removes the device. Tokens never appear in URLs or logs.
  - **Removed device** (conclusion, finding E2E-3): a removed device can no longer read the
    log that says so. A proof that verifies with the key the log last listed for a device the
    log removed is therefore answered with `DeviceRemoved` (403), the challenge used up, and
    not counted as a failed proof; any other bad proof stays `ProofInvalid`, so only a holder of
    that key learns of the removal. The proof names the length of the log the device verified
    (`ProofRequest::log_length`, a hint outside the signed statement), and the answer carries
    the log entries after it up to and including the removal, at most `MAX_LOG_PAGE`
    (`ErrorBody::removal_log`). The engine counts `DeviceRemoved` only as the answer to its own
    proof call; it forgets the account at once (security review L1, `account::forget`) and shows
    "removed by ..." when those entries continue its own verified log with a valid removal of
    itself (`AccountState::removal_in`), and otherwise stops syncing, shows the server's report
    and forgets only once the person confirms ("Follow-up check of the overall security
    review" below); `ProofInvalid` never does that. A recovery device answered so means "this
    code was used before" (E2E-5). `SessionError::Removed` in `hangar_drive_crypto::session`.
  - **Scope:** the server sets a session's scope at sign-in from the verified log. A regular
    device may make every call; a recovery device only the calls of the recovery session
    (section 4, "Recovery session").
- **Rate limits:** per IP and per account on the challenge, proof, invite, pairing and upload
  endpoints.
  - **Shape** (conclusion, server security review M1, M6): the limits are checked before a
    body is read. Each public endpoint is limited per address (IPv4, IPv6 /64) and, with four
    times the limit, per network (IPv4 /16, IPv6 /48). Sign-in is limited per account only by
    failed proofs, keyed by account and device and only for devices the log lists, so nobody
    can fill the table with invented accounts or lock an account out with challenges. A proof
    counts only after its check failed, and a valid proof always goes through, also over the
    counter (overall review M1). A full
    table evicts the entries whose window ended, oldest first. A public body must arrive
    within 10 seconds; connections per address are capped in the accept loop, except for
    trusted proxies, which limit per client themselves. Calls with a bearer token are limited
    per address and network before the token is looked up (overall review, info).
- **Client IPs:** taken from `X-Forwarded-For` only when the operator has marked the proxy as
  trusted. No proxy is trusted by default, and the self-hosting guide names the exact proxy
  address to trust, never a whole private range (server security review L1).
- **Docker defaults:** the image runs as non-root, and Compose binds to `127.0.0.1` by default,
  with a memory and a process limit (server security review M4, L7).
- **Admin commands** (conclusion, server security review L5, L6): `gc` and `purge` refuse
  while the server runs on the same data folder, which it holds locked (`server.lock`); a
  folder purge is confirmed by typing the folder ID.

### 7. Cross-platform name policy

- Names in the protocol are compared in NFC. The exact bytes from disk are kept.
- Case-only and normalization-only collisions become conflicts. A case-only rename is a rename.
  - **Case keys** (conclusion, finding M3): two names collide by case when any of three keys of
    their NFC forms is equal: the full lowercase, full Unicode case folding (which joins `ſ` with
    `s` and `ς` with `σ`, as APFS does) and the per-character simple uppercase (which joins `ı`
    with `i`, as the NTFS upcase table does). A false collision only makes a conflict copy, a
    missed one would put two names on one file, so the keys err towards collisions.
- Names that are invalid on Windows are marked "cannot sync on this device" and are never renamed
  silently. This covers reserved names even with an extension (`CON`, `PRN`, `AUX`, `NUL`,
  `CONIN$`, `CONOUT$`, and `COM` and `LPT` with a digit 0 to 9 or a superscript ¹ ² ³; conclusion,
  finding L4), `< > : " / \ | ? *`, control characters, a trailing dot or space, and names of
  more than 255 UTF-16 code units.
- **Display names** (conclusion, finding L3): device, folder and pairing names refuse control
  characters, format characters (General Category Cf, which holds every bidirectional control)
  and line and paragraph separators, so a name cannot reorder or hide the text of a prompt such
  as "Add device <name>?". File names keep their bytes; the app shows them isolated.
  - **Blank and padded names** (conclusion, finding N5): a display name also needs a visible
    character and must not start or end with white space. A name made only of white space, of
    the Hangul fillers U+115F, U+1160, U+3164 and U+FFA0 (letters that render blank), or of a
    mix of both is refused, so a prompt cannot show an empty name or a name padded to look like
    another one. A padded name is refused rather than trimmed, because the name is signed and
    sealed as given; callers trim user input before they submit it. Fillers inside a name stay
    allowed, since Korean text may use them.
  - **Visible character and padded edges** (conclusion, overall security review N12): a visible
    character is a letter, number, punctuation or symbol (General Category L, N, P, S) that is
    no filler; the blank Braille pattern U+2800 joins the fillers. The combining grapheme joiner
    U+034F and the variation selectors are combining marks and never visible, and a name may not
    start or end with them or a filler, except a variation selector right after a visible
    character, which belongs to it (an emoji such as U+2764 U+FE0F). The rule is decided by what
    a character is not (white space, Cc, Cf, Zl, Zp, M, Co, a filler, a default ignorable code
    point), so any other unassigned code point counts as visible until the tables know it.
    Default ignorable code points
    (`Default_Ignorable_Code_Point`, reserved ones such as U+2065 included, `DEFAULT_IGNORABLE_RANGES`)
    render as nothing in any renderer, so they are never visible and pad an edge like a filler
    (follow-up check of the fixes: before, a name of U+2065 alone passed as not blank). Vector
    `name.display_names`.
- **8.3 short name aliases** (conclusion, overall security review N14): a name of the shape of
  a short name (a base of at most eight characters ending in `~` and digits, an optional
  extension of at most three) is marked "cannot sync on this device" on Windows
  (`WindowsNameProblem::ShortNameAlias`). Windows opens a path by its short name too, so such a
  name can address another entry: `HANGAR~1` at the root is usually `.hangar-drive`, and a write
  under it would land in the reserved directory past the ignore list. Which short names exist
  depends on the volume and the order of creation, so every name of that shape is refused, not
  only the reserved one; elsewhere such names sync as usual.
- **Shell junction names** (conclusion, follow-up review of the Windows handles, M1): a name
  that ends in a dot and a GUID in braces (`Bilder.{0AFACED1-E828-11D1-9187-B532F1E9575D}`) is
  marked "cannot sync on this device" on Windows (`WindowsNameProblem::ShellJunction`). The
  Explorer shell takes such a folder for the namespace extension the GUID names; with
  `CLSID_FolderShortcut` and a `target.lnk` inside, a shell path through it resolves to the
  link's target, which another device could otherwise sync into a root. Files of that form are
  refused too; elsewhere such names sync as usual.
- **Code points HFS+ ignores** (conclusion, overall security review N15): the case keys drop
  U+200C to U+200F, U+202A to U+202E, U+206A to U+206F and U+FEFF before they are computed, the
  code points HFS+ ignores when it compares names (Apple TN1150, not measured on a volume), so
  two names that differ only in them collide by case and become a conflict copy instead of two
  names on one file. The comparison key keeps them.
- Long paths: the app manifest declares `longPathAware`, and file system calls use `\\?\`
  paths, because the manifest alone works only when the `LongPathsEnabled` registry value is set.
- 8.3 short names from watcher events are resolved to long names before matching.
- **Reading a file** (overall security review N6): the open uses `FILE_OPEN_REPARSE_POINT` on
  Windows and `O_NOFOLLOW` on Unix and refuses a handle that is a reparse point, so a link put
  in place of the file is never read through. The directories above the file are opened by
  handles as well, each relative to the one above it (amendments "Directory handles on Unix" and
  "Directory handles on Windows", L1), so a directory swapped for a link or junction between the
  check and the open changes nothing: the engine reads the file in the directory it checked.
  Before the Windows amendment the directories were checked by path on Windows, and a program
  that may write in the sync root could swap one of them for a junction in between and make the
  engine read, and upload, a file from outside the root.
- Locked files (sharing violations from Office, antivirus, the indexer) are retried with backoff
  and never block the whole run.
- Downloads go to a temporary file and are renamed atomically.
- **File IDs on Unix** (conclusion, acceptance review): device and inode alone do not identify
  a file, because Linux gives a freed inode number to the next new file at once (9,998 of
  10,000 delete and create cycles on ext4 below overlayfs, [[unix-inode-reuse-measurement]]). A
  file another program deleted and created again with the same size and mtime would then pass
  the replace check (L3). The file ID on Linux and macOS therefore mixes the birth time
  (`stx_btime` from `statx`, `st_birthtime`) into device and inode; it is set once per inode and
  survives writes, renames, time and mode changes, so a move keeps its ID. `st_ctime` is not a
  fallback: it changes with every rename and every time or mode change (same measurement), so
  moves would lose their ID, a directory would get a new ID with every entry added to it, and
  the engine's own `set_meta` would read as a replace. Code:
  `crates/hangar-drive-sync/src/localfs/unix.rs` (`unix_id`, read through `statx` relative to a
  directory handle since the amendment "Directory handles on Unix", with the same values std's
  metadata gave on glibc and macOS).
  - **Residual risk:** where the file system reports no birth time (ext4 with 128 byte inodes,
    ext3, 9p, NFSv3, many FUSE file systems, and kernels before 4.11 without `statx`),
    the ID stays device and inode. There, a file another program deleted and created again
    with the same size and mtime (to the tolerance) on the same inode is taken for the expected
    one: an incoming replace overwrites the other program's file instead of keeping it as a
    conflict copy, and an incoming delete moves it to the trash. The same holds for two files that get the same inode
    within one timestamp tick on a file system with coarse timestamps. The inode generation
    (`FS_IOC_GETVERSION`) would close part of it, at the cost of opening every file during a
    scan; open point.
- mtime counts only together with a hash, with a 2 s tolerance on FAT and exFAT.
- Alternate data streams and atime are not synced.

#### What is synced

The reports say nothing about links, empty directories, permissions or ignored names beyond ADS
and atime. Everything in this subsection is a conclusion of this ADR.

| Entry | Version 1 |
| --- | --- |
| Regular files | synced: content, size, mtime and the execute flag |
| Directories, also empty ones | synced; an empty directory is a directory node with zero entries |
| Execute permission | one flag, bit 0 of the entry `flags`. Linux and macOS read it from the owner's execute bit and set or clear it when writing. Windows cannot see it: a Windows device keeps the flag from the synced tree when it changes a file, and files it adds have it cleared. Other mode bits and owners are not synced |
| Hidden files and dotfiles | synced like any file. The Windows hidden, read-only and archive attributes are not synced |
| Files with the Windows system attribute | not synced (managed by the OS, for example `desktop.ini`) |
| Symbolic links, all platforms | not synced and never followed |
| Junctions, mount points and other reparse points on Windows | not synced and never followed. This includes other providers' cloud placeholders, so a scan never starts their download |
| Hardlinks | every name is synced as an independent file; the link is not kept, and equal content dedups to the same objects. The local index groups names that share a file ID, so a change through one name rehashes all of them, and a second name is never taken for a move |
| FIFOs, sockets, device nodes | not synced |
| Built-in ignore list | never added to a tree: `desktop.ini`, `Thumbs.db`, `ehthumbs.db`, `.DS_Store`, names starting with `._`, `Icon\r`, `$RECYCLE.BIN`, `System Volume Information`, `.Trashes`, `.Spotlight-V100`, `.fseventsd`, Office owner files `~$*`, Office temporary files `~*.tmp`, LibreOffice lock files `.~lock.*#`, `.hangar-drive` at every depth (security review 2026-12-03, before that only at the sync root), and `.git` at every depth (amendment 2026-11-28 "Git repositories are never synced") |

- **Reserved directory:** `.hangar-drive` at the sync root holds the root marker and the
  temporary download files. It lies on the same volume as the files, so the final rename is
  atomic. It is never synced. Since the security review of 2026-12-03 the name is ignored at
  every depth, including its case variants (`is_reserved_dir` in
  `crates/hangar-drive-protocol/src/name.rs`): below the root it is the data of an earlier sync
  root (marker, quarantine) that became part of a folder, for example the account folders of a
  device that was reset and set up again below `~/Hangar Drive`. A pure name rule keeps the scan,
  the trees of other devices and every view deciding the same. What devices before 0.3.0
  uploaded of such a directory stays on the server, carried over like an old `.git`
  (`crates/hangar-drive-sync/src/ignored.rs`), so the rule never reads as a delete.
- **Part of the protocol:** the ignore list and the exclusion rules live in
  `hangar-drive-protocol` and change only with the protocol version, so every device decides
  the same and no device uploads what another ignores.
- **Entry kinds:** `kind` in a directory node entry is 1 for a file and 2 for a directory. A
  version 1 parser refuses every other value; links can come later as a new kind.
- **Sync root:** it must not be a reparse point and must not lie inside another provider's sync
  root. [[sync-prior-art-research]] (section 6) marks the second rule as an assessment.
- **Excluded or impossible locally:** a version 1 client never adds an excluded entry to a tree.
  If an incoming tree holds an entry this device cannot create, for example a name that is a
  symbolic link locally, the entry is marked "cannot sync on this device", as for invalid
  names, and the device never deletes it from the tree.

> [!question] Unverified
> - The exact names Office and LibreOffice use for owner, lock and temporary files on each
>   platform and version.
> - Whether reading a file behind another provider's cloud placeholder reparse point starts its
>   download, and which reparse tags such placeholders use.
> - Whether NTFS reports stale size and mtime for the other names of a hardlink until the file
>   is opened, which would make the file ID grouping above mandatory rather than an optimisation.

### 8. Dependencies decided here

- **`notify`:** the change watcher, CC0-1.0. CC0 is outside the MIT, Apache-2.0 and BSD policy.
  - It is accepted as a documented exception, as the sister app already does, because CC0 waives
    all rights and is more permissive than MIT.
  - The Linux backend's `inotify` (ISC, equivalent to MIT) needs no exception: ISC is on the
    license allowlist below.
  - The workspace MSRV goes to 1.91 together with the first change that adds `notify` 9.
- **`sqlx` (server metadata):** MIT or Apache-2.0, same stack as the sister relay server.
- **Not adopted:** `fastcdc` (no CDC in version 1) and `blake3` (HMAC-SHA-256 keeps the review
  surface at the primitives the sister app already uses).
- **`unicode-normalization` (NFC names):** `(MIT OR Apache-2.0) AND Unicode-3.0`. The Unicode
  data license is permissive.
- **License allowlist:** `deny.toml` in the project root enforces this section; the CI job
  `licenses` runs `cargo deny check licenses sources` on every push and pull request.
  - Allowed for every crate: MIT, Apache-2.0 (also `WITH LLVM-exception`), BSD-3-Clause, ISC,
    Zlib and Unicode-3.0. ISC and Zlib are permissive licenses equivalent to MIT; Unicode-3.0 is
    the data license above. This also covers `inotify` (ISC) and `ring` (`Apache-2.0 AND ISC`)
    without a crate exception.
  - Every other license is allowed only for the named crate, as an exception below.
  - Paths and licenses measured with `cargo tree -i <crate> --workspace` and `cargo deny list`
    against `Cargo.lock` of 2026-11-26.
- **`option-ext` 0.2 (MPL-2.0):** pulled only by `dirs-sys` 0.5 through `dirs` 7, which
  `hangar-drive-sync` uses directly and `tauri` and `tauri-build` use as well.
  - MPL-2.0 is a file-level copyleft: its obligations cover only the MPL files themselves. The
    crate is used unmodified from crates.io, so no project file falls under the MPL.
  - Shipping a binary keeps one duty: recipients must learn where the source of the MPL files is
    (MPL-2.0 section 3.2). The unmodified crates.io source satisfies it; the release's
    third-party notices name it.
  - Alternative: replacing `dirs` in `hangar-drive-sync` (for example with `etcetera`, MIT or
    Apache-2.0) would not remove the crate, because `tauri` pulls `dirs` anyway. Accepted.
  - The same reasoning applies to the MPL-2.0 crates Tauri pulls for HTML processing
    (`cssparser`, `cssparser-macros`, `dtoa-short`, `selectors`, through `dom_query` in
    `tauri-utils` and `wry`); they get the same exception. There is no alternative short of
    leaving Tauri.
- **`xxhash-rust` 0.8 (BSL-1.0):** pulled only by `notify` 9 (section 8, `notify`), not used by
  project code.
  - The Boost Software License 1.0 is permissive like MIT; it does not even require the notice in
    binary distributions, only in copies of the source.
  - Alternative: none short of replacing `notify` with own watchers per platform, which this
    section rejected. Accepted.
- **`webpki-root-certs` 1.0 (CDLA-Permissive-2.0):** the Mozilla root certificate data, pulled by
  `rustls-platform-verifier` in `hangar-drive-sync`. CDLA-Permissive-2.0 is a permissive data
  license (keep the license text, no copyleft). Accepted as an exception; the alternative would be
  dropping the platform verifier for TLS.
- **App shell** (conclusion, 2026-11-26): the desktop app (`src-tauri/Cargo.toml`, each with its
  reason there) adds the official Tauri plugins `dialog`, `notification`, `autostart`,
  `clipboard-manager`, `single-instance` (feature `deep-link`) and `deep-link` (MIT/Apache-2.0),
  `keyring` 4 with `keyring-core` for the OS keychain, as the sister app does, `qrcode` 0.15
  (MIT/Apache-2.0, without the `image` feature) for the pairing QR code, and `resvg` 0.50
  (Apache-2.0 OR MIT, without default features) as a build dependency that rasterizes the tray
  icons from `src/tray/icons/*.svg`. Four crates they pull need an exception, checked by
  `cargo deny`:
  - `clipboard-win` 5 and `error-code` 3 (BSL-1.0): the Windows clipboard of `arboard`, pulled by
    the clipboard plugin; BSL-1.0 is accepted on the same grounds as `xxhash-rust`, and the
    sister app ships the same crates.
  - `tiny-keccak` 2 (CC0-1.0): pulled by the deep link plugin through `rust-ini`,
    `ordered-multimap`, `dlv-list` and `const-random`; CC0 is accepted on the same grounds as
    `notify`.
  - `arrayref` 0.3 (BSD-2-Clause): pulled by `resvg` through `tiny-skia-path`, at build time only,
    so it is not part of the shipped app. BSD-2-Clause is BSD-3-Clause without the endorsement
    clause, so it is at least as permissive. Alternative: tray icons rasterized once and committed
    as PNGs, which drift from the SVGs the window generates and tests.
- **Signed updates** (conclusion, app shell security review): `tauri-plugin-updater` 2.14
  (Apache-2.0 OR MIT, without default features, with `rustls-tls` and `zip`) installs an update
  only when its minisign signature verifies against the public key in `tauri.conf.json`; it is
  registered only once that key and an endpoint are there, and the command `install_update`
  refuses until then. It adds `minisign-verify` (MIT); `reqwest`, `rustls` and `ring` are in the
  tree through the sync crate already. Key handling: [[0002-version-scheme]], "Signed updates".
- **Exceptions pinned to versions** (conclusion, security review I2): every license exception in
  `deny.toml` names the exact locked version (`notify@9.0.0`, ...), so a new version fails the
  check until its license was looked at again. `cargo deny --locked check advisories` runs in the
  job `licenses` too; the advisories it lists with a reason are the zbus 5 D-Bus crates merged
  into zbus 6 (RUSTSEC-2026-0370, -0371, -0372, Linux, through `keyring` and the notification
  and single instance plugins) and `proc-macro-error` (RUSTSEC-2024-0370) of Tauri's GTK 3
  stack. cargo-audit also warns about RUSTSEC-2024-0429 (glib 0.18 `VariantStrIter`, unsound,
  never called here) and RUSTSEC-2026-0543 (chrono, locked but in no build), which cargo-deny
  does not match against the graph.

## Consequences

- The data model and the crypto formats are fixed before any sync code exists, which is the
  cheapest moment to get them right.
- **Exact sizes:** the server cannot see them, because of Padmé padding. Small files cost one
  object each, and dedup is weaker than with CDC for files edited in the middle.
- **Visible metadata:** the server still sees object counts, object types and padded sizes,
  the padded sizes of records and sealed pairing names (overall security review N13; before,
  exact sizes, which told the number of folders, devices and generations),
  upload and commit times, which device wrote, the device log, the reference graph between commits and objects,
  merges, side commits and re-anchor commits, live and retained bytes, and upload volume per
  device. The README and
  the UI state this honestly.
- **One head:** a device publishes only while it reaches the server. Concurrent writers retry
  their merge, and the version that reached the server first keeps the name.
- **Commit bodies:** the bodies of heads are kept for the life of a folder, without server times
  or reference deltas once their trees expire. They hold no content, but show the server for as
  long which device wrote how many heads in which order; deleting the folder or an operator
  purge removes them. The commit table grows with the number of heads.
- **Disk sizing:** with quota Q, headroom H, account budget B per 24 hours, window W days,
  upload age limit M days, minimum count cap C, record cap R and pin cap `P = Q + H`, the
  objects and records one account can keep stored at a time T are bounded by
  `(Q + H) + B × (W + M) + P + P + C + R`,
  that is `3 × (Q + H) + B × (W + M) + C + R` (conclusion, from the rules of section 5; R and
  the side commit rules since the server security review, H1 and L3). Each stored object
  is in exactly one retention class (section 5, "Retention classes"), so the terms below never
  count a byte twice:
  - Classes 1 and 2, live or kept for the window at T: every such object was live at some time
    in the last W days, or was uploaded in them (side commits and uploads whose commit never
    came included). It was therefore live at the start of the window, at most `Q + H` because
    the upload and commit checks keep live bytes within the quota plus the headroom, or it
    became live later, in one of two ways. Either the budget counted it in the last W + M days, at
    most `B × (W + M)`: a revived object at the commit that made it live, a new object at its
    upload. The extra M days cover objects uploaded before the window and committed in it, which
    the commit does not count again; an upload without a commit is deleted M days after its
    upload at the latest, so none is older (amendment "uploads longer than a day"; with M = 1
    this is the former `B × (W + 1)`). A side commit retains only what it adds, for the window after its upload;
    each such object was uploaded then (counted at upload) or revived then (counted at the
    commit, H1), and a side commit never extends its base's tree, so side commits add no term. Or the pin restore allowance revived it free, at most P in the last W days.
    That allowance term is the longer retention of pinned bytes: at most P of them, for at most
    W days beyond the end of their pin.
  - Class 3, held only by admitted pins: at most P at every time, because the pin cap is checked
    in every garbage collection step, not only when a pin is made.
  - Class 4, held only by the minimum count: at most C.
  - Records: at most R per account, outside the object classes.
  - The bound holds after every garbage collection step; between two steps, objects that became
    deletable since the last one come on top.
  - With the defaults (B = Q, W = 30, M = 7, C = Q, R = 64 MiB) that is `41 × Q + 3 × H + R`
    (`35 × Q + 3 × H + R` with M = 1), plus the
    commit bodies, a few hundred bytes per head. The self-hosting guide explains this. The earlier bound,
    `34 × Q + H`, counted the pins as Q and had no allowance term; it also did not hold, because
    the pin cap was checked only when a pin was made.
  - **The pin attack, replayed** (section 5, "The attack it stops"): with the cap checked only
    at creation, 90 daily garbage pins of up to Q each could hold up to `90 × Q` in class 3 after
    their windows ended, far beyond the bound. With the lasting cap, the first garbage tree takes
    up to Q of P and every later one lapses when its window ends, so class 3 stays at most P.
    The garbage still in the window was paid from the budget and is inside `B × (W + M)`.
    Reviving pinned garbage free to keep it stored is limited to P per window by the allowance.
- **Local plaintext:** synced files and the local sync index, which holds names, are plaintext
  on disk. Version 1 relies on OS disk encryption and says so.
- **Device trust:** one compromised device can read everything and lock out the others. Retention,
  anomaly pinning, removal notifications and the recovery code limit the damage, but it is
  inherent to devices with equal rights.
- **Server trust:** the backup protects against clients, not against the server or a lost disk.
  The documentation recommends a second copy (3-2-1), and a second backup target can come later.
- **Unreviewed protocol:** the protocol is built by hand from standard parts. An external
  cryptographic review and a penetration test of the server are **release blockers**. The review
  list is in [[threat-model-and-crypto-design]] (section 7.2); it also covers the conclusions of
  this ADR: the single head and its merge rules, the fork claim and the empty seen vector, the
  kept commit bodies, the change feed and record freshness, the quota, budget and pin rules,
  the minimum count cap and the disk bound, the lasting pin cap `Q + H` with admission in
  creation order and the retention classes, the pin restore allowance and its residual risk,
  the flow "burst, remove the device, reset the whole folder" without a quota exemption and the
  garbage pin a restore can set off, the re-anchor after an older server state with its
  residual risk, the republishing of account state and the re-anchor mark, the pin rotation and
  the server key number, the conflict link and the per-device dismissal of anomaly warnings.
- **Joint work with the sister project:** the shared crypto core needs a refactoring there.
  Until it lands, Drive's builds depend on a pinned commit of that repository.

## Evidence

- [[sync-prior-art-research]]: prior art table, Nucleus lessons, watcher limits per platform,
  placeholder APIs, storage and transport, Windows pitfalls, ransomware protections.
- [[threat-model-and-crypto-design]]: threat model per attacker, key hierarchy, formats,
  rollback and fork analysis, retention rules, reuse options, risks R1 to R12.

## Next steps

- [ ] `notify` spike on Windows: buffer overflow under bulk copies, rename pairing (measurement
      filed under `raw/`).
- [ ] Agree on the shared crypto core with the sister project.
- [ ] Protocol crate: item IDs, object and commit types (at most two parents, empty seen
      vector, commit `flags` with the re-anchor bit), directory entry kinds and flags with
      `conflict_of`, change feed entries, ignore list and name policy, with tests.
- [x] Server: accounts, invites, device sign-in, object store, commit log with compare-and-swap,
      change feed, retention with the minimum count cap, the pin cap checked in every garbage
      collection step and the retention classes, quota checked at upload and at commit,
      directory node headroom, device and account upload budgets that also count revived bytes,
      the pin restore allowance, the server key number in the CLI.
- [x] Self-hosting guide: check the reverse proxy defaults that affect 4 MiB chunk uploads and
      long-lived SSE connections (nginx `client_max_body_size`, `proxy_read_timeout`); explain
      disk sizing.
- [ ] Sync core with simulation tests (including the merge rules, the join of a non-empty local
      folder, long offline periods and the re-anchor),
      then the first end-to-end sync of one folder.

## Amendment 2026-11-26: own crypto crate first

- **Change:** `crates/hangar-drive-crypto` is built now as a standalone crate in this
  repository. It does not depend on the sister app's team crypto crate, neither as a git
  dependency pinned to a commit nor otherwise. This replaces, for now, the second point of
  "Code: option B" in section 4 and the matching point under Consequences ("Until it lands,
  Drive's builds depend on a pinned commit of that repository").
- **Why:** the labels of the sister crate are fixed to `hangar-team/v1/` in its code, so Drive
  cannot reuse its identity, log, epoch, record and recovery code under the `hangar-drive/v1/`
  labels this ADR requires ("Separate identities", section 4) without first changing that crate.
  A shared core can only be extracted after a refactoring there, which is agreed with the sister
  project before it starts. Waiting for it would block the protocol, the server and the sync
  core; a git dependency on today's crate would give Drive the wrong labels.
- **What stays the same:** the crate uses exactly the primitives, crates and versions of the
  sister crate (table in section 4, plus `hkdf`, `sha2`, `hmac`, `getrandom`, `zeroize` and
  `subtle`), so the review surface does not grow and the lock file holds no second copy of a
  crypto crate. Every label starts with `hangar-drive/v1/`. Code taken from the sister crate
  (MIT, same owner) carries a comment naming its origin.
- **Differences in substance** (conclusions, part of the external review): the account log has
  one member, no roles and its own entry kinds (create, add device, remove device, rotate
  epoch); while a rotation is due after a removal, it accepts only further removals and the
  rotation, and one added regular device from a recovery device. Records carry a version per record instead of a per-device counter; the replay guard
  refuses older versions and a different record under an accepted version. There is no history
  link, because folder key rings hold every generation.
- **Format changes after the security review of the crates** (2026-11-26, findings M1, M4, L1,
  L6; formats of version 1, nothing was stored before them, so the version bytes stay 1; the
  fixed vectors in `crates/hangar-drive-crypto/testdata/vectors.json` and `test_vectors.py`
  hold the new bytes):

  | Format | Change |
  | --- | --- |
  | Folder key ring | each entry is `generation (u32) \|\| created at log index (u64) \|\| FK (32)`; the index is at least 1, never decreases along the ring and is never above the log head index of the ring's record |
  | Pairing offer | the offer bytes are followed by the inviter's Ed25519 signature over `field("hangar-drive/v1/pairing-offer") \|\| offer`; the server URL is stored in the WHATWG serialization (for example `https://drive.example/`) |
  | Commit `flags` | bit 1 marks a side commit, in the signed body |
  | Log append call | `device_wrap`: the new device's wrapped key of the current epoch, with an add device entry; never together with rotation `wraps` |
  | Account record `device-names` | `0x01 \|\| count (u32) \|\| count x ( device id (16) \|\| field(name) )`, sorted by device ID; names follow the pairing name rule |

- **Rule changes from the same review** (conclusions): the log append call is one batch of
  removals with their rotation, or one added device, and leaves no rotation due (M5), with the
  one recovery exception of section 4; records and commits of removed devices need a current
  sender, the re-seal of every record and a barrier commit per folder (H1, sections 3 and 4);
  the recovery session scope (section 4); the side commit's generation and log head are not
  below its base's (L1); discarded re-anchor heads (L2).
- **Rule changes from the review of the sync engine** (2026-11-26, conclusions): the removal as
  a resumable job that any current device completes (N1, section 4, "A resumable job"); the
  check before a barrier needs a barrier permit of the last removal and reports the heads of
  removed devices it let in (N2); a name the file system reports as existing although the tree
  says it is free is marked "cannot sync on this device" (N3); device names in conflict copy
  names have `/ \ :` and the other characters Windows refuses replaced, and API paths are
  appended to the base URL's path instead of `Url::join` (N6).
- **Later:** the shared core stays the goal of option B. When it exists, Drive moves to it only if
  its formats produce the same bytes as `hangar-drive-crypto` under Drive's labels, checked
  against the fixed vectors in `crates/hangar-drive-crypto/testdata/vectors.json`; otherwise
  Drive keeps its own crate for the differing parts, because stored logs, records and commits
  must stay readable.

## Amendment 2026-11-26: app shell and the second engine review

Conclusions of wiring the desktop app to the sync engine and of the open points N1 to N5 of the
second sync engine review. Formats of version 1 that were never shipped change in place.

- **Recovery sheet, version 2 (N1, covers N6):** `0x02 || account ID (16) || server ID (16) ||
  genesis (32) || pin flag (0x00 or 0x01) || SPKI pin (32, with flag 0x01) || server URL`, in
  `hangar_drive_crypto::recovery::RecoverySheet`, with the vectors `recovery.sheet` and
  `recovery.sheet_unpinned` in `testdata/vectors.json`, recomputed by `test_vectors.py`.
  - **Genesis anchor:** the hash of the account's first device log entry. The first entry is made
    when the code is shown, before the invite is redeemed (`account::Genesis`), so the sheet can
    name it; nothing reaches the server before the typed check group, as before (ux-concept
    4.2.1).
  - **Recovery checks it twice:** the recovery session's verified log must start with the anchor
    (otherwise "unknown code"), and the new device joins with the anchor and the head of its own
    add device entry, so neither session can be handed another account's log or a made-up one.
  - **Pin:** a sheet printed for a self-signed server carries the pin this device trusts, so the
    recovery's first connection is pinned like a pairing's; a sheet for a public CA carries none.
  - Version 1 sheets (without anchor) are refused.
  - Superseded by version 3 (amendment "Recovery link bound to the code"): the anchor alone does
    not stop a forged account that lists the recovery device.
- **Log length (N4):** reading a device log refuses a server's page that claims more than
  `MAX_LOG_ENTRIES`, before any entry is read, and stops after at most that many pages
  (`recovery::fetch_log`, `Account::sync_log`).
- **Invite check (N3):** `checkInvite` answers the host in its ASCII (punycode) form, whether a
  label is punycode and whether the link pins a key, so the window can warn before anything is
  sent. A recovery checks the new device's name first and answers `blank` or `edgeWhitespace`.
- **Pairing confirmation (N2):** before a new device sends anything, `inspectLink` reads an
  invite, a pairing offer or a recovery sheet offline and names its host and account, so the
  person confirms them first; a pairing offer carries the account ID on both screens, and after
  joining `pairResult` carries the account's devices for the person to confirm as their own.
- **Re-seal without folders** (found while testing a renewed recovery code): a removal in an
  account without folders left the device names sealed under the old epoch, so a device added
  later could not read them. The re-seal is now due whenever an account record was sealed before
  the last removal, not only a folder key ring (`Account::reseal_due`).
- **Renewed recovery code (ux-concept 10.3):** `renewRecoveryCode` shows a new code; the typed
  check group adds its recovery device and then removes the old one with its rotation, so closing
  the dialog midway leaves the old code valid and a failure in between leaves both valid, never
  none.
- **Reserved directories (N5), mtime tolerance on Linux, invite link and `/join` page:** see the
  log entry of the same day; the server prints the whole invite link from
  `HANGAR_DRIVE_PUBLIC_URL`, with the pin only on request, and serves a static `/join` page under
  its own strict CSP whose first-party script builds the deep link in the browser, so the invite
  never reaches the server.
- **App shell:** the index and the shell's `settings.json` live in the platform's local config
  folder (`dirs::config_local_dir()/Hangar Drive`), which the root check refuses as a sync root;
  secrets only in the OS keychain (service `hangar-drive`, Windows persistence `Local`); one
  instance per user session in every build, because two instances on one index and one folder
  would fight over every file; autostart on by default, applied once in release builds.

## Amendment 2026-11-26: security review of the app shell

Fixes of the app shell's security review (M1 to M3, L1 to L7, I1 to I4), each with a test.

- **Clipboard (M1):** codes and pairing links are copied with `write_secret` of the clipboard
  plugin, which on Windows adds `ExcludeClipboardContentFromMonitorProcessing` (no history, no
  cloud clipboard) and elsewhere the clipboard managers' concealed hints, and cleared after a
  minute unless something else was copied (`src-tauri/src/clipboard.rs`). `readClipboardText`
  returns only a Hangar Drive link or a code, otherwise `""` (L2).
- **Recovery file (M2):** the save dialog starts in Downloads, and a place below OneDrive
  (`OneDrive`, `OneDriveConsumer`, `OneDriveCommercial`, registry), Dropbox, Google Drive,
  iCloud Drive, `~/Library/CloudStorage` or `~/Library/Mobile Documents`, or on a volume labelled
  "Google Drive", gives `SaveResult` `inCloudFolder`.
- **Print window (M3):** the sheet is served once from memory over the app's own scheme
  `hangar-print` under a random path, dropped and wiped when served, in an incognito WebView that
  may navigate nowhere else (L3); no `data:` URL any more.
- **Secrets on removal, reset and uninstall (L1):** a device that learns it was removed forgets
  the account at once (`device-identity`, `epoch-1` to the newest epoch plus a margin, the stored
  account and the folders' sync state; the files stay) and keeps the "removed" warning until it
  is set up again; `resetDevice` does the same without the warning; a join that fails after the
  identity was stored, or joins another account, leaves nothing behind. The NSIS uninstaller
  starts the app with `--uninstall-cleanup` (not on an update), which forgets the secrets and
  removes the index folder. Narrowed later to an uninstall with the "delete app data" box
  ticked, see the amendment "Installer upgrade keeps the device keys".
- **Defense in depth (L2):** accepting a pairing request and deleting a folder everywhere ask
  again in a native dialog that names the device and its safety number, or the folder. Folder
  places reach the backend only as tokens of `pickFolder`, `defaultFolderPlace` and
  `listAccountFolders`.
- **Navigation (L3), folder checks (L4), file manager (L5), bidi isolation (L7):** the main
  window is built in code with a navigation guard (own origin, the dev server only in a
  development build); a new root is checked before it is created
  (`roots::check_planned_root`); on Windows the file manager is driven through
  `SHOpenFolderAndSelectItems` and `ShellExecuteW` on a canonical path inside the folder; the
  backend's texts isolate names with RTL letters or bidi controls (FSI ... PDI) as the window's
  `isolateName` does.
- **Recovery head (I1):** see section 5, "Residual risk: withheld log entries".
- **Error report (I3):** paths in an engine error lose the user name (`~`, `<user>`).
- **Development builds (I4):** keychain service `hangar-drive-dev` and the index in
  `<local config>/Hangar Drive/dev/`.
- **Session binding:** section 6, "Server URL".

## Amendment 2026-11-26: end-to-end test against the real server

The end-to-end test `crates/hangar-drive-sync/tests/e2e_server.rs` (the real server with real
engines, file systems and HTTP clients) found six errors; each has its own test, and the core
flow runs without workarounds.

- **E2E-1, account creation:** the group check redeemed the invite without a session and then
  called endpoints that need one. It now has two steps: `Account::create_from` redeems the
  invite and stores identity and account at once, marked as not set up; `Account::finish_setup`
  signs in as the new device, reads what an earlier attempt got through and adds the first epoch
  and the device names. The engine carries an unfinished setup on at the next confirmation or
  tick, also after a restart, and the server answers a repeated creation (used invite, same
  account, the same entry 1 byte for byte) with the same success, so a lost answer does not
  strand the account.
- **E2E-2, first commit of a new folder:** section 3, "Unknown folder". The engine no longer
  swallows a failing folder round: after three failed rounds in a row the folder shows a banner
  (`refused`, or `quotaFull`, `serverDisk`, `updateRequired` by the error).
- **E2E-3 and E2E-5, removed devices:** section 6, "Removed device".
- **E2E-4, recovered device name:** the recovered device writes its name into the sealed device
  names, as pairing does; should that fail, `finish_recovery_cleanup` writes it after its
  re-seal.
- **E2E-6, device name on the server:** section 4, "Sealed name", and section 3, "Pairing
  slots".
- **Public URL required:** section 6, "Server URL".

## Amendment 2026-11-26: the window's last commands

The window called nine commands the app shell did not have yet (`disconnectThisDevice`, `undo`,
`restoreDeletedFolder`, `cancelRestore`, `redownloadFolder`, `getServerNumber`,
`confirmServerNumber`, `fixServerWithOffer`, `restoreRemoteDeleted`). They now run in the engine
(`crates/hangar-drive-sync/src/engine.rs`, `folder.rs`), with the shell as a thin layer; a test of
the shell (`every_command_the_window_calls_exists_with_its_arguments`) reads the window's bridge
and fails for a command the shell lacks or an argument name it does not read. Conclusions:

- **Disconnecting this device** (conclusion): after "these are not my devices" right after a
  join (security review N2) and from the device list, the device forgets the account at once, as
  a reset does (L1): its identity and every epoch secret leave the keychain, the account and the
  folders' sync state leave the index, and its session token, which lives only in memory, goes
  with the connection. It cannot take itself out of the account's log, since no device removes
  itself (section 4, the log rules), and the server has no call that ends a session; a token runs
  out on the server within the hour (`SESSION_SECS`). So the device stays in the log of that
  account until a device of that account removes it. That is harmless: the entry only names
  public keys, and the private keys that could use them are gone, so nobody can sign in as that
  device, open an epoch secret wrapped to it or sign anything in its name. A device the person
  pairs again later is a new device with new keys. Before any folder is chosen nothing of this
  device reached the other account. Tests `disconnecting_after_the_join_forgets_the_strangers_account`
  (engine) and `disconnecting_this_device_forgets_the_account` (shell).
- **Undo** (conclusion; section 5, "A restore is a commit"): "Keep this", a restored file, a
  folder reset and restored trash items answer with an undo token. The token names what the
  action changed in the remote tree, each item with its node before (`UndoState`), kept in memory
  for the last 20 actions. Undoing publishes the device's own pending changes first (a "keep
  this" lives on the disk until its round) and then a new commit that puts exactly those items
  back, so the history keeps both states and changes of other devices since stay. An item the
  server never held is left alone. Where no token can be drawn the window shows no "Undo".
- **Folders deleted everywhere** (section 3, "Folder list"): the sealed folder list carries no
  retired entries, so every device remembers the folders it saw in the list and keeps one that
  left it under "Gelöschte Ordner" for the retention window. Bringing one back undoes the retire
  call (`DELETE /api/v1/folders/{folder}/retire`, `ServerApi::bring_back`) and then names the
  folder in the list again; both steps may be repeated.
- **Restores that wait for the upload budget** (UX 9.1): a restore the server holds back with
  `budget_exceeded` is a stored job, tried again every 15 minutes and computed on the then
  current state; `cancelRestore` drops it, and a job that expired or no longer fits leaves the
  list.
- **Download again** (UX 8.2): only for a folder stopped because its marker is missing. The shell
  checks and creates the old place, and the folder forgets what it held on disk while it keeps
  its verified chain, marks and history, so its protection against an older state stays.
- **Pin rotation** (section 6): `getServerNumber` shows the server key number of the key the
  server presented in the aborted handshake (the HTTP client keeps its SPKI hash after a
  mismatch, `ServerApi::seen_pin`); `confirmServerNumber` takes exactly that key, after one more
  question in a native dialog that shows the number (security review L2, now three actions),
  and only while it is still the key of the number shown (`confirm_server_number(&pin)`, overall
  security review N7). An
  offer (`fixServerWithOffer`) gives only URL and pin, through
  `PairingOffer::server_address`; for an offer whose log head is newer than the verified log,
  the log is fetched through the offered address, verified from the anchor and the offer checked
  again, and the old address stays on any failure.
- **Files another device deleted** (UX 8.1): one activity entry per round and folder, with
  "Wiederherstellen", which restores every file of it that is still gone from the head before the
  round, in one commit; a file that came back meanwhile stays as it is.

## Amendment 2026-11-26: overall security review

Fixes of the overall security review of engine, crypto, protocol and server (H1, H2, M1 to M3,
N1 to N7, N12 to N15 and the info points), each with a test that replays the attack and fails
without the fix.

### Engine

Tests in `crates/hangar-drive-sync/tests/` unless named otherwise.

- **Pairing only without an account (H1):** `EngineCore::start_pairing` refuses while the device
  belongs to an account or a pairing is open, and `Account::join` refuses
  (`SyncError::AlreadySetUp`) before it writes anything when the keychain holds an identity or
  the index an account. The join stores its identity and epoch secrets under the same keychain
  names, so a compromised window could pair a set-up device into a stranger's account: its
  identity was replaced, the clean-up of a failed join deleted its epoch secrets, and the folders
  the person then added went to the stranger. A failed join now deletes exactly what it wrote
  (its identity, the epoch secrets it fetched, the account it saved), and a refused join ends
  the pairing instead of retrying. Test `pairing_guard.rs`, taken over from the review's proof of
  concept, and `a_join_over_a_stored_identity_touches_nothing`.
- **"Removed" from the server (H2):** `device_removed` counts only as the answer to the
  device's own proof (`NetError::DeviceRemoved`); on any other route it is a protocol error,
  since a token says nothing about which key made it. How the engine then decides was changed
  by the follow-up check (amendment "Follow-up check of the overall security review", H2): it
  forgets at once on a removal it verified in the log the server sends with the answer, and
  never by itself otherwise. Without such a removal it stops syncing, shows
  `Warning::RemovalReported`, signs in again once an hour with a fresh challenge and proof, and
  forgets the account (L1) only when the person confirms (`confirm_device_removed`, the
  shell's `confirmDeviceRemoved`); a proof the server accepts again ends the report. A clock
  set back since the last report makes the probe due at once (follow-up check of the fixes:
  before, the device stayed stopped until the clock caught up, also when the server accepted
  it again; `a_clock_set_back_does_not_stop_the_probes`).
  - **The trade-off against L1:** replaced by the follow-up check (H2 there): the automatic
    forgetting after three answers over a day is gone.
  - Tests `removal_report.rs` (`device_removed_on_the_feed_does_not_forget`, the confirmation,
    `a_bare_removal_answer_never_forgets_by_itself`, a server that accepts the device again),
    `removal_proof.rs`, `http.rs`
    (`device_removed_counts_only_as_the_answer_to_the_proof`) and the end-to-end flow.
- **Offers with a new server identity (M2):** `fix_server_with_offer` checks an offer whose log
  head is ahead of the verified log through a temporary connection to the offered address: the
  log goes into a fresh `AccountState`, which must contain the device's own verified head, and
  the offer's signature is checked against it. Nothing is stored and the account is not
  refreshed until the address is taken; before, the refresh through a forged offer's server
  stored its feed cursor (up to `u64::MAX`, a freeze) and records before the check. A feed
  sequence below the device's cursor is an older state: the cursor goes to 0, the whole account
  is read again and verified as always, and the window shows `ServerNotice::OlderAccountState`.
  Tests `older_feed.rs` (`a_forged_offer_touches_nothing_before_its_signature_is_checked`,
  `a_feed_sequence_pushed_to_the_maximum_does_not_freeze_the_device`).
- **Trees beyond the limits of a folder (M3):** decoding a server's tree stops at 512 levels and
  2^20 items before more objects are fetched (`codec::MAX_TREE_DEPTH`, `MAX_TREE_ITEMS`; 512
  levels is the deepest path macOS's `PATH_MAX` of 1024 bytes can hold, and 2^20 items keep the
  three trees of a folder below about a gigabyte), and `Tree::check` and the encoder's order
  walk the tree once, O(n), where the walk from every item to the root was O(n x depth). A head
  beyond the limits is taken into the verified chain and the history, but its tree never: the
  folder stops (`StopReason::TreeLimit`, `Warning::TreeLimit`), and "Undo a device" publishes on
  that head with the reference delta computed by `codec::reachable`, which lists a tree's
  objects without building it (bounded by `MAX_REACHABLE_OBJECTS`), then makes the folder
  active again. Measured (debug build, Windows): a chain of 40,000 directories is refused after
  513 directory nodes in about 40 ms, and `Tree::check` of it takes about 60 to 100 ms. Tests
  `tree_limits.rs`.
- **The confirmed server number (N7):** `confirm_server_number(expected_pin)` takes the key only
  if it is still the candidate of the number shown; `ServerNumberView::pin` (not serialized for
  the window) carries it to the shell. A number shown again for another key in between keeps
  the old pin. Test `the_server_number_confirmed_becomes_the_pin` (`commands.rs`).
- **No proxy for loopback (N5):** plain HTTP, allowed only to the loopback address, never goes
  through a proxy of the environment (`no_proxy`); for https the environment's proxy only
  tunnels the end-to-end checked TLS connection (`docs/self-hosting.md`, "Forward proxies on the
  devices"). Test `http_proxy.rs`.
- **Reading a file (N6):** section 7, "Reading a file", with its residual risk. Test
  `a_link_in_place_of_a_file_is_not_read` (`localfs.rs`); it needs the right to create symbolic
  links, which Windows grants only in developer mode, and skips without it.
- **Info:** the quarantine is cleaned with every hourly scan (`FileSystem::housekeeping`), not
  only when a root is opened (`the_quarantine_is_cleaned_while_the_root_stays_open`);
  `inspectLink` names a punycode host for a pairing offer and a recovery sheet as for an invite
  (`InspectedLink::*::punycode`, `inspect_link_names_a_punycode_host_of_an_offer_and_a_sheet`);
  the pin mismatch flag explains only a failure of the TLS handshake, so a timeout after a
  mismatch is "unreachable" (`a_later_timeout_is_not_reported_as_a_pin_mismatch`); release
  builds keep integer overflow checks (`[profile.release] overflow-checks = true` in the root
  manifest, with its reason).

### Crypto and protocol

- **Signature before the log (M2):** `PairingOffer::server_address` checks the signature first
  when the inviter is a current, regular device of the verified log, so a forged offer in a
  known device's name with a head far ahead is `Signature`, not `AheadOfLog`; only an inviter
  the log does not list yet makes the device fetch the log
  (`a_device_of_the_account_takes_url_and_pin_only_from_a_signed_offer`).
- **Display names (N12), short name aliases (N14), code points HFS+ ignores (N15):** section 7.
  Tests in `crates/hangar-drive-protocol/src/name.rs`, vector `name.display_names` (24 names).
- **Padmé for records and sealed names (N13):** formats of version 1 that hold no data yet
  change in place; the vectors and `test_vectors.py` hold the new bytes
  (`records_are_padded_with_padme`, `sealed_names_are_padded_with_padme`).

  | Format | Change |
  | --- | --- |
  | Sealed account record | the ciphertext seals `length (u64) \|\| plaintext \|\| zeros` to `padme(8 + len)`, checked strictly on opening (`OpenError::Padding`); the largest record is `MAX_RECORD_LEN`, the bound the server checks |
  | Sealed pairing name | the ciphertext seals `length (u64) \|\| name \|\| zeros` to `padme(8 + len)`; the server accepts 10 to 144 padded bytes (`SEALED_NAME_MIN_PADDED`, `SEALED_NAME_MAX_PADDED`) |
  | Pairing name key | HKDF info `field("hangar-drive/v1/pairing-name-key")`; the associated data keeps `pairing-name`, so no byte string serves as both |

- **Framing (info):** a field of 4 GiB or more panics as a documented invariant instead of
  saturating its length prefix, which gave two different field lists the same bytes
  (`framing::length_prefix`, also for the framed hash and MAC); every field is bounded far
  below that by the protocol limits before it is framed
  (`a_field_of_four_gib_is_refused_not_saturated`).
- **Keys only from the verified log (info):** `AccountKey::derive` and `RecordCipher::new` are
  crate-internal; outside the crate a record key comes only from `AccountKey::for_epoch` and
  `RecordCipher::for_epoch`, which check the secret against the epoch's commitment.
- **`MAX_GENERATIONS` (info):** a folder key ring holds at most 4096 generations
  (`folder_keys::MAX_GENERATIONS`); every device removal adds one to every ring, so the bound
  is far above any account's life, and a ring that claims more is refused before it is read,
  which bounds the work and memory of opening one.
- **Corrections of the design report** (info; the raw report stays as it was): Padmé pads every
  object, full chunks included, because the 8-byte length prefix makes a full chunk `4 MiB + 8`
  bytes, which pads to `4 MiB + 128 KiB` (about 3 %), not only a file's last chunk; and the
  pairing secret P is 128 bits (16 bytes, `recovery::ENTROPY_LEN`), as section 4 says, not 32
  bytes.
- **Fuzz targets (info):** `decode_sheet` (`RecoverySheet::decode`), `open_name` (sealed pairing
  names, `PairingSecret::open_name` is public for it) and `decode_api_json` (the JSON of the
  server API) in `crates/hangar-drive-crypto/fuzz`; they build with `cargo check`, a fuzz run
  needs nightly.

### Server

Tests in `server/tests/overall_review.rs` unless named otherwise.

- **Failed proofs (M1):** a proof is checked first; only a failed check counts against the
  device's failure counter, and only for a device the log lists, in the address branch (a proof
  signed for another URL) as in the signature branch. Over the limit a failing proof is answered
  `rate_limited`, but a valid proof always goes through. Anyone who knows the account and device
  IDs can send bad proofs in a device's name, so a counter that also refused the valid proof let
  a third party lock the device out; the counter guards nothing a valid Ed25519 proof needs.
  Tests `m1_a_third_party_does_not_lock_a_device_out` and the reversed
  `sign_in_invite_pairing_and_upload_are_rate_limited` (`flows.rs`).
- **Bring-back and the allowance (N1):** the pin restore allowance covers bringing back a
  retired folder once per pinned head. Migration `0003_overall_review.sql` adds
  `pins.brought_back_ms`; a bring-back takes the allowance only while no pin on that folder and
  head carries it, and sets it on all of them, so a pin of a later retirement of the same head
  does not reopen it. Otherwise a device could retire and bring back a pinned folder over and
  over for free, until the allowance it drained was missing for the restore it exists for. Test
  `n1_the_allowance_brings_a_pinned_folder_back_only_once`.
- **Folder removal after the collection (N2):** a folder the collection deletes gets a row in
  `folder_tombstones` in the same transaction, and the row goes only after the folder's
  directory was removed. While it exists, `find_or_create` refuses to make the folder ID again
  (`rate_limited`, retried by the device). Before, an upload between the collection's commit and
  the removal created the folder again, put its file into the old directory and lost it with
  the directory, while its row stayed: a committed object without a file. A tombstone left by a
  crash is finished by the next step of the account. Chosen over renaming the directory before
  the commit, which leaves objects without files when the transaction then fails or the process
  dies in between. Tests `n2_an_upload_while_a_deleted_folder_is_removed_is_not_lost` (the
  store stopped inside `delete_folder` through `Deps::store_layer`) and
  `n2_a_tombstone_left_by_a_crash_is_finished_by_the_next_step`.
- **Unlisted proxy (N3):** a request whose peer is a private, shared (RFC 6598), loopback or
  link-local address, sends `X-Forwarded-For` and is not a trusted proxy logs one `operator
  warning` per address (at most 64 addresses), since every client behind such a proxy shares its
  rate limits. The header stays ignored; a public peer with the header is an ordinary client and
  is not reported. A warning at start is not possible: the server learns its proxy only from
  the first request. Unit test
  `a_local_peer_with_a_forwarded_header_that_is_not_trusted_is_found_once` (`client_ip.rs`).
- **Memory of the largest commit (N4):** measured with a counting allocator
  (`server/tests/commit_memory.rs`, `#[ignore]`, release build): a commit with
  `MAX_REFERENCE_DELTA_IDS` (1,048,576) added IDs, a 67 MiB body, held 312 MiB of heap at its
  peak. Two causes: the IDs bound as one `Vec<String>` plus one JSON text (about 160 MiB), and the
  body buffer grown by doubling (a 128 MiB buffer and the copy from the 64 MiB one). The IDs
  now go to SQLite in pages of 4096, written straight into one reused text, and the body buffer
  is reserved at the announced `Content-Length` (within the limit). Peak after: 115 MiB, the body
  plus the parsed IDs. At the 80 MiB body limit, with a side delta, that is about 140 to 175 MiB
  per call, so `HANGAR_DRIVE_HEAVY_REQUESTS` stays at 4: about 0.7 GiB at most for four such
  calls, below the 1 GiB `mem_limit` of `docker-compose.yml`. SQLite allocates outside the Rust
  allocator; its share stays small, since each statement gets one page of IDs and its temporary
  tables spill to disk. The call with a million IDs takes about 45 s under the write lock, which
  is an open point for its own measurement.
- **Info:** `PRAGMA secure_delete=ON` on every connection, so deleted rows (token hashes,
  records, reference lists) do not linger in free pages of the database file or its copies
  (unit test `deleted_rows_are_overwritten`, `db.rs`); a server that terminates TLS itself sends
  `Strict-Transport-Security: max-age=31536000` without `includeSubDomains` or `preload`, which
  would bind hosts it does not serve, and a server behind a proxy sends none, since only the
  proxy knows whether every client reaches it over https (`tls_cli.rs`,
  `a_server_behind_a_proxy_sets_no_hsts`); calls with a bearer token are limited per address
  (3000 per minute) and network (12000) before the token is looked up, and the address limits
  of a route come before its token, the account limits after it, so a flood of made-up tokens
  costs no database read beyond the limit (`ratelimit::check_address`, `check_account`); the
  backup section of `docs/self-hosting.md` names the database file and `server.secret`.

## Amendment 2026-11-26: follow-up check of the overall security review

The last points of the follow-up check of the overall security review (N-1 to N-4), the
decision on H2 (a verifiable removal) and the skeleton check of device names. Each has a test
that fails without the fix.

- **Resetting a folder (N-1):** `reset_folder` changes the folder on every device, so the shell
  asks in the system's dialog every time, not only above a threshold, with the folder's name and
  the number of files that disappear: files of the folder's current state that the entry does
  not hold, counted by the engine before the question (`EngineCore::reset_folder_preview`,
  `ResetPreview`). Files that only change keep their history and are not counted. The window's
  own question is gone; "no" answers `null` and the window shows nothing (`resetFolder` answers
  `RestoreOutcome | null`). Tests `a_reset_preview_counts_the_files_that_disappear`
  (`crates/hangar-drive-sync/tests/commands.rs`), `a_folder_reset_runs_only_after_a_yes` and
  `destructive_commands_ask_natively_first` (`src-tauri/src/commands.rs`).
- **Removing devices after a recovery (N-2):** `finish_recovery_cleanup` asks in the system's
  dialog as soon as regular devices are to be removed and lists their names (isolated against
  bidirectional text); only devices the engine offered (`recovery_devices`) are passed on, so
  the engine never removes a device the question did not name. The used recovery device is
  removed without a question, as before. "No" answers `null` and the window stays at the step.
  Tests `the_recovery_cleanup_passes_on_only_offered_devices`,
  `destructive_commands_ask_natively_first`, and in the window "stays at the old devices after
  a no in the system's question".
- **Hiding warnings (N-3):** `dismiss_warning` (`dismissSuspect`) takes only the ID of a warning
  the engine shows at that moment; a made-up ID would otherwise hide a warning before it
  appears. Only "suspect device" (`Suspect`) is on the allowlist (`dismissible`), since it is
  the only kind with "That was me" in the window; every other kind is refused, and an old
  hidden entry of another kind no longer hides it. `RemovalReported` in particular can never
  be hidden, only confirmed. The list of hidden IDs keeps the newest `MAX_DISMISSED` (64); warning IDs
  are per folder and kind, so a device collects only a few, and the oldest fall out first. The
  question before turning autostart off stays. Tests `only_a_shown_warning_can_be_hidden`
  (`commands.rs`), `the_removal_report_cannot_be_dismissed` (`removal_report.rs`) and the unit
  tests in `crates/hangar-drive-sync/src/engine.rs`.
- **Limits of a folder on the disk (N-4):** `MAX_TREE_ITEMS` and `MAX_TREE_DEPTH` (section
  "Trees beyond the limits of a folder" of the overall review) also hold for the local scan
  and for the tree to publish (`FolderSettings::max_tree_items`, `max_tree_depth`, smaller in
  tests). The scan checks them while it walks, so a folder far beyond them is not read to its
  end, and the merged tree is checked before it is encoded, since disk and server can each be
  within the limits while their merge is not (`Tree::within`, O(n)). A folder beyond them stops
  with its own reason (`StopReason::LocalTooLarge`, `StopReasonApi::TooLarge`, "too large for a
  folder" in twelve languages) and publishes nothing: no other device would take such a tree
  in. It tries again with a full scan once the watcher reports a change in it (at most once a
  minute) or with the hourly scan. Tests `local_limits.rs` (too many items, too deep, a merged
  tree beyond the limit).
- **Verifiable removal (H2), decision of the main agent:** the server sends with `device_removed`,
  and only as the answer to the device's own proof, the signed end of the device log from the
  head the device names. The proof names it in the new optional field `log_length` of
  `ProofRequest` (not part of the signed statement; the session vector is unchanged), and the
  error body carries the entries in the new optional field `removal_log` (`ErrorBody`, a
  `LogPage`): the entries after that length up to and including the entry that removed the
  device, at most `MAX_LOG_PAGE`. The device checks them with the existing device log verifier
  from its own verified head (`AccountState::removal_in`: the first entry must be the one after
  the head and chain to its hash, every entry goes through `apply` on a copy). A valid removal of
  itself makes it forget at once and show who removed it; a bare code, a forged or missing
  entry, or a chain that does not start at its own head never makes it forget: the warning stays
  until the person confirms. The automatic forgetting after three answers over a day is gone.
  The HTTP client reads error bodies up to 1 MiB for this (`MAX_ERROR_BODY`).
  - **The trade-off against L1:** L1 forgets the secrets of a removed device so that a thief or
    the next owner finds nothing to open. The day without a confirmation kept L1 for a device
    nobody looks at, but it let any server, or anyone with a valid certificate for its name,
    wipe the keys of any device by saying "removed" for a day, which on the last device of an
    account without its recovery code lost the account. The log closes that gap from both
    sides: a real removal is signed by a device of the account, so a device that was really
    removed now forgets at once, sooner than after a day, which serves L1 better; and a server
    cannot forge a removal, since every entry must verify from the device's own head, so a
    false claim never wipes anything. What is left without the person is the case where the
    server will not or cannot show the removal: it withholds the log, the gap is longer than a
    page (more than 512 log entries since the device last synced), or the device's own head is
    no longer part of the server's log. Then the device stays stopped and shows the warning, and
    its keys stay until the person confirms. That is accepted: a server that withholds the log
    is not trusted with a wipe either, the keys of a removed device open only what the server
    still serves (it refuses the device's sign-in), and the device keeps reading its folders'
    plaintext from disk anyway.
  - **Privacy of the log end:** only a holder of the removed device's key gets the answer, the
    entries are the device log every device of the account reads anyway, and they stop at the
    removal, so the removed device learns nothing the account did after it.
  - Tests: `a_removal_counts_only_from_the_own_head` (`crates/hangar-drive-crypto/src/devicelog.rs`:
    the real removal, another device, no removal, a gap, a wrong first index, a broken signature,
    a removal signed by a key the log does not list); `removal_proof.rs` (a real removal entry
    forgets at once; a missing log, a log without the removal and a forged removal never forget;
    a chain said to start before or after the own head never forgets);
    `a_removed_device_loses_its_session_proof_and_commits_at_once` (`server/tests/flows.rs`: no
    log without a head, the log from the head up to the removal and not beyond it, verified by
    `removal_in`); `device_removed_counts_only_as_the_answer_to_the_proof` (`http.rs`: the proof
    carries `log_length`, the log reaches the engine); the end-to-end flows
    `a_removed_device_learns_that_it_was_removed` and `the_core_flow_works_against_the_real_server`
    now see the removal verified and forgotten without a confirmation, also for a device whose
    log end runs over a recovery device's entry.
- **Device names that look alike (skeleton check):** when a device is named or renamed and when
  a pairing request arrives, the engine compares the name with the names of the account's
  current regular devices (`EngineCore::similar_device_name`,
  `hangar_drive_protocol::name::looks_alike`): NFKC, default ignorable code points dropped, runs
  of white space as one space, full case folding, and a small homoglyph table
  (`name::HOMOGLYPHS`) for Latin, Cyrillic and Greek letters and the digits 0 and 1, taken from
  the single code point mappings of `confusables.txt` of Unicode Technical Standard #39
  (Unicode 16.0) [UNVERIFIED: the entries were chosen from the standard's table and common
  glyphs, not checked line by line against the file]. The table is applied once before and once
  after folding, since a capital look-alike (Cyrillic `В` for `B`) folds to a small letter that
  looks like nothing Latin; two names look alike when either skeleton is equal. False positives
  cost a hint and a question, a miss lets a stranger's device pass for one of the person's own,
  so the check errs on the side of "alike". A pairing request carries the name it looks like
  (`PairRequestView::similar_to`): the window says "There is already a device with this name"
  and the native question before the device is added names that device. A rename to a look-alike
  name is refused (`DeviceNameError::LooksLike`) unless the shell asked natively and the person
  said yes (`rename_device(.., allow_look_alike)`); "no" shows the reason at the field. The
  recovery name of a new installation is not checked: the old devices it resembles are usually
  the ones the cleanup removes. Tests `look_alike_device_names_are_found` and
  `the_homoglyph_table_maps_only_to_basic_latin_and_once` (`name.rs`),
  `a_pairing_request_names_a_device_that_looks_the_same` and
  `a_rename_to_a_look_alike_needs_the_confirmation` (`commands.rs`), the questions in
  `src-tauri/src/confirm.rs`, and the window tests in `src/devices/devices.test.tsx`.

| Wire change | Where | Compatibility |
| --- | --- | --- |
| `ProofRequest.log_length: Option<u64>` | request of `POST /session/proof` | optional and left out when empty; a server of an older build refuses it as an unknown field (no build is released yet) |
| `ErrorBody.removal_log: Option<LogPage>` | `device_removed` answer of the proof | optional; replies ignore unknown fields |

## Amendment 2026-11-26: installer upgrade keeps the device keys

Finding HIGH of an independent security review: a manual upgrade or downgrade on Windows forgot
the device's account. The pre-uninstall hook (`src-tauri/windows/hooks.nsh`) started
`--uninstall-cleanup` whenever `$UpdateMode` was not 1, but the Tauri NSIS template of tauri-cli
2.12.6 sets that only when the installer itself runs with `/UPDATE`, which only the updater does.
An interactive installer of a newer or older version preselects "uninstall before installing" and
runs the installed version's uninstaller without `/UPDATE`, so the cleanup removed
`device-identity`, every epoch secret, the index and `settings.json` on each manual upgrade
([[tauri-nsis-uninstall-code-reading]]). With the updater off until the owner adds its key (see
[[0002-version-scheme]]), that is the only way to update. No build had been released, so no
installed copy carries the old hook.

- **Decision:** the cleanup runs only after the person's explicit choice:
  `${If} $UpdateMode <> 1` `${AndIf} $DeleteAppDataCheckboxState = 1`. The template's "delete app
  data" box on the uninstaller's confirmation page is always shown, unchecked, and read in
  `un.ConfirmLeave` before the uninstall section runs; silent and passive uninstalls leave it
  empty ([[tauri-nsis-uninstall-code-reading]]). The box is reliable in the reinstall path too,
  because that path runs the same uninstaller with its pages, so no extra message box is needed.
  Keeping the keys is the safe default on an upgrade: a lost identity means setting the device up
  again, a kept one costs nothing there.
- **Wording:** custom language files (`src-tauri/windows/German.nsh`, `English.nsh`, entered in
  `bundle.windows.nsis.customLanguageFiles`) replace the CLI's built-in ones, identical except for
  `deleteAppData` ("App-Daten und Geräteschlüssel dieses PCs löschen" / "Delete app data and this
  PC's device keys") and `${PRODUCTNAME}` instead of the placeholder the bundler leaves unfilled.
  They have to be compared with the built-in files after every CLI update.
- **Trade-off against L1** (amendment "Security review of the app shell"): L1 made every
  uninstall forget the device's secrets so that the next user of the PC finds nothing to open.
  That stays available, but as a choice: an uninstall without the tick, and every upgrade or
  downgrade, now leaves the device identity and the epoch secrets in the user's Credential Manager
  and the index in `%LOCALAPPDATA%\Hangar Drive`. Both belong to the same Windows user, who could
  read them while the app was installed anyway (SECURITY.md, "Installation per user"); a person
  who gives the PC away ticks the box or uses "Dieses Gerät zurücksetzen" first. The device stays
  in the account's log either way until another device removes it.
- **Tests:** `cleanup::tests::the_uninstall_hook_runs_the_cleanup_only_when_the_person_ticked_it`
  interprets the hook's conditions for every combination of the two variables (it fails with the
  old hook), and `the_delete_box_names_the_device_keys_in_every_installer_language` checks the
  language files and their entries in `tauri.conf.json`. The hook and both language files were
  compiled and run with makensis 3.13 in a harness ([[tauri-nsis-uninstall-code-reading]]). The
  real installer flow is a manual check before every release ([[0002-version-scheme]]).

## Amendment 2026-11-26: recovery link bound to the code

Finding LOW of an independent security review, "recovery link as phishing into a foreign
account". The recovery sheet's link carries server URL, pin and genesis anchor, and a link can
come from anyone. Whoever knows an account's device log (the server's operator, a copy of its
database) can build an account of their own: the same account ID, their own entry 1 and device,
the code's recovery device listed in it (its public keys and its proof of possession are public in
the real log, and the proof binds only account ID, device ID and the recovery flag), an epoch
secret they hold wrapped to its KEM key, and a link to their server with their own genesis
anchor. The real code then passed every check there (the log starts with the link's anchor and
lists the recovery device, current, with exactly the derived keys), and the new device joined an
account whose epoch secret the attacker knows: what the person then put into it was readable by
the attacker.

**Decision: recovery sheet, version 3, with an anchor tag.**

```text
sheet      = 0x03 || account ID (16) || server ID (16) || genesis (32) || anchor tag (16)
             || pin flag (0x00 or 0x01) || SPKI pin (32, with flag 0x01) || server URL
anchor tag = HKDF-SHA256(salt none, ikm = the code's 128 bit entropy,
                         info = field("hangar-drive/v1/recovery-anchor") || field(account ID)
                                || field(genesis), 16 bytes)
```

- `RecoveryCode::anchor_tag`, `RecoverySheet::new` and `RecoverySheet::is_for` in
  `crates/hangar-drive-crypto/src/recovery.rs`. The recovering installation checks the tag right
  after the code is typed and before it connects anywhere (`EngineCore::recover_account`), and
  `recovery::add_device_with_code` checks it again before it reads the log, so every caller of the
  recovery step does. A sheet that fails answers the new window code `wrongSheet`
  (`RecoverError::WrongSheet`, `RecoveryError::WrongSheet`), with the text
  `error.recovery.wrongSheet` in all twelve languages: the link does not belong to the code, take
  the link or QR code from the same sheet as the code, and do not use a link somebody sent.
- **Why it holds against the attack:** the attacker knows the complete log, every public key and
  the server database, but not the code. HKDF-Expand is HMAC-SHA256 under a key extracted from
  the code's 128 bits, a PRF, so without the code nobody can make the tag for any (account,
  genesis) pair, and a tag seen on a real sheet covers only the real genesis. The attacker's
  account cannot reuse the real genesis either: entry 1 is signed by the creating device and
  every later entry by a device the log lists, so a log that starts with the real anchor continues
  only with entries real devices signed, and an epoch secret is accepted only against the
  commitment such an entry carries. Forging a tag by guessing succeeds with probability 2^-128 per
  link the person opens. The check also keeps the recovery device's sign-in away from a server the
  code was not made for.
- **Why not the key derivation:** feeding the genesis anchor into the recovery device's keys would
  bind as well, but entry 1 lists the first recovery device, so the anchor (the hash of entry 1)
  depends on that device's keys: circular. Moving the recovery device out of entry 1, or a signed
  commitment in a later log entry, would change the log, the account creation and the server's
  admission rules; the tag changes only the sheet, which was never shipped.
- **Bound and not bound:** account ID and genesis anchor are bound. Server URL, server ID and pin
  are not: a server may move, and a wrong server cannot produce a log that starts with the real
  anchor (N1), so they need no binding of their own.
- **Code renewal:** every new code (setup, `renewRecoveryCode`, the new code after a recovery in
  `finish_recovery_cleanup`) makes its own sheet with its own tag over the same account and
  anchor, so a renewed code's link differs from the old one in the tag only. An old sheet's link
  with a new code is refused as `wrongSheet`, which tells the person to keep code and link of one
  sheet together.
- **Printed sheet:** the tag is part of the link and its QR code only; the sheet prints no field
  for it, since the person pastes or scans the link and never types its parts. No safety number
  was added: the cryptographic binding needs no comparison by the person.
- Versions 1 and 2 are refused (`SheetError::Version`); no build with either was released.
- Vectors: `recovery.anchor_tag` is new, `recovery.sheet` and `recovery.sheet_unpinned` are
  version 3, recomputed independently by `crates/hangar-drive-crypto/test_vectors.py`.
- Tests: `a_sheet_is_only_for_the_code_it_was_made_with` (crypto: another genesis or account with
  the real tag fails, another code fails, server URL, server ID and pin are free);
  `a_forged_account_that_lists_the_recovery_device_cannot_take_the_code`
  (`crates/hangar-drive-sync/tests/engine.rs`: the attack built from public data only on a second
  in-memory server, refused as `wrongSheet` before a single call reaches that server, refused by
  `add_device_with_code` on its own, then the control that the same forged account with a tag only
  the code holder can make would pass every other check, and the good case with the real sheet);
  `a_sheet_with_another_genesis_is_refused` (another anchor with the real tag is `wrongSheet`,
  another anchor with a valid tag is still refused by the log check as `unknown`);
  `a_renewed_code_replaces_the_old_one_after_the_group_check` (same fields, new link, old link with
  the new code is `wrongSheet`); window tests for the text and the mock.

## Amendment 2026-11-26: directory handles on Unix (security review L1)

Finding L1 of the independent security review (low): on Unix the directories between the sync
root and a target were checked by path (`symlink_metadata`, file IDs against the index) and the
operation then resolved the path again. A local program with write access in the sync root could
swap a checked directory for a symbolic link in between, and a write, delete, rename, directory
creation, metadata change or read landed outside the root.

- **Decision:** on Linux and macOS every operation of `LocalFs` goes through directory handles
  (`crates/hangar-drive-sync/src/localfs/unix.rs`). The root is opened with `O_DIRECTORY |
  O_NOFOLLOW`, each directory on the way with `openat` relative to the one above it and `O_RDONLY
  | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`; a link or a file on the way fails that open (`ELOOP`,
  `ENOTDIR`, `EMLINK` on FreeBSD) and is `FsError::Changed`, and where the index knows a
  directory's file ID the ID of the open handle (`fstat`) must match. The operation is relative to
  the handle of the directory that holds the target: `openat` with `O_NOFOLLOW` (reads also with
  `O_NONBLOCK` and a regular file check, so a FIFO cannot block), `statx` or `fstatat` with
  `AT_SYMLINK_NOFOLLOW`, `mkdirat`, `unlinkat`, `linkat`, `renameat2` with `RENAME_NOREPLACE` and
  `RENAME_EXCHANGE` on Linux, `renameatx_np` with `RENAME_EXCL` and `RENAME_SWAP` on macOS (the
  fallbacks of L2 and L3 unchanged, now handle-relative), and listings through `fdopendir` on the
  handle. A path is never resolved twice: a directory swapped after the walk changes only what the
  path means, and the operation stays in the directory that was checked, inside the root.
- **Reserved directory and cleaning:** `.hangar-drive/` and its levels are created with `mkdirat`
  and opened with `O_NOFOLLOW` (N5 unchanged in effect); emptying `tmp` at start enters only plain
  directories through their handles, at most 16 levels deep.
- **Stats:** `std::fs::Metadata` has no handle-relative form, so the module reads stats itself
  (`statx` with `STATX_BTIME` on Linux, falling back to `fstatat` where `statx` is missing, and
  `fstatat` with `st_birthtime` on macOS). Device (`makedev` of the `statx` halves), inode, birth
  time and modification time are the values std read before, so the file IDs in existing indexes
  stay valid (test `handle_stats_match_std_metadata`). musl builds now get the birth time too.
- **Dependency:** `rustix` 1.1 (features `fs`, `std`) for the Unix target, section 8 policy:
  Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT, Bytecode Alliance, already in the lock file
  through tempfile and polling, so no crate was added; safe wrappers, so the module has no unsafe
  code. Alternatives: `libc` directly (about fifteen unsafe blocks and an own directory reader),
  `nix` (no wrapper of `renameatx_np`). `libc` stays for `statfs` and `getuid`. `cargo deny`
  green.
- **Windows unchanged:** the IDs of the directories on the way come from handles opened with
  `FILE_FLAG_OPEN_REPARSE_POINT`, then the operation uses the path. Between that check and the
  operation a directory can still be swapped for a junction there (section 7, "Reading a file",
  residual risk); closing it needs `NtCreateFile` relative to a directory handle and a
  handle-based rename (`SetFileInformationByHandle` with `FileRenameInfoEx`), an open point.
  Closed by the amendment "Directory handles on Windows".
- **Open point, platform trash:** an incoming delete first checks the file through the handles,
  then hands the path to the platform trash (`NSFileManager trashItemAtURL` on macOS, the
  freedesktop trash in `crates/hangar-drive-sync/src/trash.rs` on Linux), which resolve it again.
  A swap in that window moves a file of the same name from outside the root into the person's own
  trash (recoverable, not deleted). The quarantine fallback is handle-based. The quarantine
  cleaning (`trash::clean_quarantine`, `housekeeping`) still walks by path below a checked plain
  directory; same class of race, open point. The quarantine cleaning goes through handles since
  the amendment "Directory handles on Windows", on both platforms; the trash hand-over stays open
  on Linux and macOS.
- **Network and WSL drives** (measured on WSL 2 drvfs, 9p): an operation on a handle whose
  directory was renamed after the walk fails with `ENXIO` instead of landing in the moved
  directory. Nothing outside the root changes there either; the engine retries on the next run.
- **Tests** (`crates/hangar-drive-sync/src/localfs.rs`, `link_swap_tests`, `cfg(unix)`): a sync
  root with `a/f` and `a/sub/` next to a directory outside it. With the link already in place,
  every operation (new file, replace, delete, trash, rename out of and into `a`, create and remove
  directory, metadata, read, stat, list) is `Changed` and nothing outside changes. With the swap
  made by a test hook exactly between the check and the operation (`race::arm`, per thread), each
  operation changes nothing outside and acts on the checked directory (now `a.moved`). Also: a
  directory replaced by another directory with a different file ID is refused, and a link at
  `.hangar-drive` is never followed, neither by a write nor by the cleaning at start. Run on
  Linux (WSL 2, ext4, kernel 6.18): all pass; the ten race tests fail against the code before this
  change with the same hook, so they reproduce the finding. CI runs them on `ubuntu-latest` and
  `macos-latest` (`cargo test --workspace`).

## Amendment 2026-11-26: one device cannot lock out the others

Security review findings MEDIUM 3 (one device locks every other device of the account out for
24 hours) and LOW 2 (event stream slots can be used up). Section 5 ("Checked at upload and at
commit", "Per device", "Disk reserve") is updated in place.

**The attack (MEDIUM 3).** With the old defaults (device budget = account budget = quota) a
compromised device uploaded a quota of garbage it never committed. The upload check counted
every uncommitted upload of the account, so every honest device got `quota_exceeded`, and the
account budget was gone as well (`budget_exceeded`). Removing the device freed nothing: the
`objects` rows did not say who had uploaded them, and the collection deleted them only 24 hours
after their upload. The attack could be repeated every day. Section 5 claimed the disk reserve
was the only case in which honest devices are blocked; that was wrong.

**Decision.**

- **Uploader per object:** migration `0004_device_uploads.sql` adds `objects.uploader`, the
  session device of the upload. Rows from before the migration keep NULL: a declared object no
  longer needs it, and an uncommitted one counts against no device and goes with the
  collection within 24 hours, as before.
- **Upload check per device:** `PUT /objects/{id}` counts live bytes plus the uploading device's
  own uncommitted bytes (instead of the account's) against Q and Q + H. One device's uploads
  therefore never take quota from another device. The running counter per device is the table
  `device_pending`, kept by triggers on `objects` (insert, `declared` 0 to 1, delete), so the
  commit call needs no change, and rebuilt by `usage::recount_pending` at every collection step.
  Measured: a commit that declares 200,000 uploads took 5.38 s with the triggers against 5.01 s
  without them (release build, Windows 11, the `m4_measure_a_large_delta` setup with and without
  an uploader; about 7 %).
- **What still bounds the uncommitted bytes:** every upload pays the budgets, so all devices
  together leave at most about one account budget uncommitted, which "Disk sizing" already
  counts as the day of uploads before the window. The commit check still holds live bytes to Q +
  H: two devices may each upload close to the quota, but only commits that fit go through
  (test `another_devices_uncommitted_uploads_do_not_count_against_the_quota`).
- **Removal deletes the uploads:** the log append that removes a device deletes its uncommitted
  objects in the same transaction (`objects::drop_uploads_of`) and recounts the counters; the
  files follow after the commit in the background under each object's stripe lock, as in the
  collection's sweep, and a crash in between leaves files without rows for the orphan sweep.
  Uncommitted objects have no references, so no tree changes. Each deleted byte is also taken off
  the removed device's budget minute in which it was paid, so the account budget it spent on
  garbage is free again at once. Only deleted bytes are given back; what the device made live
  stays paid, so adding and removing devices never keeps anything stored beyond the budgets.
- **Device budget default: half the account budget** (`config::default_device_budget`). A single
  device leaves the others at least as much budget as it can take. Rejected: an account budget
  of 2 Q with the device budget at Q, which keeps a full first upload within one day but doubles
  the `B × (W + 1)` term of "Disk sizing". The cost of the choice: one device uploads at most half
  a quota per day by default, so a first upload of a full quota from one device takes two days;
  the operator can raise the account budget or set the device budget to the account budget
  (`docs/self-hosting.md`).
- **What remains (conclusion):** a compromised device can still add devices to the account log,
  each with its own device budget, and spend the whole account budget through them. Adding a
  device is visible in the device log and on every device, and removing the added devices deletes
  their uncommitted uploads and gives that budget back. A device can also commit garbage and so
  fill the quota with live bytes; that is the person's data as far as the server can tell,
  visible in the history, and deleting it (directory nodes use the headroom) frees the quota.
  Only the disk reserve blocks honest devices for reasons outside their account.

**Event streams (LOW 2).** `GET /account/events` was limited to 32 streams per account and
2048 on the server, so one device could take all 32 slots of its account, and 64 accounts all
slots of the server. Now a device holds at most two streams (`events::MAX_STREAMS_PER_DEVICE`);
a third stream of the same device closes the device's oldest one instead of being refused. The
newest connection is the one most likely alive, so a half-open connection the server has not yet
noticed never keeps an honest device from reconnecting, and a device can only close its own
streams. A closed slot stops counting at once. The limits per account (32, still needed because a
device can add devices) and per server (2048) stay. The endpoint stays as well: the client does
not use it yet and polls the feed every 5 seconds; connecting the client to the stream is an open
point.

**Tests.** `server/tests/device_uploads.rs`:
`removing_a_device_deletes_its_uncommitted_uploads_and_frees_the_budget_at_once` (device A uses
up the account budget with uploads and commits one of them, B is refused, B removes A, the four
uncommitted rows and their files are gone, the counters are zero, the committed object stays,
and B uploads exactly the four refunded chunks at once),
`with_the_default_budgets_one_device_cannot_lock_the_others_out` (with the defaults A stops at
half the account budget and B still uploads and commits its half),
`another_devices_uncommitted_uploads_do_not_count_against_the_quota` (A's uploads fill the
quota, B uploads and commits all the same, A's commit of its garbage is refused, the collection's
recount agrees with the triggers), `a_third_event_stream_of_a_device_closes_its_oldest` (over
HTTP). Unit tests: `a_device_holds_at_most_two_streams_and_a_third_closes_its_oldest`
(`events.rs`), `device_budget_defaults_to_half_the_account_budget` (`config.rs`). The migration
was also applied to a database at 0003 with old rows (NULL uploader, triggers checked by hand
with Python's SQLite 3.50.4).

## Amendment 2026-11-26: collisions in linear time and copy names within the limit

Security review findings HIGH 2 (collision handling of the merge and the executor quadratic to
cubic) and LOW 3 (a conflict copy name longer than 255 UTF-16 units). Section 3, "Conflict copy
name", is updated in place.

**The attack (HIGH 2).** The merge fixed one collision per round and then started again from the
root; each round compared every pair of names of a directory, each comparison computing NFC and
six case keys, and `record_rekey` walked all rekeys. The executor compared every target name with
every sibling. Measured before the fix (release build, Windows 11, the machine shared with other
builds): an unchanged folder of 1,000 files in one directory 2.8 s (the review measured 112 s for
8,000), 256 case variants of one name 46 s, a join of 400 identical files 175 s, writing 2,000
new files 5.7 s. A compromised device could stop every device of the account with a directory of
20,000 files or a few thousand case variants, well inside `MAX_DIRECTORY_ENTRIES` (2^18) and
`MAX_TREE_ITEMS` (2^20).

**Decision.** The rule itself is unchanged, and every device still reaches the same merge:

- **Merge** (`merge.rs`, module docs): `fix_collisions` takes the fixes the round by round search
  would take, in the same order, in one walk per directory. The case keys of an entry are
  computed once per walk and looked up in hash maps (key to the first kept entry); a walk goes on
  where the last fix left it, because a fix never changes the entries ahead of it or their order
  (a renamed loser collides with nothing any more, a removed one is gone). Only a merge of two
  directories adds entries to another directory; that directory is walked again from its start,
  before the current one goes on if it comes first in the order (root, then item ID), as the
  restart did. Rounds in which orphans or cycles still change fix one collision each, as before;
  once they are settled, all remaining collisions are fixed in one go, bounded by the same round
  limit. Fixing a collision never makes an orphan or a cycle. `record_rekey` keeps a backward map,
  and `fix_cycles` first checks with one walk from the root whether any item has no path.
- **Copy names** (`names::DirNames`): whether a candidate collides is a hash lookup in the
  directory's key counts. Searching ` 2`, ` 3` and so on stays the rule, but the index learns
  which numbered names are taken: every number with as many digits shares stem, label and
  extension, so the name with number n is `P + n + Q`, and each case key of it is
  `key(P) + n + key(Q)` (space, digits and `)` are stable in NFC, map to themselves under every
  case mapping and end the context of a final sigma; the index checks the split on every name it
  tries, and a property test checks it on random names with combining marks, sigma, long s, the
  Kelvin sign, dotted and dotless i and ignorable code points). Losers that share `key(P)` and
  `key(Q)` skip the numbers known to be taken; when such a key leaves the directory the number
  is forgotten, so the result is always the first free name.
- **Executor** (`apply.rs`): an index of the working tree by case key per directory, built when a
  directory is first asked about and kept in step with every change of the working tree during a
  run, answers what `Tree::colliding_children` answered.
- **Keys of ASCII names** (`names::case_keys`): NFC, the HFS+ ignorables and the three case
  mappings are the identity or the ASCII mappings for ASCII, so the keys are computed directly;
  a test checks them against `CaseKeys::of`.

Measured after the fix (same machine and benchmark): 1,000 unchanged files 1.3 ms, 8,000 10 ms,
50,000 88 ms, 262,144 (one full directory) 0.67 s; 256 case variants 1.7 ms, 1,024 7 ms, 4,096
33 ms, 262,144 3.4 s; a join of 400 identical files 1.3 ms, 5,000 27 ms, 50,000 0.34 s, 262,144
2.5 s; writing 2,000 new files 5 ms, 20,000 54 ms, 262,144 0.98 s. The copy name search costs a
few key computations per copy and digit of its number, so the work is about n log n.

**Copy names within the limit (LOW 3).** `labelled` shortened only the stem, and an extension of
more than about 225 units still made a name longer than 255 units. The stem is now shortened
first, down to its first character, then the extension, and the label only when it alone would
not fit; an extension cut short loses trailing dots and spaces. Cuts fall between characters, so
no surrogate pair is split. A copy of a name Windows can hold is one Windows can hold: the label
`(...)` keeps the part before the first dot from being a reserved name or an 8.3 alias. Names
that fit with at least one character of the stem stay exactly as before. The measurements are
filed in [[merge-collision-benchmark]].

**Tests.** `merge.rs`: `linear_collision_fixing_equals_the_reference` (4,000 random merges with
case, NFC, long s, sigma and Kelvin collisions, numbered copy names, joins, orphans and cycles,
compared field by field with the old round by round implementation, kept as a test module),
`nested_directory_merges_equal_the_reference` (joins with nested directories merging into remote
ones in both ID orders), `record_rekey_equals_the_reference`, and
`collisions_take_linear_work`, which counts key computations in a debug build without a clock:
an unchanged folder of 50,000 files, a join of 5,000 identical files and 2,048 case variants.
`names.rs`: `indexed_copy_names_equal_the_plain_search` (entries come and go, also ones that look
like numbered copies), `copy_names_for_many_variants_take_linear_work` (3,000 losers in case and
long s variants), `keys_split_at_the_number`, `fast_keys_equal_the_protocol_keys`,
`long_extensions_fit_windows` (a 250 unit extension, an extension cut at spaces, surrogate
pairs, a 400 character device name). `apply.rs`: `sibling_index_equals_the_pass_over_the_directory`,
`many_new_files_take_linear_work` (20,000 new files).

## Amendment 2026-11-26: server notices reach the window, downloads respect the disk

Follow-up to a security review of the engine (MEDIUM 1, MEDIUM 2, LOW 4).

**Anomaly pins reach every device (MEDIUM 1).** The engine dropped every feed notice except three,
so section 5's "all devices are told through a feed notice" did not hold. Now
(`crates/hangar-drive-sync/src/engine.rs`):

- `Notice::AnomalyPin` is stored per folder and commit in the engine's settings (`pins`, at most
  32, kept across restarts because the feed tells each pin only once) and shown in every snapshot
  as `Warning::Suspect` with the folder, the pinned commit as the timeline entry, the retention
  days, the pin's end (`until`) and `lapsed`.
- The suspect device is the writer of the first commit after the pinned one in this device's own
  verified timeline (`burst_writer`), never a device the server names; the notice carries no
  device. Narrowed by the amendment "Follow-up review of the delta binding" (MEDIUM 3): a device
  is named only when its own verified heads after the pin drop enough to set off a burst. A device that does not sync the folder, or has not pulled the burst yet, leaves the
  device empty and the window names the folder (UX 9.4).
- A pin the pin cap lets go comes again with its end set to the server's now. A pin notice that
  ends within an hour of the device's clock, or earlier than known, marks the pin as lapsed (the
  margin covers clock skew; a fresh pin lasts 90 days). A pin leaves the device once its end plus
  the retention window has passed. "Das war ich" stays per device ("No shared dismissal"); the
  suspect warning is still the only one that can be hidden.
- `QuotaWarning`, `AccountBudget` and `DiskReserve` become the quiet notices `quota` (with the
  numbers on the storage line), `budgetAccount` and `serverDisk`; `MinimumCountCap` now names the
  retention window instead of 0 days. Quiet notices appear once each instead of piling up while
  the app runs. They have no "cleared" signal from the server and stay until the app restarts
  (open point below).

**Downloads respect the disk (MEDIUM 2).** A manifest may name the same chunk up to its limit
(`MAX_FILE_SIZE` 4 TiB) while the quota counts only distinct objects, so one small upload could
fill the disks of all devices, and `FsDisk::write_file` fetched every repeated chunk again. Now
(`crates/hangar-drive-sync/src/folder.rs`):

- Before anything is fetched, the free space of the sync root's volume
  (`FileSystem::free_bytes`, `crates/hangar-drive-sync/src/space.rs`: `GetDiskFreeSpaceExW` or
  `statvfs`; replaceable in tests through `MemFs::set_free_bytes`) must hold the file plus a
  reserve of 256 MiB (`DISK_RESERVE_BYTES`; since the amendment "Follow-up review of the delta
  binding", LOW 4, 5 % of the volume, at least 256 MiB and at most 10 GiB). Otherwise the write fails with `DiskFull`, nothing is
  fetched or written, the item backs off from one minute doubling to 32 minutes, and the window
  shows the existing `diskFull` banner with the bytes the waiting files need until they are
  written or the folder is in sync.
- Within one write, a chunk ID that comes again is kept as plaintext until its last use, up to
  64 MiB (`CHUNK_CACHE_BYTES`); beyond that it is fetched again, so memory stays bounded.
- One apply run fetches at most 1 GiB (`ROUND_DOWNLOAD_BYTES`); the first file of a run always
  goes, the rest waits for the next round, which checks the free space again.

**Incoming mass deletion has no threshold (LOW 4, open point).** `planner.rs` holds only local
deletions above the threshold for a decision. A mass deletion another device commits is applied
here without a question. The threat model treats this as inherent: a device of the account may
delete, and every deleted file goes to the recycle bin or the quarantine and stays in the server's
history for the retention window, so it can be brought back. Whether incoming deletions should
also wait above a threshold is an open product decision (it would let a compromised device's
deletions sit undecided on every other device, and hold up honest reorganisations). Decided in
the amendment "incoming mass deletes" (2026-11-27): they wait above a threshold.

**Open points.**
- Quiet notices end only with a restart; a "condition cleared" feed notice would let them go when
  the server clears the condition.
- The disk reserve is a constant; a setting may follow if it proves too much for small disks
  (now 5 % of the volume within 256 MiB and 10 GiB, see LOW 4 of the follow-up review).

**Tests.** `crates/hangar-drive-sync/tests/server_warnings.rs`:
`a_burst_by_one_device_warns_every_device` (A replaces every file, the memory server sends the
pin, B and A show "suspect" naming "Laptop" with the pinned commit as a timeline entry, "Das war
ich" on B hides it only there, a lapse marks it on A),
`quota_budget_and_disk_notices_reach_the_window_once`,
`a_download_waits_for_space_and_fetches_a_repeated_chunk_once` (a file of three identical chunks
is not written with too little space, the banner names its size, and after space returns every
object is fetched at most once). Unit tests in `engine.rs`
(`pin_notices_are_kept_once_and_a_lapse_is_noticed`, `the_burst_writer_comes_from_the_timeline`),
`space.rs`, `src-tauri/src/notifications.rs`, the decoder shapes in `src-tauri/src/commands.rs`,
and the window (`src/problems/problems.test.tsx`, `src/main/MainWindow.test.tsx`).

## Amendment 2026-11-26: reference deltas bound to the tree

Security review finding HIGH: no one checked a reference delta against the tree. The server
checked a delta only against its own view of the deltas before it (`check_delta` in
`server/src/service/commits.rs`), never that the new root stayed live; the signed body held no
delta; the delta pull did not deliver it; honest devices computed their delta from their tree.
A compromised device that was not removed yet could (1) keep the tree and drop every object of
it, so devices saw no change while the collection deleted the folder after the window; (2) lock
the folder for every honest device for good, because each later honest diff then dropped an
object the server no longer held live and was refused as `commit_refused`, which the client did
not handle, and the re-anchor (all objects as added) was refused because they were live; (3)
declare garbage as added with the tree unchanged, live for ever against the quota. LOW 1 of the
same file: the burst share could be diluted by adding garbage first.

**Format** (no release yet, so the format changes in place; labels stay `hangar-drive/v1/`):

```text
body = ... || field(counter, u64) || field(flags, u32) || field(delta digest, 32) || field(seen)
flags bit 2 = full delta (never on a side commit)
delta digest = SHA-256( field("hangar-drive/v1/commit-delta") || field(mode, u8: 0 diff, 1 full)
               || field(added ids, ascending) || field(dropped ids, ascending) )
```

`ReferenceDelta::validate` requires both lists strictly ascending, so a delta has one spelling.
`crates/hangar-drive-crypto/src/commit.rs` (`DeltaDigest`, `SignedCommit::check_delta`); vector
`commit.side_delta_digest` and the four commit vectors recomputed in Rust and by
`test_vectors.py`.

**Delta per commit kind** (`R(c)` is the set of objects reachable from commit c's tree):

| Commit | Mode | Relative to |
| --- | --- | --- |
| First commit | diff | the empty set |
| Normal commit, restore, conflict copies of a merge | diff (full when the diff does not fit and the set does) | the first parent, the head the device verified |
| Merge commit | diff | its first parent, the current server head, never the side commit |
| Side commit | always diff (a full side commit is malformed) | its base, the head it was built on |
| Stage of a publish too large for one commit | diff | the previous stage |
| Re-anchor | full | none |
| Barrier | full when `R` fits one delta, else the empty diff | none |
| Repair after `delta_mismatch` | full, without the side commit | none |

A diff is exact: `added = R(c) \ R(parent)`, `dropped = R(parent) \ R(c)`. The client no longer
truncates the dropped list (`fit_delta` is gone): every device recomputes it, so a missing ID
would make an honest commit look forged. A commit whose diff and full set both exceed
`MAX_REFERENCE_DELTA_IDS` is split by the stages as before; one that only drops that much with a
tree that large stays refused (open point).

**Server** (`server/src/service/commits.rs`):
- The uploaded delta must match the signed digest and mode, else `commit_refused`.
- A diff: every added object held (`missing_objects`), none live; every dropped one live; and the
  new root live afterwards (added, or live and not dropped). A violation is the new code
  `delta_mismatch` (409) with up to 64 of the IDs that do not fit in `missing`, never
  `commit_refused`. The side commit's diff is checked against its base the same way.
- A full delta: every object held (`missing_objects` otherwise, so a device can upload objects the
  collection already deleted), the root in the list, and then the list replaces the live set:
  objects in it that are not live are added, live objects outside it are dropped
  (`split_full`). Quota, budgets, the burst signal and the retention intervals see exactly that
  change, like a diff.

**Devices** (`crates/hangar-drive-sync/src/folder.rs`, `verify_tree_deltas`): after a pull
verified the chain, every new head and side commit is checked: the digest of `R(tree)` against
`R(first parent)` (side commit: its base; full: `R(tree)` alone) must equal the signed digest.
The server applied exactly the signed delta, so this proves that the server's live set matches
the tree. A mismatch is refused like a bad signature
(`ChainError::Commit(CommitError::DeltaMismatch)`): the folder takes nothing in, publishes
nothing on top and shows the error until the person removes the device that wrote it.
Exceptions:
- A mismatching commit by a device the verified log has removed since passes, because it comes
  in only behind a barrier the removing device or the person accepted; the barrier's full delta
  already reset the live set.
- A commit whose trees can no longer be read (the parent's objects collected after the window, a
  tree beyond the limits) cannot be checked.

In both cases the device sets `full_next`, and its next commit carries a full delta.

**The delta pull does not deliver the delta** (deviation from the review's proposal, a
conclusion): with the digest in the signed body, the device recomputes the delta from the two
trees it decodes anyway and compares digests, and the server's check of the uploaded delta
against the same digest ties its live set to that delta. Delivering the lists would add nothing
to the proof and cost up to 32 MiB per commit, for every device on every pull, plus storing the
lists for as long as the window. The IDs a device would want for diagnosis are in the server's
`delta_mismatch` answer.

**Repair path, so that honest devices are never locked out:**
- A publish whose diff the server answers with `delta_mismatch` sets `full_next`, seals every
  directory node and manifest of the same tree again (`codec::encode_fresh`), uploads every
  object the server lacks, and sends the tree once more with a full delta and without the side
  commit. That rebuilds the live set from what the honest device declares and uploads, also
  after the collection deleted objects (state after attacks 1 and 2).
- The re-anchor sends a full delta (before, its all-added delta could never pass) and seals its
  tree fresh, since the server that showed an older state may lack objects the index lists as
  uploaded.
- The barrier after a removal sends a full delta when the tree fits; if the server lacks objects
  of it, the barrier falls back to the empty diff and the device's next publish carries the full
  delta with the objects uploaded again. Since the amendment "Follow-up review of the delta
  binding" (HIGH 1) such a barrier is followed by a repair commit at once.

**Burst signal (LOW 1):** every head commit records an event with the folder's file data before
the change, also one that drops nothing (migration `0005_delta_binding.sql`, column
`drop_events.live_before`). The share of dropped bytes counts against that data just before the
change and also against the data before the window's first change, whichever share is larger.
Adding garbage first and then dropping every real file within the hour now sets off the pin.

**Open points.**
- Garbage added more than an hour before the drop still dilutes the share; a longer lookback or
  an absolute byte threshold would close it at the price of more false alarms.
- Chunks hashed under an older generation and not yet uploaded when a rotation happens could not
  be sealed for upload until the file changed; a full repair that needed such a chunk waited the
  same way. Closed by the amendment "content hashed before a key rotation".
- Objects a repair re-adds count as revived bytes against the repairing device's budget (or the
  pin restore allowance), like any restore.
- A commit that drops more than `MAX_REFERENCE_DELTA_IDS` objects of a tree that itself holds
  more than that many cannot be published yet (no delete stages).

**Tests.** `server/tests/delta_binding.rs`:
`a_head_that_keeps_its_root_but_drops_it_is_refused` (attack 1 with the root: `delta_mismatch`
naming the root; a never live root; a full delta without its root),
`a_delta_the_commit_did_not_sign_is_refused` (garbage on top of the signed delta, another
digest, a flipped mode, a hidden drop),
`a_full_delta_rebuilds_a_broken_live_set_with_objects_uploaded_again` (attack 1 without the root,
the collection deletes the files, a diff naming them gets `delta_mismatch`, the full delta asks
for the deleted files, takes them, and diffs fit again),
`garbage_added_first_does_not_dilute_the_burst_signal` (20 chunks for 20 GB of real data, 80 of
garbage, then every real chunk dropped: the pin holds the head before the drop; the test fails
without the fix). `crates/hangar-drive-sync/tests/delta_binding.rs` (memory server, which now
keeps the live set like the real one):
`a_head_whose_delta_does_not_fit_its_tree_is_refused_until_its_device_is_removed` (B refuses C's
forged head and publishes nothing, A removes C, the barrier's full delta resets the live set, B
goes on), `an_honest_device_heals_a_broken_server_view_and_commits_again` (empty live set and
deleted objects: the device's diff gets `delta_mismatch`, the full delta uploads everything
again, B verifies it, and the next commit is a diff again). Unit tests:
`the_delta_digest_binds_mode_order_and_both_lists`, the flag rules, the protocol's order check.
The end to end test against the real server passes unchanged.

## Amendment 2026-11-26: content hashed before a key rotation

**Problem.** Chunk IDs are keyed per generation. A file hashed under generation 1 whose round
failed before the upload (at the pull, say) kept its generation 1 chunk IDs after a removal
rotated the ring to generation 2. `seal_chunk` seals under the writable generation and refuses a
chunk whose ID differs, and the scan does not hash a file again while its size and time are
unchanged, so every publish ended in `LocalChanged` and the file never went up. A full repair
after `delta_mismatch` that needed a generation 1 chunk the collection had deleted failed the
same way.

**Decision.** A chunk that does not seal to its ID marks its content for the next scan, which
hashes the file again under the newest generation even when size and time are unchanged
(`FolderSync::rehash`, in memory only). When the failing content's chunk list names an older
generation, every other content with chunks the server lacks and an older generation is marked
too, so a rotation costs one failed publish attempt, not one per pending file; a file that merely
changed marks only itself. The new chunk IDs give the file a new content key, which publishes
like any local change.

- **Not chosen:** sealing such chunks with the older generation's keys. A removed device knows
  them, so new data under them would be readable by it. Uploads use the writable generation only.
- **Not chosen:** hashing every unpublished file of an older generation in each scan. That needs
  the server's and the synced tree's contents as a set in every scan, while the failed upload
  already names exactly the affected contents.
- **Manifests and directory nodes** are not affected: `codec::encode` seals every object the
  object cache does not know as on the server under the writable generation in each encode, and
  the cache holds only uploaded or downloaded objects. An object the server lost after a rotation
  is sealed again under the writable generation by `codec::encode_fresh`.

**Tests.** `crates/hangar-drive-sync/tests/removal.rs`:
`content_hashed_before_a_rotation_but_not_uploaded_still_goes_up` (eight files hashed in a round
that fails at the pull, a removal rotates to generation 2, the next round publishes all of them;
it fails without the fix, and also when only the failing content is marked),
`a_repair_after_a_rotation_uploads_lost_old_chunks_under_the_new_generation` (the collection
deleted every object of a generation 1 tree after the rotation, the full repair uploads the file
again under generation 2; it fails without the fix).

## Amendment 2026-11-26: directory handles on Windows (security review L1)

The amendment "Directory handles on Unix" left the race of finding L1 open on Windows, the
first target platform: the IDs of the directories on the way were read from handles opened with
`FILE_FLAG_OPEN_REPARSE_POINT`, and the operation then resolved the path again. A local program
with write access in the sync root could swap a checked directory for a junction (or a directory
symbolic link) in between, and a write, delete, rename, directory creation, metadata change or
read landed outside the root.

- **Decision:** on Windows every operation of `LocalFs` goes through directory handles as well
  (`crates/hangar-drive-sync/src/localfs/windows.rs`, the same `plat::Spot` and `plat::Folder`
  interface as `localfs/unix.rs`). The root is opened with `CreateFileW` and
  `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT`, each directory on the way with
  `NtCreateFile` relative to the handle of the one above it (`OBJECT_ATTRIBUTES.RootDirectory`,
  the bare name as `ObjectName`, `OBJ_CASE_INSENSITIVE` as `CreateFileW` uses) and
  `FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT`. A junction, a directory symbolic link or
  another reparse point on the way opens as itself and is refused by `FILE_ATTRIBUTE_REPARSE_POINT`,
  a file on the way fails with `STATUS_NOT_A_DIRECTORY`; both are `FsError::Changed`, and where
  the index knows a directory's file ID the ID of the open handle must match. The operation is
  relative to the handle of the directory that holds the target: opens, creates and stats with
  `NtCreateFile` and `FILE_OPEN_REPARSE_POINT` (plus `FILE_NON_DIRECTORY_FILE` or
  `FILE_DIRECTORY_FILE` where the kind is known), deletes with `SetFileInformationByHandle` and
  `FileDispositionInfoEx` with `FILE_DISPOSITION_FLAG_POSIX_SEMANTICS` (the classic
  `FileDispositionInfo` where the file system refuses the extended class, FAT and exFAT;
  read-only files stay refused, as `DeleteFileW` refuses them), renames with
  `NtSetInformationFile` and `FileRenameInformation`, `RootDirectory` set to the handle of the
  target's directory and `ReplaceIfExists` false wherever the code expects "already exists"
  (L2), and listings with `GetFileInformationByHandleEx` and `FileFullDirectoryInfo` on the
  directory handle. The reserved directory and its levels are created or opened in one step
  (`FILE_OPEN_IF | FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT`, N5 unchanged in effect).
- **Names below the Win32 parser:** names reach `NtCreateFile` as they are, so the path as a
  whole has no `MAX_PATH` limit (each name keeps its 255 unit limit) and no device name mapping
  (`CON`, `NUL`; `name_problem` refuses them before any path is built, unchanged). The module
  refuses, as a second line, every name that is empty, `.` or `..` or holds `\`, `/`, `:` or a
  NUL, so no name can reach another directory or an alternate data stream.
- **Stats and IDs:** attributes, size and write time from `GetFileInformationByHandle`, the reparse
  tag from `FileAttributeTagInfo`, the file ID from `FileIdInfo` with the volume serial number,
  else the 64-bit file index: the same values as before, so the IDs in existing indexes stay
  valid (test `handle_stats_match_std_metadata` against std's metadata and a handle opened by
  path). Kinds as std's `FileType` decides them: a name surrogate reparse point (junction,
  symbolic link) is a link, any other reparse point `Reparse`.
- **Replace (L3):** Windows has no swap of two names by handle (`ReplaceFileW` takes paths), so
  the replace is two renames by handle, neither of which replaces: the old file moves into the
  reserved `tmp` directory under a random name (`FILE_NON_DIRECTORY_FILE`, so a directory put in
  its place is not moved), then the new file takes the freed name. Afterwards the old file is
  checked against the expectation and removed or kept as a conflict copy, as before. If someone
  takes the name in the moment between the two renames, the old file goes back, or, if that
  fails as well, next to it as a conflict copy, and the replace reports `Changed`; nothing is lost.
  The new file gets the old one's creation time and its hidden, archive and not content indexed
  attributes, as `ReplaceFileW` gave them (read-only left out). **Trade-off:** for that moment the
  name is free, so a program that opens it exactly then finds no file; `ReplaceFileW` swapped by
  path and had that race of L1 instead. The new file keeps the ACL it got in `tmp` (inherited
  from the root, as for every new file since L2), not the old file's explicit ACL.
- **Recycle bin (open point of the Unix amendment, closed on Windows):** the shell's
  `IFileOperation` takes a path and resolves it again. Before the hand-over the directories from
  the root down to the file's directory are walked again with handles that do not share delete
  (`windows::pin`), the pinned directory must have the file ID of the one checked before, and the
  file is checked again in it. While these handles are open, nobody can rename, move or delete
  any of these directories (an open for `DELETE` fails with a sharing violation; delete access
  covers delete and rename, CreateFileW documentation of `FILE_SHARE_DELETE`), so what the path
  means in the file system stays the one checked. That alone does not make the shell act on the
  checked file: the shell resolves paths through its own namespace, see "Shell namespace" in the
  amendment "Follow-up review of the Windows handles", which adds the check that closes it.
  Files inside a pinned directory stay free to go (measured,
  test `a_pinned_directory_cannot_be_renamed`), so the shell can still move the file into the
  recycle bin. A directory someone holds open for deleting at that moment fails the pin with a
  sharing violation (`Locked`, retried later). **Residual window:** the file itself is not pinned
  (the shell needs to move it); a program that swaps the file for another file of the same name in
  between makes the shell recycle that other file, which is inside the root and recoverable: the
  L3 class of race, unchanged. On Linux and macOS the open point of the Unix amendment stays.
- **Quarantine cleaning (both platforms):** `trash::clean_quarantine` walked by path below a
  checked directory. The cleaning at start and in `housekeeping` now goes through handles on
  both platforms (`clean_quarantine` in `localfs/windows.rs` and `localfs/unix.rs`): only plain
  directories are entered, each through its own handle, at most 16 levels deep, and a link or
  junction is removed as itself, never followed. The age rule stays in `trash::expired`.
- **Platform behaviour met on the way** (measured on Windows 11 Pro 10.0.26300, NTFS):
  `SetFileInformationByHandle` with `FileRenameInfo` refuses a `RootDirectory` with
  `ERROR_INVALID_PARAMETER`, so the native `NtSetInformationFile` is used, whose documentation
  defines `RootDirectory` as the target directory of a relative name; `FileRenameInformation`
  refuses a buffer shorter than the structure with `STATUS_INFO_LENGTH_MISMATCH`; a directory with
  an open handle below it cannot be renamed by others (documented in the remarks of
  `FILE_RENAME_INFORMATION`), so a user's rename of a folder can fail while an operation of the
  engine below it runs (milliseconds; the person retries, the engine never holds handles across
  runs).
- **Dependency:** none added. `windows-sys` 0.61 gains the features `Wdk_Foundation`,
  `Wdk_Storage_FileSystem` and `Win32_System_IO` (`NtCreateFile`, `NtSetInformationFile`,
  `OBJECT_ATTRIBUTES`, `IO_STATUS_BLOCK`); `ReplaceFileW`, `MoveFileExW` and the path-based Windows
  code in `localfs.rs` are gone. The unsafe code is in the module `nt` of `localfs/windows.rs`,
  each block with its `SAFETY` note. `cargo deny check` green.
- **Microsoft documentation:** `NtCreateFile` (winternl.h, ntdll; "If this value is non-NULL, the
  ObjectName member specifies a file name relative to this directory"; `FILE_OPEN_REPARSE_POINT`
  "bypass normal reparse point processing"), `FILE_RENAME_INFORMATION` (ntifs.h; `RootDirectory`
  "a handle for the root directory under which the file will reside after it is renamed",
  `ReplaceIfExists` false fails if the target exists), `FILE_DISPOSITION_INFORMATION_EX` (ntddk.h;
  POSIX semantics remove the name when the delete handle closes), `CreateFileW` (`FILE_SHARE_DELETE`:
  "Otherwise, no process can open the file or device if it requests delete access", "Delete
  access allows both delete and rename operations"). Retrieved 2026-11-26 from
  learn.microsoft.com.
- **Tests** (`crates/hangar-drive-sync/src/localfs.rs`, `link_swap_tests`, now on every
  platform): each test runs with every link kind the machine can make, a junction (made with
  `cmd /C mklink /J` as an argv array, no admin rights needed) and a directory symbolic link,
  which needs developer mode or elevation and is skipped with a note otherwise (skipped on the
  development machine). With the link already in place every operation is `Changed`; with the
  swap made by `race::arm` exactly between the check and the operation, nothing outside the root
  changes and the operation acts on the checked directory (now `a.moved`); the listing test now
  also compares a size, since the outside twin has the same names. New on Windows:
  `a_trash_after_the_swap_hands_the_shell_no_path_through_the_link` (the outside twin has the
  same size and time and the expectation no file ID, so only the pin stops the shell), and in
  `localfs/windows.rs` `handle_stats_match_std_metadata`,
  `names_that_are_not_single_names_are_refused_by_the_open`,
  `times_before_the_epoch_convert_like_std` and `a_pinned_directory_cannot_be_renamed`. In
  `tests/localfs.rs`, `the_quarantine_cleaning_never_follows_a_link` replaces the test that
  called the path-based cleaning. **Counter-check:** against the code before this change the ten
  race tests fail on Windows with the same hook (they reproduce the finding), and the trash test
  fails with the pin switched off (the shell recycled the outside file). Run on Windows 11 (NTFS):
  every test of `hangar-drive-sync` passes; on Linux (WSL 2, ext4) the `localfs` unit and
  integration tests pass with the new Unix quarantine cleaning.

## Amendment 2026-11-26: follow-up review of the delta binding

A read-only security review of the amendment "reference deltas bound to the tree" kept the
format, the digest and the server check, and found four gaps.

**HIGH 1: a check skipped behind an unreadable tree.** A device skipped the delta check of a
commit whose tree or parent tree it could not read (`readable_set` gave up on a missing object or
a tree beyond the limits) and only set `full_next`, which took effect at its next publish. A
compromised device commits X1, whose root names a manifest it never uploads, and right after X2
with the old tree and a forged delta; every device skipped both and took them in.
- `DeltaCommit` carries the server's unsigned time of the call, `server_ms`, absent once the
  commit expired. A missing object counts as "the collection took it" only for a commit older
  than `UNREADABLE_AFTER_MS` (one day, the shortest retention an operator can set) or without a
  time; for a younger commit of a current device it is a delta mismatch. A server decides
  retention anyway, so its time gives it nothing new (conclusion).
- A tree beyond the limits anywhere on the way stops the folder as `StopReason::TreeLimit` does,
  not only for the last head.
- A skipped check, a mismatch of a removed device behind a barrier, and a barrier that kept the
  empty diff now write a repair commit at once (`FolderSync::repair`): the remote tree again on
  the frontier with a full delta, nodes and manifests sealed again, missing objects uploaded,
  with no local change needed.

**MEDIUM 2: repair and barrier stuck on the upload budget.** Bytes a commit makes live again
count against the device budget, so after a removed device dropped more than a budget slowly
(below the burst signal), the full barrier was refused with `budget_exceeded` until the
collection had deleted the data.
- Server (`revived`): bytes whose last drop came from a head of a device the log has removed
  since go through the pin restore allowance, like bytes of a pinned tree. Not free: a device
  that can add and remove devices could otherwise keep garbage stored for nothing by dropping it
  from a device it then removes. Reviving bytes this account already paid for keeps costing
  budget in every other case, because that cost is what bounds keeping dropped data alive
  through revive and drop cycles (section 5, "Upload budgets").
- Client: the barrier also falls back to the empty diff on `budget_exceeded` and
  `quota_exceeded`, so the removal finishes, and the repair follows once it fits.

**MEDIUM 3: who is named suspect.** The window named the writer of the first commit after the
pinned one. A malicious server could place a pin right before any device's commit, and after a
removal the barrier that drops the removed device's garbage named the barrier's writer.
- Each verified head's timeline record holds the file objects its delta drops and the parent's
  file objects (`TimelineRec::dropped_files`, `files_before`), counted from the trees by the
  delta check; a full delta counts chunks only, so a barrier or repair that keeps the tree drops
  nothing.
- `burst_writer` names a device only if its verified heads after the pin, within the hour after
  the first of them, drop at least the server's default share (30 %) and count (20 to 500,
  at most all file objects of a small folder). Otherwise the warning names no device and the
  window offers the device list instead of "Gerät entfernen" (already in place). A pin on a
  commit outside this device's history names no device either.
- Open point: commits a device published itself have no counts, so on the device that wrote a
  burst the warning names no device.

**LOW 4: the disk reserve.** A download now leaves 5 % of the volume free, at least 256 MiB and
at most 10 GiB (5 % of a 4 TB disk would hold back 200 GB; 10 GiB covers a system feature update
and a swap file), checked per file against the free space read right before it
(`folder::room_for`). Unknown free space is no room: every supported platform reports it, so
`None` means the call failed, and the file waits as on a full disk. `ROUND_DOWNLOAD_BYTES` is
documented as a bound on traffic per round, not on the disk. `FileSystem::volume_bytes` is new
(`space::volume_bytes`: `GetDiskFreeSpaceExW` total, `statvfs` `f_blocks`).

**Test double.** The memory server keeps the live set after every head and checks a side
commit's diff against its base like the real server.

**Tests.** `crates/hangar-drive-sync/tests/delta_binding.rs`:
`a_forged_delta_behind_a_tree_nobody_can_read_is_refused` (X1 and X2 as above with a current
server time: B refuses with the mismatch; it failed without the time rule),
`an_unreadable_old_tree_is_skipped_and_repaired_at_once` (without a server time: B writes a full
repair commit at once and the live set is the tree again). `server/tests/delta_binding.rs`:
`bringing_back_what_a_removed_device_dropped_costs_no_budget` (device budget 20 kB, C drops
12.4 kB with a diff that sets off no pin, C is removed, A's full delta is accepted; it failed
with `budget_exceeded` before; A's own drop and revival still pays). `engine.rs`:
`a_pin_before_a_commit_that_drops_nothing_names_no_device`,
`a_barrier_after_a_pin_does_not_name_its_writer`, the burst writer test reworked.
`crates/hangar-drive-sync/tests/disk_reserve.rs`:
`twenty_files_of_one_gib_leave_five_percent_of_the_volume` (100 GiB volume, 10 GiB free, twenty
files of 1 GiB: 5 GiB stay free, 1 GiB before), checked on the policy function, since `MemFs`
would need the 20 GiB in memory.

## Amendment 2026-11-26: follow-up review of the Windows handles

A read-only security review of the amendment "Directory handles on Windows" found the handle
walk itself sound (reparse points on every level, alternate data streams, 8.3 names, case, the
FFI) and six points, all fixed with tests.

- **M1, shell namespace (medium):** the recycle bin hands the shell a path, and the shell
  resolves it through its own namespace, not the file system's. A folder named `x.{CLSID}`, or
  a plain folder with the read-only attribute and a `desktop.ini` that names a CLSID
  (`CLSID2=`, `Flags=2`), is a namespace junction there; with `CLSID_FolderShortcut`
  (`{0AFACED1-E828-11D1-9187-B532F1E9575D}`) and a `target.lnk`, the shell item of
  `root\x\victim.txt` is `outside\victim.txt`, and `DeleteItem` recycled the file outside the
  root (reproduced by the review; measured here with `SIGDN_FILESYSPATH` on Windows 11, without
  deleting anything). The pin of the directories does not help, since nothing in the file system
  changes. A peer that syncs the first form into a root makes the attack remote. Three layers:
  - `trash::to_recycle_bin` reads the file system path of the parsed item and of its parent
    (`IShellItem::GetDisplayName(SIGDN_FILESYSPATH)`, freed with `CoTaskMemFree`) and compares
    them with the checked path and its directory (`CompareStringOrdinal`, case ignored, as the
    file system compares names); any difference is a failure, and the file goes to the
    quarantine through the handles. The item's own path is the decisive one, since the copy engine
    deletes what the item is; the parent is compared as well because the copy engine works in the
    item's parent folder, so a namespace that reported the right item path under a foreign
    parent would still be refused. Conclusion, not measured beyond the two forms above.
  - `windows_problem` refuses names that end in `.{GUID}` (section 7, "Shell junction names"),
    so the first form never reaches a root from another device. The engine reports it as
    `NameReason::Reserved`, like `ShortNameAlias` (`engine::name_reason`), and the rename field
    of the window says "reserved on Windows" (`src/domain/windowsNames.ts`).
  - `trash_file`: when the platform reports success but the checked file is still in place and
    still matches, it recycled something else; the checked file goes to the quarantine and the
    result is `Quarantine`, never `RecycleBin`.
  Tests: `a_shell_junction_name_never_reaches_the_shell` (first form: the shell resolves outside,
  the engine refuses the name, nothing outside changes), `the_recycle_bin_refuses_a_path_the_shell_resolves_elsewhere`
  (second form with a plain name: the shell resolves outside, the result is `Quarantine`, nothing
  outside changes), `shell_junction_names_cannot_sync_on_windows` in the protocol crate. The
  counter-check without the resolution check was not run, since it would put the outside file
  into the person's real recycle bin; the shell's resolution to `outside\f`, asserted in both
  tests, shows what `DeleteItem` would have acted on.
- **L1, buffer length (soundness):** the length passed to `SetFileInformationByHandle` was
  raised to the size of `FILE_RENAME_INFORMATION` for every class, so the 4 byte
  `FILE_DISPOSITION_INFO_EX` and the 1 byte `FILE_DISPOSITION_INFO` were read past their end.
  The length is now passed as given; only the rename raises its own buffer to the structure's
  size, as `NtSetInformationFile` requires.
- **L2, listing parser:** the parser of `FILE_FULL_DIR_INFO` records read a whole record (72
  bytes) after checking only 68. It is now a safe function over a byte slice that reads each
  field by its offset, ends the chain at a record whose fixed part or name does not fit or whose
  `NextEntryOffset` points into the fixed part, and is tested with hand-built buffers
  (`the_listing_parser_stays_inside_the_buffer`, the last record at `bytes - 68`); the offsets are
  checked against windows-sys (`the_record_offsets_match_the_sdk`).
- **L3, backups across a crash:** the old file a replace pushed out waits in `tmp` until it is
  settled, and the cleaning at start deleted `tmp`, so a crash in between (or a failed
  `keep_as_conflict`) lost an edit the person made at the last moment. The old file now always
  waits under a name ending in `.bak` (on Linux and macOS the new file takes such a name before the
  exchange), and the cleaning at start moves such files through the handles into
  `.hangar-drive/trash/recovered/` instead of deleting them; that directory expires like every
  quarantine entry, 30 days after the last file moved in. Other leftovers (half-written downloads)
  are still removed. Tests: `a_backup_left_in_tmp_is_recovered_at_start` and
  `a_crash_after_the_swap_of_a_replace_loses_no_old_file` (a hook right after the swap panics),
  both failing before the fix (run on Windows) and passing after it on Windows and Linux.
- **L4, one entry without a stat:** an entry whose own open was refused (an ACL, a filter
  driver) failed the whole listing. It is now listed with the attributes, size and write time of
  its directory record and without a file ID; a reparse point stays `Reparse`. Listing it as
  `Other`, as the review proposed, would drop a known file from the next tree and send its delete
  to every device; without a file ID the scan matches it by path. Test
  `an_entry_without_a_stat_does_not_fail_the_listing` (`icacls` denies SYNCHRONIZE to everyone on
  a file in `tests/.tmp/` and resets it afterwards), failing before the fix.
- **L5, rename onto the same file:** a case-only rename (the target name holds the source
  itself) used a replacing rename, so a file put under the target name after the file ID check
  was replaced for good. On Windows the rename now never replaces: NTFS takes a case change of
  the same entry without `ReplaceIfExists` (measured), and a file put there meanwhile is "already
  exists". Test `a_rename_onto_the_same_file_never_replaces_another_one` (a second hard link of
  the file passes the ID check and is then swapped for another file), failing before the fix.
  Linux and macOS keep the plain rename: on a case-insensitive APFS volume `RENAME_EXCL` may refuse
  the case change of the same entry (not measured), and two names of one inode make `rename` a
  no-op; open point for macOS.
- **Not done (info):** remembering the root's file ID in `LocalFs::new` and comparing it in every
  open of the root would need the ID passed to every platform function; the root path itself is
  outside the threat model (amendment "Directory handles on Unix").
- **Dependency:** none added; `windows` 0.62 gains the feature `Win32_Globalization`
  (`CompareStringOrdinal`). `cargo deny check` green.

## Amendment 2026-11-27: security review of the crypto and protocol crates

A read-only security review of `crates/hangar-drive-crypto` and `crates/hangar-drive-protocol`
found one medium, one low and six informational points. All are fixed, with tests. The byte
formats of entries, records, objects, offers and commits do not change, so the fixed vectors
stay as they are (`test_vectors.py`: all 61 match). Two rules that server and clients share
change (device log, replay guard), and the app's stored guard marks gain the epoch.

**MEDIUM 1: the reserve of the device log could be used up.** The last 64 places of the log took
removals and rotate epoch entries, and a rotate epoch entry was accepted at any time. A
compromised current device could append about 8190 plain rotations, fill the log up to
`LogFull` and never be removed; with many devices added before, 64 places did not hold a removal
of each of them either.
- **No plain rotations** (conclusion): a rotate epoch entry is accepted only while a rotation is
  due after a removal, or for the account's first epoch (`LogError::NoRotationDue`). The app
  makes no other rotation (`finish_setup` makes the first epoch, every later rotation comes from
  `remove_devices`), and a rotation without a removal protects nothing a removal did not already
  ask for. A plain rotation "once something else was appended since the last one" was not
  chosen: it would keep an add and rotate cycle of two entries per call for nothing the app
  uses. The epochs of a log are now at most its removals plus one.
- **The reserve holds every device:** `RESERVED_LOG_ENTRIES = 2 * MAX_CURRENT_DEVICES + 2` (132;
  first set to `2 * MAX_DEVICES + 2` and raised with the follow-up below). In the reserve the log
  takes removals, the due rotation, and one regular device added by a recovery device per epoch;
  the very last place takes only the due rotation. The recovery add keeps a log in the reserve
  from getting stuck when the person has only the recovery device left. Bound (conclusion,
  checked by the tests below): an attacker with regular devices only uses at most two places per
  device it removes (it keeps itself and the recovery device), plus one for a rotation due when
  the reserve began; the person then needs one place to add a device through the recovery
  device, one per remaining device and one for the rotation. With `c` current devices at the
  start of the reserve and `d` (0 or 1) for a due rotation that is at most `2c + d` places.
  Corrected with the amendment "recovery in one piece": the person's part must fit in one piece
  (it is one batch now), and after every complete batch an account has at most `MAX_DEVICES`
  devices (the place above the limit is taken only inside a recovery batch), while a due rotation
  follows a removal, so `c + d <= MAX_DEVICES` and at most 128 places are needed; the earlier
  premise `c + d <= MAX_CURRENT_DEVICES` (130) was looser than needed.
- The server's `admit_batch` is unchanged; a plain rotation batch after the first epoch is now
  refused there by the same verifier (`NoRotationDue`). Throttling appends is the server's part.
- Tests (`devicelog.rs`): `only_the_first_rotation_needs_no_removal`;
  `the_last_places_are_reserved` (rewritten: a regular device adds nothing in the reserve, no
  plain rotation, one recovery add per epoch, the last place only for the due rotation);
  `after_the_worst_abuse_the_owner_still_removes_the_attacker` (64 devices, the attacker removes
  every device but the owner's, each with its rotation, and tries plain rotations and adds in
  between; the owner then removes it and rotates within the log);
  `after_the_worst_abuse_the_recovery_device_still_gets_the_account_back` (the same with a
  rotation due at the start of the reserve and only the recovery device left: it adds a device
  that removes the attacker and the recovery device and rotates);
  `the_reserve_holds_a_removal_of_every_device`. Both abuse tests fail with the old reserve of
  64 places. They move the log to the reserve without thousands of signed entries
  (`fast_forward`: the checks of the next entry read only the length and the newest hash).
- **Recovery over the device limit** (follow-up, conclusion): the device cap also bound the
  recovery device. A compromised regular device could remove the person's regular devices and
  fill the account up to `MAX_DEVICES` with devices of its own; the recovery device then could
  not add a device (`TooManyDevices`), so the recovery sheet never got back in.
  - A regular device added by a recovery device may exceed `MAX_DEVICES` by exactly one, up to
    `MAX_CURRENT_DEVICES = MAX_DEVICES + 1` (65). A regular device still adds nothing at 64 or
    more, so only the person's recovery device reaches the extra place, and a recovery device
    adds nothing at 65. The device it adds can then remove every other device.
  - Every bound that counts current devices follows: a rotation wraps to at most 65 devices, so
    `MAX_WRAPPED_KEYS` is 65; one append call removes every other device of a full account with
    its rotation (64 removals and the rotation, which is what the app's removal and recovery do
    in one call), so `MAX_APPEND_ENTRIES` rose from 16 to 65. The crypto crate checks both at
    compile time against `MAX_CURRENT_DEVICES`. The server's wrap check
    (`wraps_cover_current_devices`) compares with the log's current devices and needed no
    change; no other list is bounded by the device limit (device names allow 1024, the create
    entry 8). The reserve grew to `2 * MAX_CURRENT_DEVICES + 2` above.
  - Not chosen: exempting the recovery add from the cap altogether (a recovery code holder could
    then grow the account without bound and every rotation's recipients with it), and reserving
    a place below the cap for the recovery device (it would lower what the person can use, and
    an account with two recovery devices would need two).
  - Tests: `a_full_account_still_lets_the_recovery_device_in` and
    `the_reserve_holds_the_device_over_the_limit_too` (`devicelog.rs`: 65 devices before the
    reserve, the attacker's worst use of it, then the recovery path within the log), and
    `server/tests/recovery_cap.rs`, `a_full_account_still_lets_the_recovery_sheet_in_and_remove_everyone`
    (over the socket: the attacker removes the owner and fills the account to 64, a regular add is
    refused, the recovery session adds the new device as the 65th, and that device removes all 64
    others with one append call and one wrap).

**LOW 1: a huge record version blocked the re-seal.** The replay guard ordered records by version
only, and the re-seal after a removal writes the version plus one. A malicious server together
with a compromised current device could give a device a record at version `u64::MAX`; after that
device's removal the guard refused every re-sealed record of the new epoch for good.
- **Order `(epoch, version)`** (`RecordGuard::check`): a record under a newer epoch than the
  mark's is newer whatever its version; one under an older epoch is refused
  (`GuardError::StaleEpoch`); within one epoch the version rule stays (an older version is
  refused, a different record under the same version is equivocation). The guard only sees
  records that opened, whose sender is current in the verified log, so a record of a newer epoch
  always comes from a current device.
- **Marks hold the epoch:** `RecordMark { epoch: Option<Epoch>, version, digest }`. The app stores
  them as `marks` in its account value. An account stored by an older version has `guard` tuples
  without the epoch, read once (`resume_marks` in `crates/hangar-drive-sync`): a mark takes the
  epoch of the record kept for its key when that record's SHA-256 is the mark's digest and its
  version the mark's (`RecordMark::from_legacy`); otherwise the epoch stays unknown and the mark
  keeps the version-only rule until the next accepted record. The next save writes only `marks`.
- **Server rule:** unchanged. The server stores only the current epoch and only the stored
  version plus one, so what it stores never goes back in either order.
- Open point for the sync engine: `AccountRecords` documents its versions as the server's. A
  device that was shown a forged high version still re-seals at that version plus one; an honest
  server refuses that with `record_version`, and the record the device then fetches may be the
  removed device's, which no longer opens. Other current devices re-seal, and the device accepts
  their records under the new order; a device that is the only one left should re-seal at the
  version the server holds.
- Tests: `a_huge_version_of_a_removed_device_does_not_block_the_next_epoch` (the attack: b's
  record at `u64::MAX`, b removed, a's re-sealed record at version 4 of epoch 2 is accepted; the
  epoch 1 records are refused as stale, an older version or another record of epoch 2 as
  before), `a_mark_without_epoch_keeps_the_version_rule` and
  `a_legacy_mark_takes_the_epoch_of_its_own_record` (crypto), `old_guard_marks_are_migrated`
  (sync).

**Info.**
- `object::padme` returns `Option<u64>`, `None` where the rounded length would pass `u64::MAX`
  (lengths above `2^64 - 2^57`). The callers (objects, records, pairing names) add the length
  prefix with `checked_add` and refuse such lengths. Test `padme_does_not_overflow_near_the_top`.
- Pairing: the offer body is written into a buffer of its final size, signature included, so no
  grown buffer leaves copies of the pairing secret in freed memory. Test
  `offer_buffers_are_allocated_at_their_final_size`.
- Pairing: typing P as a code without the offer is documented as not supported. The code carries
  neither account ID nor log head hash, so a device that only typed it has no trust anchor. The
  app pairs only through the scanned offer; no feature changed.
- `FolderView::reanchor_base` finds the bases of side commits by map lookups (the kept chain
  through the view's positions, the segment through its own map) instead of a linear search per
  head, and the check for side commits without a head uses a set. Test
  `reanchor_finds_side_bases_on_the_kept_chain_and_in_the_segment` (bases on the kept chain and in
  the segment are found, one on the dropped part of the chain is refused, as before).
- `RecordKey` is deserialized through `try_from` with the rule of `RecordKey::new` (a folder
  exactly for per-folder kinds), so no JSON, feed entry or stored state yields a mismatched key.
  Test `record_keys_are_checked_when_read`.
- Fuzz target `verify_built_delta`: builds commits from the input's fields, signs them with the
  fixture's keys (one device current, one removed with its rotation) and runs `verify_delta`,
  `check_delta` and `reanchor_base`, so `step`, the removed signer rule and the re-anchor walk are
  reached behind the signature. It compiles (`cargo check` of the fuzz package); it was not run,
  since no nightly toolchain is installed here.

## Amendment 2026-11-27: security review of the sync server

A security review of `server/` found three medium and four low points and a few infos; each
was checked in the code first and is fixed with tests (`server/tests/server_review.rs`,
`server/tests/deploy_files.rs`, unit tests in the named modules). The device log throttle
below is the server side of the crypto review's log reserve (amendment "security review of the
crypto and protocol crates").

- **M1, address tables flooded without a session:** the authorization layer counts every call
  with a bearer token per address before the token lookup (`CallIp`, 3000/min, IPv6 per /64)
  and per network (`CallNet`, 12000/min, IPv6 per /48). Each request of one /48 with a new /64
  added a key, so a few networks filled the table of 100 000 keys within a minute, and from
  then on every new honest key got `rate_limited`. Now every address scope keeps at most
  `MAX_ADDRESSES_PER_NET` (256) keys of one network at a time; beyond that a new address is not
  tracked and only the network limit, counted first, applies to it. Ended windows are evicted
  on every new key, not only in a full table, so the per network counts hold only live keys.
  `CallIp` also fails open in a full table (about 400 networks at once): it only bounds token
  lookups, which `CallNet` still bounds. The sign-in scopes keep refusing new keys in a full
  table, so an online search for proofs or invites never gains from a flood. Code:
  `server/src/http/ratelimit.rs` (`hit_in`, `Table::groups`, `Scope::fails_open`).
- **M2, one account holding the global write lock:** the commit call took `BEGIN IMMEDIATE`
  first and then loaded up to 2^21 IDs into its temporary table and checked them, so commits
  full of IDs the server does not hold (refused with `missing_objects` only at the end) held
  the write lock of every account, and sign-ins, uploads and pairing of others ran into the
  10 s busy timeout. The call now has two phases on one pooled connection
  (`commits::commit_call`, `db::begin_write_on`). Without the lock it reads the account, the
  folder and the head (refusing `head_moved` early), decodes and verifies both commits, loads
  the IDs into `commit_ids` (writes to the temporary database only, which take no lock on the
  main one) and checks that every added object is held. Under `BEGIN IMMEDIATE` it reads the
  account again (and decodes again if the device log grew), then runs the unchanged checks:
  compare and swap, parents, counters, every rule that depends on the head, and the held checks
  once more. The collection deletes object rows in its own write transaction, so the second
  check sees every deletion before it and none can come before the commit is durable; the
  object locks order only file removal against uploads and are not involved. Option (a) was
  taken because it removes the cost the attack needs; (b) is added on top: `CommitAccount` (30
  commits per minute and account, before the body is read) and `CommitRefusedAccount` (20
  refused commits per 10 minutes, `head_moved` and the server's own failures not counted; once
  used up, every commit of the account is refused before its body is read for the rest of the
  window). Measured on Windows 11, debug build, the largest delta (1 048 576 IDs, none held)
  and an empty write transaction every 20 ms beside it
  (`m2_measure_a_refused_commit_with_the_largest_delta`, the same test run against the previous
  code in a temporary worktree): before, a write waited **1.64 s** for the lock (2 writes during
  a call of 5.5 s); after, the longest wait was **14.6 ms** (54 writes during a call of 3.7 s).
  Tests: a commit stopped by a test hook right before the lock (`Hooks::commit_prepared`) does
  not delay another account's sign-in; an object deleted while it waits makes it fail with
  `missing_objects` under the lock; a commit of phantom IDs never reaches the hook; refused
  commits brake only their own account.
- **M3, no writable temporary folder in the image:** confirmed in the code. The bundled SQLite
  (libsqlite3-sys 0.40) is built without `SQLITE_TEMP_STORE`, so temporary tables and sorts
  spill to files beyond the page cache; `unixTempFileDir` tries `SQLITE_TMPDIR`, `TMPDIR`,
  `/var/tmp`, `/usr/tmp`, `/tmp` and `.`, all on the read-only root file system of the
  container (`read_only: true`, no tmpfs), so a large commit could fail with an I/O error.
  Fixed without RAM: the image sets `SQLITE_TMPDIR=/data/tmp`, and the server creates
  `<data dir>/tmp` (0700 on Unix) at every start and empties it in `serve` under the data
  folder lock (an admin command beside the server must not remove its files). No environment
  variable is set at run time, which edition 2024 makes `unsafe`. Open: checked by reading the
  code and by `deploy_files.rs`; a large commit in the real container was not run (Docker was
  not available).
- **L1, connection slots per network:** the server limited connections per address only, so
  with TLS in the server 64 IPv4 addresses took all 4096 slots. `PeerConnections` now also
  counts per network (the rate limiter's network key): four times the address limit and at
  most a quarter of all slots (`Concurrency::connections_per_net`). The TLS handshake timeout
  went from 10 s to 5 s.
- **L2, trickling bodies in the heavy slots:** a commit or record body holds one of the four
  heavy slots while it arrives (the slot bounds the memory of these bodies, finding M4), and
  only an idle timeout of 30 s and a total of 120 s ended a slow one. Heavy bodies must now keep
  64 KiB/s on average after a grace of 5 s (`extract::HEAVY_PACE`, `read_paced`); a body that
  falls behind is answered 408 and frees its slot. Taking the slot after the body was rejected:
  it would give up the memory bound.
- **L3, trusted proxies with TLS in the server:** an operator who moved from a proxy to TLS in
  the server kept trusting `X-Forwarded-For` from the old proxy's addresses, which clients could
  then reach directly. The server now refuses to start when TLS in the server is configured and
  `HANGAR_DRIVE_TRUSTED_PROXIES` is not empty (`ConfigError::TlsWithTrustedProxies`).
- **L4, backup command:** the documented `tar` wrote the archive with `server.secret` world
  readable and used an unpinned image. It now runs with `umask 077`, gives the archive to the
  operator's user, and uses the Caddy image that `docker-compose.yml` already pins by digest;
  the guide says the archive is a secret.
- **Device log throttle (crypto follow-up):** a compromised current device could append
  rotations at the call rate until the log was full and it could no longer be removed. The log
  format now refuses rotations nothing made due; on the server, appends that add a device or
  rotate without a removal count against `LogAppendAccount` (30 per hour and account), and
  rotations without a removal also against `LogRotateAccount` (one per hour). A batch that
  removes devices, the rotation the log has due and the one append of a recovery session are
  never counted, so a stolen device always stays removable (`service::devicelog::Throttle`).
- **Infos done:** `SECURITY.md` names the self-hosted server's scope (sign-in bypass, access
  across accounts, denial of service without a session) and what is out of scope (operator
  misconfiguration). `HANGAR_DRIVE_BIND` sets the listen address: loopback by default outside
  the image, `0.0.0.0` in the image; the health check follows it. The proxy examples send HSTS
  without `includeSubDomains`, like the server. The nginx example gives `/api/v1/folders/` a
  read timeout of 300 s. The guide says a certificate change in the TLS mode needs a restart.
  The data folder is made 0700 at start on Unix (a process umask would need `unsafe`, and a
  private folder covers every file in it). An upload claims its staging bytes before the disk
  check, so two uploads cannot both pass on the same free space.
- **Not done:** a total time limit for `GET /objects` bodies. The body stream is polled only
  when the socket takes data, so a timer inside it does not fire for a client that stops
  reading; it needs a write timeout on the connection, which hyper's HTTP/1 server does not
  offer. Open point. The health check in the TLS mode still only connects (info 5): a real
  handshake needs a client configuration that accepts the server's own certificate.
- **Breaking changes:** outside the image the server now listens on `127.0.0.1` unless
  `HANGAR_DRIVE_BIND` is set; with TLS in the server and trusted proxies it does not start.
- **Dependency:** none added.

## Amendment 2026-11-27: security review of the sync engine

A security review of `crates/hangar-drive-sync` (threat model of section 4: the server is not
trusted, other devices of the account may be hostile) found work that grew with the square of a
directory or with the history, unbounded memory and storage, and gaps in the local mass delete
guard. Fixed with tests unless marked open; the complexity tests count operations, not time, so
they hold in a debug build.

**HIGH 1: the scan was quadratic in the size of a directory.** `Tree::lookup_exact` looked at
every entry of each directory on the path and fell back to the comparison key of every entry;
the scan asked once per entry found, in the walk of a partial scan and for the remote tree of a
new file. Measured by the review: 64,000 entries in one directory took 117 s per round, at
`MAX_DIRECTORY_ENTRIES` about 30 minutes, which a hostile device sets off with empty files and an
honest large folder meets as well.
- `tree::NameIndex`, built once per scan: the exact names per directory borrow from the tree, the
  comparison keys are computed once per node and only when a lookup first needs them; where
  several entries match, the smallest item ID wins, as before. The scan takes all its lookups
  through it (`folder.rs`, local index for the walk, the identification and unreadable
  directories, the remote index on first need).
- Tests: `name_index_equals_the_walk_over_the_children` (random trees with names equal by key
  but not by bytes, and duplicate names), `scan_lookups_take_linear_work` (50,000 entries in one
  directory, half found only by key: at most 6 units of work per entry; the walk over the
  children needs more than 10 per entry already for the first 200 lookups, 2.5 * 10^9 for all).

**HIGH 2: the delta check held every tree of a pull in memory.** `verify_tree_deltas` read the
reachable set of the tree and of the parent's tree of every commit and kept every set until the
end (`readable_set` with a cache without eviction); 200 commits over a tree of a million files
need an estimated 15 to 20 GB, and every device of the account fell into an out of memory loop.
- `codec::ReachState` holds one reachable set as reference counts (references from reachable
  directory nodes and manifests, repeats counted, the kind of each object). `goto(root)` first
  counts the references of objects of the new root that were not reachable, then takes away
  those of the old root's objects that lose their last one; a subtree both roots share is never
  read. The objects form an acyclic graph (an ID is the keyed hash of a plaintext naming its
  children), so `added` and `dropped` are exactly the set differences of the earlier walk
  (`reachable_typed`). A head's first parent is the head before it, so a pull reads the first
  tree once and then only what each commit changed, and holds one set.
- The check (`DeltaWalk`) keeps the roots found unreadable (gone or beyond the limits), as the
  cache did. A move also reads the dropped nodes of the old tree; when that fails, the target is
  read alone, and the old tree then counts as unreadable, as a full read of it would have found.
  A forged tree that names one ID as two kinds keeps the kind first reached; the counts stay
  consistent, only such a tree's set can differ from the earlier walk's (conclusion).
- Stricter in one case (conclusion): an object missing in a subtree both trees share no longer
  makes the check unreadable, since it is never read; the diff is then computed exactly, and a
  commit whose delta does not fit is refused, where before an old enough commit passed as
  unchecked. An honest commit always fits its diff.
- `take_outcome` (the removal job) uses the same check. `readable_set` stays only for the single
  tree of a barrier.
- Tests: `counted_transitions_equal_the_set_differences` (500 random graphs with chunks repeated
  within and across manifests, one manifest in many places, one directory node under many
  parents, roots that reuse subtrees of others; sequences of moves also back, to no root and to
  a subtree: `added`, `dropped`, the dropped manifests and chunks and the set itself equal the
  earlier walk's, kept as the test reference), `many_commits_over_a_large_tree_read_only_the_changes`
  (200 commits over 20,000 files in 100 directories: at most 20,101 + 6 * 200 node reads, about
  8 million before, and at most the tree plus four objects held). The integration tests of the
  delta binding pass unchanged.

**MEDIUM 1: the executor was quadratic for chains of renames.** Each pass tried every pending
item, and a chain of renames onto the name the next item gives up freed one name per pass
(measured by the review: 16,000 in 65 s).
- `apply.rs` registers a waiting operation under what it waits for (`Reason`: its parent's
  creation, a name of a directory by each of its case keys, the directory to empty, a move of a
  directory between it and its target, the return of a parked item) and wakes it on the
  matching `Event` of the working tree (an entry left a directory, an item arrived, an item
  moved, a parked item came back). Passes keep the ID order: an operation woken before the
  place the pass has reached runs in the next pass. A pass with nothing to run parks one item
  as before.
- One correction of the earlier passes: a move that leaves its content to the next pass counted
  as no progress, so as the last pending operation it ended blocked until the next round; it now
  finishes in the same run.
- Tests: `event_scheduling_equals_the_passes` (3,000 random runs with chains, swaps, cycles,
  moves below the item itself, late emptied directories and skipped items: working tree, synced
  tree, disk and report equal the earlier passes, kept as the test reference with the
  correction), `a_chain_of_renames_takes_linear_steps` (20,000 renames: at most 3 steps per
  item; about 2 * 10^8 before).

**MEDIUM 3: the local index grew without a bound.** The plaintexts, object IDs and chunk lists
of every object ever seen stayed until the folder was removed.
- `FolderSync::prune_cache`, with the hourly scan (`engine.rs`): kept are the object IDs of the
  remote and the local tree (found by encoding them against the cache, nothing is uploaded, so
  the next publish seals no unchanged node again), the plaintexts and IDs of everything
  reachable in the cache from the remote root, the last fully synced head and every commit of
  the timeline seen within `HISTORY_CACHE_MS` (30 days, the server's default retention), and the
  chunk lists of every file of the three trees. Everything else is a cache: a restore of an older
  commit fetches its nodes again, and its chunk lists come with its manifests. A tree that does
  not encode leaves everything as it is. New `Store::retain_cache`.
- Before a plaintext or a chunk list is written, the free space of the index volume is checked
  (`SpaceGuard`, again after 8 MiB or 2 s): without the reserve a download leaves
  (`folder::disk_reserve`), the write fails with `StoreError::DiskFull`, shown as "disk full"
  (`ErrorKind::DiskFull`), and the system drive is never filled. Unknown free space does not stop
  it.
- Tests: `the_cache_keeps_only_what_is_named`, `a_full_index_volume_stops_the_cache_with_its_own_error`
  (index), `the_cache_shrinks_and_syncing_and_restoring_go_on` (`tests/cache_prune.rs`: 30
  versions of 20 files, the plaintexts and chunk lists fall to below a quarter, a download, a
  publish and a restore of the first version work afterwards).

**MEDIUM 2: open point, `MAX_DELTA_TOTAL`.** (Closed for the pull and the removal job by the amendments "delta pages" and "delta pages in the engine"; the re-anchor stays open there.) A pull, a re-anchor (from cursor 0) and the removal
job read the whole delta after the cursor and refuse more than 200,000 commits as a protocol
error. A new device, a re-anchor and a device that was offline long are then locked out for
good, and a hostile device writes that many commits in about an hour. Not changed here: the
check of the chain (`FolderView::check_delta` in the crypto crate) takes the delta as a whole,
because heads of a removed device are let in only with a barrier later in the same delta, and a
prefix that ends before the barrier is refused. A fix that is not half needs the crypto crate.
Draft:
- The crypto crate verifies page by page into a scratch view: each page continues the chain of
  the one before; heads of a removed signer without a barrier yet are kept as compact pending
  metadata (commit ID, device, sequence, first parent, root, delta digest; about 200 bytes),
  settled by a later barrier or, after the last page, by the refusal and the takeover as now.
- The engine runs the tree check per page with the counted set above (it already reads only the
  changes), keeps the scratch view, the pending heads and the cursor in the store, so a pull
  resumes after a restart, and adopts the view, the timeline and the remote tree only after the
  last page. The barrier rule stays as it is; `MAX_DELTA_TOTAL` then bounds a page set in
  memory, not the history.
- The protocol does not change (the pages are the server's). Next step: a task for the crypto
  crate (`check_delta_page` with the pending set) and the engine part with tests over more than
  200,000 commits of the memory server.

**LOW 1: the local mass delete guard.**
- "Delete them" (`resolve_held(false)`) now approves exactly the held items
  (`FolderMeta::approved`, which replaces `approve_deletes`); a delete that came later goes
  through the guard again. Before, the flag let every local delete of the next round pass.
- While a question is open (`held` not empty), every further local delete is held as well. A held
  item that is back on the disk leaves the question.
- The threshold counts this device's local deletes of the last `DELETE_WINDOW_MS` (10 minutes,
  `FolderMeta::recent_deletes`, approved deletes not counted) together with those of the round,
  so 50 files every 10 seconds are held from the second batch on.
- Tests (`tests/mass_delete.rs`): `an_approval_lets_only_the_held_deletes_go`,
  `an_open_question_holds_every_further_delete`,
  `a_slow_delete_is_held_once_the_window_reaches_the_threshold`. The guard for incoming deletes
  is a task of its own (window and texts).

**LOW 2:** the activity list looked through the grouped deletes once per change
(`engine.rs`); it takes one set now.

**LOW 3:** `Merger::fix_cycles` asked `Tree::path` for every item, which walks up to n steps for
an item on a cycle. The items that reach the root are found by one walk down and the set grows
as fixes link items back (a fix moves only an item without a path, so no item loses its path).
Test `many_cycles_take_linear_work` (10,000 two-item cycles from local moves: at most 20 units of
work per pair, about 4 * 10^8 before); the random merge tests against the reference pass.

**LOW 4: the Linux trash.** `$topdir/.Trash-$uid`, `$topdir/.Trash/$uid`, the home trash and
their `files/` and `info/` were created with `create_dir_all` and used without a check, so a link
or a directory of another user on a shared volume took the file elsewhere. Each is now looked at
with lstat and used only as a plain directory of this user that nobody else may write to; a
missing one is created with mode 0700 and checked again. Anything else sends the file to the
quarantine. `$topdir/.Trash` must be a plain directory with the sticky bit, as before. The
decision is a pure function (`trash::xdg`), tested on every platform
(`trash_directories_must_be_plain_and_private`); the system calls compile and run only on Linux.
A swap of a checked directory by its owner between the check and the rename stays possible (the
owner is this user).

**Crypto review LOW 1, the open point of the sync engine.** A device that a malicious server and
a compromised device showed a forged high record version re-sealed after a removal at that
version plus one; an honest server refuses it with `record_version`, and as the last current
device it stayed in the old epoch for good. `Account::reseal_after_removal` now fetches the
refused record and, when it is not under the current epoch, seals it again under the current
epoch at the server's version plus one (`reseal_at_server_version`); the new epoch is newer than
every mark of the old one. A version at `u64::MAX` is sealed one below, refused, and goes the
same way. Test `the_last_device_reseals_at_the_server_version_after_a_forged_one`
(`tests/removal.rs`; fails without the fix).

**Info.**
- The watcher keeps at most `MAX_CHANGED_PATHS` (10,000) paths per drain and asks for a full scan
  beyond (`Changes::add_path`, test `many_changed_paths_become_a_full_scan`); so does
  `FolderSync::note_changes` for paths that pile up.
- A failing random generator gave every new item the ID `ff..ff`, so two new items could share
  one ID (the comment said "a hash of a counter"). `EntropyIds` now gives distinct IDs for the
  rest of the run and the run is refused with the generator's error (test
  `a_failing_generator_gives_distinct_ids_and_an_error`). The executor's placeholder for "no
  item" is the root's ID, which no item has.
- The client index sets `secure_delete`, so paths of a removed folder or a reset device do not
  stay in free pages of the file.
- Open (LOW 5): the timeline and the chain are written as JSON with the folder metadata on every
  save and grow with the history; a table of their own in the index is the follow-up.

**Public API:** `FolderMeta::approve_deletes` is replaced by `approved` and `recent_deletes`;
new `FolderSync::prune_cache`, `tree::NameIndex`, `codec::ReachState`, `codec::ObjectGraph`,
`codec::StoreGraph`, `codec::cached_reachable`, `Store::retain_cache`, `StoreError::DiskFull`,
`watch::MAX_CHANGED_PATHS`, `folder::DELETE_WINDOW_MS`, `folder::HISTORY_CACHE_MS`. Nothing of it
is used by the app shell. **Dependency:** none added.

## Amendment 2026-11-27: delta pages

The crypto part of the open point MEDIUM 2 of the amendment "security review of the sync engine"
(`MAX_DELTA_TOTAL`). The engine part (pulling, storing the state, adopting after the last page)
follows in the sync crate.

- **Page by page check without a format change** (conclusion): `FolderView::begin_check` (and
  `begin_check_before_barrier` for the removing device's check without the removed signer rule)
  returns a `DeltaVerifier`; `push_page(state, page)` checks the next page and returns a
  `DeltaPart` (the heads and side commits that passed so far and, before a barrier, the removed
  heads among them); `finish(state)` returns the verdict `check_delta` gives for the whole delta:
  `DeltaVerdict::Accepted { view, rest }` or `DeltaVerdict::RemovedSigner(refusal)`, or the
  error. `check_delta`, `verify_delta` and `verify_delta_before_barrier` are that check with the
  delta as one page. Nothing passed by a page is accepted before `finish`.
- **Why it needs no protocol change:** the removed signer rule asks of every head of a removed
  device that a later head of a current device names a log head at or after the removal. Read
  forward, that is one number: the highest removal index among the heads still waiting; a head of
  a current device that names a log head at or after it settles every waiting head at once,
  because a smaller index waiting is covered by the same head. The draft's pending metadata per
  head (about 200 bytes each) is not needed for the verdict.
- **Same refusals as the whole delta:** a commit that does not decode, verify or keep the order
  of sequences refuses at once (the whole delta reads all of them first); a refusal of the chain
  rules is kept and returned by `finish` only after the removed signer rule, as before. A head
  waits until its call is complete, because its side commit may start the next page: the open
  call holds at most a head and one side commit.
- **Memory:** per verified head the scratch view's chain entry (60 bytes stored,
  `VERIFIER_BYTES_PER_HEAD`) and its place in the view's index; besides that the open call, the
  marks per device and fixed fields. The commits themselves stay with the page.
- **Stored state:** `DeltaVerifier::encode` and `decode` (a strict local format of the crypto
  crate, version byte 1), so the engine can resume after a restart. A stored state is trusted
  like the rest of the local index; it resumes only with the device log the check began with
  (`ChainError::LogChanged` otherwise, and on any page with another log: begin again).
- **Not covered:** `FolderView::reanchor_base` still takes the server's commits after the base
  as a whole, because it walks back from the last head; a re-anchor across more than
  `MAX_DELTA_TOTAL` commits needs its own step (a first pass that keeps the first parent per
  head, then this check from the base).
- Tests (`commit.rs`): every delta any test of the crate verifies is also checked against the
  former whole delta check (kept for the tests as `verify_whole`), cut at four sets of random
  page boundaries with the state stored and resumed between pages, in both modes, and the removed
  heads before a barrier are compared; `pages_check_exactly_what_the_whole_delta_check_does` (240
  random deltas from an empty view and from a verified chain, with a removed signer and barriers,
  merges with side commits and mistakes of every kind; acceptance and the refusals
  `RemovedSigner`, `Counter`, `Sequence` and `SideUnexpected` are reached);
  `the_page_by_page_check_holds_a_fixed_size_per_head` (3000 heads in pages of 512: at most two
  commits held, the stored state grows by the chain entries only);
  `a_stored_delta_check_resumes_only_with_its_own_log` (strict decoding, another log refused).
  A deliberately wrong variant that closes the open call at the end of every page fails 8 of the
  tests.
- The formats on the wire and the fixed vectors do not change (`test_vectors.py`: all 61 match).

## Amendment 2026-11-27: incoming mass deletes

Decides the open point LOW 4 of the amendment "server notices reach the window, downloads
respect the disk" ("incoming mass deletion has no threshold"). A single compromised device, or a
slip on another device, removed the working copy of every device within seconds: incoming
deletes went to the recycle bin at once (`FolderSync::apply_plan`), the server is not trusted
(section 2), and the recycle bin is no reliable protection (it may be off, full or emptied, and a
quarantined file is gone after 30 days).

**Decision.** Deletes another device made wait on this device for the person's decision once
the incoming *file* deletes of a folder since the last decision, within a day
(`LONG_DELETE_WINDOW_MS`, 24 hours, which holds the local guard's 10 minute window), reach

- at least 1,000 (`INCOMING_DELETE_ALWAYS`), or
- at least 100 (`INCOMING_DELETE_MIN`) and at least 25 % (`INCOMING_DELETE_PERCENT`) of the
  folder's size, which is the fewest files the folder held over that day plus the deletes
  carried out within it (`FolderSync::files_before`).

A folder of fewer than 100 files never asks. Moves keep their item and are no delete;
directories are held with their files but not counted; files that came into the folder within
the day are not counted either (see "Follow-up review" below). The decision is the pure function
`planner::hold_deletes`; `FolderSync::guard_incoming` applies it after the plan. (The first
version of this amendment counted over the 10 minute window only and took the share of the
current file count; the follow-up review below changed both.)

**Reasons for the numbers.** 100 is the local guard's threshold (Nextcloud's default), so both
directions ask from the same size. The share keeps honest tidying up quiet: removing 100 old
files from a folder of 5,000 is 2 %, removing a quarter of a folder is what an attack or a slip
looks like. 1,000 asks regardless of the share, so a large folder cannot lose thousands of files
without a question. Over a day, many small commits (one device deleting 50 files every few
seconds, or 99 every 10 minutes) add up instead of slipping through one by one.

**Behavior.**
- An incoming delete is an item of the synced tree and of the disk that the server's tree and the
  plan no longer have. Held items go into the executor's skip set: they stay on the disk and in
  the synced tree, so the merge keeps seeing them as deleted remotely and everything else of the
  folder keeps syncing. Deleted directories above a held item are skipped as well.
- While a question is open, every further incoming delete is held too. A local change to a held
  file wins by the existing merge rules (modify against delete keeps the file), so it leaves the
  question and is published again.
- The state lives in `FolderMeta` (`incoming_held`, `incoming_revision`, `incoming_devices`,
  `incoming_approved`, `recent_incoming`, and since the follow-up review `file_minimums`,
  `fresh_files`, `long_deletes`), all `#[serde(default)]`, so metadata stored before loads
  unchanged and a question and the day's counts survive a restart.
- "Ja, hier löschen" approves exactly the held set, bound to `incoming_revision`, which grows
  whenever the set gains items; the app reads the revision before its native question and passes
  it on, so deletes that arrived during the question ask again. Approved deletes are not counted
  in the window, and either decision starts the day's count again.
- "Wiederherstellen" (the default) pulls, grafts every held file (and every held empty
  directory) from the synced tree onto the current server tree (`folder::graft`: old IDs, missing
  parents, a "restored" name on a clash) and publishes it as a new commit; the content comes from
  this disk. The files come back on every device.
- The question names the writing device when the non-side commits that arrived with the held
  deletes come from exactly one device of the verified timeline; otherwise "another device".
  Below the title it says since when that device is in the account (follow-up review, L5).
- What this device's own action removes (a restore, a folder reset, an undo, through
  `publish_tree`) is approved on this device; other devices ask.

**Interface.** `Warning::IncomingDelete { folder, device: Option<String>, device_added:
Option<Millis>, count, sample }`,
`EngineCore::list_incoming_delete`, `incoming_delete_revision`, `resolve_incoming_delete`; Tauri
commands `list_incoming_delete` and `resolve_incoming_delete` (native question before "delete
here", like `resolve_mass_delete`); a notification and the tray's "Braucht dich" like the local
guard; the window shows the local guard's dialog in an incoming variant (UX 8.1, keys
`incoming.*`).

**Consequences.** A compromised device can still delete on the server, but every other device
keeps its copy until a person decides there, and restoring from any device brings the files back
everywhere. An honest large reorganisation by deleting (not moving) asks once on each other
device. The re-anchor after an older server state is not approved automatically: a mass delete it
brings asks as well, which is the safe side when the server is in doubt.

**Tests.** `planner::tests::incoming_deletes_are_held_from_the_thresholds_on` (99/100, 24/25 %,
999/1000); `tests/incoming_delete.rs` (thresholds at the edges, the window over several commits,
moves not counted, holding, approval of only the shown state, restore back on the deleting
device, local change wins, restart keeps the question, own restore does not ask);
`folder::tests::metadata_without_the_incoming_guard_fields_loads`; engine commands in
`tests/commands.rs`; notification, native question and command checks in `src-tauri`; dialog,
banner and texts in the window's tests.

### Follow-up review of the incoming guard

An independent review of this amendment found two ways around the threshold, a gap next to it,
a spoofable name in the question and two smaller points.

**M3: diluted and paced deletes.** (a) A device added 3,500 empty files to a folder of 500, then
deleted the 500 real ones in one commit: 500 is below 1,000 and below 25 % of 4,000. (b) 99
deletes every 10 minutes never reached 100 in the window. Fixed:
- The share is taken of the fewest files the folder held over the day, kept as the fewest per
  hour (`file_minimums`), plus the deletes carried out within the day. Files added before a
  delete raise the count only after that day's minimum, so they cannot dilute it. The hourly
  minimum is kept only once the folder was fully synced (`sync_base`), so a first download or
  "download again" is no baseline.
- The deletes add up over the long window since the last decision (`recent_incoming` now keeps
  a day), so the pace of a slow delete does not matter within a day.
- Files that came into a fully synced folder within the day (`fresh_files`, at most
  `FRESH_FILES_CAP` = 20,000; past it the oldest are forgotten and count like any other file,
  which only asks sooner) are not counted as deletes: creating a project and removing part of
  it again does not ask. An old file cannot be made fresh: a move or a content change keeps its
  item ID, and a delete followed by a new file under the same name deletes the old ID (held) and
  brings a new one, which waits for the name until the decision.
- The **local** guard had the same pacing flank (100 per 10 minutes, so 99 per 10 minutes went
  out). It keeps its rule and adds the same long window for the old files this device deleted
  since the last decision (`long_deletes`), by the same share rule and never below the set
  threshold. Dilution did not apply there (no share).
- Bound: a device that waits a full day after adding the filler files dilutes the share again;
  1,000 deletes ask regardless.
- Tests: `tests/incoming_delete.rs` (`files_added_just_before_do_not_dilute_the_share`,
  `deletes_paced_below_the_short_window_add_up_over_the_day`,
  `deleting_part_of_a_new_project_does_not_ask`, `a_little_cleanup_every_day_does_not_ask`,
  `deleting_and_writing_again_under_the_same_names_is_held`,
  `the_long_window_survives_a_restart`); `tests/mass_delete.rs`
  (`deletes_paced_past_the_window_add_up_over_the_day`,
  `deleting_files_made_today_does_not_add_up`).

**M4: mass overwrites (open point, not built).** Emptying or encrypting the content of every file
is no delete: each device takes the new versions at once (the ransomware pattern), and the
server's history is no reliable protection, since the server is not trusted. Today the executor
replaces a file atomically (`LocalFs::write_atomic` with `replace`; on Windows two renames by
handle through `tmp`, on Unix an exchange), and `LocalFs::settle_old` removes the old file
afterwards, or keeps it as a conflict copy when it was not the expected one. Nothing keeps it.
The existing pieces are the quarantine `.hangar-drive/trash/<item ID>/` (30 days,
`trash::QUARANTINE_DAYS`, cleaned by age at start and hourly through handles,
`plat::clean_quarantine`), `trash/recovered` for backups left by a crash, and the disk reserve
of the download path (`folder::disk_reserve`, 5 % within 256 MiB and 10 GiB). The "suspect"
banner (UX 9.4) comes from the server's anomaly pin and names a timeline entry to restore, so it
cannot say that versions were kept on this disk. The design:
1. Count incoming content changes of old files from other devices (same item, new content, not
   fresh) in the same long window and by the same rule (`hold_deletes`); from the threshold on,
   the folder marks every further incoming replace of the window as "keep".
2. A new `FileSystem` method, defaulting to `write_atomic`, replaces with "keep": `settle_old`
   moves the old file by handle into `.hangar-drive/trash/kept/<time>-<item ID>/<name>`
   instead of removing it (the same rename as the quarantine of a delete).
3. Before keeping, the free space after the copy must stay above `disk_reserve`; if not, the
   oldest entries under `trash/kept` go first (never other quarantine entries), and if that is
   not enough the version is not kept. This needs a listing of `trash/kept` with sizes and an
   eviction through the same handle code as `clean_quarantine`, on Windows and Unix.
4. The 30 day cleaning covers `trash/kept` as it is.
5. Finding them again: the folder's `.hangar-drive/trash/kept/`, newest last; a later version of
   the window could list them in the restore dialog.
This touches the platform file code that the reviews L1 (handles on Unix and Windows) hardened,
adds a port method with a space-bounded eviction and needs real-file-system tests per platform,
so it is not a small change; built halfway it would promise a protection it does not give.
Recorded here as the next step instead.

**L5: a spoofable name in the question.** Any current device can rename any device in the
sealed device names (`Account::set_device_name`), so a hostile device can call itself "Laptop".
The question now has a quiet line below the title, "{device} ist seit {date} in deinem Konto."
(`incoming.deviceSince`), with the date the verified device log added the writing device
(`Account::device_added_ms`, the issuing device's clock), the date the device list shows next to
it. The engine sends it as `device_added`; without a named device there is no line. Tests:
`tests/commands.rs` (equal to the device list), the window's dialog and text tests.

**L1: record versions at the top.** `put_device_names` and `put_folder_list` took the held version
plus one unchecked, a panic with overflow checks once a version reached `u64::MAX`; both now
refuse with an error (`next_record_version`). The re-seal at the server's version
(`reseal_at_server_version`) took any number the server named: a malicious server naming
`u64::MAX - 1` made the device seal at `u64::MAX`, freezing the record. It now takes the
server's version only when it is below the version the server refused (this device holds a
forged higher one, the case it was made for) or when it is the version of the record this device
just opened and accepted. Starting low under a new epoch would avoid the problem, but the server
demands exactly its version plus one under any epoch (`server/src/service/records.rs`), so that
needs a server change: reported, not made. Tests: `account::tests::a_record_at_the_top_takes_no_further_version`,
`tests/removal.rs::a_bare_high_version_from_the_server_is_not_taken`.

**Info: the clipboard clearing.** A clearing thread that found its copy was the last one could
drop the next copy's secret from the held slot right after that copy set it; ending the app in
that minute left the new code on the clipboard. A copy and its clearing now each run under the
lock of the held slot, and a clearing only acts while the slot still holds its own text
(`src-tauri/src/clipboard.rs`, test `a_clearing_never_drops_the_next_copy`).

## Amendment 2026-11-27: delta pages in the engine

The engine part of the open point MEDIUM 2 of the amendment "security review of the sync
engine" (`MAX_DELTA_TOTAL`), on the page by page check of the amendment "delta pages".

- **Pull page by page** (`folder/pull.rs`, `FolderSync::pull_delta`): the pull of a round and the
  removal job ask for one page after the cursor, check it (`paging::check_page`: the page size,
  sequences above the cursor and rising, `more` only with an item, the server's sequence not
  below its items, the frontier not above the server's sequence) and hand it to
  `DeltaVerifier::push_page`. What a page lets through (`DeltaPart`) goes on at once: the
  heads' roots into the map of first parents, the check of every commit's reference delta
  against the trees (the counted set of the amendment "security review of the sync engine", now
  part by part: `TreeChecker`) and its timeline record with the drop counts. No list of raw
  commits is kept. A head the verifier holds back for its side commit comes out with the next
  page; its sequence and server time come from the last page's (`carry`), kept for that.
- **Nothing before `finish`:** the view, the remote tree, the timeline and `full_next` change
  only after `DeltaVerifier::finish` accepted the whole delta, as before. A refusal of the chain
  rules, of the tree check (a current device's delta that does not fit its tree), of paging or
  of the bound drops the stored state, so a refused delta is checked again from its start.
- **Stored state** (Check of the round only): after every page the index holds the verifier
  (`DeltaVerifier::encode`), the cursor, the frontier it began after, the last page's sequences
  and server times, the last head, the two flags of the tree check, and the page's timeline
  records under a key of their own (`pull/<folder>` and `pull/<folder>/<n>` in the account
  values; the records first, so a crash between the two writes only repeats a page). After a
  lost connection or a restart the next round goes on from there when the frontier is the same
  and the verifier decodes with the device log of this round; otherwise (another frontier,
  `ChainError::LogChanged`) it begins again. The counted set of the tree check is not stored: the
  first page after a restart reads the parent's tree once. Removing a folder removes its stored
  pull (`Store::delete_folder`).
- **Memory:** per head the verifier's chain entry (60 bytes), its timeline record and its root,
  about 200 bytes in all; of the commits only one page (at most 1,024 items of the protocol) and
  the open call. The timeline records are what the folder keeps afterwards anyway (LOW 5 of the
  review stays open: the timeline lives in the folder metadata).
- **Bound:** `MAX_PULL_COMMITS` (four million commits, `FolderSettings::max_pull_commits`)
  replaces `MAX_DELTA_TOTAL` for the pull and the removal job. Reason (conclusion): the server
  takes at most 30 commits per minute and account (amendment "security review of the sync
  server", M2), so a device that commits without a pause needs about 92 days to reach it, which
  the person and the operator see long before; the memory at the bound is below a gigabyte.
  Progress against endless pages stays: every page that announces more must hold an item and
  move the cursor, and only commits the devices really signed pass the check, so a server can
  only page forward over commits that exist.
- **Before the barrier:** the device that is refused by the removed signer rule reads the delta a
  second time page by page with `begin_check_before_barrier` and collects the removed heads; the
  removal job does the same for its permit, and its normal checks (another device wrote the
  barrier, the delta is already safe) use the same pull. These passes store no state; a removal
  job that stops is resumed by its own record and reads its delta again.
- **Incoming deletes:** the records are added to the timeline in one step after `finish`, as
  before, so the writers the incoming guard names (timeline records since the last apply) are
  the same. Within one page a part's side commits come before its heads, as for a whole delta
  before; over pages the records keep the server's order.
- **Re-anchor, open point:** `FolderView::reanchor_base` still takes the server's commits from
  cursor 0 as one list (bound `MAX_DELTA_TOTAL`, 200,000), because it walks back from the
  server's last head by first parents to the verified chain and checks that segment forward;
  it needs the whole delta and cannot be fed page by page without a change of the crypto crate.
  Draft of that change (not made here): a first page by page pass keeps per head only its ID
  and first parent (40 bytes, the map the walk back uses today) and the last head; the walk back
  gives the base and the segment's first sequence; a second page by page pass from the base
  checks the segment with the normal rules (a `DeltaVerifier` that starts from the base entry
  and the marks up to it, which `begin` does not offer yet) and collects the side commits.
  The engine part would then use the same stored state as the pull. Until then a re-anchor
  across more than 200,000 commits is refused as before, and only after the person confirmed
  "the server shows an older state".
- **Tests** (`tests/delta_pages.rs`, pages of four calls and a bound of 60 for the real sizes):
  `a_device_without_a_frontier_takes_a_long_delta_in_pages` (120 commits: beyond the bound
  refused with nothing taken in and nothing stored, within it every page, the folder equals the
  server's and the timeline A's), `a_pull_cut_off_midway_goes_on_from_its_stored_state` (cut after
  ten pages: nothing taken in, the stored state below 12 kB, the next round reads at most the
  remaining pages plus one, every commit once in the timeline),
  `a_changed_device_log_begins_the_pull_again` (a device added between the cut and the next
  round: the pull reads every page again and ends at the server's head),
  `a_rewound_server_after_a_cut_off_pull_stops_the_folder_and_keeps_nothing` (older state after a
  cut: the folder stops as `OlderState`, its frontier unchanged, the stored state gone),
  `a_device_joins_a_folder_with_more_commits_than_the_former_bound` (200,001 commits, ignored, run
  with `--ignored`). Every other test of the crate (delta binding, removal with removed signers
  and barriers, older states, the simulation, incoming deletes) passes unchanged on the paged
  pull. The memory server counts and cuts delta pages (`ServerState::delta_pages`,
  `delta_pages_left`).
- **Interface:** `FolderSync::fetch_delta` is gone; `take_outcome` takes the pulled delta and is
  crate internal; `write_barrier` takes the covered timeline records; new
  `FolderSettings::max_pull_commits`, `folder::MAX_PULL_COMMITS`, `paging::check_page`. Nothing
  of it is used by the app shell.

## Amendment 2026-11-27: follow-up check of the sync server fixes

An independent check of the amendment "security review of the sync server" found four points;
all are fixed with tests.

- **M2, address limits shared by every session behind one address (medium):** the token
  lookup limits (`CallIp`, `CallNet`) counted every call with a bearer token, so a compromised
  device in the same household (same public address) used them up, with made-up tokens or its
  own session, and the honest device got `rate_limited` for everything, also for removing it.
  A session token is now 16 random bytes and a 16 byte HMAC-SHA-256 tag over them under the
  server secret (`sessions::new_token`, label `hangar-drive/v1/session-token`). The
  authorization layer checks the tag in constant time (`sessions::issued_here`): a token with
  a valid tag counts against `CallToken` (per token, before the lookup) and, once
  `authenticate` admitted it, against `CallDevice` (per account and device); any other token
  counts against the address limits as before. The tag only picks the limit: whether the
  session exists, has not expired and belongs to a current device is still decided by
  `authenticate` alone, so a revoked token stays refused (test
  `a_token_the_server_issued_is_not_admitted_by_its_tag_alone`). It is no oracle: a valid tag
  needs the server secret, and it tells nothing a holder of the token does not know. Chosen over
  a cache of valid sessions, which would be empty after a restart, exactly when a flood would
  keep honest devices from being looked up once. Tokens issued before the change (at most one
  hour old) and after a lost `server.secret` carry no valid tag and only count as unknown.
  128 random bits stay out of reach of guessing. The upload address limit (`UploadIp`) is gone
  for the same reason; uploads count per account (`UploadAccount`) as before. Tests:
  `made_up_tokens_from_the_same_address_do_not_lock_out_a_session`,
  `a_flooding_device_does_not_keep_another_device_from_removing_it` (both from 127.0.0.1 with
  every limit divided by 30), `issued_tokens_and_sessions_never_touch_the_address_limits`.
- **L2, commit limits per account:** one device used up `CommitAccount` or set off the brake of
  `CommitRefusedAccount` for the whole account. Both count per device now (`CommitDevice` 30
  per minute, `CommitRefusedDevice` 20 per 10 minutes), with higher caps per account
  (`CommitAccount` 120 per minute, `CommitRefusedAccount` 60 per 10 minutes), so one device
  alone never reaches the account's caps, while the account as a whole still cannot keep the
  write lock busy. Tests: `one_device_uses_up_only_its_own_commits`,
  `refused_commits_brake_the_device_and_then_the_account`.
- **L3, the least pace cut off slow honest uplinks:** the 64 KiB/s pace of heavy bodies now
  applies only while another call waits for a heavy slot (`App::heavy_waiting`); without
  contention only the idle timeout (30 s) and the total timeout (120 s) apply, and the read
  looks again every 500 ms whether someone started to wait. A trickling body thus still frees
  its slot as soon as it holds someone up. Tests:
  `a_slow_body_passes_while_nobody_waits_and_is_cut_off_once_someone_does`,
  `a_heavy_body_below_the_pace_is_cut_off_after_the_grace`.
- **L4, connection cap per IPv4 /16:** one client of a provider or carrier NAT held the cap of
  its /16, and every other customer of it was locked out in the TLS mode. Connections now count
  per IPv4 /24 (IPv6 /48, `client_ip::connection_net_key`), and the network cap applies only
  while fewer than half of the 4096 slots are free; the counts are kept all the time, so the cap
  holds at once when the slots run short. Test
  `a_providers_network_is_capped_only_per_24_and_only_when_slots_run_short`.
- **Dependency:** none added (`hmac` was already used for the challenges).

## Amendment 2026-11-27: recovery in one piece, adds per day, delta check on a growing log

An independent follow-up check of the amendments "security review of the crypto and protocol
crates" and "delta pages" found three points; all are fixed with tests.

**H1 (high): a race in the recovery.** The recovery device added the person's new device F in
one call, and F removed the lost devices and rotated in a second call after signing in. A hostile
device that stayed online removed F with its rotation in between, as often as it liked; in the
reserve each round cost three places, so after about 44 rounds the log was full and the hostile
device stayed for good. And at the second-to-last place a recovery device could still add F,
which then could remove nobody.
- **One batch** (conclusion): a third batch shape, `BatchShape::Recovery`, in the recovery
  session's one append call: `[add device F (signed by the recovery device), remove device*
  (signed by F), rotate (signed by F)]`, the only batch with two signers, admitted only when the
  sender is a current recovery device. Rotation wraps go to every device current after the
  batch; `device_wrap` carries F's wrap of the epoch before it (so F opens the records it
  re-seals and can fetch that epoch later); the server stores both. `LogAppendRequest::validate`
  no longer refuses both kinds of wraps in one request; `append_wraps_fit` checks which kind
  fits which shape. `MAX_APPEND_ENTRIES` is 66 (the add, up to 64 removals, the rotation).
- **A log rule as well** (conclusion): after a recovery device's add, only F may write, and only
  removals and its rotation, until that rotation (`LogError::RecoveryOpen`), so every verifier
  sees that nothing came in between, not only the server. A recovery device adds only where the
  log still has room after the add: two places (a removal and the rotation), one when a rotation
  is already due; otherwise `Reserved`.
- **The two-step way is gone:** the add of a recovery device alone is no batch the server
  admits (`RecoveryOpen`), and the recovery session's scope check asks for at least two entries
  and the rotation's wraps. Keeping it would keep the race; the stuck-log exception (finding M5,
  section 4) needs nothing else, since F makes the due rotation in the same batch. Which devices
  the recovery removes is the app's choice; `epoch::recover` takes the list.
- **Reserve:** after every complete batch an account has at most `MAX_DEVICES` devices, and the
  person's part is one recovery batch of `1 + c' + 1` places; the bound of the amendment above
  is corrected there (at most 128 of the 132 places).
- Tests: `nobody_writes_between_a_recovery_and_its_rotation` (the attacker's removal of F, its
  other entries and a second add are refused while the recovery is open; the batch in parts or
  without its rotation is refused), `the_recovery_batch_cannot_be_used_by_a_regular_device` (a
  regular device's add with removals and rotation by the added device, a removal signed by
  another device, another sender), `a_recovery_fits_at_the_end_of_the_log` (no add at the
  second-to-last place, the batch at the last three places, with a due rotation at the last two,
  and after the worst use of the reserve), the reworked
  `a_recovery_device_may_add_one_device_while_a_rotation_is_due` and
  `a_full_account_still_lets_the_recovery_device_in` (`devicelog.rs`);
  `server/tests/recovery_cap.rs`: the full account recovered in one call over the socket, the
  attacker's session ends in the same call, the recovery session cannot add on its own, a
  regular session cannot send the recovery shape; `flows.rs`, the recovery session test.

**M1 (medium): add and remove cycles filled the log before the reserve.** Removals are free and
adds were limited to 30 an hour: a device that adds a throwaway device, removes it and rotates
appends three entries per add, about 90 an hour, and the reserve was reached in about four days.
- **Adds per day** (conclusion): every added device of a regular device also counts against
  `ADDS_PER_DAY` = 20 per account and day (`server/src/service/devicelog.rs`). Each cycle needs
  an add, so the log grows by at most 60 entries a day that way: about 134 days from an empty log
  to the reserve, and the reserve still keeps every device removable. Twenty new devices a day is
  far above any household's pairing; removals, the due rotation and the recovery are never
  counted.
- Not chosen: counting removals of devices the remover added "recently". The log has no time
  of its own, and every recency the log can express (same epoch, a few entries) the attacker
  controls, since its own removals advance it; a format rule cannot bound a rate. Counting
  removals at all would let an attacker use up the count that the person needs to remove it.
- The count lives in memory in the device log service until the rate limiter has a day scope of
  its own (a scope `LogAddDayAccount`, 20 per 86,400 s, is the clean place).
- Tests: `adds_are_bounded_per_day` and the reworked
  `one_plain_rotation_an_hour_and_removals_after_every_limit` (unit tests), the reworked
  `device_log_appends_are_throttled_and_removals_never` (`server_review.rs`: 20 adds, then
  refused, also an hour later; the removal of the thief passes; a day later adds pass again).

**M5 (medium): the delta check began again on every log change.** A hostile device changes the
log about once a minute, so a slow device with a long history never reached `finish`.
- **Pinned to the log it began with** (conclusion): `DeltaVerifier` applies every rule to the log
  as it was at `begin_check`; pages, `finish` and `decode` take a newer log that extends it
  (`ChainError::LogChanged` only for a log that does not hold the pinned head). The check stops
  instead (`DeltaVerifier::cut`) at the first call with a commit that names a log head beyond the
  pinned one, or whose signer the newer log has removed since; that call and everything after
  it is the next delta, checked from the accepted view against the newer log. `finish` refuses
  with `LogChanged` only when the newer log removed a device whose heads were already checked.
- **Why it is never weaker:** every accepted commit names a head of the pinned log, where the
  newer log vouches for the same signers and keys; no accepted head comes from a device the newer
  log removed after the pinned head, and so no head that would cover a removed signer under the
  pinned log is one the newer log would not count. The removed signer rule therefore reads the
  same under both logs, and the accepted part is exactly what `check_delta` against the newer log
  accepts for it, with the same view. A delta whose commits need the newer log is left to the
  next pull, never let through on the older one; with an unchanged log nothing changes.
- **Progress:** the commits written after the pin are at the end of the history, so the cut
  falls there and the long part before it is accepted; a restart is needed only when a device
  with heads already checked is removed during the check, which the removal itself bounds (and
  adds per day bound for throwaway devices).
- Tests: `a_growing_log_does_not_restart_the_check` (the newer log between pages: the check stops
  at the first commit naming it; the rest as the next delta gives the result of the whole delta
  against the newer log), `a_removal_in_the_newer_log_is_never_missed` (b removed during the
  check and the barrier left out: known from the first page, b's heads are left to the next
  delta, which the rule refuses; known only at the end or after a resume from storage,
  `LogChanged`), `a_stored_delta_check_resumes_with_its_own_log_or_a_longer_one`. Every delta of
  every test still runs against the whole delta check at random page boundaries.
- API changes for the engine: `DeltaVerifier::cut()` is new; `push_page`, `finish` and `decode`
  take a newer log; the stored state's format byte is 2 (states of format 1 are refused as
  `InvalidView`: begin again). `AccountState::last_removal_index_at` is new.

The formats on the wire and the fixed vectors do not change (`test_vectors.py`: all 61 match);
the shared rules change (recovery batch, the open recovery, the add's room at the end of the
log).

## Amendment 2026-11-27: the engine on the recovery in one piece and the growing log

The engine part of the amendment "recovery in one piece, adds per day, delta check on a growing
log" (H1 and M5).

**Recovery in one append** (`crates/hangar-drive-sync/src/recovery.rs`, `engine.rs`).
- `recovery::prepare` (steps 0 to 3): the sheet is checked against the code, the recovery
  session reads the verified log, checks the genesis anchor and the code's recovery device
  (current, a recovery device, the code's keys), and lists the current regular devices with
  the time their add entry was issued. It writes nothing.
- `recovery::recover_with_code` (step 4): reads the log again, unwraps the current epoch's
  secret, and sends one `LogAppendRequest` built by `epoch::recover`: the add of the new device
  (signed by the recovery device), the removal of the chosen devices that are still current
  regular devices and of every current recovery device, the used one included, and the
  rotation (signed by the new device), with the rotation's wraps and the new device's wrap of
  the epoch before (`device_wrap`). The log head after the batch is computed here and must be
  the server's answer (security review I1). The former `add_device_with_code` (the add alone) is
  gone, as the server no longer admits it.
- The engine keeps its three calls in their order. `recover_account` signs in as the recovery
  device and runs `prepare`; the session, the sheet, the code and the new device's keys wait in
  memory (`Recovering::before_join`). `recovery_devices` lists the devices from the verified log.
  `finish_recovery_cleanup` makes the one append with the chosen devices, signs in as the new
  device, joins at the head after the batch, and runs the removal job, whose append step finds
  the removals in the log already (`removal::resume`), so it re-seals and writes the barriers with
  the new device's own removal (`BarrierPermit::of_own_removal`); then the device name and the
  new code as before.
- **Records sealed before the batch:** the batch removes the devices that sealed the account's
  records, and a record opens only when its sender is current, so the new device could not open
  them against the whole log. At its join, and only for a device a recovery device added, a
  record that does not open is opened once more against the log right before the batch
  (`Account::recovery_base_of`), the state every current device held then; the guard checks it
  as always. Nothing a removed device seals after the batch is stored (the server takes records
  of the newest epoch only), and the new device seals everything again under the new epoch right
  after the join. Conclusion: the new device trusts the records the account held right before the
  recovery, as a device joining before the removal did in the two-step way.
- **Before the choice nothing is in the account:** an end of the app or a cancel between
  `recover_account` and `finish_recovery_cleanup` leaves the log as it was and the code unused
  (a code is "used" exactly when its recovery device is removed, which only the batch does). A
  failed append leaves the same; the person starts again.
- **Keeping every old device stays possible:** `epoch::recover` needs a removal unless a rotation
  is due, and the batch always removes the used recovery device (as the cleanup did before), so
  the list of chosen devices may be empty. No behavior change for the person there.
- **What changes for the person:** before the choice the recovery session cannot read the sealed
  device names (its scope is the log, its own wrapped keys and one append), so the devices come
  without names, with their ID and the date they were added. And a "code used" or "unknown code"
  now ends `finish_recovery_cleanup` as well, when another device removed the recovery device
  between the two calls.
- The memory server keeps a recovery's `device_wrap` under the epoch before the batch and
  announces the batch's epoch in the feed, as the server does.

**Delta check on a growing log** (`folder/pull.rs`).
- A stored check resumes with a longer log (`DeltaVerifier::decode` takes it). When it stops at the
  first call that needs the newer log (`DeltaVerifier::cut`), the pull finishes the part before
  it and, in the same round, checks the rest as the next delta from the accepted view against
  this round's log, with the cursor back at the accepted frontier. A check begun in this round
  is pinned to this round's log and is not cut.
- A page that names a log head beyond this round's log (`AheadOfLog`) or an unknown generation
  keeps the stored state: the round reads the log and goes on from the state stored before that
  page. `LogChanged` (a log without the pinned head, or a removal of a device whose heads were
  checked) and a stored state of format 1 (`InvalidView`) begin again.
- The stored state is written after a page only when an eighth more pages were read since the
  last write (at least one page), so writing stays linear in the delta, since each write holds
  every chain entry checked so far; the timeline records of every page are stored at once, and
  records after the last state are written again on the resume. Removing the stored pull also
  removes such records.
- Tests (`tests/delta_pages.rs`): `a_growing_log_goes_on_with_the_pull` (a device added between
  the cut and the next round, A's later commits naming the newer log head: the next round reads
  at most the remaining pages, the page of the cut again and one more, and ends at the server's
  head with the whole timeline) replaces `a_changed_device_log_begins_the_pull_again`;
  `a_stored_pull_without_its_pinned_log_head_begins_again` (the stored pinned head changed: every
  page again).

**Changes the app needs** (not made here; `src-tauri` and `src` build unchanged):
- Recovery dialog, device list (`recoveryDevices`): `Device.name` is empty before the join; show
  "Gerät, hinzugefügt am {date}" from `added` instead of a name, in every language.
- The step text: the new device is not in the account until "Fertig"; closing the dialog before
  ends the recovery without changes, and the code stays valid.
- `finishRecoveryCleanup` can now fail with the reasons `recoverAccount` had ("code used", "code
  unknown", "not reachable"); it reports them as `SyncError::Invalid` or `Net`. The app maps them
  to the recovery texts and lets the person start again.
- Keeping all old devices is allowed (an empty list); the used code always stops working.

## Amendment 2026-11-27: a recovery survives every failure after its append

A security review of the recovery in one piece found that every failure after the append made
the account unusable for good, and two smaller gaps. Fixed in `crates/hangar-drive-sync`; tests
in `tests/recovery_resume.rs`.

**HIGH 1: a failure after the append threw the only key away.** Once the batch is sent, the code
is spent and the chosen devices are gone, yet every later failure ran into "nothing happened,
start again": a head the server answered wrongly, an answer lost after the commit, the end of the
app before the join, a failed sign-in of the new device, or a failed join. The join deleted the
new identity, the engine dropped it, and a person who had removed every old device lost the
account. Without any hostile server, two cases led there as well: a record under an epoch older
than the current one (the new device only gets the wraps of the current epoch and the one after
the batch), and a record a hostile but current device left signed but unreadable (the server only
checks header and signature); the join's refresh stopped at either.
- **Pending recovery.** Right before the append goes out, the engine stores the new device's
  identity in the keychain (`recovery-identity`) and a marker in the local index
  (`recovery-pending`: account, device, name, server address, pin, server ID, genesis anchor, the
  head after the batch computed by this device, the removed devices). The marker holds nothing
  secret. It goes once the new device joined and wrote the barriers, or once the recovery
  device's own verified log shows that the batch is not in.
- **Resolution by the new device's own log.** Whatever the server answers to the append, the new
  device signs in and joins at the head this device computed (with the genesis anchor). A join
  that works proves the batch is in; a head the server made up is no reason to stop any more,
  since the join checks the computed head against its own verified log (I1 holds: the anchor is
  never the server's value). When the join fails while the recovery session is still open, the
  recovery device reads its log: while it still lists the recovery device (which the batch
  removes) and not the new device, the batch is not in, and the marker and the key go, the choice
  stays, and the same code works again (a server that hides a batch it took from the recovery
  device can make this device drop the key; such a server can withhold the whole account
  anyway, and the next attempt works on the log it shows). Otherwise everything stays: the engine tries again in its
  loop (every `POLL_INTERVAL_MS`), at a repeated `finishRecoveryCleanup`, after a restart, and
  when the person types the code again (`recoverAccount` first lets the pending device join; only
  a log that still lists the recovery device drops the earlier attempt). A marker of another
  account makes `recoverAccount` refuse; "reset this device" removes marker and key as every
  other secret.
- **A join cut short is completed.** The join stores the account before it writes the records it
  could not read anew; a restart in between finds the stored account with the marker and runs
  `Account::complete_recovery_join` (every record read again from cursor 0, the same leniency,
  then the writes), then the barriers.
- **Lenient join, only after the own recovery** (`Account::join_recovered`). A record that opens
  neither against the log nor against the log before the batch, or whose epoch secret the server
  does not hold for the new device (`not_found`), counts as missing; failures of the connection,
  the keychain or the local index still stop the join, so it is tried again. The leniency holds
  only for a device whose add a recovery device signed (`recovery_base_of`) and only during that
  join; `Account::join` for pairing is unchanged, and the replay guard checks every record the
  join does take. When the new device is the only regular device left, it writes the missing
  records anew under the new epoch at the server's version plus one: a folder list it could not
  open becomes an empty one, the device names list only itself, and a folder whose key ring it
  could not open leaves the folder list (no device holds that key any more; the folder's files
  are out of reach either way; replaced by LOW 2 of the "follow-up review of the recovery after
  its append" below: the folder stays and the `foldersUnreadable` warning names it). With other regular devices left it writes nothing; they re-seal
  under the new epoch (N1). A later device names or folder list write after a skipped record
  takes the server's version plus one as well.
- **What the person loses in the worst case:** with a hostile device that overwrote the folder
  list, the list of folders (their rings stay on the server, unnamed); never the account.
- Tests: `a_lost_answer_after_the_append_still_joins`,
  `a_recovery_cut_off_before_the_join_finishes_after_a_restart`,
  `typing_the_code_again_finishes_a_pending_recovery`,
  `a_record_under_an_older_epoch_does_not_stop_the_join`,
  `an_unreadable_record_of_another_device_does_not_stop_the_join`,
  `an_unreadable_folder_list_becomes_an_empty_one`,
  `a_join_cut_off_midway_is_tried_again` (an identity the cut off join left under the device
  identity's entry, with no stored account, is removed exactly when it is the pending one:
  `Account::drop_unfinished_join`),
  `an_append_that_did_not_go_through_starts_over_with_the_same_code`. The former test
  `a_recovery_refuses_a_head_the_server_made_up` becomes
  `a_recovery_joins_at_its_own_head_when_the_server_makes_one_up`. The memory server can lose an
  append's answer, drop an append, and go offline right after one.

**MEDIUM 1: a device added while the person chose survived.** The append read the log again and
removed only the chosen devices, so a device added between the list and the append stayed in the
account unseen. The list now keeps the head of the log it was read from (`RecoveryChoice::shown`);
`recovery::build_recovery` refuses with `RecoveryError::ListChanged` before anything is written
when the log moved on, the engine reads the list again and answers
`SyncError::RecoveryListChanged` (`ErrorKind::RecoveryListChanged`, `"recoveryListChanged"`), and
`recoveryDevices` returns the new list. Test:
`a_device_added_while_the_person_chooses_is_offered_too`.

**Typed refusals of the append.** "Code used" and "code unknown" at `finishRecoveryCleanup`
were `SyncError::Invalid` with a fixed text, which the app had to compare. They are
`SyncError::RecoveryCodeUsed` (`ErrorKind::RecoveryCodeUsed`, `"recoveryCodeUsed"`) and
`SyncError::RecoveryCodeUnknown` (`ErrorKind::RecoveryCodeUnknown`, `"recoveryCodeUnknown"`, also
for a sheet the code was not made for) now, both before anything is written. Test:
`a_code_used_in_between_is_its_own_error`.

**LOW 1: an account left without a recovery device went unnoticed.** The app could end after the
join and before the new code was added. The snapshot now carries the warning
`{"kind": "noRecoveryCode", "id": "noRecoveryCode"}` while the account is set up and its log has
no current recovery device; it cannot be hidden and goes once a new code is confirmed
(`renewRecoveryCode`, which also ends a recovery that joined but stopped before its code). While
a recovery is pending and this device has no account yet, the snapshot carries
`{"kind": "recoveryPending", "id": "recoveryPending"}`.

**Changes the app needs** (not made here):
- Decode and show the warnings `noRecoveryCode` (banner with "Neuen Wiederherstellungscode
  erstellen", calling `renewRecoveryCode`) and `recoveryPending` (the recovery is being completed;
  typing the code again also works), in every language.
- Map `ErrorKind::RecoveryCodeUsed` and `ErrorKind::RecoveryCodeUnknown` from
  `finishRecoveryCleanup` instead of comparing error texts.
- Map `ErrorKind::RecoveryListChanged` from `finishRecoveryCleanup`: tell the person that the
  account's devices changed, reload `recoveryDevices` and let them choose again.
- After a failed `finishRecoveryCleanup` keep the dialog: the call can be repeated (before the
  append the choice stays; after it the pending recovery is completed).

## Amendment 2026-11-27: follow-up review of the recovery after its append

A second security review of the previous amendment found one medium and several low points.
Fixed in `crates/hangar-drive-sync`; regression tests in `tests/recovery_resume.rs` (among them
the review's two probes with the expectation turned around) and one test against the real
server.

**M1: a retry after a refused append could keep a device unseen.** When the recovery's reads
missed a device added right before its append, the batch built on the shorter log was refused
(the real server refuses an append whose first entry does not chain to the log's head:
`a_recovery_built_on_a_stale_log_is_refused_by_the_real_server` in `tests/e2e_server.rs`).
`settle_unsent` then took the new log as the shown one and returned the send error, so a retry
with the same choice went through and left the added device in the account. Now `settle_unsent`
compares the recovery device's log with the one the person chose from: when it ends elsewhere,
the choice takes the new list and `finish_recovery_cleanup` answers
`SyncError::RecoveryListChanged`; only on the same log is the send error returned. Test:
`a_device_added_between_read_and_append_is_offered_before_the_retry`.

**LOW 2: too much counted as unreadable, and a folder left the list silently.**
- `unreadable` takes only failures to open: `not_found` for the epoch wrap, a wrap that does not
  open, a missing secret, the record header, and the opening errors of a record (malformed,
  format, sender, signature, decryption, padding). The replay guard, a version the server named
  wrongly, a record ahead of the log, an unknown epoch, the checks on what an opened record holds,
  the connection, the keychain and the local index stop the join as before (unit test
  `only_records_that_do_not_open_are_unreadable`).
- A folder whose key ring the join could not open stays in the folder list. Its ring is kept as
  unreadable in the stored account (`Account::unreadable_records`) and read again, leniently and
  against the log before the batch as well, at every refresh that fetches it, until it opens (the
  server shows it intact, or a remaining device re-seals it). Then the barriers of the recovery's
  removals are written for that folder (`Account::take_recovered_rings`,
  `Account::removed_by_own_recovery`), which it could not get while its ring was unreadable;
  without them it would stop at the removed devices' heads. That they are due is stored with the
  account (`rings_recovered`) and cleared only once they are written, so an end of the app in
  between writes them at the next start (test
  `barriers_for_a_ring_that_came_back_survive_a_restart`). The same holds for the folder list
  and the device names while another regular device is left to re-seal them. This is the only
  leniency after the join, and only for these keys.
- The window is told with one warning, `foldersUnreadable`, which names the folders whose key
  could not be read and says whether the folder list itself could not be read (the empty list the
  only device left had to start with). One warning is enough for the person: both cases mean
  "some folders are not reachable right now", and the folder names are what they can act on. It
  cannot be dismissed while it names a folder; with only the folder list it can, since nothing
  comes back by waiting. Test: `a_ring_the_server_damages_during_the_join_comes_back` (the
  review's probe `a_ring_the_server_damages_during_the_join_drops_the_folder_for_good` turned
  around).
- This replaces the rule of the previous amendment that dropped such a folder from the list.

**LOW 3: the marker was not protected.** The keychain entry of the pending recovery now holds a
format byte, the SHA-256 of the marker and the identity; a marker that does not match it, or one
without its key, is refused and nothing is acted on (the key and the warning `recoveryPending`
stay). A key without a marker (the app ended between the two writes, before the append) is
removed at the next start. Test: `a_changed_marker_is_refused`.

**LOW 4: the leniency could outlive the join.** The recovery counts as pending until its marker
is gone; a failure to remove it is returned. The stored account notes whether its join after the
recovery is still open (`recovery_join_open`), and `complete_recovery_join` does nothing once it
finished, so a marker left behind brings no leniency back. Test:
`a_marker_left_after_the_join_brings_no_leniency_back`.

**LOW 5: the device names of the new device alone.** While the new device could not read the
names and another regular device is left, it does not write a list of itself alone (that would
drop every other name); the remaining device re-seals the names under the new epoch, and the
loop adds the new device's name once the names are readable. Test:
`unreadable_names_wait_for_the_device_that_is_left`.

**LOW 7: a reset could destroy the only key.** `reset_device` refuses with
`SyncError::RecoveryPending` (`ErrorKind::RecoveryPending`, `"recoveryPending"`) while a recovery
is pending and this device has no account yet. `reset_device_discarding_recovery` resets anyway;
the app calls it only after the person confirmed that the account may then be lost. Test:
`a_reset_during_a_pending_recovery_needs_the_forced_reset`.

**LOW 6 (a server that forks), not changed:** `settle_unsent` drops the earlier attempt's key
when the recovery device's log still lists the recovery device. Keeping it as "superseded" until
a new join succeeds was considered and not done: the key helps only if the server later shows a
log with the first batch after all, and then the new attempt's device lives in the other fork,
so neither key gives one consistent account; keeping keys of abandoned forks with no way to use
them leaves secrets behind (security review L1). A server that forks controls what every device
sees and can withhold the account in any case. With M1 above, a log that moved on is shown to
the person instead of being acted on.

**Precision on the leniency:** `Account::join` (pairing) runs the strict refresh. The leniency
needs the log before a recovery batch (`recovery_base_of`), which exists only for a device whose
add a recovery device signed, and the writes in place of unreadable records need
`Account::join_recovered`; the engine joins a paired device through `Account::join` only, so
none of this applies to it.

**Changes the app needs** (not made here):
- Decode `{"kind": "foldersUnreadable", "id": "foldersUnreadable", "folders": [names],
  "folderList": bool}`: a banner naming the folders (they could not be opened after the
  recovery and come back by themselves once the server or another device provides them), and
  with `folderList` that the list of folders had to start empty. Dismissible only without
  folders.
- Map `ErrorKind::RecoveryPending` from `resetDevice`: explain that a recovery is not finished
  and that resetting may lose the account for good; offer "Reset anyway", which calls
  `resetDeviceDiscardingRecovery` after a native confirmation.

## Amendment 2026-11-28: the engine stays responsive during long work

**Finding (release 0.1.0, Windows, own server over HTTPS).** After the setup with two folders of
about 1,600 files the window stayed empty. The engine thread was inside one sync pass for
minutes (`FolderSync::round` -> `upload` -> `ServerApi::put_object`), while two
`EngineHandle::call(|core| core.snapshot())` waited for it. Cause: `Engine::spawn` ran
`EngineCore::tick`, and each tick ran a whole round per folder (scan with every hash, every
upload, the commit, every download) before it took the next command or sent a snapshot. The loop
also took only one command per pass and paused for the full tick interval even with work left.

**Decision: a work budget per pass.** `engine::WORK_BUDGET_MS` (1 s of `Clock` time) is shared by
the folders that run a round, each with at least 250 ms (`FolderSettings::work_budget_ms`, set by
the engine per pass; direct callers of `FolderSync::round` and the round inside `revert` run
without one). A round stops at a clean point once the budget is spent and reports
`RoundReport::more`; every phase still does at least one unit, and a phase that starts after the
budget is spent still gets a quarter of it, so a round whose scan and plan took the budget moves
the transfer on.
- **Hashing:** the scan hashes in batches of at most 32 files or 64 MiB and checks the budget
  between batches. Files left over wait for the next scan: a file the local tree knows keeps its
  known version (`recheck`); a new file stays out of the tree (`deferred`, path and size); the
  next scan lists both again, also a partial one. A file the synced tree knows by item is always
  hashed, since leaving it out would read as a local delete. A remote file at the path of a
  waiting new file does not keep it from waiting (see "Follow-up review" below). A large first
  scan therefore publishes in several commits, each a valid tree.
- **Uploads:** checked before each object but the first. A cut ends the publish with
  `PublishFailure::Yielded` before the commit: nothing half is committed, and the round saves
  and returns. A side commit is signed (and takes a counter value) before the head's upload, so
  a cut there skips one counter value, as a lost compare-and-swap already does; harmless, since
  counters only need to grow. The next round plans and encodes again (directory
  nodes and manifests have keyed IDs from their plaintext, so they get the same IDs) and asks
  the server what it lacks, so nothing is uploaded twice. Objects uploaded without a commit are
  kept by the server for 24 hours (`retention.rs`, "young uploads"), which covers a cut, an
  offline phase or an end of the app in between. Stages of a publish too large for one commit
  are whole commits each, as before.
- **Downloads:** checked before each file but the first, next to the existing bound of 1 GiB per
  round; a file is written atomically and is not split. *Superseded the same day:* a file of
  several chunks now arrives in parts across rounds (amendment "transfers that never hold the
  engine thread").
- **The loop:** when the last pass reports more work it does not pause, runs every waiting
  command (not one per pass) and starts the next pass. The thread sends the stored state as a
  first `BackendEvent::Snapshot` before the first pass (`EngineCore::first_snapshot`).

**Snapshot.** `sync.bytesLeft` was always 0 and now carries the bytes left: during an upload the
exact bytes of the objects the server still lacks (`FolderSync::upload_left`), otherwise the size
of the local files whose content the synced tree lacks, plus the size of the remote files whose
content is not on this disk, plus the new files that wait for their hash; renames and new times
count nothing. The upload count of a folder and `pendingFiles` include the new files that wait
for their hash, so a large first scan never reads as up to date. The upload count falls only with
a commit (the synced tree follows then), so during one upload `bytesLeft` is what moves from
snapshot to snapshot. `lastSync` is set only by a pass that was not cut and ends in sync. New
field `folders[].fileCount` (`Option<u64>`, JSON `"fileCount": number | null`): the files of the
folder on this disk, directories and the folder's marker not counted, plus the new files that
wait for their hash, so the number does not jump during a large first scan; `null` before the
first scan, like `bytes`, which now counts the waiting files' bytes as well.

**Network calls.** Every request of `HttpServer` has a connect timeout of 15 s and a request
timeout of 60 s (head and every read of the body; reqwest 0.13 blocking), with at most four
attempts and a bounded backoff; the event stream uses its own read timeout of 75 s. No single
call blocks without bound. *Superseded the same day:* connect timeout 10 s, no retry after a
timeout, pool idle limit 5 s (amendment "transfers that never hold the engine thread").

**Not split yet.** The pull of a folder's delta and of the head's tree (the tree check walks the
tree's objects; the plaintext cache makes a repeated walk cheap, but a cut needs the paged pull
state to keep it, which today only a lost connection does), re-anchoring after an older state,
and a person's restores (`publish_tree`) still run to their end within one pass. A single file of
several GiB is hashed, sealed or written whole. These are follow-up work. *Partly superseded the
same day:* hashing and downloading a large file are split (amendment "transfers that never hold
the engine thread"); pull, re-anchoring and restores are still whole.

**Follow-up review of the budget (security review, same day).**
- **H1 (high): a waiting new file and a server item at its path ended in "cannot sync" for good.**
  The scan decided against the remote tree before the pull (a new folder starts with an empty
  remote tree); the download then met the file on disk (`Exists`, nothing lost) and the item
  stayed in `cannot_sync`: on a join of a large non-empty folder files stayed unsynced for good,
  later changes did not arrive, and the folder still said in sync. Now `apply_plan` leaves every
  item of the plan at the path of a waiting new file (comparison key per name) alone in that
  round, with its subtree, and reports `more`; once the file is hashed the merge sees both, as
  without a budget. This holds after every pull of the round, also the one after a lost
  compare-and-swap, and keeps the budget during a join instead of hashing every overlapping file
  at once. Tests: `rounds::a_join_with_the_budget_leaves_no_file_unsynced`,
  `rounds::edits_after_a_join_with_the_budget_reach_both_devices`,
  `rounds::a_new_file_waiting_for_its_hash_meets_a_remote_file_of_its_name` (both versions kept,
  one as the conflict copy), control `rounds::a_join_without_the_budget_leaves_no_file_unsynced`.
- **L1: a cut round could report in sync.** `RoundReport::in_sync` is false while files wait for
  their hash or the round was cut; the engine sets `lastSync` only for a pass without a cut. Test:
  `rounds::a_round_with_files_waiting_for_their_hash_is_not_in_sync`.
- **L2: a server that keeps nothing drove the loop without a pause.** A server that answers
  `put_object` but keeps listing the objects as missing made every pass cut and ask for the next
  one at once. The upload remembers what it sent before a cut (`cut_sent`); when the next upload
  finds one of those missing again, its cut does not set `more`, so the loop keeps its pause.
  Test: `a_server_that_keeps_nothing_does_not_drive_the_loop_without_a_pause`
  (`ServerState::forget_puts`).

**Snapshots after commands and cheap snapshots.**
- After the waiting commands the loop sends a changed snapshot right away
  (`EngineCore::changed_snapshot`), before the pass, which may work for its whole budget, so a
  pause, a resume or a paused folder shows at once. Test:
  `a_command_shows_in_a_snapshot_before_the_next_pass`.
- A folder's numbers (upload and download counts, bytes left, files and bytes on disk) are kept
  with a `folder::SummaryKey` and computed again only when it changes: the editions of the local,
  synced and remote trees (`Tree::edition`, a process-wide unique number set by every insert and
  remove, equal for a tree and its unchanged clones), whether the local tree is known, the
  folder's state, the waiting files, the upload's bytes left and the cannot-sync list. A snapshot
  of an unchanged folder of 100,000 files walks no tree. Test:
  `a_snapshot_of_an_unchanged_folder_walks_no_tree` (`EngineCore::folder_sums_computed`), and
  `the_file_count_serializes_and_follows_the_disk`.

**Tests** (`tests/engine_budget.rs`, with the test hooks `memory::SharedClock`, `WorkCost`,
`ServerState::put_cost`, `get_cost`, `object_puts` and `MemFs::set_read_cost`):
`the_engine_answers_and_reports_progress_during_a_large_upload` (engine thread with the app's
5 s pause: commands answered within 1.5 s during the upload, progress snapshots with falling
`bytesLeft`, every object uploaded once),
`an_upload_cut_off_by_the_end_of_the_app_resumes_after_a_restart` (no commit after the first
pass, the restarted engine finishes, every object once, the server holds exactly the committed
tree), `a_large_first_scan_hashes_in_slices_and_commits_every_file` and
`a_large_download_writes_files_in_slices`. All four fail with the budget switched off.

**Second performance review: rounds that cost only what they do (same day).** An analysis found
that the budget made every cut round repeat the whole preamble of its upload, and that idle
rounds cost a pull, a scan and several saves per folder every 5 s. Changes (`folder.rs`,
`engine.rs`, `watch.rs`):
- **A: a cut upload goes on.** A round cut during its upload keeps the plan and its encoding
  (`PendingPublish`), valid while the editions of the three trees, the frontier, the remote root
  and the writable generation are unchanged and nothing was stored outside a round (a person's
  action drops it in `FolderSync::save`). Each upload keeps its queue across rounds
  (`UploadJob`, keyed by the encoded root and the writable generation): the next round asks the
  server only about what the last round sent (the L2 check, now one small query), and before the
  upload reports done the server is asked about every candidate again unless that ask was in this
  round, since it deletes uploads no commit names after a day. Objects found present or sent
  during the uploads under way (`known_present`) are not asked about again by an upload of a
  new plan; that ask before the commit covers them. A scan with no reported path and nothing
  waiting reads nothing. The upload phase ends at the round's budget, but never before a quarter
  of the folder's share and at least 250 ms (`UPLOAD_FLOOR_MS`) have passed in it, fixed once
  per round for all uploads of the round; the engine shares the pass budget only among the
  folders that run a round. Nothing is committed half: every upload and its final ask finish
  before `content()`, signing and sending. Measured in
  `a_cut_upload_goes_on_without_asking_about_every_object_again` (60 files, 121 objects, 13
  passes): 362 object IDs asked in 14 queries and one delta pull, against 1,694 IDs and a pull
  per pass before.
- **C: intermediate commits.** Once an upload sent `FolderSettings::stage_bytes` (256 MiB) or
  `stage_objects` (8,192 objects) since its last one, and at least `stage_interval_ms` (30 s,
  within the server's 30 commits per device and minute) after it, it commits the server's tree
  plus the files whose every chunk is on the server, with the directories they need
  (`stage_ready`, a single walk; a name that collides by any of its keys waits), through the
  existing `publish_stage`. A file still uploading never shows. This runs before the side commit
  and the final commit. When the disk held the head before fully, the sync base moves to the
  stage, so the final commit needs no side commit; a folder never fully synced keeps none. Other
  devices see a large first upload grow, and the 24 hour collection of uncommitted uploads no
  longer makes a first upload of more than a day start over. Tests:
  `rounds::a_large_upload_commits_as_it_goes_and_the_other_device_sees_a_part` (40 files, six
  commits, the other device saw 8, 16, 24 and 32 files) and
  `rounds::a_restart_after_an_intermediate_commit_goes_on` (no conflict copy, every object once).
  *Amended 2026-12-13:* what a stage brought to the server now enters the synced tree with it
  (`staged_items`, `take_staged`). Before, it waited for the final commit, so a file deleted or
  changed in between met the device's own upload as another device's change: it came back, or
  became a conflict copy of itself. The stage's items are stored in `InFlightRec::staged` before
  the commit goes out, and the pull takes them over when the reply was lost, also when the
  connection's own retry was answered with `head_moved`. *Amended 2026-12-18:* files below a
  directory that joins one of the same name on the server are taken in as well: the stage takes
  over the rekeys its items need (`staged_rekeys`), and a file both sides had before the join
  enters with the time this disk holds. Known limit: such a file, deleted on this device before
  the final commit, comes back when the two sides differed in its time. *Amended 2026-12-20:*
  the stage takes in conflict copies and entries below a directory whose name differs from the
  server's only in case as well, at the place the disk has them, so their move to the server's
  place is the only change left. Before, every plan after the stage made each copy the server
  already had a second time (5 conflicts gave 10 copies). The synced tree may then give one name
  to two items; it is a base per item, not a folder tree. Known limit: a conflict copy deleted or
  renamed on this device between the stage and the final commit comes back under its conflict
  name.
- **Directories the apply moved are listed again (2026-12-20).** A change the person makes below
  a directory right before the round renames it is reported under the old path, which leads
  nowhere by the next scan. The file stayed on this device and the folder said it was in sync
  until the hourly full scan (fault simulation with an excluded directory, seed 1101; with an
  intermediate commit per object, seed 462). The next scan now lists every moved directory with
  all below it (`FolderSync::reread_moved`), whatever the watcher reports.
- **F: idle folders are skipped.** With `FolderSettings::pull_on_demand` (set by the engine) a
  round pulls only when the change feed reported a head other than this device's frontier
  (`FolderSync::note_remote_head`, also a lower one, so an older state is noticed), at start,
  after a failed pass or round, after a feed read from its start or a changed log, and hourly
  with the full scan. `FolderSync::wants_round` skips a folder whose last round ended in sync with
  nothing reported, waiting or stored since; it still reads the root marker each pass, since no
  watcher reports its loss. `save()` writes nothing when no row and no metadata byte changed.
  Tests: `an_idle_folder_costs_only_the_feed` (20 idle passes: 20 calls, no pull, no save),
  `a_head_the_feed_reports_is_pulled_in_the_next_pass`,
  `a_head_the_feed_missed_is_pulled_within_the_hour`.
- **N: the watcher wakes the loop.** Every watcher event rings a `watch::Waker`; the engine thread
  runs a pass `WAKE_DEBOUNCE_MS` (400 ms) after the first event of a burst instead of after its
  5 s pause. A command still runs a pass at once. The watchers hold a sender of the loop's
  channel, so the last `EngineHandle` ends the thread with a stop message. Test:
  `a_change_on_disk_wakes_the_engine_before_its_pause` (synced after about 430 ms with a 120 s
  pause).
- **H: read order.** The queue holds chunks by path and chunk index, then sealed nodes and
  manifests; chunks the disk cannot produce come first, so a changed disk ends the upload early.
  Test: `rounds::chunks_go_up_in_path_and_chunk_order`.

Every new test except the feed pull fails with its change taken out (the feed pull is a guard
that also held when every round pulled). Not done: the store has no batch in its trait, so the
chunk list and cache writes are not grouped into one transaction yet (`SqliteStore::batch` is
generic and cannot be called through `dyn Store`).

**Security review of the client changes (same day).**
- **MEDIUM 1: a file rewritten every second drove the device into the server's commit limit.**
  With the watcher's wake-up every change made a commit; past 30 per device and minute the
  server refused and the client's wait held the engine thread for every folder. Now the commits
  of a folder's rounds are paced by a bucket of `PUBLISH_BURST` (3) that refills by one every
  `PUBLISH_INTERVAL_MS` (5 s, `FolderSettings::publish_interval_ms`): the first changes after a
  quiet spell go out at once, a stream of changes makes one commit per 5 s. Only the commit
  waits (`PublishFailure::Held`, after the upload and its last ask, before the side commit):
  the round keeps its plan, ends without `more` and not in sync, nothing of the plan reaches the
  disk, and the folder's rounds wait until `FolderSync::hold_until` unless a pull is due or
  files wait for their hash; the loop wakes for it (`EngineCore::next_due_in`). A bucket rather
  than a fixed gap, so a clock that stands still (tests) or a few quick actions are not held.
  All rounds of the device share
  `DEVICE_COMMITS_PER_MINUTE` (20) commit calls per minute, intermediate, side and repair commits
  and refused calls included (`FolderSettings::commit_allowance`, `FolderSync::round_commits`);
  an intermediate commit keeps one for the final commit. The person's actions (restores, undo)
  are not held. Files younger than a few seconds are not deferred: the interval already bounds
  the commits, and a deferral would need its own rules for files that never settle. Tests:
  `a_file_rewritten_all_the_time_makes_few_commits` (60 changes in 30 s: at most 9 commits, the
  first at once; 60 before, 20 with the device budget alone),
  `the_folders_of_a_device_share_one_commit_budget` (four folders, one minute: at most 20; 56
  with the folders' pacing alone).
- **LOW 2:** `codec::remember_uploaded` caches plaintexts best effort; the first failure (an
  index volume near its reserve) ends the caching for the call, the object IDs stay mandatory.
  Before, every round uploaded, failed there and started over. Test:
  `index::tests::a_full_index_volume_does_not_stop_remembering_an_upload`.
- **LOW 3:** files that wait for their hash (`deferred`, `recheck`) are hashed first, so a
  folder that keeps changing in front of them in path order cannot starve them, and the round
  leaves remote items at a waiting path alone with `more` only when its scan hashed something.
  Test: `rounds::files_waiting_for_their_hash_are_not_starved_by_constant_changes`.
- **INFO:** `SqliteStore::batch` was used only by its own test and an outer rollback after
  `save_folder` would have left `FolderSync`'s saved metadata and deltas out of step with the
  index; it is removed, and `save_folder`, `delete_folder` and `retain_cache` use plain
  transactions again (the savepoints were only for nesting in a batch).

## Amendment 2026-11-28: upload throughput of the server

A first sync of many small files was bound by the server, not by the network: every file is
at least two objects (manifest and chunk), and an analysis of the upload path found one hard
limit and several costs that ran under the database's global write lock. The changes below
raise the throughput without weakening any guarantee of the threat model: the server is not
trusted by the devices (end-to-end encryption, signed commits and logs), but protects itself
against abuse by an account or device (quota, budgets, disk reserve, rate limits) and keeps its
own integrity (a committed row always has its file, nothing confirmed is lost on power
failure). Code in `server/`; tests in `server/tests/upload_throughput.rs`,
`server/tests/deploy_files.rs` and unit tests in the named modules.

- **Upload rate configurable, exact `Retry-After`.** `Scope::UploadAccount` allowed 1200
  uploads per minute and account, so at most 10 small files a second. The operator now sets it
  with `HANGAR_DRIVE_UPLOADS_PER_MINUTE` (default 1200 unchanged, accepted 60 to 12000; the
  upper bound is about what one disk sustains at three flushes per stored object, more would
  only let one account queue work in front of the others). The per token and per device call
  limits (`CallToken`, `CallDevice`) become `max(3000, uploads + 1800)`, so one device can use
  the configured rate and still make its other calls; with the default this is the 3000 they
  always had. The limits for unknown tokens (`CallIp`, `CallNet`) and every sign-in limit are
  unchanged. A refused call now carries the seconds until the refusing fixed window ends
  (`ratelimit::Denied`, `RateLimiter::check` and `blocked`; a key refused by a full table waits
  for the oldest window of that table) in `Retry-After`, instead of a flat 60, also for failed
  proofs and device log appends (the day budget of adds included). Refusals that clear within
  moments ask for a short wait: a busy upload slot 1 s, a folder whose directory is still being
  removed and an upload that raced a folder removal 2 s (`error::RETRY_SOON_S`). Refusals
  without a window that ends (a busy heavy slot, a session route called without a session) keep
  60. Security: the counters, keys and order of the checks are the same; only the number in the
  header is now true, which tells an attacker nothing he could not measure. High values of the
  upload rate only make sense with few trusted accounts, since every upload goes through the one
  database write path and one account at a high rate slows the others (`docs/self-hosting.md`).
- **The file goes in place outside the write lock** (`service::objects::store`). Before, the
  upload took `BEGIN IMMEDIATE`, checked, inserted the row, renamed the staged file into place
  and flushed the directory, and only then committed: every upload of the server waited behind
  one directory flush, and on Linux the flush of a directory is a full journal commit. Now,
  under the object's stripe lock: (1) read-only checks (first the account's count of folder
  removals, then folder retired, folder being removed by a tombstone, the object already has a
  row, the quota has room), where the held check is mandatory, since otherwise an upload could
  rename a file over the file of an object that has a row; (2) the disk reserve, then the
  rename and the directory flush, outside any database transaction; (3) one write transaction
  that repeats every check (removals, retired, held, quota, budget, disk reserve) and inserts
  the row. Any refusal or error in (3), and a failed install, removes the file again before the
  stripe lock is released. Steps (1) to (3) run in a task of their own (`store_locked` under
  `tokio::spawn`) that owns the stripe guard: a request whose connection drops cannot release
  the stripe while a file is being put in place or removed (follow-up review LOW 3). The task
  also owns the account's upload slot (`app::OwnedUploadSlot`), so a dropped request cannot let
  more than `HANGAR_DRIVE_UPLOADS_PER_ACCOUNT` uploads of one account into this step.
  - *Invariant "a committed row has its file":* the file is durable before the row commits, as
    before. The garbage collection (`remove_object_files`) and the orphan sweep
    (`sweep_orphan_files`) remove a file only under the same stripe lock and only when no row
    exists, so they wait for an upload in flight and then see its row. Object rows are inserted
    only by this function, under the stripe, so no row can appear between (1) and (3); should
    one appear anyway, the file is left to it (`Recorded::Held`).
  - *A folder deleted whole between (1) and (3)* (follow-up review MEDIUM 1): folder
    directories are removed without stripe locks (garbage collection of a retired or
    never-committed folder, `purge retained`, the operator's `purge folder`), which could take
    the new file with them. The first version compared only the folder row (1) saw; a folder
    that did not exist in (1), was made by another upload and was then purged was missed, and
    (3) made it again and committed a row whose file was gone (reproduced by the review). Now:
    every transaction that deletes folders of an account raises `accounts.folder_removals`
    (migration 0006, `usage::count_folder_removal`) and leaves a tombstone that goes only after
    the directory is removed (`purge folder` now writes one too, in the same commit; a tombstone
    of a failed removal is cleared by the garbage collection's next try). (1) reads the count
    before it looks at the folder; (3) reads it again. A removal committed after that first read
    changes the count and (3) refuses (`removal_raced`); a removal committed before it either
    still has its tombstone, which (1) and the folder creation in (3) refuse, or removed its
    directory before this file went in place. `purge account` deletes the account row, which
    (3) sees as a missing count. A per-folder lock in memory was considered (the review's first
    suggestion) but not chosen: the database counter needs no lock across the garbage
    collection's transaction and its later file removal, and it also holds should a removal
    ever run in another process.
  - *How (3) refuses after a changed count* (follow-up LOW 2): the folder (1) saw is still the
    same row (key and creation time; SQLite may hand a deleted folder's key to a new row, both
    are equal only if the clock went back by more than the folder's age): the upload goes on, a
    removal of another folder costs nothing. Tombstone present, another row with the ID, (1) saw
    no folder, or the account gone: `rate_limited` with `Retry-After: 2`, the device tries
    again. The folder (1) saw is gone without a tombstone: if it had a head (only an operator
    purge removes such a folder), `folder_retired`, so the device stops instead of making the
    operator's deleted folder again; if it never had a head, `rate_limited` with 2 s, because
    the garbage collection also deletes a never-committed folder without objects a day after
    it was made (a device that uploaded without committing and slept), and the device's retry
    makes the folder again (acceptance review). `folder_identity` reads `head_pk IS NOT NULL`
    for this; the equality check stays on key and creation time.
  - *Crash between (2) and the commit:* a file without a row, removed by the orphan sweep once
    it is an hour old, as before for a crash between file and row. A file is never removed when
    the commit's outcome is unknown. A dropped connection no longer interrupts the steps.
  - *Cost of a refusal:* a refusal in (3) now costs a rename, a directory flush and a delete;
    the read-only checks in (1) refuse the common cases (held, retired, over quota) before
    that, and uploads stay rate limited. The budget is charged only in (3), as before.
  - Tests: `an_upload_refused_after_its_file_went_in_place_leaves_no_file` (budget),
    `a_disk_that_fills_while_the_file_goes_in_place_refuses_and_removes_it`,
    `a_second_upload_of_an_object_never_replaces_its_file` (a second upload with other bytes
    waits at the stripe and never installs), `concurrent_uploads_of_one_object_store_it_once`,
    `the_orphan_sweep_waits_for_an_upload_in_flight`,
    `a_folder_deleted_while_the_file_goes_in_place_refuses_the_upload` (a committed folder:
    `folder_retired`, the folder not made again),
    `a_never_committed_folder_collected_during_the_upload_asks_to_retry`, `a_folder_made_after_the_check_and_purged_refuses_the_upload`,
    `a_folder_made_after_the_check_and_collected_refuses_the_upload` (`purge retained`),
    `a_folder_still_being_removed_refuses_for_a_moment`,
    `a_removal_of_another_folder_does_not_stop_an_upload`,
    `a_busy_upload_slot_asks_to_retry_in_a_second`,
    `an_upload_finishes_after_its_connection_dropped`. Removing the held check in (1), the
    removal count check in (3), the task around the steps or the committed distinction makes
    the respective tests fail (checked by mutation).
  - **Not done: `synchronous=NORMAL` for the upload transaction.** In WAL mode it would keep
    the database consistent (frames are written in order, so a later durable `FULL` commit
    makes every earlier one durable), but a confirmed upload could be lost on power failure,
    and the device would only learn of it at its next commit (`missing_objects`). The pragma
    is per connection, so it would have to be switched on a pooled connection and back. With
    the rename and the directory flush out of the write lock, the WAL flush of the commit is
    the one flush left under it; its saving does not outweigh a weaker promise.
- **`objects/missing` in one statement.** It ran one `SELECT` per ID (up to 4096 per call).
  Now the IDs travel as one JSON array of hex strings into `json_each`, as in the commit call,
  and the statement returns the positions of those without a row (`NOT EXISTS` on the unique
  index `(folder_pk, object_id)`), sorted, so the answer keeps the request's order. The text is
  static, nothing of the request becomes SQL. Test:
  `missing_answers_a_full_list_in_request_order` (4096 IDs, held ones spread over the list).
- **SQLite pragmas** (`db.rs`): `cache_size` 16 MiB per connection (`-16384`, SQLite's default
  is 2 MiB), so the object and reference indexes of a large account stay in memory; at most 8
  connections make 128 MiB, which `mem_limit: 1g` holds beside the four heavy slots' bodies
  (comment in `docker-compose.yml`). `journal_size_limit` 64 MiB, so one large commit no longer
  leaves a WAL of its largest size on disk for good. `synchronous=FULL` and `secure_delete`
  stay. Test: `every_connection_has_the_cache_and_wal_limits`.
- **First orphan sweep an hour after the start** (`retention::sweep_due`,
  `FIRST_SWEEP_DELAY_MS`): it walked every object directory right at the start, competing for
  the disk with the first uploads of a new server; now it runs an hour after the start and then
  daily, by the server's clock (a clock that steps back delays it). Files without a row stay at
  most an hour longer, which costs only disk space. Tests:
  `the_first_sweep_waits_an_hour_and_then_runs_daily`,
  `the_first_file_sweep_runs_an_hour_after_the_start` (with the manual clock).
- **New object directories flushed into their parents** (`store::FsStore::install`). The rename
  was flushed in its directory, but a directory created for it (account, folder, the two fan-out
  levels) was not flushed into its parent, so after a power failure the directory entry, and
  with it a confirmed object, could be missing. Now every directory the install creates is
  flushed into its parent once, when it is made, under a store-wide lock that also makes an
  install which finds its directory present wait until its creator has flushed it. Existing
  directories cost nothing extra; a new fan-out directory costs one flush, at most 65,792 per
  folder over its life. Windows skips directory flushes (NTFS journals the metadata). Test:
  `new_directories_are_flushed_into_their_parents_once` (counts the flushes, so it runs on
  every platform).
- **Smaller points.** The staging file is written through a 256 KiB buffer instead of one write
  per body frame (`STAGING_BUFFER` in `http/handlers.rs`); limits and timeouts are unchanged,
  and the flush and `sync_all` still happen before any lock. 256 KiB rather than 1 MiB because
  every upload in flight holds one (8 per account by default) inside the container's memory
  limit. `docker-compose.yml` sets the new variable and rotates the logs (`json-file`, 10 MB,
  5 files). `docs/self-hosting.md` gains a section for Nginx Proxy Manager (the server's network
  with one fixed address, the advanced configuration with `proxy_request_buffering off`,
  `client_max_body_size 100m`, timeouts and the event stream location, finding the address to
  trust from the `operator warning`, diagnosis with the `ms` of the upload route, the data
  folder on an SSD).

**Expected effect** (not measured on a Linux host yet; the development machine is Windows,
where directory flushes are skipped and the main gain does not show): uploads of different
objects no longer queue behind each other's directory flush, so the write lock is held for the
checks, the insert and the WAL flush only, and with SSDs the server reaches the configured rate
instead of about one directory flush per upload. The `missing` call costs one statement instead
of up to 4096. A measurement on Linux (uploads per second with 1, 4 and 8 parallel uploads,
before and after) is open.

### Parallel uploads on the device

The device sent one object at a time (`FolderSync::run_job`): every object waited for the round
trip and the server's flushes of the one before, so a first sync of many small files left the
line idle although the server takes `HANGAR_DRIVE_UPLOADS_PER_ACCOUNT` (default 8) uploads of an
account at once. Code in `crates/hangar-drive-sync/src/upload.rs` and `folder.rs`; tests in
`crates/hangar-drive-sync/tests/parallel_uploads.rs`, the HTTP side in `tests/http.rs`.

- **Design.** `ServerApi::uploader` hands out an `ObjectUploader` (`Send + Sync`) for worker
  threads beside the `&mut ServerApi` of the engine thread. The upload loop is split into
  dispatch and booking (`FolderSync::dispatch`, `fill`, `collect`, `finish`): the engine thread
  pops objects in the queue's read order (path, chunk index, so the disk is still read mostly
  from front to back), draws each chunk's nonce from the round's entropy source and hands the
  object to a `Lane`; the workers (scoped threads) read the chunk, seal it and send it. Results
  are booked on the engine thread exactly as before (`sent`, `sent_round`, `known_present`, bytes
  left, stage counters), and the loop returns only once nothing is in flight, so the next
  round's check of what was sent, the final missing query before the commit and the
  intermediate commits work as before. *Superseded the same day* (amendment "transfers that
  never hold the engine thread"): the sending workers are no longer scoped to the round, and
  the loop returns at its deadline or for a waiting command with objects still in flight; they
  stay in the job's lane and are booked by the next round. A commit (final or intermediate)
  still happens only once nothing of its upload is in flight. Without an uploader (test doubles, `upload_workers` 1,
  a queue of one object) the same loop runs inline through `ServerApi::put_object`.
- **Cap.** `FolderSettings::upload_workers`, default `UPLOAD_WORKERS` = 4, clamped to
  `MAX_UPLOAD_WORKERS` = 8 (the server's default per account): 4 keep the line busy across
  the round trip and leave slots for another device of the account. Folders run one after the
  other in a pass, so parallelism lives at one level; in addition `HttpServer` holds
  `UploadSlots` (a semaphore, `ServerConfig::upload_slots`, default 4) shared by every uploader
  it hands out, so uploads of several folders can never exceed the cap together.
- **Stops.** The deadline of the round's upload phase, a stage that is due and the first
  failure stop dispatching; objects in flight finish and are booked, then the loop reports
  `Yielded`, `StageDue` or the error as before. A chunk that no longer seals marks its content
  for a new hash (`mark_rehash`) as before. Engine commands wait at most for the objects in
  flight (bounded by the request timeout), not for the rest of the queue. *Superseded the same
  day:* commands no longer wait for objects in flight at all (amendment "transfers that never
  hold the engine thread").
- **Busy slots and sessions.** The HTTP client retries `429` with `Retry-After` inside the
  request (at most `RetryPolicy::max`, 8 s; the server says 1 s for a busy slot), on the worker
  thread only. Still refused, the object is queued again and the upload goes on with one object
  less at once; only one object at a time that is still refused ends the round as before
  (reported as offline, no 60 s stall of the pass). Workers never sign in: a `401` comes back
  as `unauthorized` and the engine thread sends that object again through `put_object`, which
  signs in and renews the token the uploaders share (`SharedToken`).
- **Copies and traffic.** Request bodies are `bytes::Bytes` (already in the lock file through
  reqwest): a sealed chunk moves into the request without a copy and a retry sends the same
  buffer. The uploaders count on the client's shared `TrafficCounter` (atomics), so the traffic
  line sees parallel uploads as before.
- **Randomness.** Nonces are drawn in dispatch order on the engine thread
  (`object::NONCE_LEN`, now public), so the entropy source is never shared between threads
  and seeded tests stay reproducible. The in-memory server offers an uploader only after
  `ServerState::enable_parallel_uploads`; the seeded simulation and the tests that watch the
  order of uploads keep one thread.
- **Measured** (`parallel_uploads_take_less_wall_time`, debug build, Windows, in-memory
  server with 5 ms per upload, 126 objects, whole round including scan and hashing): one at a
  time 3.4 s, four workers 1.4 s. Not measured against a real server over a network yet.

## Amendment 2026-11-28: transfers that never hold the engine thread

**Goal (owner).** The app works smoothly under any load: no hang, no stutter, no frozen window.
The work budget of the amendment "the engine stays responsive during long work" bounded a pass
to about a second, but within that second the engine thread still waited for the server: for
every object in flight before a round could end, for `Retry-After` and backoff waits, for a
renewed sign-in, for one download at a time, and for a whole large file to be hashed or
written. A command sent during such a wait sat behind it. Code in
`crates/hangar-drive-sync/src/` (`interrupt.rs`, `download.rs`, `progress.rs`, `upload.rs`,
`folder.rs`, `chunker.rs`, `http.rs`, `localfs.rs`, `engine.rs`); tests in
`tests/engine_budget.rs`, `tests/large_transfers.rs`, `tests/http.rs` and unit tests in the
named modules. Measurements in [[transfer-responsiveness-measurement]].

### Lanes detached from the round, commands interrupt

- **Waiting commands.** `interrupt::Interrupt` counts the commands sent to the engine thread
  and not started yet (`EngineHandle::call` raises it until the command runs; dropping the last
  handle raises it for the stop). A round with a budget treats a waiting command like a spent
  budget (`FolderSync::spent`, `FsDisk::spent`): it stops at its next clean point (between hash
  batches and chunks of a large file, between downloaded files and chunks, between uploaded
  objects), and the pass breaks off before the next folder's round. A round without a budget (a
  person's action, tests that expect whole rounds) never looks at it.
- **Upload lanes outlive the round.** The sending workers of `upload::Lane` are plain threads
  that own what they send; only the sealing threads (`Sealers`, which borrow the disk and the
  keys) are scoped to the round. `FolderSync::dispatch` waits for answers in slices of 50 ms
  (`UPLOAD_WAIT_SLICE`) and returns at its deadline or for a waiting command with objects still
  in flight; they stay in the job's lane (`UploadJob::flight`) and the next round books them
  first. Nothing is committed while objects of the upload are in flight: `finish` reports
  `Done` or `StageDue` only once the lane is empty (`Next::Empty`); a deadline while answers are
  out turns either into `Yielded`. A dropped lane (job evicted, folder gone, sign-out) sets a
  flag, so its workers send nothing they still find queued, and its answers are never booked.
- **No idle threads.** A folder that does not run a round (paused, stopped, nothing to do) and
  a paused engine close their lanes (`FolderSync::release_transfers`): the workers end once
  their request is answered, the answers stay for the next round. Uploads of other plans of the
  same folder are closed while another one runs (review fix), so at most one lane per folder
  keeps threads waiting. A paused folder starts no new upload; what was in flight finishes.
- **Feed reads during long work.** A pass that only carries on the last one's work
  (`EngineCore::note_continuation`: no command, no change on disk) reads the account's feed
  only every `CONTINUATION_REFRESH_MS` (5 s), not once per one-second slice; a command, a wake
  or a pull asked for after an error reads it at once.
- **Calls that yield.** `HttpServer` gets the engine's interrupt (`ServerApi::set_interrupt`):
  waits for `Retry-After` and backoff run in slices of 50 ms, and a sign-in after an expired
  session is not started while a command waits. Such a call ends with `NetError::Interrupted`
  (transient); the pass then asks for the next pass without the full pull of a lost connection.
  Worker threads never see the interrupt: they are not on the engine thread.

### Parallel downloads in parts, checked before they land

- **Lanes.** `download::FetchLane`: up to `DOWNLOAD_WORKERS` (4, at most 8) threads per folder
  fetch sealed chunks through `ServerApi::fetcher` (`HttpFetcher`: the client's pool, token and
  traffic counter, 4 fetch slots per account connection), ahead of the executor in the order it
  writes the files (item ID), while the round's thread opens each chunk and writes the files one
  at a time as before. The plan for the lane names at most four windows of chunks. A worker
  never signs in; a chunk fetched with an expired token is fetched again on the round's thread.
  A `rate_limited` answer narrows the lane by one. A failure belongs to the run that asked: a
  new plan asks again (review fix).
- **Memory.** One lane holds at most `FETCH_WINDOW_BYTES` ahead (8 chunks, 32 MiB), counted by
  the expected size of every object in flight or fetched and not taken; all lanes of one engine
  share one `FetchBudget` (`FETCH_ACCOUNT_BYTES`, 64 MiB). The chunk the executor needs now is
  fetched beyond both, so a lane never waits for room that only it could free. A new plan drops
  what it no longer names. A cut run keeps its lane for the next round; a finished one drops it.
- **Large files in parts.** A file of more than one chunk (4 MiB) is written chunk by chunk into
  a part file `dl-<content key in hex>.dl` in the root's reserved `tmp` directory
  (`FileSystem::partial_write`), and a round stops between two chunks at its budget or for a
  waiting command; the next round goes on from there. An append is refused unless the part file
  is the one created then (file ID, one link, length equal to the offset). At most two part
  files per folder (`MAX_PARTIAL_DOWNLOADS`); the free space check counts only what is left.
- **Check before it lands (security review M1).** `partial_finish` opens the part file, checks
  file ID and link count, reads the whole content back through that handle and compares the
  SHA-256 of every chunk with what was written, then syncs that same handle, sets time and
  execute flag and puts it in place by one rename (the same end as `write_atomic`). A changed
  part file never lands; the download starts over. Only a waiting command stops the check, not
  the budget (a large file would always outlast it); it runs again in full next time.
- **Plaintext does not stay behind (security review N1).** Part files of contents the plan no
  longer brings in go at the next apply; a stopped or removed folder, a new root and a sign-out
  remove all of a folder's part files; opening a root empties its `tmp` directory.
- **Fixed in the review:** the link count on Windows was not checked (`single_link` returned
  true); it now reads `nNumberOfLinks` of the handle as Unix reads `st_nlink`, with a test that
  fails on the old behavior (`localfs::tests::a_part_file_with_another_name_is_refused`).

### Hashing large files in steps (security review M3)

A pausable hash (a file the scan may leave for later) stops between two chunks once the stop
condition holds and comes back as `ChunkError::Paused` with the chunk IDs so far
(`chunker::PartialHash`); the next scan goes on from there only while the file is provably the
same: same size, modification time and file ID, the same change stamp
(`FileSystem::change_stamp`: `ctime` on Unix, NTFS `ChangeTime` on Windows, both moved by a
write that keeps size and modification time), the same generation, and within `RESUME_WITHIN`
(10 minutes). A file without a file ID or a change stamp is hashed from the start; a folder that
stops running drops its partial hashes. The change stamp is read only for files of more than one
chunk, so a scan of many small files pays no extra open per file (review fix).

### Live progress

`progress::Live` turns the bytes a round moves (an object the server confirmed, a chunk written
to the disk) into snapshots between passes, at most one per `LIVE_EVERY` (200 ms, five per
second), whose `sync.bytesLeft` counts down from the snapshot the window shows. The app forwards
them like any snapshot (`src-tauri/src/events.rs`, `events::forward`, cache `shell.snapshot`).
Review fix: the base is renewed with every snapshot sent (after commands, at start, at the end
of a pass), so progress reported by a command outside a pass never sends an older snapshot whose
warnings would come back for a moment and notify again.

### HTTP client

- Connect timeout 10 s (`http::CONNECT_TIMEOUT`, was 15 s; the operating system's own limit on
  Windows is about 21 s, as stated in the code).
- A request that timed out is not sent again: every retry would hold the calling thread for
  another full limit; the next pass tries again. Other transient failures keep their bounded
  retries.
- Idle connections leave the pool after 5 s (`http::POOL_IDLE_TIMEOUT`; reqwest keeps one 90 s
  by default), below the server's idle limit (10 s) and the proxy's, so no request goes out on a
  connection the other side closed meanwhile.
- Upload bodies are streamed from the shared buffer (`SentBody`) and count their bytes for the
  traffic line as they go out.
- HTTP/2 is not active: reqwest 0.13 is built with `blocking`, `json` and `rustls-no-provider`
  only, and `h2` is not in the lock file, so the client speaks HTTP/1.1 with a keep-alive pool;
  parallelism comes from the lanes' threads and their connections.
- The app does not wait for detached workers on exit: it never joins the engine's threads, and
  they end with the process.

### Server: writer queue, bounded threads and proxy connections, image

Committed in `9e7a405` and `54e92f4`; code in `server/src/db.rs`, `config.rs`, `lib.rs`,
`main.rs` and `server/Dockerfile`, guide in `docs/self-hosting.md`.

- **Writers take turns.** SQLite lets a waiting writer sleep and retry (1, 2, 5, 10 up to
  100 ms between tries), so with several uploads at once a writer often slept on after the lock
  was free; the code records single uploads of over a second at the tail on a fast disk. Writers
  of one database now queue in arrival order inside the process before `BEGIN IMMEDIATE`
  (`db::begin_write`), taking the turn before a pool connection, with a fallback to SQLite's own
  lock after 10 s (`BUSY_TIMEOUT`), so nested write transactions cannot wait for themselves.
- **Commits hold connections.** A commit waits for its turn with its connection, so heavy
  requests are capped at half the pool (`MAX_HEAVY_REQUESTS` = 4 of 8 connections).
- **Threads.** Tokio's blocking pool is capped at 64 threads (`MAX_BLOCKING_THREADS`), below the
  Compose process limit (`pids_limit: 256`).
- **Proxy connection limit.** A trusted proxy gets half of the 4,096 connection slots
  (`TRUSTED_PROXY_CONNECTIONS` = 2,048), not all of them: behind a published port every process
  of the host arrives from the trusted gateway address.
- **Image.** Cross-compiled with `tonistiigi/xx` 1.9.0 from `rust:1.100.0-alpine` instead of
  emulated (the Dockerfile states minutes instead of about an hour for arm64; not measured
  here), dependencies in their own layer, full LTO with one codegen unit (7 % smaller than thin
  LTO, as stated there), remapped paths, OCI labels, distroless `static-debian13:nonroot` base.
- **Not measured yet:** the load test `server/tests/load.rs` (ignored, runs against a running
  image) has no recorded result in this wiki; uploads per second against a real server over a
  network remain open, as in the amendment "upload throughput of the server".

### Evidence

- Windows 11, debug build: `cargo test --workspace` green; the three integration test files
  above three times in a row without a failure. Linux: `cargo clippy -p hangar-drive-sync
  --all-targets -- -D warnings` and `cargo test -p hangar-drive-sync` green in `rust:1.100.0`
  (Debian), with `tests/.tmp` on a Linux file system ([[transfer-responsiveness-measurement]]).
- Tests that pin the behavior: `a_command_is_taken_at_once_while_uploads_hang_on_a_slow_server`,
  `a_pass_yields_to_a_waiting_command_before_a_round`,
  `passes_that_carry_on_an_upload_read_the_feed_only_now_and_then`,
  `progress_arrives_several_times_per_second_within_a_round` (`tests/engine_budget.rs`);
  `many_small_files_download_in_parallel`, `a_large_download_goes_on_where_it_stopped`,
  `a_stopped_download_run_ends_at_once` (`tests/large_transfers.rs`); the timeout,
  `Retry-After` and pool tests in `tests/http.rs`; `download::tests`, `chunker::tests`,
  `interrupt::tests` and the part file tests in `localfs::tests`.
- The timing bounds of the tests are about ten times what a desktop measured, so a slow CI
  runner passes while the old behavior (a command behind a one-second upload) still fails.

## Amendment 2026-11-28: Git repositories are never synced

**Decision (owner).** Hangar Drive never syncs `.git`, in any synced folder, in either direction.
Found in a security review: a Drive folder that holds a repository synced `.git` both ways, so a
hostile or compromised device of the account could write `.git/config` (`core.fsmonitor`,
`core.hooksPath`) or hooks onto the other devices, which runs code there as soon as Git runs; and
two active clones that sync their `.git` into each other break both. Code in
`crates/hangar-drive-protocol/src/name.rs`, `crates/hangar-drive-sync/src/ignored.rs`,
`planner.rs`, `folder.rs`, `engine.rs` and `watch.rs`; tests in
`crates/hangar-drive-sync/tests/git_dir.rs` and unit tests in `name`, `ignored`, `planner` and
`engine`.

### The rule

- `name::is_git_dir` joins the built-in ignore list (`name::is_ignored`, section 7) at every
  depth, whatever the entry is on disk: a directory, or the `.git` file of a worktree or a
  submodule. Every spelling some file system or Git reads as `.git` counts, on every platform,
  so a Linux device decides the same as a Windows one:
  - compared with the case keys of the name policy, which also drop the code points HFS+
    ignores: `.GIT`, `.g` + dotless i + `t`, `.g` + ZWNJ + `it` (Git on Windows and macOS,
    CVE-2014-9390);
  - as Git's `is_ntfs_dotgit` (`core.protectNTFS`): trailing dots and spaces dropped (`.git.`,
    `.git . `), an alternate data stream cut off (`.git:x`, `.git::$INDEX_ALLOCATION`), and the
    8.3 short name `git~1` in any case.

  A cheap check on the length of the name runs first, so the three Unicode keys are computed
  only for names that can be one; the scan and the views ask for every entry. `.gitignore`,
  `.gitattributes` and `.gitmodules` are ordinary files and stay synced.
- As for every ignored name, the scan never adds it or anything below it (also not from the
  index of an older version: `FolderSync::load` drops it from the local tree at once, with its
  file IDs, and the scan does not take it from the index), `roots::count_files` does not count
  it, and the watcher reports no change on or below it (`name::is_ignored_path`), so the many
  writes of a `git commit` start no round. It is silent: no "not synced" entry and no
  cannot-sync entry, since it is expected.
- The ignore list is part of the protocol (section 7) but changes here without a new protocol
  version: devices of version 0.1.0 keep uploading `.git`. The rest of this amendment makes
  that mix safe for the devices of this version.
- **What the rule does not do.** It removes `.git` directories, not every Git configuration. A
  hostile device can still sync the layout of a bare repository (`HEAD`, `objects/`, `refs/`,
  `config`) under another name, and Git run inside it reads that `config`. Hangar Drive cannot
  tell such a directory from ordinary files; set `git config --global safe.bareRepository
  explicit` on every device, so Git opens a bare repository only when it is named.

### Remote `.git` entries are carried over, never applied and never deleted

The server's trees can hold `.git` entries: version 0.1.0 synced them, and the index of a device
that ran it holds them in its synced and local tree. Dropping them in the next commit would be
unsafe: a device of version 0.1.0 applies a remote delete of a path it holds like any other
delete (to the recycle bin or the quarantine, but gone from the repository), so it would remove
its real `.git`. So every device of this version carries them over (`crate::ignored`):

- **Planner.** The ignored subtrees of the synced tree are taken as present and unchanged
  (`ignored::with_ignored_of`, like a delayed delete), where the disk still holds the directory
  above them; so their absence from the scan is never a local delete, the merged tree keeps the
  server's version of them, and the commit carries them over as they are. The executor's start
  (`Plan::disk`) never holds an ignored entry, and every ignored entry of the merged tree is in
  its skip set: no `.git` entry of another device is created, replaced or deleted on this disk,
  and none is read for an upload. The re-anchor merges the same way.
- **Executor.** `FsDisk` refuses every operation on or below an ignored path (create, write,
  set times, rename from or to, delete to the recycle bin or the quarantine, remove a
  directory, park, unpark), a last line behind the planner. "Keep this version" of a conflict
  writes past the executor, so it checks the same rule itself, and a conflict link that names
  an entry on or below `.git` never makes a conflict group.
- **A directory left behind.** When another device deletes a directory that still holds a real
  `.git` on this disk (or only a `desktop.ini`, a `Thumbs.db` and the like), the executor
  removes its files and then finds it not empty. If it holds nothing but ignored entries
  (`holds_only_ignored`: listed, never entered below an ignored entry, nothing changed), the
  delete counts as done and the directory stays on the disk untouched. Before, the folder
  tried again in every round and never became in sync. The scan then does not take in a
  directory that this device does not know (neither by path nor by file ID), that the server's
  tree does not hold, and that holds only ignored entries, so the deleted directory does not
  come back on every device. **Deliberate side effect:** a new directory that holds only a
  `.git` (a fresh `git init`) or only a `desktop.ini` syncs with its first real file. An empty
  directory without any ignored entry syncs as before, and a directory with a file the scan has
  not seen yet is never taken as deleted, since the listing finds that file.
- **They leave the tree only with their directory.** When the person deletes the directory
  above a `.git` (or the whole repository), that `.git` is not put back, and the delete of the
  directory with everything below it goes out. A device of version 0.1.0 then deletes its copy of
  the repository with its `.git`, which is what the person did; a device of this version
  deletes the repository's files and keeps its own `.git`. A `.git` at the root of a folder stays
  in the tree for good.
- **Person's actions.** A restore of a folder, an item or deleted items, and an undo, publish
  their tree with the `.git` entries of the server's current tree in place of their own
  (`ignored::carry_ignored`): an old `.git` never comes back through the history, and the
  current one is never dropped by it. `FolderSync::tree_at` leaves them out, so the version
  history, the trash, the timeline counts and the reset preview never show them, and a restore
  cannot pick one. The name issue rename refuses every ignored name.
- **A real entry moved into `.git` by another device.** A device of version 0.1.0 can rename a
  real directory to `.git` or move an entry into a `.git` directory. Before, a device of this
  version planned that move and skipped it in every round, so the folder never became in sync.
  Now the items this disk holds under a real name that the target places on or below a Git
  directory (`ignored::leaving_for_ignored`) leave the disk like an incoming delete: the
  executor works toward the target without them, through the same delete path as any incoming
  delete (`trash_file`: the recycle bin or the quarantine), an emptied directory goes, and
  nothing is written below `.git`. The merged tree still holds them at their new place, so the
  server keeps them and no device publishes anything for them.
  - **Local work stays.** A file of this disk that is new or changed since the base, and every
    directory above it that leaves too, stays at its place under a new item ID, like a conflict
    copy (`planner::keep_local_work`); the old IDs keep the server's version below `.git`. So
    such a move takes no more from a disk than a remote delete, where the merge rules keep a
    changed or new file (security review of the `.git` move, M1). A copy whose name another
    entry took meanwhile gets a free conflict name. A file this device moved into a directory
    another device renames to `.git` is kept twice rather than lost: at its new place as a copy
    and at its old place from the server.
  - **Guarded.** The leaving items count as incoming deletes, so renaming a large directory to
    `.git` waits for the person like any incoming mass delete. "Restore on all devices" moves
    the held items back out of `.git` to their place (where the place is still there and its
    name free by the merge's collision rule), instead of grafting copies (M2). One that cannot
    go back stays below `.git`, so the next round asks about it again.
  - **Only `.git`.** It is the one name version 0.1.0 synced that this version ignores. A move
    into another ignored name can only come from a client that breaks the name rules; that
    entry keeps its cannot-sync notice and stays on the disk (L2).
  - Tests in `tests/git_dir.rs`: `a_directory_an_old_device_renames_to_git_leaves_the_disk_and_the_folder_settles`,
    `new_and_changed_files_in_a_directory_renamed_to_git_stay_as_copies`,
    `a_kept_copy_whose_name_was_taken_gets_a_conflict_name`,
    `a_changed_file_moved_into_an_existing_git_stays_at_its_place`,
    `a_large_directory_renamed_to_git_waits_for_the_incoming_delete_guard` (held, then
    approved) and `restore_on_all_devices_moves_entries_back_out_of_git`.
- **Views and guards.** `in_sync`, the sync base, the files and bytes left to transfer and the
  restore count leave them out, so a folder whose server tree holds `.git` from an older device
  is in sync and waits for nothing. The guard for incoming mass deletes counts only the real
  files of the synced tree (`files_before`): tens of thousands of hidden `.git` files would
  otherwise dilute its share rule until a real mass delete passed unasked.

### Open points

- **Carried entries cost space.** The carried `.git` entries stay invisible, but their objects
  stay referenced by every new head: they stay in the live set, count toward the quota and
  toward the tree's item limit (`max_tree_items`) until their directory is deleted or a restore
  to a state without it runs; a `.git` at the root of a folder stays for good. The server needs
  no change. `[UNVERIFIED: no measurement of how much a real repository adds]`
- **Devices of version 0.1.0 stay exposed until they are updated.** They go on uploading `.git`
  changes (devices of this version never apply them) and they apply what another device of
  0.1.0 writes into `.git`. Update every device of the account.
- **Moves seen as a delete and a create.** On a volume without stable file IDs (some network
  and FAT volumes) the scan of any version sees a moved directory as a delete and a create. A
  repository moved there goes to its new place on the other devices without its `.git`, since a
  delete never takes a local `.git` along: a device of this version keeps its own `.git` at the
  old place (in a directory that holds only it, which is not synced again), and the working tree
  at the new place is no repository until it is cloned or moved there by hand. A device of
  version 0.1.0 applies the delete and the create to its synced `.git` as well, which may leave
  a mix of two states there. A move on a volume with stable file IDs is a rename of the
  directory, and the `.git` inside moves with it on every device.

## Amendment 2026-11-29: three non-goals narrowed by the owner

The owner asked for twelve features for the user's convenience (the plan is on the board). Three
of them run against section 2; the owner decided on them as follows. Each decision only opens the
way: the design of each feature gets its own amendment or ADR before it is built.

- **Ignore rules per device (instead of "User-defined ignore patterns" as a non-goal).** A device
  may exclude directories of a folder, at first those it recognises as generated (a
  `CACHEDIR.TAG`, `node_modules` next to a `package.json`, a `.venv` with a `pyvenv.cfg` and the
  like), after asking once per folder. The rule stays on the device: no change to the protocol,
  the crypto or the folder records. Items the server holds under an excluded path are carried
  like `.git` (section 7, `ignored.rs`): never applied, never deleted, so excluding a synced
  subtree late deletes nothing on other devices. A rule for the whole account would change the
  folder records and needs a version gate; it stays open.
- **Share links for single files, as the operator's opt-in (instead of "Sharing between people
  and teams").** Only one file as a snapshot, under a random key of its own (never the folder's
  object key), that travels in the link's fragment; an expiry of at most 30 days, revocable,
  counted against the account's quota; off by default on the server. Stated plainly in the app
  and the docs: the browser decrypts with a page the operator serves, so a malicious operator
  can read a shared file by changing that page. Sharing folders or with accounts stays a
  non-goal.
- **Files on demand, stage 1 only.** A subdirectory can be kept "only on the server" on one
  device: the per-device exclusion above, applied to a synced subdirectory, with its local copy
  removed only after a native question and brought back by one click. Real placeholders (the
  Windows Cloud Files API, reparse points) stay a non-goal until a spike measures them and an
  ADR of their own replaces this item and the reparse rule of section 7.

Unchanged: no client API deletes commits or objects (section 5). A storage overview shows what
takes space and tidies only local data (quarantine, conflict copies); old versions on the server
stay the operator's.

## Amendment 2026-11-29: session tokens bounded by expiry and per device

The deep security review of 2026-11-29 found that the tags of the amendment above (M2, "address
limits shared by every session behind one address") never expired and that one device could
hold any number of sessions. A device collected thousands of tokens in an hour, each with a
bucket of its own, and after its removal their tags still kept it clear of the address limits,
so it could keep the database pool (8 connections) busy for every account. Replaces the token
format of M2; its reasoning about picking the limit by the tag stays.

- **Format:** a session token is `expiry(8) || random(8) || tag(16)`, the tag an HMAC-SHA-256
  under the server secret over expiry and random (`sessions::new_token`). 64 random bits are
  enough: guessing a token means forging a 128 bit tag. `sessions::issued_here` checks the tag
  in constant time first and the expiry after (the expiry is no secret, it travels in clear);
  an expiry further than `SESSION_SECS` ahead is refused too.
- **No lookup without a live tag:** a made-up tag, an expired one, the old format or one under a
  new `server.secret` counts against the address limits (`CallIp`, `CallNet`) and gets 401
  without touching the database (test
  `a_token_without_a_valid_tag_is_refused_without_a_lookup`, run with the pool closed).
- **A live tag without a session** (revoked, removed device, pushed out) costs one lookup and is
  then marked (`Scope::RefusedToken`, limit 1 in a window of `SESSION_SECS`, as long as the tag
  lives); that call and every later one count against the address limits.
- **At most `MAX_SESSIONS_PER_DEVICE` = 4 sessions per device:** a proof deletes the oldest
  beyond it in its write transaction (index `sessions_device`). Enough because the engine keeps
  one server client per account whose upload workers share its token, next to short-lived
  check clients (pairing, recovery, `fetch_log`). More concurrent clients per device would push
  each other out; a later local contract has to count them.
- **Uploads:** `PUT` of an object without `Content-Length` gets 411 before an upload slot or a
  reservation (it used to reserve the largest blob); every client sends the length. The warning
  about the disk reserve is logged at most once a minute (`app::Throttle`).
- **Compatibility:** tokens issued before the change carry no valid tag; every device gets one
  401 after the server update and signs in again by itself (`http.rs`, `send`). Worth a line in
  the release notes.
- **Tests** (`server/tests/token_review.rs`):
  `the_tokens_of_a_removed_device_count_against_the_address_limits`,
  `an_expired_token_counts_against_the_address_limits`,
  `a_token_without_a_valid_tag_is_refused_without_a_lookup`,
  `a_device_keeps_only_its_newest_sessions`, `an_upload_without_a_length_is_refused`,
  `the_disk_reserve_warning_is_logged_at_most_once_a_minute`.
- **Known:** a server clock set back makes `expires <= now + SESSION` fail once, so every device
  signs in again once; harmless.

## Amendment 2026-11-29: recovery sheet version 4, chunk IDs after a rotation, permissions on replace, held large transfers

Four changes to the sync crate after the deep security review of 2026-11-29 and its follow-up
check.

- **Recovery sheet version 4** (`hangar_drive_crypto::recovery::VersionedSheet`, wired in
  `links.rs`, `engine.rs` and `recovery.rs` of the sync crate):
  - **Format:** the sheet bytes keep the layout of version 3 with version byte `0x04`. The tag
    is HKDF-SHA256 of the code's entropy with the label `hangar-drive/v1/recovery-sheet-tag`
    over account ID, genesis anchor, server ID, origin, pin flag and pin. The origin is the
    server URL as the sign-in binds it (`session::base_url`), so a base path with or without
    its last `/` is one origin.
  - **Bound fields:** account ID, genesis anchor, server ID, origin and pin (or its absence).
    New sheets are version 4. `recover_account` checks the tag with the version the sheet
    carries (`VersionedSheet::verify`) right after the code is typed and answers `wrongSheet`
    before any request; only the checked fields are read afterwards. A server that moves to
    another address or certificate needs a new sheet.
  - **Version 3 stays readable** so that a sheet printed with 0.2.x still recovers its account.
    Its tag binds account and genesis anchor only. The remaining risk: whoever holds a backup of
    the server's database, an old sheet and the old code can run a mirror with the real log and
    server ID under a domain and certificate of their own. The engine reports the version a
    recovery started from (`EngineCore::recovery_sheet_needs_reprint`); a reminder to print a
    new sheet follows in the window.
  - The sentence "Server URL, server ID and pin are not bound" of the amendment "recovery link
    bound to the code" (2026-11-26) holds for version 3 sheets only.
  - **Limits of version 3, as of 2026-12-02** (security review before 0.2.2, low finding;
    from the code, nothing decided yet):
    - **No end of acceptance.** `VersionedSheet::decode` reads version 3 with no date, app
      version or account condition (`SheetVersion::from_byte`,
      `crates/hangar-drive-crypto/src/recovery.rs`), and a recovery from it goes through
      (`a_version_3_sheet_still_recovers_and_asks_for_a_reprint` in
      `crates/hangar-drive-sync/tests/engine.rs`). The mirror attack above therefore stays
      possible for as long as an old sheet and its code exist. Ending the acceptance (for
      example after a release that has asked every account for a new sheet for long enough) is
      still to be planned; until then a version 3 sheet is only reported, never refused.
    - **The window does not tell the versions apart.** `InspectedLink` (`src/backend/types.ts`)
      carries host, account and pin flag, no sheet version, and the recovery screen shows the
      host of either version in the same small help line (`recover.linkOk`, "Gefunden:
      {host}", `src/setup/RecoverFlow.tsx`). With a version 3 sheet the host is the only thing
      that tells the real server from a mirror, and nothing checks it but the person: showing
      the server address prominently for version 3 (and saying that this sheet does not vouch
      for it) is still to be built.
    - **The reminder reaches only the issuing device.** `oldSheet` comes only from the device
      that issued the current code (section "Recovery sheet reminder" below); a device that
      joined later reminds periodically, without saying that the sheet is an old one.
    - **Who can use the gap:** as above, someone who holds a copy of the server's database and
      can make the person recover on a mirror with an old sheet; the recovery then runs on the
      mirror, and the real server never sees the lost device removed.
- **Chunk IDs after a rotation** (`folder.rs`, `chunker.rs`):
  - A changed file and a join are always hashed under the newest generation. Whether the bytes
    are still those of the previous version (or of the remote file) is told locally from the
    same read, under that version's generation (`HashJob::compare`); those IDs never leave the
    device. One read per changed file instead of two.
  - An upload never asks the server about chunk IDs of a content whose chunk list names an
    older generation unless a commit named that content (`FolderSync::stale_contents`): such a
    content (an edit made offline before this device learnt of the rotation) is hashed again
    under the writable generation. Asking would hand the server, and a removed device that knows
    the older keys, an ID to check guesses of the content against.
  - **Committed marker:** the store notes the contents a commit named (`Store::mark_committed`,
    table `committed` of the index): the contents of new manifests once their commit is in, and
    every content with a generation that a decoded commit names, and the contents an undo puts
    back (they were in the remote tree). Restoring an old version, restoring items or the
    folder, and undoing an action stay possible after a rotation on the device that hashed the
    content, also with an index written before the notes existed (a restore reads the old commit
    first, an undo notes its own contents). The notes cost no measurable time: the download of
    5000 files took 10751 ms with them and 10985 ms without (`perf_paths`, release, run alone).
    The table is added without a schema version bump, so an older build still opens the index;
    chunk lists keep their generation (the scan's comparison and `mark_rehash` need it).
  - **Cost:** a content hashed under an older generation and never committed goes up again in
    full under the new one after a rotation.
- **Permissions on replace** (`localfs.rs`, `localfs/unix.rs`, `localfs/windows.rs`): a file
  another device's version replaces keeps the permissions the person gave it here; a new file
  gets the defaults.
  - **Unix:** the permission bits `mode & 0o777`, never setuid, setgid or sticky; the execute
    flag follows the version (`0o100` set, or every execute bit cleared). Owner and group of the
    file are not carried over. Before the new file becomes visible it gets the old bits as read
    from the name, limited to the defaults it was made with; the exact bits follow through its
    still open handle once the file moved aside by the exchange proves to be the one checked
    (its file ID, read in the same stat as its mode). Without a known file ID, or with a file
    swapped in after the check, the new file gets nothing wider than the defaults.
  - **Windows:** the DACL of the old file when it is one the person set: automatic inheritance
    on and an entry of its own. A DACL of inherited entries only, or of a file this app made
    by handle (no automatic inheritance, no inherited flags), is left alone; a NULL DACL is
    never copied. It is read and written as stored (`GetKernelObjectSecurity`,
    `SetKernelObjectSecurity`), through the handle of the old file after it was moved aside and
    only when that handle's file ID is the one the replace checked, so a file swapped in after
    the check gives the new file neither rights nor its creation time and attributes; without a
    known file ID nothing is copied. The new file is opened with `WRITE_DAC`, which its
    creator holds. A DACL that cannot be kept does not stop the replace; it is counted
    (`localfs::permissions_not_kept`) without a path, for the shell to log.
- **Held large transfers** (`ports.rs`, `folder.rs`, `engine.rs`; UX 9, point 6): through the
  port `TransferConditions` (`hold_large`, reasons `MeteredNetwork` and `EnergySaver`; the
  default `NeverHold`) files larger than `LARGE_TRANSFER_BYTES` (50 MiB) wait before they start
  to go up (the scan keeps the known version) or come down (the apply step leaves the item for
  a later round). They count in `SyncSummary::waiting_metered`, with the reason in
  `EngineCore::transfer_hold`, and not as work under way: `pending_files` and `bytes_left` leave
  them out, so a folder with only held files left shows as up to date with the line about the
  held files. "Sync now" (`release_held_transfers`) lets them go until a pass ends without
  further work; then they hold again. Small files and metadata always go. Limits: transfers
  under way are never stopped (a started hash, a download in parts, an upload already
  planned), and a join that the synced or the remote tree needs is hashed in any case.

## Amendment 2026-11-29: last seen per device

UX concept 10.1 shows each device's last contact ("zuletzt vor ...") and, after 90 days, the
hint "Lange nicht gesehen". Before this amendment the server kept no such time, so the engine's
`Device::last_seen` was always empty.

- **What the server keeps** (`server/migrations/0007_device_seen.sql`, `service/devices.rs`):
  one row per device of an account (account and device ID, as in `sessions`) with the start of
  the UTC hour of the device's last call that passed the session check, its scope and its rate
  limits. A sign-in alone does not count. No address, no user agent, no exact time.
- **Write load:** the session check reads the stored hour in the query it makes anyway (a
  `LEFT JOIN` on the table's primary key). Only a call in a later hour than the stored one
  starts a write, which runs beside the call in the writer queue, so the call never waits for
  it; while it is under way, further calls of the same device start none, and the statement
  changes the row only to a later hour. That is at most one write per device and hour. Test
  `a_device_is_written_at_most_once_an_hour` (`server/tests/device_seen.rs`).
- **Route:** `GET /api/v1/account/devices` (`ApiCall::GetDevices`, reply `DevicesSeen` of
  `hangar-drive-protocol`), only for a regular device's session and only for the session's own
  account, which comes from the session alone; the route takes no account or device. It lists
  only devices the verified log lists as current, with `last_seen_ms` a multiple of
  `LAST_SEEN_PRECISION_MS` (one hour). Rate limits as for the other account calls (per token,
  per device). Recovery sessions are refused.
- **Removed devices:** the removal deletes the row in its own transaction. A write already
  under way inserts only while the call's session still exists, and the removal deletes the
  sessions in the same transaction, so no row comes back. The row goes with its account
  (`ON DELETE CASCADE`).
- **Trust:** only the display depends on it, as for the conflict marker in section 3. No sync,
  retention, removal or recovery rule reads it. A malicious server can only suppress the hint
  about a device not seen for long (by reporting a recent time) or show it falsely (by reporting
  an old one or none); it learns nothing from it that its own request handling does not already
  show it, and the person decides about removing a device in any case.
- **Rounding:** one hour is enough for "zuletzt vor ..." beyond the first hour and for a 90 day
  hint, and keeps the stored data, its copies in backups and the write load small. The app words
  a time within the current hour without minutes, since the server never knows them.

## Amendment 2026-11-29: held transfers wired, last seen in the app, recovery sheet reminder

The app shell now feeds the hold for large transfers, the device list shows the server's last
seen times, and the engine knows which recovery sheet this device printed.

- **Held transfers in the shell** (`src-tauri/src/conditions.rs`, `upkeep.rs`, `state.rs`,
  `lib.rs`):
  - The `ConditionsMonitor` starts once at app start and lives in the app state. Its
    `ConditionsWatch` implements `TransferConditions` by the rule `large_transfers`: a metered
    network gives `MeteredNetwork`, battery with the energy saver gives `EnergySaver`, anything
    else (battery alone, unknown, offline) holds nothing. It is set on the engine in the opener,
    before the first pass. The shell's threshold is the engine's `LARGE_TRANSFER_BYTES`.
  - A thread of the shell (`upkeep`) waits for changes of the conditions and nudges the engine
    only when large transfers switch between going and waiting, so held files start at once.
  - "Sync now" (window and tray) lets held files go: `Shell::sync_now` sets a flag that the
    nudge's engine call takes (`release_held_transfers`, then the pass). A click while a nudge
    still waits gets a call of its own, so the release is never lost.
  - `SyncSummary::waiting_reason` (`waitingReason`) names the reason of the held files, `None`
    while none waits.
  - When the power source or battery saver notification cannot be registered, the conditions
    thread reads `GetSystemPowerStatus` every 60 s (`poll_plan`, `Deadlines`); the 24H2 energy
    saver keeps the value of its own notification. The network cost is polled as before when
    its event cannot be registered.
  - The same thread reads `localfs::permissions_not_kept` at least once a minute and logs a
    rise with the count only, never a path.
- **Last seen in the client** (`http.rs`, `engine.rs`, `memory.rs`):
  - `ServerApi::devices_seen` reads `GET /api/v1/account/devices` with the device session; a
    `401` signs in again, and the `not_found` of an older server without the route reads as no
    times. The default of the trait has none.
  - `list_devices` reads the times at most once an hour, after a failed read again after 5
    minutes, only while the server answers and never during a setup or a recovery; a failed
    read keeps the last answer. A clock set back does not postpone the next read beyond an
    hour. `device_list` gives the list without a call and serves every
    other path (rename, remove, disconnect, pairing, recovery).
  - This device shows its own clock, never the server's time for it. A time in the future is
    shown as now. Only devices the verified log lists as current get a time; the recovery
    device is never listed (UX 10.1).
  - `DeviceList::not_seen_for_long` names the other devices with a time at least
    `not_seen_days` days ago, for a calm hint; `not_seen_days = min(RETENTION_DAYS, 30)`, 30
    today. A device away longer than the retention window has missed versions and deleted
    items the server no longer keeps, and a lost device keeps its keys until it is removed. A
    device without a time is never in the list.
  - This replaces the 90 days of UX 10.1 and of the amendment "last seen per device": after 90
    days a device has long since missed what the server dropped after 30, so the hint would come
    too late to help. UX 10.1 now names 30 days; the hour rounding is fine for either.
  - As in the amendment "last seen per device": only the display reads it. No sync, retention,
    removal or recovery rule does.
- **Recovery sheet reminder** (`reminder.rs`, `engine.rs`, `src-tauri/src/settings.rs`):
  - The engine notes per account the recovery device whose code it issued with a version 4
    sheet (`sheet_v4`): at the setup, at a confirmed renewal and at the end of a recovery.
  - Only the device that issued the current code reports `oldSheet`: it issued it without the
    note, so before version 4. A device that joined later cannot know the sheet and reminds
    only periodically.
  - The pure rule (`reminder::recovery_reminder`): never in the first 7 days after this device
    joined the account; an old sheet is due, and "I still have it" quiets it for 30 days only,
    since its gap stays until a new sheet is printed; otherwise due 182 days after the later of
    the code's creation (from the log) and the last "I still have it". A last confirmation in
    the future counts as none.
  - The time of the last confirmation is kept by the shell in its settings
    (`recovery_reminded_ms`), so per device. Commands `get_recovery_reminder` and
    `confirm_recovery_reminder`; "print again" is the existing `renew_recovery_code`.

## Amendment 2026-11-29: recent changes per folder

The board asked for a list of a folder's recent changes with device and time, and for deleted
files that come back with one click. Most of it was there: the timeline (UX 9.1) lists sessions
with counts, the tree of an entry compares it with now, and the trash (UX 9.3) restores deleted
files at their old place. What the person could not see is **which file** changed in a session
and how: the timeline says "3 Dateien geändert" without names, the tree compares with now
rather than with the state before, and the activity list of the main window is this device's
memory of the running session only, for all folders together.

- **One more view on the same history** (`changes.rs`, `EngineCore::get_changes`,
  `api::ChangePage`): no new store, no new record, no server change. The engine walks the heads
  of the folder's timeline (side commits left out, as in the timeline and the trash) newest
  first and compares each head's tree with the tree of the head before it. Every difference is
  one row: a file added, changed (its content), deleted, renamed or moved, and a directory
  renamed or moved. Added and deleted directories give no row of their own; their files do.
  A change of the modification time, the execute flag or the conflict link alone gives no row,
  so the list names only what the person can see in the file. The oldest known head has no
  predecessor and gives no rows: it would list the whole folder as new.
- **Moved and renamed at once:** the row stays `moved` with the old parent in `from`, and
  `from_name` carries the old name, set only when the name changed too. A kind of its own
  (`movedRenamed`) was weighed and rejected: it would still need both the old parent and the old
  name, so `from` would hold two things or a second field would be needed anyway, and the kinds
  would no longer each mean one thing (another parent, another name).
- **Who and when:** the head's writer and `seen_at_ms`, as in the timeline. A side commit and
  its merge come from the same device in one call, so the merge's writer is the right name. The
  name comes from the verified device list of the account log (`current_devices` with
  `device_display_name`), now one helper for the timeline, the trash and this list; a device no
  longer in the log has no name, and the window says "unbekanntes Gerät".
- **Bounded and paged:** a page holds at most `changes::PAGE.rows` (100) rows and compares at
  most `changes::PAGE.pairs` (20) pairs of heads, so one call decodes at most 21 trees however quiet the
  history is. The cursor names the newer head of the pair it stopped in and how many of that
  pair's rows were sent (`<commit hex>:<count>`); the rows of a pair are sorted by path, then
  item ID, so the next page continues exactly. Heads that arrive meanwhile do not move the
  cursor. A cursor whose head is no longer in the timeline, or that does not parse, is refused
  (`invalid`). A pair whose tree the server no longer holds is counted (`expired_count`) and
  skipped; an offline error ends the call, so the window shows the error instead of "expired".
- **Restoring takes the existing paths, nothing parallel:**
  - A deleted file that is still gone carries `trash_id`, the trash's own item ID
    (`<commit before the delete>:<item>`), and its "Wiederherstellen" calls `restoreTrash`. That
    runs `FolderSync::restore_items`: the current state is pulled first, an item that is back
    already stays as it is, a name now held by another file gives the `(restored <date>)` name,
    the restore is a new commit with an undo token, and the budget, quota and expiry answers are
    those of the trash. A deleted file that is back has no `trash_id` and no button.
  - A changed file carries `before_id`, the timeline entry before the change. "Frühere Fassung"
    opens the versions tab on that entry, where `restoreFile` with its rules (UX 9.2) brings the
    old content back; the list itself never replaces a file.
- **Why not more:** the history of one file stays the timeline's filter: since 2026-12-02
  `getTimeline` with a `path` runs `EngineCore::get_file_timeline`, which keeps of the folder's
  newest 500 entries (`TIMELINE_LIMIT`) only those whose tree holds a file at that path with
  content the next older entry does not hold there (`holds_new_file_version` in
  `crates/hangar-drive-sync/src/engine.rs`; entries that changed only other files or deleted
  this one are left out, an expired entry only counts as expired; tests
  `the_history_of_one_file_lists_only_its_own_versions` and, for the command,
  `the_timeline_of_one_file_lists_only_its_entries` in `src-tauri/src/commands.rs`). Since
  2026-12-03 the file test comes first and the change counts (`diff_counts`) are computed only
  for the entries kept (`entry_view`, test
  `the_history_of_one_file_counts_only_the_entries_it_keeps`), so the filter no longer compares
  up to 500 pairs of whole trees to show a handful. `expired_count` stays the folder's count in
  the file view too: an expired entry has no tree left that could tell whether it touched the
  file, so "older versions are no longer available" may overstate there but never hides one.
  Before that the shell ignored `path` and the filtered view showed every entry of the folder. The path decides, as in a restore: after a
  rename the list starts at the entry that brought the new name, and the versions under the
  old name are only in the folder's full list. A persistent activity log was rejected: it would
  be a second record of the same facts that can disagree with the history, and unlike the
  history it would be neither signed nor verified.
- **Command:** `get_changes(folder_id, cursor)`, granted in the main window's capability like
  every other command.

## Amendment 2026-11-30: generated directories excluded per device

Builds the first item of the amendment "three non-goals narrowed by the owner". It **reduces,
not closes,** the HIGH finding of the deep security review that a synced working copy shares
`node_modules/` and `target/` with every device of the account (one compromised device swaps a
package or a compiled library there, and the next build on another device runs it). The owner
decided that exclusions hold per device, not for the account. Code in
`crates/hangar-drive-sync/src/exclusions.rs`, `ignored.rs`, `planner.rs`, `folder.rs`,
`engine.rs` and `index.rs`; shell commands `list_exclusions`, `count_generated`,
`answer_generated`, `include_excluded` (with a native question, `confirm::include_excluded`);
window `src/main/BannerArea.tsx` (`generated`) and `src/main/FolderDialogs.tsx`
(`GeneratedDialog`, `ExcludedDialog`).

**What stays open of the finding.** An excluded directory no longer takes another device's
files, but a working copy still runs what it syncs: `package.json` scripts, `build.rs`,
`.cargo/config.toml`, a `Makefile`, `.vscode/tasks.json` and the sources themselves come from
every device of the account. A `node_modules` the folder synced already keeps taking another
device's packages until the person answers, and a directory without a signal is never found. A
finished `.venv` another device puts into a project is synced like any directory, and tools
that pick an environment up by itself (editors, `uv`, `poetry`) then run its interpreter and its
`.pth` files here.
**Recommendation, beyond the release:** build and release from clones outside every sync root
(ADR 0002, "Release clone outside of every sync root", generalised); treat a synced working copy
as content, not as a place to build from.

### Detection: only clear signals

- A directory that holds a regular file `CACHEDIR.TAG` starting with the standard signature
  `Signature: 8a477f597d28d172789f06886806bc55` (<https://bford.info/cachedir/>; Cargo writes it
  into every `target`, checked on this repository's own `target/CACHEDIR.TAG`). A file of that
  name without the signature is no signal.
- A `node_modules` whose parent holds a regular file `package.json` (npm, pnpm, Yarn).
- A virtual environment (`exclusions::python_env`): a regular file `pyvenv.cfg` (PEP 405), a `bin`
  or `Scripts` directory, a `lib` or `Lib` directory, and nothing but the entries such an
  environment holds (`PYTHON_ENV_ENTRIES`). `pyvenv.cfg` alone is no signal: `python -m venv .`
  in a project puts it next to the project's own sources, which must keep syncing.
- Not `build`, `dist`, `out` or `__pycache__`: people keep real work under the first three, and
  the last exists once per package. The rules are one pure function (`exclusions::detect`) with
  its own tests.
- **A signal from another device is no signal** (security review M1). In a directory the folder
  synced already, a `CACHEDIR.TAG` or a `pyvenv.cfg` counts only when it is this disk's own work
  (new or changed here since the last sync); one that came down unchanged could make a real
  working directory look generated, and a hostile device must not get it left out here by one
  click. A directory that came down from another device is looked at after the apply
  (`note_generated_arrivals`) only as a `node_modules` next to a `package.json`: nobody keeps real
  work under that name, and leaving it out costs nothing. Considered: showing such findings with
  a warning; rejected, since a warning next to a convenient button is clicked through.
- **Known to the server counts as synced only while the index is new** (security re-checks
  N-new-3 and M-new-2). `FolderMeta::fresh_index` is set when a folder's index is made here (a
  folder added or joined, a reset device, a restored index; `serde(default)`, so no further
  schema change is needed) and cleared once a round brought the disk to a plan that knew the
  server's head. While it is set, a directory the server's tree holds counts as synced, and its
  signal as come from there when this disk has not changed it, or, unknown to the local tree, has
  the size and the time of the server's file. The scan of a new index runs before its first pull,
  so after that round the open findings are checked against the pulled tree
  (`recheck_findings_against_remote`): one by a server-held signal is taken as kept, and one that
  was held is read by the next scan as an ordinary directory. **Afterwards the synced tree alone
  decides, and a held finding is never freed:** otherwise a compromised device that uploads a
  `pyvenv.cfg` and a `.pth` file at the path of an environment the person just made here would
  have the question dropped, the local environment uploaded and its `.pth` file (which Python
  runs) written into it; and two devices' own environments in one project were merged silently.
  A signal compares by content and size with the synced version, not by its time: a join keeps
  the server's metadata, so the local and the synced row of one file can differ in their time
  alone.
- **A `target` synced before this version.** Considered: taking a synced tag as own work when the
  last change to it came from this device. Rejected: the commits name a device per commit, not
  per item, so finding the last writer of one file means decoding the trees of the history in
  every scan, and a hostile device that rewrites the tag in the same commit as this device's own
  change would still pass. Instead such a `target` is not asked about until its tag is written
  here again (after `cargo clean`, or a deleted `target`); the release notes of 0.2.2 say so in
  twelve languages (`src/changelog.json`).
- Nothing below a finding, an exclusion or a directory the person keeps is looked at.
  A kept or open place stops counting for this as soon as another directory stands where the one
  above it was (another file ID).
- **An answer stays with its project.** A directory without a known file ID is judged by the item
  at its path. If the identification of that scan finds that item moved away and the directory
  above the finding is new (a project renamed, a new one under the old name at once), the
  finding is held for its own answer and leaves the scan before anything is hashed (2026-12-25).

### The question: once per finding, calm, and never more than is shown

- One quiet banner per folder (`Warning::Generated`, after "names", never raises the tray).
  **The banner answers only what it names in full** (M1): up to three findings it names and
  answers with "Ausnehmen" or "Weiter synchronisieren". From the fourth on it names three and has
  only "Ansehen", which opens the list: every directory with its path, its kind and the files
  below it on this disk (counted to 100,000, `COUNT_LIMIT`), each with its own two buttons, and
  "Alle ausnehmen" below the whole list, where everything it answers is in view. Once everything
  is answered the dialog stays and says "Alles beantwortet." under the last answer's line:
  closing by itself would take the place away under the cursor and the screen reader's focus.
- **The list never waits for the engine** (2026-11-30, after the owner's report that "Ansehen"
  took very long while the engine hashed a 163 GB `target`): the engine thread answers commands
  only between slices of work, and the count used to walk up to 200,000 entries on it. Now the
  rows come from the warning in the snapshot at once; the counts follow from `countGenerated`,
  whose engine call only hands out a `FileCountJob` (the tree's counts, the paths to list and a
  read-only `DirLister` of the root, a clone of `LocalFs` that shares its directory IDs, L1); the
  shell runs the walk on a blocking thread, one count at a time. A count stops before its next
  listing once its folder is stopped, removed or moved (`CountStop`). An answered row leaves at
  once and comes back with the error if the answer fails or the list is full.
- **The count is bounded** (security re-check N-new-1): a finding the local tree holds is counted
  from the tree, without collecting it, up to `COUNT_LIMIT` files and `COUNT_BUDGET` items
  visited; one that waits is listed at most `COUNT_DEPTH` = 64 levels deep, every entry read
  (directory or file) takes one from a budget of `COUNT_BUDGET` = 200,000 shared by all findings
  of one call, and every listing as many as the directories it opens from the root; counts run
  one at a time, a second waits for the first. A finding not counted to the end shows its kind
  alone. No count is kept: each opening of the list counts anew, so it
  never shows an old number after a change below the directory (security re-check N-new-4).
- The window passes the ids it showed; an id the engine does not hold open answers nothing, so
  the window can never exclude a directory the scan did not find. At most 64 open findings per
  folder (`MAX_OPEN`).
- **A new finding waits for the answer** (`Finding::held`), so a fresh `node_modules` of tens of
  thousands of files does not upload while the question is open. **A finding the folder synced
  already keeps syncing** until the answer: silently stopping what synced before would be a change
  the person did not choose.
- "Weiter synchronisieren" is remembered (`kept`, at most `MAX_KEPT` = 1024; past it the first in
  their order is forgotten, which only means it may be asked about again).
- **Full list** (N2): at most `MAX_EXCLUDED` = 1024 exclusions per folder. An answer that would
  pass it changes nothing, the findings stay open and are never taken as kept, and the window says
  so (`GeneratedAnswer::Full`, `generated.full` in twelve languages).

### Where the rule lives: this device's index only, behind a schema version

- `FolderMeta::exclusions` in the local index (`excluded`, `open`, `kept`), never in a commit, a
  folder record, the protocol or the shell's settings. No other device learns of it and none
  changes what it syncs. A rule for the whole account would change the folder records and stays
  open.
- **Version gate (M2):** the index moves to schema version 2 (`index::SCHEMA_VERSION`, no table
  change). An app of version 0.2 would otherwise read the folder metadata without the unknown
  field, scan an excluded directory as new content and upload it, or delete what it holds. It
  refuses a version 2 index with "the index has schema version 2", so a downgrade asks the person
  to reset the device instead of acting on half a rule. Tested in
  `index::tests::version_one_migrates_to_two_and_an_older_app_refuses_two`.
- **A place, not a path:** an exclusion names its directory by the item ID of the directory that
  holds it and its own name (`Place`), so a project renamed here or on another device keeps its
  `node_modules` excluded; names are compared with the case keys of the name policy. A join gives
  the local items the server's IDs: the folder takes the plan's rekeys over, and the plan itself
  resolves the rule under the new IDs as well (`Excluded::rekeyed`, N3), and an item the folder
  now carries for an excluded directory leaves the cannot-sync list. A rename seen within one scan
  is caught after the items are identified, before anything is hashed.
- **Its last path** (`Exclusion::path`) stands in while no tree holds the directory above it:
  another device deleted the project, the excluded directory stays on this disk, and what is left
  around it must not come back as new content. A directory made again at that place takes the
  exclusion only while a generated directory of its kind is still there (N1,
  `generated_on_disk`); otherwise the rule is not bound. **The 30 days (`DANGLING_MS`) run only
  once nothing lies at the last path** (security re-check M-new-1): what another device's delete
  of the project left here (`web/node_modules` without its `package.json`) has no signal any
  more, and dropping its rule after the time would have the next full scan upload all of it as
  new content. It stays covered as long as the directory is there.

### What happens to content already on the server: nothing

An excluded directory is an ignored entry exactly like `.git` (amendment "Git repositories are
never synced"), with the same code (`crate::ignored` takes the folder's rule next to the built-in
list):

- The scan never adds it, the watcher's reports below it start no round, the executor refuses
  every operation on or below it (`FsDisk::refuse`), "keep this version" of a conflict refuses
  it, and the views (in sync, files and bytes left, history, trash, restore counts) leave it out.
- The server's items under it are carried over unchanged: excluding a synced directory, or
  deleting it on this disk afterwards (`rm -rf node_modules`), never goes out as a delete, and
  another device's changes in it never reach this disk. Deleting it on the other devices was
  rejected: the owner's other machines need their packages, and a delete that one device's local
  choice spreads to all is what section 5 guards against.
- **Restore and undo** (H3) publish the server's current subtree of an excluded directory in
  place of their own, as for `.git` (`ignored::carry_ignored`): an older version of it never
  comes back through the history, and the current one is never dropped by it.
- It leaves the server only with the directory above it, when the person deletes that (the whole
  project) on any device, as for `.git`.
- A file another device moves into the excluded directory leaves this disk like an incoming
  delete (recycle bin or quarantine); local work in it stays as a copy (the `.git` rule M1).
- **The base learns nothing this disk never had.** Carried items keep the base version this
  device last had: if the base took the server's newer version, a delete of the project here
  would take along what another device wrote there meanwhile (fault simulation, seed 11). Two
  consequences in `apply_plan`: a directory of carried items that the target drops stays in the
  base while a carried entry below it stays (seed 1), and a base item the target moves into an
  ignored entry while this disk does not hold it leaves the base (seed 24).

### Taking it back

"Wieder synchronisieren" in the folder's list ("{count} ausgenommene Ordner" in the row menu)
removes the exclusion, remembers the place as kept, and makes the base forget the server's items
below it. The next merge meets them and the disk's entries as new on both sides, the way a join
does: equal files once, directories merged by name, a file that differs kept as a conflict copy.
Nothing on this disk or on the server is deleted for it. **When entries meet on both sides**
(H1, security re-check N-new-2: the server holds an entry below it at a path where this disk holds
one too, a file on either side; equal size and time say nothing about the content, and a file
against a directory is a change of type; `FolderSync::include_conflicts`, an upper bound of the
copies), the shell asks natively first and names how many (`excluded.includeAsk`,
`excluded.includeCopies`); "no" changes nothing. Without such entries it asks nothing. **The
answer is bound to the question:** the preview carries the server's head and the count
(`IncludePreview`), and the engine refuses the call when the head moved since or more entries now
meet than the question named (`preview_still_holds`).

### Tests

- `exclusions.rs`: detection only on clear signals; the layout of a virtual environment and a
  project made in place; the rule by place across renames, case and the rekeys of a join;
  answers only for known findings; a full list leaves the finding open and never kept; kept
  places bounded; the last path, binding only with a signal, and the 30 days; `covers` with case
  keys computed once per component; metadata written before the change.
- `index.rs`: version 1 migrates to 2, an app that knows version 1 refuses 2.
- `ignored.rs`: an excluded place is ignored like `.git` and never reads as a delete.
- `planner.rs`: an old ID back at the server's place takes its name from a newer entry.
- `tests/exclusions.rs` (two devices), besides the earlier ones: a cache tag or a `pyvenv.cfg`
  another device puts into a synced working directory is never proposed, the same tag made here
  is; `python -m venv .` in a project is no finding; a join with a held `node_modules` carries
  the server's packages and leaves nothing in cannot-sync (the counter check without
  `Excluded::rekeyed` and the cleanup passed as well: the folder's own rekeys before the apply
  already resolved the rule there, so the planner change only keeps the plan's own output
  consistent); what another device's delete left here stays excluded and is never uploaded, also
  two months on (a counter check without the M-new-1 change fails it); after a new index a tag
  the server holds is not proposed (fails without the recheck); syncing again counts every entry
  on both sides, also of equal size, and a change of type; the count of a finding is bounded,
  kept until the next scan and dropped with a change below it; an environment held here stays
  held when another device uploads one with a `.pth` file at its path, nothing of either side
  crosses (fails without the M-new-2 change: the question was dropped); two devices' own
  environments in one project are never merged (passes with and without it, since neither
  uploads anything while held: it guards the behaviour, not the fault).
- `engine.rs`: an answer to sync again is bound to the head and the count it was asked about.
- Fault simulation (`tests/simulation.rs`): `seeded_simulation_with_an_excluded_directory` and
  its fault run, 500 seeds green.

### Open points

- **Kept twice rather than lost:** a file the excluding device changes while another device
  moves it into the excluded directory stays here as a copy, and the moved one may carry the
  change too (as for `.git`). The fault simulation allows exactly that duplicate.
- **Found by signal, not by tool:** a dependency directory under another name, or a cache
  without a tag, is not found; neither is a `target` synced before this version until its tag is
  written here again (in the release notes of 0.2.2).
- **Files on demand, stage 1** can use the same rule with a place the person picks; the window
  can only answer findings today, by design.
- `[UNVERIFIED]` whether every Poetry, pipenv and uv environment has exactly the venv layout;
  conda environments have no `pyvenv.cfg` and are not found.
- **A new index trusts the server's tree for one round:** a hostile device that uploaded a signal
  with the size and the time of this disk's file before the reset could still have that finding
  taken as kept. The window is the first round of a new index only.

### Amended 2026-12-18: an absence that is no delete

The fault simulation with an excluded directory found two ways in which a file this disk never
held read as deleted by its person, and the delete went out to every device:

- **Moved out of the excluded directory by another device** (seed 377). The synced tree still
  named the files, ignored at their old place. Once their directory had come down at the new
  place, they were ignored no more, and any wait before their own download (a full disk, several
  rounds, a crash) made them a local delete. They now leave the synced tree, stored, before the
  apply (`ignored::leaving_ignored`) and come down as new files.
- **A crash between a file's index row and its landing** (seed 383). The row is stored ahead of
  the write. When the next scan could not read the directory, it kept the row as if the file
  were there. Below an unreadable directory such rows now count as the synced tree has them, or
  not at all (`FolderSync::unlanded`, `BuildRequest::unlanded`).

Tests: `a_package_moved_out_of_an_excluded_directory_is_never_deleted_while_it_comes_down`,
`a_file_that_never_landed_is_not_deleted_with_its_directory` and
`a_version_that_never_landed_is_not_taken_back_by_the_old_one`.

### Amended 2026-12-22: a directory that moved, and a file that could not be read

Two more ways to lose files, both found by the fault simulation:

- **A project renamed or moved on this device** (seed 2377). A `node_modules` the folder syncs
  was looked up in the synced tree by its new path only, counted as new and was left out of the
  scan until an answer. The answer was given already (or the question open without a hold), so no
  rule covered it, and its absence went out as a delete to every device. The scan now knows a
  directory by its item, through its file ID (`Detection::item_at`); one moved into another
  project on its own keeps syncing too, and the question comes for its new place. A signal file
  from another device stays known as such even when the move happened while a scan read the
  directory and the local tree lost it: the synced tree then tells (`signal_from_sync`).
  Limits: without file IDs a renamed project is still a delete at the old place and a question
  at the new one; on a Unix file system without birth times a new `node_modules` can inherit the
  ID of a deleted directory and then syncs without a question, which loses nothing.
- **An edit in the scan after a crash** (seed 3522). A file that changed while the scan hashed it,
  or was locked, kept the version of its row. After a crash that row can name a version that
  never landed (see seed 383 above): it then counted as synced, and the edit went out over the
  other device's version without a conflict copy. Such a file now counts as the synced tree has
  it until a scan has read it (`identify::landed_version`, also used by `FolderSync::unlanded`).

Tests: `renaming_a_project_whose_packages_sync_deletes_nothing`,
`moving_synced_packages_to_another_project_deletes_nothing`,
`packages_made_again_in_a_renamed_project_keep_their_answer`,
`a_signal_from_another_device_is_not_proposed_after_a_rename`,
`a_signal_from_another_device_is_not_proposed_after_a_move_during_the_scan` and
`a_version_that_never_landed_is_not_edited_away`.

### Amended 2026-12-22: what a deleted project leaves behind

The fault simulation with an excluded directory also found folders that never settled and
contents kept twice:

- **A left-over directory holds a name** (seeds 2135, 3106, 3680, 4317). When another device
  deletes a project, this one keeps the directory around its excluded `node_modules`. That
  directory is on no tree, so no merge ever renamed it, and an item that takes its name failed in
  every round. It now gets a conflict name on this device (`FolderSync::make_way`): the
  exclusions below it are stored for the new place before the rename and for the old one until
  after it, so a crash in between uploads nothing. If a rule of the ignore file covers the
  content, the directory stays and the item is marked "cannot sync". If a program holds a file in
  it, the item waits as for a locked file. An item marked only because its name was taken is
  tried again once the name is free (`FolderSync::retry_freed_names`).
- **The exclusion follows its directory.** An exclusion was found by its project only; with the
  project gone, a move of the left-over directory or of one above it would have uploaded the
  packages. It now also keeps the items above it (`Exclusion::above`) and the file ID of the
  directory itself (`Exclusion::dir_id`). The ID is dropped once a full scan misses a directory
  that was missing before, because a file system may give it to a new directory.
- **A file moved into a directory that leaves** (seed 1538) keeps its item, so the merge no
  longer keeps it a second time.
- **A commit whose reply was lost** (seeds 2156 and 3693). Only intermediate commits recorded
  what they bring in sync; now every commit does (`InFlightRec`, with limits on the number of
  records and items). The next merge no longer takes this device's own upload for news.

Seed 4424 was the test's check: a content kept twice by design that the person then moved on.

Limits: an excluded directory that the person renames itself (`node_modules` to `packages`)
syncs like any other. A left-over directory taken out of the folder is still excluded when it
comes back to its old place within 30 days (`DANGLING_MS`). At another place it counts as new once
a full scan has dropped its file ID, and without file IDs so does one that moves: its packages go
up from there, without a question if no project is around them; nothing is deleted. An exclusion
stored by an older version follows a directory above that was renamed while the app was closed.

A power loss between storing the exclusions and the rename loses nothing: the index runs with
`synchronous = NORMAL`, so the save can be missing while the disk has the rename. The scan then
finds the directory at its new name by its file ID, as if the person had moved it. Without file
IDs its packages go up under the new name.

Tests: `a_file_takes_the_name_a_left_over_directory_holds`,
`a_name_that_is_free_again_is_no_reason_to_give_a_file_up`,
`a_left_over_directory_a_path_rule_covers_never_makes_way`,
`a_left_over_directory_in_use_makes_the_file_wait`,
`a_crash_while_a_left_over_directory_makes_way_uploads_nothing`,
`a_power_loss_while_a_left_over_directory_makes_way_uploads_nothing`,
`the_limits_of_a_left_over_directory_that_moves_lose_nothing`,
`a_left_over_directory_the_person_moves_stays_out`,
`a_left_over_directory_moved_during_a_full_scan_stays_out`,
`a_new_directory_with_the_id_of_a_deleted_left_over_one_syncs`,
`a_file_moved_into_a_directory_that_leaves_is_kept_once` and
`a_commit_with_a_lost_reply_is_still_this_devices_own`.

### Amended 2026-12-22: made again below a renamed directory

- **The item at a path.** A scan looked an entry up by its path in the local tree, which knows
  the entries of a directory renamed since the last scan only at their old path. A file or
  directory made again there under its old name has another file ID, so it became a new item next
  to the old one, whose delete waits, and got a conflict name on every device. That hit packages
  installed anew and every file an editor replaces on saving. The scan now looks the name up in
  the item of the directory above (`identify`, `Detection::item_at`). Moves by file ID still come
  first, and an entry below the moved directory comes before one at the old path.
- **An answer given before the packages went up** holds for the directory made again as well
  (`Exclusions::keeps_syncing`). It was held for a question nobody asked, stayed out until the
  next full scan, and the folder reported "in sync".
- **Conflict copies keep their ID over all tries of a publish** (`KnownIds`,
  `FolderSync::known_ids`). While the server failed at every commit, each try gave them new IDs
  and stored another record: 1,200 rekeys after 30 tries with 40 files. A changed file still
  makes another record per edit.
- **A replaced file no scan could read yet** (security review, M1). Its new file ID was noted
  while the read waited: a locked file, a scan cut short. With the size and time of the old file
  it then counted as unchanged for good, and the folder reported "in sync". The ID now counts as
  known only once the content was read (`rebuild::build`).

Limits: without file IDs a rename is a delete and a new directory, as before. A project renamed
before its kept packages first went up, with a new project at once under the old name, lends that
one its answer: the new packages go up while their question is still open.

Tests: `packages_made_again_in_a_renamed_project_go_up_without_a_full_scan`,
`packages_kept_but_not_synced_yet_go_up_after_a_rename_without_a_full_scan`,
`a_file_replaced_in_a_renamed_directory_is_no_conflict`,
`a_replaced_file_that_could_not_be_read_is_read_later` and
`failed_tries_of_a_merge_do_not_pile_up_its_conflict_copies`.

## Amendment 2026-11-30: suspicious local changes

**Context.** The board asked for ransomware protection: detect many changes that suddenly look
encrypted, stop and ask, and reset a whole folder to an earlier time. An inventory of the code
before this amendment:

| Need | State before |
| --- | --- |
| Mass deletes on this device | held before they go out, asked (`deletes.*`, security review LOW 1, M3) |
| Mass deletes of another device | held on this disk, asked (amendment "incoming mass deletes") |
| Many replaced or dropped objects, any device | the server's burst signal pins the state before for 90 days and tells every device (section 5, "Anomaly pinning"; UX 9.4, `suspect.*`) |
| Reset a whole folder to an earlier time | `reset_folder`, "Undo a device" (`find_before_device`), reachable from the suspect dialog's step 3 |
| Many files rewritten in place on this device | **not held**: uploaded, then the server pins after the fact; every other device downloaded and applied the encrypted versions in the meantime |
| "Looks encrypted" | **none**: no check of the content at all |

So the server side and the restore path existed; the gap was this device: ransomware that
encrypts in place (or writes encrypted copies and deletes the originals below the delete
guard's threshold) reached the server and every other disk before anyone was asked. The
recovery from the pin then cost a restore on every device and the budget of the uploads.

**Options.**
1. A count of local modifications alone (like the delete guard). Rejected: a build, a `git
   checkout`, a photo tool rewriting metadata or a formatter rewrite hundreds of files honestly;
   the server's burst signal already covers "many changes" after the fact.
2. Entropy of the new content alone. Rejected: photos, videos, archives and Office files are
   random after their header; a library of them would ask on every edit.
3. **Old against new** (chosen): judge a changed file by what its previous name says it was. A
   name with a known signature or a text extension sets an expectation; the new bytes look
   encrypted only when they are random from the first byte (Shannon entropy of the first 4 KiB at
   least 7.5 bits per byte, at least 1 KiB sampled) and carry no known signature of any format.
4. Downloading the old version's first chunk to compare. Rejected: network work in the scan for
   every changed file; the old name already carries the expectation.

5. **Hold the whole round** for a minute after the newest file that looked encrypted (the first
   version of this amendment). Rejected: an attack slower than one file a minute published each
   file once its minute was over, so a slow attack put encrypted content on the server below the
   threshold; and every honest change of the folder waited with it.
6. **Hold each file on its own** (chosen, "variant A"): a file that looked encrypted is kept out
   of every publish for the whole window, while the rest of the folder syncs on. The server
   never receives such a version within the window, so "get the server's state back" needs
   nothing from the history.
7. Let the files go out and restore from the history (count published suspicious files, fetch
   the version before the first record from the timeline; "variant B"). Not needed: with 6 no
   suspicious version reaches the server within the window, and A was possible at every place
   (see the held deletes of originals below), so B was not built.

**Decision.**
- **The check** (`crate::shape`, pure): `looks_encrypted(old_name, sample)`. Expectations: ZIP
  (docx, xlsx, pptx, odt, zip, epub ...), compound file (doc, xls, ppt, msg), PDF, PNG, JPEG, GIF,
  RIFF, ISO media (`ftyp`: mp4, mov, heic; older QuickTime movies with `moov`, `mdat`, `wide`,
  `free` or `skip` first), 7z, RAR, gzip, PSD, TIFF and raw formats, BMP, FLAC, Ogg, Matroska,
  MP3, RTF, and some 50 text extensions. No database extension: an SQLCipher store is random
  from its first byte by design, and `.db` names many formats. A new version with any known
  signature is a format change, never "encrypted" (a document saved as PDF; an Office document
  protected by password, which becomes a compound file). An unknown extension is never judged.
- **No extra I/O** (conclusion): hashing reads the first chunk of every changed file anyway
  (`chunker::hash_file_from`); the sample (16 head bytes, length, entropy) comes from that
  buffer, one pass over at most 4 KiB with a 256 entry histogram. A paused hash keeps its sample
  (`PartialHash::sample`). The UI's responsiveness is untouched, since hashing already runs in
  the round's budget.
- **What is judged** (`folder::suspicious_verdicts`, after the hash step of the scan): a file of
  the synced tree whose content changed, against its synced name; and a new file whose name
  extends, by up to three extensions, the name of a synced file at the same place
  (`a.docx.locked` next to `a.docx`), whether that original is still on the disk or not. So
  ransomware that writes every encrypted copy first and deletes the originals later is judged
  at the first copy, before any copy could go out; no sample has to be kept for a later look.
  A new file is also judged against the synced or the server's file at its exact place when
  their content differs (security re-check H): after "download again" (`forget_disk`) the base
  is empty and every file on the disk is new, so a document encrypted in place meets the
  server's version at its place as a join and would otherwise go out as a conflict copy. A file
  hashed again that no longer looks encrypted leaves the record.
- **The record:** `FolderMeta::suspicious` (item ID to the time first seen) and
  `suspicious_revision`, both `#[serde(default)]`. Item IDs and times only; no names, no content,
  nothing in a log.
- **Holding** (`FolderSync::plan_round`, `planner::PlanInput::suspended`): every item of the
  record is held on its own. The planner takes it as its synced version (or leaves a new file
  out), so the merged tree and every publish keep the version from before; the executor's
  starting point holds the file as it really is on the disk and the item is in the skip set, so
  the disk keeps it unchanged. The synced originals of new files in the record that are gone
  from the disk (`FolderSync::suspicious_originals`) are held like delayed deletes, so the
  delete of an original never goes out without its copy. Everything else of the folder is
  planned, published and applied as usual, with three exceptions that keep the hold whole:
  - a held change is no local work that `keep_local_work` copies under a new ID when another
    device moves its directory into `.git` (version 0.1.0), since that copy would publish what
    the hold keeps back;
  - a directory the plan drops that holds a held change on the disk is skipped as well
    (`planner::held_ancestors`), so its delete is not tried and failed in every round;
  - a remote item at the place of a held new file, new there or moved there, is left alone for
    the round, as one at the place of a file that waits for its hash (`apply_plan`), instead
    of meeting the file on disk and landing in `cannot_sync` for good; once the file is let
    go, the merge sees both. After "download again" this is also what keeps the server's
    version from being written over an encrypted file of the join.
- **The guard** (`FolderSync::guard_suspicious`), after the scan and before anything is pulled,
  published or applied in a round:
  - records older than a day (`SUSPICIOUS_WINDOW_MS`, the long delete window) or of items gone
    from both trees are forgotten; a record time ahead of the clock (a clock set back) is cut to
    now, so it holds the file for one window and not until the clock catches up;
  - from **20** (`SUSPICIOUS_THRESHOLD`) the folder stops: `StopReason::Suspicious`, the
    revision grows by one;
  - below that, the folder stays active and the records are only held. A slow attack (one file
    a minute or slower) adds up to 20 within the day without any of its files reaching the
    server. A record goes out only once its window is over or after "Das war ich".
  - The round wide wait of the first version is gone: it held only changes that did not look
    encrypted (the suspicious ones are held on their own now), so it protected nothing more and
    delayed honest work.
- **Quiet while holding:** a folder whose only difference is the held items counts as quiet
  for the engine's pass (`FolderSync::round_with`), so it is not planned again every five
  seconds for a day. A change, a pull or the hourly full scan wakes it; the hourly scan lets the
  records go once their window is over, so a file goes out at most an hour after its day. The
  folder's numbers (`EngineCore::pending`, `EngineCore::bytes_left`) leave held files out, so
  the row does not show an upload that never moves. The directories above held items that the
  server dropped, and server items at the place of a held new file, count as held for this.
- **Visible while held** (security re-check G): a held file is not hidden behind "up to date".
  `Folder::held_count` counts the held files of an active folder, and `not_synced_count`
  includes them; the row's status then says "{count} ausgelassen" instead of "Aktuell" (full
  status "Aktuell, {count} Dateien zurückgehalten", `folder.status.held`) and opens the list of
  `listNotSynced`, where each held file has the reason `suspicious` and the time it goes out by
  itself (`NotSyncedEntry::until`, "Wirkt verschlüsselt, wird bis {time} zurückgehalten.",
  `names.notSynced.suspicious`). No decision is offered from that list (conclusion): below the
  threshold the record changes with every scan, so a decision there would need its own
  revision of the held set, a new command with its native question and a second dialog; the
  files go out by themselves after their day, an honest file costs only that wait, and from 20
  files the stop's decision path takes over.
- **The numbers** (conclusion): 20 is the floor of the server's burst signal, so this device
  asks before the server would pin. A day matches the delete guards' long window. A false alarm
  needs 20 files of a known type rewritten into signature-less random bytes within a day, which
  honest work hardly does (an archive, a photo, a video, a protected document and a converted
  file all keep or change to a known signature); the price of one is a question and one click.
  The price of a single honest file that looks encrypted (an encrypted copy `report.pdf.gpg`
  next to its original, say) is a day's delay before it reaches the other devices.
- **Decisions** (`EngineCore::resolve_suspicious`, bound to `suspicious_revision`, read by the
  app before its native question, so a stale dialog cannot decide a later stop):
  - **"Stand vom Server zurückholen"** (`FolderSync::revert_suspicious`) asks natively first
    as well (`confirm::suspicious_revert`, with the folder and the number; added after the
    security review before 0.2.2, low finding: reversible through the recycle bin, but a weighty
    decision like the others), then takes back the files of the record only: a synced file of
    the record that differs on this disk goes to the recycle bin (`FileSystem::trash_file` with the indexed size, time and file ID, so a file changed
    again since the scan stays) and comes back in its synced version, one missing here comes
    back, a new file of the record goes to the recycle bin, and the synced originals of those
    new files that are gone come back (`meta.restore`). Ignored entries (a `.git` an older
    device synced) and items in `meta.cannot_sync` are never put into `meta.restore`, so the
    list does not grow for good and the number is right. Every other file stays as it is on the
    disk and syncs as usual. The folder is active again with a full scan; the restore path of
    the delete guard writes the synced versions back. Items to restore are not delayed
    (`plan_round` leaves `meta.restore` out of the delayed set). None of the record's versions
    was published, so the synced version of each file is the one before its change: this
    holds within the window, which is the only time a record exists. The returned number is
    the files that come back, with the server files at the places of trashed new files (the
    join after "download again"); the dialog shows it.
  - **"Download again"** (`redownload_folder`, `forget_disk`) is refused while the record holds
    files, and the record is not cleared by it: with the base forgotten the person's decision
    would be lost to a join.
  - **"Das war ich"** (`FolderSync::approve_suspicious`) asks natively first (the files go to
    every device), then clears the record and makes the folder active; files that look
    encrypted later count from zero.
- **Nobody answers** (conclusion): the folder stays stopped, across restarts (the state is in
  the metadata), with a notification once and the red banner; other folders keep syncing.
  Waiting loses nothing of these files: the server and the other devices hold their versions
  from before, and the disk keeps the encrypted versions for the decision. Changes of the
  folder that do not look encrypted wait with the stop as well; below the threshold they had
  gone out already.
- **Budget, quota, conflicts:** a stopped folder uploads nothing, so neither the device's
  budget nor the account's nor the quota is touched, and no server pin is set off. Held files
  upload nothing either. The revert downloads only; "Das war ich" uploads like any change.
  While stopped nothing is pulled, so no conflict copies arise; after the decision the ordinary
  merge applies (a remote edit of a reverted file wins, since the disk holds the synced version
  again; against "Das war ich" the ordinary conflict rules decide). A remote edit of a file
  held below the threshold is not applied to it (the executor leaves it); once it is let go,
  the merge sees both changes and keeps both. The delete guard stays independent: after "Das
  war ich" the deletes of the same attack still ask as mass deletes.
- **Whole folder to an earlier time:** the suspect dialog (UX 9.4) already leads to it; after
  "Stand vom Server zurückholen" the dialog offers the versions tab for damage that reached the
  server another way. A reset while the folder is stopped is not offered: the next round would
  merge the encrypted local versions over it.
- **A stop reason of a newer version:** `StopReason` has a fallback `#[serde(other)] Unknown`.
  A version from this one on reads a stop reason it does not know as stopped: no scan, no
  upload, nothing applied (`StopReasonApi::Unknown`, folder row "Aktualisierung nötig",
  `folder.reason.unknown`). A version before this one does not know `Suspicious` and cannot
  read the folder's metadata; it does not start the engine, but loses nothing, since it writes
  nothing. From this version on a folder that does not open keeps no other folder from syncing
  (`EngineCore::open_stored_folder`):
  - a place that does not open (the folder or its drive is gone, or it is no directory) stops
    the folder as missing in memory (`FolderSync::stop_missing`) on a root that refuses every
    call (`ports::NoLocalRoot`), so the window shows "Ordner fehlt" and finding it again
    (`relocate_folder`) or downloading it again works. The stop is never stored: while it
    lasts, every save writes the state from before it (`FolderSync::stop_unsaved`), so a place
    that opens at the next start syncs again without the person. The first save after the
    folder left that stop forgets the state from before, so a later stop as missing (the marker
    gone while the app runs) is stored like any other;
  - metadata that does not read, or a stop reason of a newer version, leaves the folder in
    `EngineCore::unopened`: the window shows it as stopped, "Zustand beschädigt"
    (`StopReasonApi::Unreadable`) for metadata that does not read and "Aktualisierung nötig"
    (`StopReasonApi::Unknown`) for a newer version's stop; every command for it fails with
    "unknown folder", its row menu offers neither "stop syncing" nor "delete everywhere", and
    nothing of its stored state is written. `FolderSync::save` writes nothing while the state
    is `Unknown`, so not even a command on a loaded folder rewrites the newer version's
    metadata.
  - Removing a device (`remove_with_barriers`) leaves such folders out instead of failing for
    all, and the removal job keeps them (`RemovalJob::later`, `#[serde(default)]`, kept across
    later removals): when one opens (`EngineCore::insert_folder`), its barrier is written with
    the permit of this device's removal (`removal::write_later_barrier`); without a connection
    it stays on the list for the next opening. Heads of a removed device that no barrier covers
    stop the folder in its round meanwhile (security review H1). `RemovalOutcome::later` counts
    them; the window shows no number for it, since that would need a component of its own, and
    the stopped folder row is the visible note.
  - Nothing is logged: a path or a name would be personal, and the crate logs nothing else.

**Interface.** `Warning::SuspiciousChanges { id: "suspicious-<folder>-<revision>", folder_id,
folder_name, count }` (not dismissible), `StopReasonApi::Suspicious`, `StopReasonApi::Unknown`,
`StopReasonApi::Unreadable`,
`EngineCore::suspicious_revision`, `EngineCore::resolve_suspicious`; Tauri command
`resolve_suspicious` with `revert` or `continue` (native question before either, checked by
`destructive_commands_ask_natively_first` and
`getting_the_server_state_back_runs_only_after_a_yes`); notification `suspicious.title`; UX 9.6,
keys `suspicious.*`, `folder.reason.suspicious`, `folder.short.stopped.suspicious`,
`folder.reason.unknown`, `folder.short.stopped.unknown`, `folder.reason.unreadable`,
`folder.short.stopped.unreadable`, `folder.status.held`,
`names.notSynced.suspicious` in all twelve languages; `Folder::held_count`,
`NotSyncedEntry { reason: "suspicious", until }`.

**Consequences.** Ransomware that encrypts in place on a device that syncs, or writes encrypted
copies next to the originals, puts none of these versions on the server within the window, at
any speed; from 20 files the person is asked and gets the versions from before back in one
click. Limits:
- **Malware with the person's rights** can do what the person can: confirm the native question
  by automated input, change or delete the index (and with it the record), read the keys from
  the keychain and talk to the server itself. The guard is no defence against such an attacker,
  only against ransomware that just encrypts files.
- **File heads kept or put in front:** ransomware that keeps the first bytes of a file, or puts
  a known signature in front of the encrypted bytes, is not seen.
- **Unknown extensions:** a file whose name sets no expectation is never judged.
- **Partial encryption past 4 KiB:** only the first 4 KiB are sampled; a file encrypted further
  in is not seen.
- **New encrypted files under names that extend no synced file** are not seen; neither is an
  attack slower than 20 files a day.
- **The detection is a heuristic** (security review before 0.2.2, low finding). Further gaps,
  read from `crates/hangar-drive-sync/src/shape.rs` as of 2026-12-02:
  - **Small files:** a sample under 1 KiB (`MIN_SAMPLE`) is never judged.
  - **Encoded ciphertext:** only a sample from 7.5 bits per byte (`RANDOM_MILLIBITS`) counts as
    random. Base64 has 65 symbols with `=`, so its entropy cannot exceed about 6.02 bits per
    byte, hex 4 bits: ciphertext written as base64 or hex into a `.docx` or `.txt` is not seen.
  - **More than three added extensions:** `earlier_names` strips at most three
    (`EXTRA_EXTENSIONS`), so `report.docx.a.b.c.d` is not linked to `report.docx` and counts as
    a new file under an unrelated name.
  - **Chance matches** (conclusion, not measured): a random start passes as a known format when
    it begins with an MP3 frame sync (`0xFF` and three set bits, 1 in 2048) or one of the
    two-byte signatures `MZ`, `BM`, `1F 8B` (3 in 65,536), so about 0.05 % of encrypted files
    are not counted. Against the threshold of 20 this delays the stop by a file now and then; it
    does not hide an attack.
- **A long revert:** "Stand vom Server zurückholen" for thousands of files moves them to the
  recycle bin one by one on the engine thread; every other folder and command waits until it is
  done.
These still meet the server's burst signal and the delete guards.

**Tests.** `shape::tests` (entropy, signatures, honest photos, archives, protected and
converted documents, unknown names, small files, earlier names); `planner::tests::
suspended_changes_are_held_on_their_own`; `tests/suspicious_changes.rs` (stop before upload, a
few held on their own while an attack reaches the threshold, a slow attack of one file every 61
seconds with nothing encrypted on the server and all 20 originals back, ordinary edits next to a
held file, a few going out after their window, a record time ahead of the clock, rewritten
photos and unknown formats never asking, "Das war ich" only for the shown revision, the revert
leaving an honest edit, delete and new file alone, ignored `.git` entries of the synced tree
never restored, encrypted copies of deleted originals, copies written first and originals
deleted later, a stop reason of a newer version); `tests/commands.rs`
`files_that_look_encrypted_never_reach_the_other_device` and
`a_few_files_that_look_encrypted_are_held_without_an_upload_that_never_moves`;
`planner::tests::a_held_change_moved_into_git_by_another_device_is_no_local_work_to_keep`,
`planner::tests::a_directory_another_device_deleted_stays_while_it_holds_a_held_change`;
`tests/suspicious_changes.rs` `a_held_file_in_a_directory_deleted_elsewhere_leaves_the_folder_quiet`,
`a_server_file_at_the_place_of_a_held_copy_waits_instead_of_failing`,
`a_server_move_onto_the_place_of_a_held_copy_waits_too`,
`download_again_judges_files_encrypted_in_place_against_the_servers_versions` (20 files
encrypted in place, marker gone, "download again": the join stops, nothing reaches the server,
the encrypted files stay unwritten, the revert brings all 20 back and counts them),
`download_again_waits_while_files_that_look_encrypted_are_recorded`;
`tests/folder_open.rs` (a folder whose place is gone shows as missing while the other syncs and
is found again; the stop for it is not stored, so the next start syncs it again, while a stop
after the place was found again is stored as the folder's own; a folder a
newer version stopped takes no command and keeps its metadata byte for byte; damaged metadata
shows as unreadable and is kept; removing a device goes on past such a folder and writes its
barrier once it opens);
`folder::tests::a_stop_reason_this_version_does_not_know_reads_as_unknown`,
`folder::tests::metadata_without_the_incoming_guard_fields_loads`; the native question, the
notification and the command checks in `src-tauri`; banner, dialog and texts in the window's
tests, the held files in the status and their list (`FolderList.test.ts`, `MainWindow.test.tsx`
with the mock scenario `suspiciousHeld`). The fault simulation (500 seeds) stays green: its
contents are short texts.

**Next to excluded directories** (amendment "generated directories excluded per device").
Both rules keep a change of this disk off the server, so they never contradict each other. A
file below a directory this device excludes is never scanned, so it is never judged; a record
made before the directory was excluded is dropped by the guard, since the plan carries the
server's version there and never touches the disk, and such a record must not count towards
the threshold that stops the folder. Syncing the directory again makes every file on this disk
there new against the server's version at its place, so the scan judges each anew: one that
looks encrypted is held like any other, and never goes out as a conflict copy
(`tests/suspicious_excluded.rs`).

**The re-anchor** (follow-up 2026-12-02, found in the security review of the resumable scan).
`FolderSync::reanchor` merged and published the disk without the guard: a person who confirmed
"go on with the server's older state" while ransomware ran put every encrypted file on the
server, at any number. It now runs the guard after its own scan, like every round: from the
threshold the folder stops for the decision instead (`StopReason::Suspicious`, the re-anchor
returns without a commit), and once the person decided, the next round finds the older state
again and asks again. Below the threshold the records and the originals their copies were made
from are taken as the re-anchor's base has them (`planner::hold_back`), so the server's
version stays, and the local tree after the re-anchor keeps them as the disk holds them
(`planner::keep_held_on_disk`, shared with the plan), so later rounds hold them on and let them
go after their window. Limit: a held file whose synced version is newer than the re-anchor's
base keeps the base's version on the server; the synced one is lost with the older state either
way. Tests: `tests/suspicious_changes.rs` `a_reanchor_stops_for_many_files_that_look_encrypted`,
`a_reanchor_holds_a_few_files_that_look_encrypted_back` (both failed before the change).

Follow-up of the acceptance and security review (2026-12-03):

- **Everything the plan holds back** (acceptance review N1, data loss). "Get the server's state
  back" puts the encrypted files in the recycle bin and records their items in `meta.restore`;
  the next round stops at the older state before it plans, and the re-anchor merged the disk
  without them, so their deletes went out (the server kept 11 of 31 files, the 20 were gone from
  server and disk). The re-anchor now takes the items to restore, the held deletes
  (`meta.held`), the deletes still within their delay (`meta.deleted_seen`) and the originals of
  the copies that look encrypted as present from its base, as `planner::plan` does, and leaves
  them out of the local tree that follows, so no delete goes out and the next rounds bring the
  items to restore back.
- **The mass delete guard** runs on the re-anchor's deletes as well
  (`FolderSync::mass_delete_holds`, shared with `plan_round`): deletes past their delay that
  reach the threshold together with this device's windows are held for the person's decision
  (`meta.held`, the usual question) and the merge is made again with them present; the deletes
  that went out are counted (`note_deletes`). A re-anchor is no approval of a mass delete.
- **The outcome reaches the window** (security review S1). `FolderSync::reanchor` and
  `EngineCore::reanchor` return `ReanchorOutcome { Reanchored, StoppedSuspicious }`; the
  `reanchor` command answers `confirmed`, `declined` or `held` (`ReanchorAnswer`), and the dialog
  says the folder is still paused and points to the files instead of "running again".
- **Originals kept by ID** (security review S2). The original a copy that looks encrypted was
  made from was found by its name in the synced tree in every round. After a re-anchor the synced
  tree is the older base, where a file renamed since has its old name, so the original's delete
  went out in the next round. The originals found by name are kept in `meta.suspicious_sources`,
  keyed by the copy (copy to its originals), for as long as the copy's record lives, so two
  copies of one original each keep it (security re-review N2); an index of an older version
  loads it empty and finds originals by name alone, as before.
- **State and scan checked** (security review S3, S4). Only a folder stopped for
  `StopReason::OlderState` re-anchors (`Invalid("the folder does not wait for a re-anchor")`).
  A scan that does not end (`ScanEnd::Suspended`, which needs a round's budget) or that stops the
  folder (too large) ends the re-anchor with an error before anything goes out; a stop the scan
  made stays, otherwise the folder waits for the person again.
- **Failures after the scan** (security re-review N1). Everything after the scan and the guard
  runs in `FolderSync::publish_reanchor`; when it fails (merge, sealing, upload, "the disk
  changed", the commit), the folder goes back to `StopReason::OlderState` and is stored, as
  after a failed scan, instead of staying active against the older state. The deletes the mass
  delete guard holds go into `meta.held` only once the re-anchor commit landed.
- **Known limit, kept on purpose:** the window of a suspicious record
  (`SUSPICIOUS_WINDOW_MS`) runs on while the folder is stopped (for the older state or
  otherwise); a record older than the window when the person re-anchors is no longer held.

Tests (each failed before its change): `tests/suspicious_changes.rs`
`files_got_back_before_a_reanchor_come_back_instead_of_being_deleted`,
`a_reanchor_holds_a_mass_delete_seen_before_the_older_state`,
`the_delete_of_a_renamed_original_stays_held_after_a_reanchor`,
`a_reanchor_of_a_folder_that_does_not_wait_for_one_is_refused`,
`a_reanchor_of_a_folder_grown_too_large_publishes_nothing`,
`a_reanchor_that_fails_after_its_scan_waits_for_the_person_again`,
`a_reanchor_whose_scan_fails_waits_for_the_person_again` (covered by the S4 change),
`two_copies_of_one_original_each_keep_its_delete_held`, the outcome in
`a_reanchor_stops_for_many_files_that_look_encrypted`; `src-tauri/src/commands.rs`
`a_reanchor_that_stopped_answers_held`; `src/problems/problems.test.tsx` "says the folder is still
paused when the re-anchor stopped for encrypted files".

Each part of what the re-anchor holds back has a test that fails without that part alone
(acceptance re-check 2026-12-03, by mutation):
`files_got_back_long_before_a_reanchor_come_back_too` (the items to restore),
`the_original_of_an_older_encrypted_copy_stays_in_a_reanchor` (the originals),
`a_delete_seen_just_before_a_reanchor_waits_for_its_delay` (the delay),
`the_deletes_of_a_reanchor_count_for_the_mass_delete_guard` (`note_deletes`), and
`a_reanchor_whose_answer_was_lost_goes_out_when_confirmed_again` shows that a re-anchor whose
commit the server took without the answer reaching the device ends in the older-state question
again, and the next confirmation goes out on top of it. The held deletes need no test of their own:
while `meta.held` is not empty, the mass delete guard holds every unapproved delete anyway.

## Amendment 2026-11-30: preparation progress and folder status icon

**Context.** The first sync of a large folder reads and hashes every file before anything goes
up. Seen live on 2026-11-30 with 441,168 files (180 GB): for a long time the row said
"Uploading · 441,168" at 0 B/s and the header "456,846 files are syncing", which reads as a hang.
The files left unhashed at a round's budget (`FolderSync::deferred`) count as uploads on purpose
(amendment "the engine stays responsive during long work"), so the count was right and the verb
was wrong. Separately, the row showed its state twice (a dot or arrow before the words and a plain
folder icon), and a folder that waits for a decision looked like any running one.

**Decision 1: an explicit phase per folder.** `api::Folder` carries `phase: FolderPhase`, an enum
next to `FolderStatus`, which keeps the transfers:

| Phase | When | Payload |
| --- | --- | --- |
| `idle` | no local work, or the folder is not active (paused, stopped) | none |
| `scanning` | the first walk of a folder whose tree is not known yet (`!local_known`, full scan) | none |
| `preparing` | files are read and hashed over several rounds | `filesDone`, `filesTotal`, `bytesDone`, `bytesTotal` |
| `waiting` | nothing else to do, but large files wait for a metered network or the energy saver | `reason` (`HoldReason`) |

- **Counting.** Only what the scan reads anyway: the sizes come from the stats the walk took,
  `bytesDone` grows when a file's hash completes (or fails), plus the chunks already hashed of a
  large file paused part way (`PartialHash::bytes_read`). There is no extra pass over the disk.
  The total is recomputed in every scan as done plus what that scan still has to hash
  (`progress::Preparation::plan`), so files that appear or go during a long preparation move the
  total, never the done part. A preparation begins with the first scan that has files to hash and
  ends with the first scan that leaves none for the next one; within one round it is invisible,
  since the snapshot is taken after the round. Held files (metered network) are no hash jobs and
  never keep a preparation open; a folder stopped as too large drops it.
- **Throttling.** The snapshot after each pass (about once per second while the engine works)
  carries the counters. The first walk can take minutes inside one round, so its start goes out as
  a live snapshot through `progress::Progress::phase`, and so does its end, so the live snapshots
  of the uploads later in the same pass no longer show the walk; phase reports have their own
  throttle of at
  most one event per 500 ms (`PHASE_EVERY`), skip a phase the window shows already and a folder the
  window does not show yet, and are forgotten when the next pass starts from its own snapshot.
- **Waiting** is decided by the engine where it knows both: an idle folder whose status is up to
  date and whose own large transfers are held (`FolderSync::held_transfers`). The summary keeps
  its account-wide `waitingMetered`.

**Decision 2: the window's rules for the time left.** A pure module (`src/domain/preparation.ts`)
observes the counters of each snapshot at its arrival time: a moving average of the byte rate
with a time constant of one minute; no estimate in the first minute of a preparation or without
a rate above zero ("Restzeit wird geschätzt …"); a new value at most every 30 seconds; rounded the
way a person says it (under a minute "gleich fertig", up to ten minutes whole minutes rounded up,
up to 90 minutes steps of five, beyond that whole hours); never a countdown in seconds. The
header sums all preparing folders as their bytes left at the sum of their rates, since one engine
prepares them one after the other, and recomputes at once when the number of folders changes. It
names the preparation ("3 Ordner werden vorbereitet · noch etwa 25 Min.") only while every
folder with work is preparing; as soon as a transfer runs it names the files as before. That
sentence is the header's tooltip and accessible name; its visible words are the short form
("Wird vorbereitet · noch etwa 25 Min.", without an estimate "Wird vorbereitet …"), since the full
one was cut off in windows up to 800 px wide. While a folder is still in its first walk, the sum
stays "estimating": that folder has no total yet. The
percent is rounded down and never shows 100 while the preparation runs.

**Decision 3: the folder icon carries the state.** One function (`folderLook` in
`src/main/FolderList.tsx`) gives the icon's tone and sign, and the row's words come from the same
state, so they never disagree: a running folder with a banner about it says that it needs the
person instead of "up to date" or its transfer, a stopped folder keeps its reason. The separate
dot or arrow before the words is gone.

| State | Tone (token) | Sign |
| --- | --- | --- |
| up to date, server reachable | green (`--ok`) | check |
| uploading, preparing, first walk | blue (`--busy` = `--traffic-down`) | arrow up |
| downloading | blue | arrow down |
| a transfer while offline | gray (`--muted`) | the arrow of its direction |
| paused, waiting for the device's conditions | gray | two bars |
| up to date while offline, files held back | gray | none |
| a question about a running folder: held deletes in either direction, generated directories, changes of a removed device | yellow (`--warn`) | exclamation mark |
| an error or a stop: every stop reason (missing, older state on the server, too large, unknown or unreadable state, changes of a removed device, too many files that look encrypted), files held back for looking encrypted (the icon follows the red banner, owner's decision 2026-11-30), suspected ransomware | red (`--error`) | exclamation mark |

- The brief asked for the accent for work; the accent is the green of "done" in this app, so work
  takes the existing download blue and differs from done by hue as well as by sign.
- Every tone keeps 3 : 1 against every surface a row sits on (with the hover tint) in both
  themes, and the sign, drawn in the page color on the tone's badge, 3 : 1 against the tone
  (`styles.test.ts`). In forced colors the badge is drawn in `CanvasText` with the sign in
  `Canvas`, so the shape stays without the hue.
- The icon is decorative: the row's accessible name carries the status words, so the icon gets
  no name of its own and nothing is announced twice.
- Conflicts and names that Windows refuses have no folder in their banners; they stay with the
  header's attention state and do not color a folder.

**Decision 4: the progress bar.** A thin bar at the foot of the row or card, outside the row's
button (no overlay; the row stays one control), `role="progressbar"` with `aria-valuenow` and an
`aria-valuetext` of percent and time left. It has no animation under
`prefers-reduced-motion`. A first walk has no total and shows words only.

**Tests.** `progress::tests` (counters, throttle, a new pass forgets the phases);
`tests/engine_budget.rs` `a_large_first_scan_reports_its_preparation_until_every_file_is_hashed`,
`a_paused_folder_shows_no_preparation`, `the_first_walk_of_a_folder_shows_at_once_as_scanning`,
`live_snapshots_after_the_first_walk_no_longer_show_it`;
`tests/transfer_hold.rs` (the waiting phase in both directions); the wire format in
`src-tauri/src/commands.rs`; `src/domain/preparation.test.ts` (ratio, moving average, first
minute, 30 seconds, rounding, the header's sum); `src/main/FolderList.test.ts` (look per state,
alerts, texts); `src/main/preparation.test.tsx` (the mock scenario `preparing` in the window).

## Amendment 2026-11-30: sync throughput and several engines

**Context.** The owner asked for files to sync fast, "with 10, 20 or 50 engines if one is not
enough". His situation: many folders, one of 184,000 files and 163 GB (a Rust `target`
directory among them) in its first hash, a server in Docker on a NAS behind a reverse proxy.
The measurement [[sync-throughput-measurement]] (`raw/2026-11-30-sync-throughput-measurement.md`)
ran the engine against the real server on one machine, from a micro benchmark of hashing up to
a whole first sync of 20,000 files and the preparation of 184,000.

**Findings.**

1. Per small file the hashing cost was overhead, not the keyed hash: mostly clearing a 4 MiB
   buffer for every file of a few KiB, and 15 to 18 % the opens (each `LocalFs` call opens
   every directory from the root down, security review L1; a hash opened the chain three
   times). The first record named only the opens; the follow-up
   (`raw/2026-11-30-sync-throughput-follow-up-measurement.md`) found the buffer.
2. Hashing scales to about eight workers on this machine (16,128 small files/s at eight,
   17,732 at sixteen after the follow-up); large files reach the disk and memory bandwidth at
   four.
3. The passes of a cut first scan listed every directory that held a file waiting for its hash
   again, so a long preparation walked most of the folder in every pass.
4. In a large folder the walk from the index and the identification of all items take 1 to
   1.5 s per pass at 184,000 files before anything is hashed, and hashing got only a quarter of
   the budget after that: about 180 files/s.
5. The server stores about 370 objects a second on an NVMe disk: a flush of the staged file and
   one SQLite commit with `synchronous = FULL` per object, all commits through the one write
   path. 4 or 8 upload workers make no difference; on a NAS disk the figure will be lower.
6. On a real server the upload rate limit decides first: 1,200 uploads a minute per account by
   default, so 10 small files a second, 4 to 5 hours for the owner's large folder.
7. Planning and publishing a pass grows with the tree (4 to 8 s at 184,000 items) and does not
   stop for a waiting command.

**Decision (done).**

- `FileSystem::open_read` and `OpenFile`: the hash takes stat, change stamp and content from
  one open file (`LocalFs`: one walk and one handle; the default goes through the path calls,
  so test doubles are unchanged). A write while the file is open still shows in its stat, so a
  file written meanwhile is still refused; a file renamed over the name meanwhile is hashed as
  the file that was opened, and the next scan finds the new one by its file ID. The open never
  goes through a link or reparse point, as every read (N6). Tests: `tests/localfs.rs`
  `a_file_opened_once_reads_as_the_path_calls_do`,
  `a_file_opened_once_keeps_reading_it_after_a_rename_over_it` and the link case in
  `a_link_in_place_of_a_file_is_not_read`.
- Follow-up of the security review of this change:
  - **The hash checks more and holds less** (N2, hardening): it compares the change stamp of the
    open file before and after the read (a write that keeps size and modification time), and
    every 64 MiB (`chunker::REOPEN_CHUNKS`) it gives the file back and opens it again by its
    path, which must name the same file (stat and stamp unchanged), else `ChunkError::Changed`.
    So a handle never holds a large file for minutes, and a file renamed over a large one ends
    its hash at the next reopen instead of after the whole old file. Tests
    `chunker::tests::a_long_hash_notices_a_file_renamed_over_it_at_the_next_reopen` and
    `chunker::tests::a_write_during_the_read_that_keeps_size_and_time_is_refused`.
  - **The version takes what the hash read** (N1): file ID and execute flag of a hashed file
    come from the hash's stat, not from the walk's (which for a waiting file is carried from an
    earlier walk). A hash whose file ID differs from the walk's read another file than the walk
    saw: nothing of it is taken, the known version stays, and the next scan lists the directory
    again. Tests in `tests/engine_budget.rs`:
    `a_waiting_file_changed_without_a_report_goes_up_as_it_is_now` (a second device gets the
    new bytes; with the version built from the walk's stat it fails) and
    `a_waiting_file_replaced_without_a_report_is_listed_again`.
  - **The test file system opens like a real one** (N3): `MemFs::open_read` is bound to the
    file's ID, not to its path: a write in place or a move shows, a file renamed over the name or
    a delete leaves the open file reading what it held. The simulation and the seed tests thus
    see the semantics of `LocalFs`. Test `a_file_replaced_while_it_is_hashed_goes_up_as_the_new_one`:
    a file renamed over the name at the first read of its hash, without a watcher report, ends
    up on the server with the new bytes, which a second device gets; the upload's check that a
    chunk seals to its ID is what brings it there (without that check the test fails).
  - **No buffer clearing per small file** (performance): a hash reads at most what is left of
    the file (`chunker::read_chunk_with`), so a file of a few KiB no longer clears 4 MiB first.
- `chunker::default_hash_threads`: one hashing worker per logical CPU but one, at most
  `MAX_HASH_THREADS` (8), instead of a fixed 4. Memory: one 4 MiB buffer per worker, 32 MiB at
  most; the backpressure of `hash_many` is unchanged.
- `FolderSync::deferred` keeps the stat each waiting file had in the walk; a partial scan takes
  such a file from there for a directory it takes from the index and lists only directories the
  index does not know or the watcher named. A file changed since is read with its current stat
  by the hash; one deleted since is not found and drops out. Test: `tests/engine_budget.rs`
  `passes_after_a_cut_first_scan_list_no_directory_again`.
- `Budget::hash_until`: hashing gets at least three times what the walk of the pass took, at
  most 5 s beyond the budget. A pass of a very large folder gets longer (8 to 17 s at 184,000
  files instead of 2 to 9 s); a waiting command still ends the hashing at the next file or
  chunk, and the other folders wait at most that much longer for each such folder in the pass
  (the grant is per folder, not shared like the budget). Unit test
  `folder::tests::a_long_walk_grants_hashing_a_multiple_of_its_time`.
- Upload and download workers stay at 4 (at most 8): more did not help against this server, and
  the server allows 8 uploads in flight per account (`HANGAR_DRIVE_UPLOADS_PER_ACCOUNT`), which a
  second device of the account shares. Downloads were not measured.

Measured effect: hashing small files 15 to 18 % faster at one to four workers from the single
open, and another 5.7 times on one worker with the follow-up (1,021 files/s before the change,
1,207 with the single open, 6,894 after the follow-up, [[sync-throughput-follow-up-measurement]]);
the preparation of 20,000 files in 5.6 to 6.7 s instead of 30 to 63 s; the preparation of
184,000 files in 208 s instead of more than 684 s (about 885 instead of 180 files/s,
measured before the follow-up).

**Several engines (proposed, not built).** A thread per folder, or a pool, would let one
folder hash while another uploads and keep a large folder's long passes from delaying the
others. It does not raise the limits that decide a first sync now: the server's upload rate per
account and its flush per stored object are shared by all folders of the account, and hashing
already uses the CPUs inside one folder. Four folders on the one engine thread measured within
the spread of one folder (120.8 s against 131.5 s before this change, 142.4 s against 134.4 and
136.1 s after it). Ten, twenty or fifty
engines would add threads that wait for the same server. The change would also be large: the
engine owns the account, the server connection, the index and the device's commit allowance on
one thread (amendment "the engine stays responsive"), and every folder round would need its own
store connection, its share of the commit limit and a consistent view of the account. In the
order that pays off:

1. Server, an operator setting without code: `HANGAR_DRIVE_UPLOADS_PER_MINUTE=12000` on a server
   with few trusted accounts (`docs/self-hosting.md`); for the owner's first sync the biggest
   single step (4 to 5 hours down to the pace of the disk and the line).
2. Server: store several uploads in one SQLite commit (group commit), so the flush per object
   becomes a flush per batch, with the same guarantee ("a committed row has its file").
   *Done 2026-12-02* (amendment "uploads committed together").
3. Engine: incremental planning, so a pass of a large folder no longer plans and encodes the
   whole tree (finding 7); this bounds large folders now, not the hashing.
4. Engine: a worker per folder for scan and hash only, the planning and publishing staying on
   the engine thread; it overlaps the hashing of one folder with the uploads of another. Worth
   measuring again once 1 to 3 are in.

**Evidence.** [[sync-throughput-measurement]], [[sync-throughput-follow-up-measurement]].

## Amendment 2026-12-01: the window never waits for the engine

**Context.** The owner: "the tool has to become extremely fast"; every action in the window
should answer at once, also while the engine prepares a very large folder (his repository with
184,000 files in a `target` directory). Every command of the window runs on the one engine
thread, which answers between slices of work (amendment "the engine stays responsive"). The
measurement [[command-latency-measurement]] (`raw/2026-12-01-command-latency-measurement.md`)
sent a command every second while the engine prepared 184,000 files: the median command waited
1.2 s, the longest 5.6 s (the first walk, 7 s in one piece), and almost every command waited
more than 100 ms. Worse, a command ended the hashing of its pass, and the next pass walked and
identified all items again before it hashed: a person clicking slowed the preparation down to
30 to 250 files a second (70,000 of 184,000 files after 600 s).

**Options.**

1. Make the long parts of a pass stop at a clean point and go on in the next pass.
2. Serve reads off the engine thread from a copy of its state. Rejected: the engine is the one
   owner of its state (trees, index, account); a second owner on another thread would need locks
   or copies of trees with hundreds of thousands of items and opens races.
3. Show the person's action at once in the window and correct it if the command fails.

**Decision (done): 1 and 3.**

- **The scan goes on across passes** (`FolderSync::scan`, `PendingScan`). With a work budget it
  stops when the budget is spent or a command waits: between two directories of the walk,
  between two entries of a directory (a new directory among them is listed once more by
  `holds_only_ignored`, which made one directory of 460 new ones take about a second), after the
  walk, after the identification and between two hash batches. What it read and decided is kept
  in the folder (walk state, identified items, hash jobs and results) and the folder's next round
  goes on from there, without walking or identifying again. A command therefore waits for one
  directory, entry or hash batch. The hashing time `Budget::hash_until` grants counts across the
  passes of a scan; once it is spent the scan ends as before even when a command waits, so the
  local tree grows and the uploads go on while commands keep coming. Each hashed file is taken
  into the scan at once (its chunk list into the index), so the end of a scan has only the tree
  to build. A scan stops for a command only once it worked 50 ms of real time in the round
  (`SCAN_YIELD_MS`, `FolderSettings::scan_yield_ms`): the scan of a small folder ends in its
  round as before, which takes a command less time than a pass of its own, and a scan kept with
  nothing left to walk goes on to the identification, so a scan gets on while commands keep
  coming.
- **Nothing of a kept scan reaches the folder's state** until it ends: the local tree, the files
  waiting for their hash (`deferred`, `recheck`), `rehash` and the held transfers are replaced
  only then, so dropping a kept scan loses nothing. Meanwhile the new files of a scan that
  hashes count as waiting (`FolderSync::deferred`), so the folder never reads as up to date while
  it is prepared (without this it did, test assertion in
  `a_waiting_command_stops_hashing_and_the_next_pass_goes_on_without_a_walk`). It is
  bound to the editions of the three trees and the writable generation (`ScanKey`), and dropped
  by every change the person stores outside a round (`FolderSync::save`, as the pending publish),
  by a folder the engine lets go (`release_transfers`: paused, stopped, the whole sync paused; a
  hash in parts goes on only within a run of the folder, security review M3), by a new place
  (`discard_partials`), by `forget_disk` and by a re-anchor (`FolderSync::reanchor`: the person
  confirms it against the disk as it is then, security review L3). The paths it took from the
  scan scope are then reported again. Failed hashes (locked files) count in `backoff` only when
  the scan ends, so a scan dropped and run again counts them once (security review I3). The
  hourly cache pruning keeps the chunk lists of the versions a kept scan hashed, which are in no
  tree yet, and drops everything else, also the lists of a scan dropped since (security review M1:
  a first version skipped the pruning while a scan was kept, and in a large folder, whose hourly
  pass keeps its scan, the cache grew without a bound; tests
  `the_hourly_pruning_runs_while_a_scan_is_kept_and_keeps_its_hashes`,
  `the_hashes_of_a_dropped_scan_go_with_the_next_pruning`). Not stored: a restart scans in full,
  as before.
- **The round ends after its scan when a command waits** (`FolderSync::round_inner`) and the scan
  worked at least `SCAN_YIELD_MS`: the scan is stored, nothing is planned, sent or applied, and
  the next pass goes on with the plan. Once in a row only (`yielded`), so commands that keep
  coming never hold the uploads back.
- **The window shows its actions at once** (`src/ui/intents.ts`): pausing and resuming (header,
  tray, folder menu) and the answers of banners ("That was me", hiding the started-over folder
  list, the recovery reminder, the answer to generated directories) lay their intent over the
  snapshot for every view alike; it ends once the command answered and a snapshot shows its
  target (at most 2 s after the answer), and a failed command takes it back with its error and
  moves the focus to the banner area. A pause claims a protection, so it shows only what holds
  (security review L1): until the engine answered, the header, the folder row and the tray say
  "Wird angehalten …" (`Changing`, `tray.state.pausing`) while the icon keeps the state that still
  holds, since a commit may still go out; "Angehalten" comes with the answer or a snapshot. A
  resume says "Wird fortgesetzt …" until a snapshot says what the folder does, never "up to date"
  on the window's own word (security review L2); a folder under way is blue and counts under
  "Wird synchronisiert". Choices about the same thing (all syncing from the tray or the header,
  one folder, one banner) go out one after the other in the order chosen, each once the engine
  answered the last (`intents.run`, chained per intent key), never dropped: the backend hands each
  command to the engine from a blocking thread of its own (`Shell::engine`,
  `src-tauri/src/state.rs`), so two commands sent at once may reach it in either order, and a pause for an hour chosen
  first could otherwise win over "until I resume" chosen after it. A folder row shows the last
  choice's error. An answer to
  generated directories that took none of them brings the banner back without a word. A banner
  button runs its command once per press (before,
  the call started before the guard against a second click). Buttons that open a native question,
  only read, or do something weighty (taking the server's state back) stay as they were, with
  only the pressed button busy.

**What stays in one piece, and why.** The identification of a fresh scan's items with its hash
jobs (0.6 to 0.9 s at 184,000 items: it reads the three trees and the file IDs as one
consistent picture), the end of a scan (building the local tree and storing it in one
transaction, 0.3 to 0.8 s), the plan (about 0.3 s), the encoding of the merged tree (0.9 to
1.6 s) and the first ask and queue of a new upload (0.4 to 1.0 s): 3 to 7 s in one piece at
140,000 to 180,000 items. Plan and encoding are computed
from the three trees as a whole, and a cut between them leaves nothing to go on from: the next
round's scan changes the trees, so a kept encoding would be thrown away (the pending publish
already keeps one when nothing changed). The clean point before them is the end of the scan,
which is now taken. What removes these waits is incremental planning (amendment "sync throughput
and several engines", step 3). The pull of the server's commits, re-anchoring and a person's
restores stay unsplit as before.

**Measured** ([[command-latency-measurement]], a command a second, 184,000 files):

| | Before | After |
| --- | --- | --- |
| Median wait | 1,200 ms | 19 ms |
| p90 | 1,985 ms | 814 ms |
| Longest wait | 5,624 ms (first walk) | 7,298 ms (plan and encoding of 140,000 items) |
| Commands over 1 s | 183 of 269 | 6 of 58 |
| Wait during the walk | 5,624 ms | p90 2 ms, longest 710 ms |
| Files hashed | 70,000 after 600 s | 184,000 after 86 s |

With a command every 200 ms (an earlier build of the change): median 3 ms, p99 88 ms, longest
1.4 s, every file hashed after 47 s. The longest waits are the whole-tree work below; on a loaded
machine they stretch (7.8 s in a run while other test suites used every CPU).

### The window's commands and the engine thread

Every Tauri command in `src-tauri/src/commands.rs`, by what it needs:

| Kind | Commands | How they wait |
| --- | --- | --- |
| Never on the engine thread | `get_snapshot`, `open_folder`, `copy_error_report`, `preview_error_report`, `save_error_report` (the newest snapshot the engine sent), `sync_now`, `retry_connection` (`Shell::nudge`, returns at once), `get_traffic`, settings, clipboard, tray, family, updates | not at all |
| Changes the engine's state | `pause`, `resume`, `pause_folder`, `resume_folder`, `answer_generated`, `include_excluded`, `dismiss_suspect`, `resolve_mass_delete`, `resolve_incoming_delete`, `resolve_suspicious`, `add_folder`, `add_account_folder`, `stop_folder`, `delete_folder_everywhere`, `restore_deleted_folder`, `restore_remote_deleted`, `find_missing_folder`, `redownload_folder`, `confirm_server_number`, `fix_server_with_offer`, `reanchor`, `accept_removed_heads`, `keep_conflict_version`, `keep_both_conflict`, `undo`, `rename_name_issue`, `ignore_name_issue`, `restore_file`, `reset_folder`, `cancel_restore`, `restore_trash`, `rename_device`, `remove_device`, `create_pairing_offer`, `answer_pair_request`, `cancel_pairing`, `confirm_device_removed`, `reset_device`, `reset_device_discarding_recovery`, `disconnect_this_device`, `renew_recovery_code`, the setup and recovery commands | on the engine thread, the one owner of the state; the frequent ones show at once in the window (optimistic, `src/ui/intents.ts`) |
| Reads the engine's own state (trees, index, account, verified log) or its server connection | `list_not_synced`, `list_exclusions`, `get_folder_number`, `list_mass_delete`, `list_incoming_delete`, `list_conflicts`, `list_name_issues`, `get_timeline`, `get_tree_at`, `get_trash`, `get_changes`, `find_before_device`, `list_devices`, `get_safety_number`, `recovery_devices`, `get_server_number`, `check_older_state`, `get_recovery_reminder`, `check_invite`, `inspect_link`, the folder checks of `pick_folder` and `list_account_folders`, `count_generated` (only the short call that hands out the job; the count itself runs off the thread) | on the engine thread, between two slices of work |
| Reads a fresh snapshot before a native question | `delete_folder_everywhere`, `resolve_mass_delete`, `reanchor`, `accept_removed_heads`, `confirm_device_removed`, `reset_device`, `save_recovery_file`, `confirm_recovery_group`, `start_pairing`, `set_device_name`, `add_account_folder`, folder hand over | on the engine thread, on purpose |

The reads stay on the engine thread: each needs state only the engine holds, and with the walk
and the hashing split a read waits at most for the whole-tree work above. The checks before a
native question read a fresh snapshot on purpose: the question names what the engine acts on
(security reviews L2 and M4), so a snapshot one pass old is not enough there.

**Tests.** `tests/engine_budget.rs`: `a_waiting_command_stops_the_first_walk_between_directories`
(the walk stops at the next entry and lists nothing twice; fails with the walk in one piece),
`a_waiting_command_stops_hashing_and_the_next_pass_goes_on_without_a_walk`,
`a_persons_change_drops_a_kept_scan_and_nothing_is_lost`,
`a_waiting_command_ends_the_round_after_its_scan_before_the_plan` (fails without the end after the
scan), `files_changed_while_a_scan_is_kept_go_up_as_they_are_now`,
`a_file_changed_behind_a_kept_walk_without_a_report_goes_up_as_it_is_now` (a second device gets
the bytes on disk now), `commands_that_keep_coming_never_starve_the_sync` (a command in every
pass, the scan stopping at its first clean point: the folder still ends up to date),
`the_hourly_pruning_runs_while_a_scan_is_kept_and_keeps_its_hashes`,
`the_hashes_of_a_dropped_scan_go_with_the_next_pruning`,
`a_reanchor_reads_the_disk_afresh_instead_of_a_kept_scan` (ended in "the disk changed" before),
`a_dropped_scan_counts_no_failed_hash`; the window: `src/main/optimistic.test.tsx`,
`src/ui/intents.test.tsx`.

**Evidence.** [[command-latency-measurement]].

## Amendment 2026-12-02: uploads committed together

**Context.** Step 2 of the order in the amendment "sync throughput and several engines": every
upload wrote its row in a write transaction of its own (step (3) of `objects::store`, amendment
"upload throughput of the server"), so one SQLite commit and, with `synchronous = FULL`, one WAL
flush per stored object. The files of uploads are flushed in parallel outside the write lock;
the commits went one after the other through the writer queue (`db::begin_write`). The promise
stays: an upload is confirmed only once its row and its file are durable, and a committed row
always has its file.

**Options.**

1. `synchronous = NORMAL` for the upload rows: refused before (amendment "upload throughput of
   the server"); a confirmed upload could be lost on power failure.
2. Answer first and commit in the background: breaks the promise outright.
3. Collect rows for a fixed time, then commit: adds that wait to every upload, also to one
   alone, and the right time depends on the disk.
4. A writer task fed by a channel: the same batches, but a background task that must live and
   end with the server and holds the app; a panic there would stall every upload.
5. **Group commit led by an upload (chosen):** the upload that finds no batch running writes
   every row waiting at that moment in one transaction and commits once; rows that arrive
   meanwhile form the next batch. No timer, no extra task, no new dependency.
6. One flush for the files of many uploads too (`syncfs`): Linux only, flushes unrelated files
   of the file system; not pursued.

**Decision (done).** `server/src/service/objects/batch.rs`, `UploadBatches` in
`App::upload_batches`.

- An upload whose file is in place queues its row (`NewRow`) and waits for its outcome. Whoever
  holds no answer and gets the leader lock (`tokio::sync::Mutex`, first come first served)
  takes up to `MAX_BATCH` (64) queued rows, opens one write transaction through the writer
  queue and writes each row in a savepoint (`record_in`: every check of step (3) as before,
  then the insert), commits once and hands each upload its outcome. The answer to the device
  comes only after that commit returned. An upload alone is committed at once, as before.
- A row refused on its merits (quota, folder limit, budget, disk reserve, retired folder, raced
  removal, folder being removed) rolls back its savepoint only, with whatever it wrote (a new
  folder, the budget charge); the others stay. The checks of a row see the rows before it in
  the batch, so the quota and the budgets hold across the batch, also with rows of several
  accounts in it. Budget and disk reserve notices are raised after the batch, outside its
  transaction.
- **A failed statement ends the batch** with nothing committed (`RowError::Failed` against
  `RowError::Refused` in `record_in`). An error a helper returns is told by its code: every
  failed statement becomes `internal` (`From<sqlx::Error> for ApiError`), so `internal` counts
  as failed and any other code as a refusal on its merits. Before (acceptance review
  2026-12-03), every helper error counted as failed: an account at its folder limit
  (`folders::find_or_create`) ended the whole batch, and the rows of other accounts in it were
  answered with that account's `quota_exceeded` and lost their files
  (`an_account_at_its_folder_limit_is_refused_without_ending_the_batch_of_another`). SQLite may
  roll the whole transaction back with an error such as `SQLITE_FULL`, `SQLITE_IOERR` or
  `SQLITE_NOMEM`, and sqlx 0.9.1 (`sqlx-sqlite`, `connection/worker.rs`) then hides it: a
  rollback without an open transaction returns `Ok` and sets its depth to 0, the next
  `Connection::begin` sends a plain `BEGIN` whose "savepoint release" is a `COMMIT`, and the
  final commit at depth 0 reports success without any SQL. With savepoints taken through
  `begin`, earlier rows of the batch were answered 201 without a row and later rows were
  committed one by one (security review 2026-12-03, reproduced by
  `a_row_whose_transaction_sqlite_rolled_back_ends_the_batch_with_nothing_stored`). Now:
  - the savepoints are plain SQL (`SAVEPOINT upload_row`, `ROLLBACK TO`, `RELEASE`), which
    fail with `no such savepoint` once the transaction is gone, instead of `begin`;
  - one more savepoint wraps the whole batch, and releasing it right before the commit checks
    that the batch is still in its transaction;
  - on a failed statement or savepoint, or a transaction that does not begin, every row gets
    `internal` and its file is removed, except a row held before the batch, which stays held.
    The batch stops at the first failed statement, so no statement of it runs outside its
    transaction and nothing of it is on disk;
  - should the release of the batch's savepoint fail all the same (a row error swallowed
    somewhere), rows written after the loss may have committed on their own (a savepoint
    outside a transaction begins one, and its release commits it): their outcome is unknown,
    so stored rows get `internal` and keep their files, as after a failed commit.
- A failed commit leaves the outcome on disk unknown: every row that would have been stored gets
  `internal` and **keeps its file**; without a row the orphan sweep removes it once it is an
  hour old. That sweep runs an hour after the start and then once a day
  (`retention::sweep_due`), so such a file stays up to about 25 hours. The device's retry puts
  the same bytes in place again. Before, an upload removed its file after any failed commit,
  which could have left a committed row without its file had the WAL frame reached the disk
  despite the error.
- The stripe lock of each object is held until its upload has its answer, so the garbage
  collection and the orphan sweep still wait for it. The leader runs inside its own upload's
  task, which a dropped connection does not cancel; should it end without answering (a
  panic), the waiting uploads treat the outcome as unknown and keep their files, and the
  leader lock is free again. A row nobody waits for any more is skipped: its upload task, and
  with it the stripe lock, is gone, so committing it could leave a row without its file. Store
  tasks are never cancelled, so only a panic or a shutting down runtime gets there.
- Rate limits, upload slots per account, the staging claim and the disk reserve check are
  unchanged; they act before the row is queued.
- Test hooks: `Hooks::upload_row` (answers a `RowFault` for each row after its insert: pass,
  refuse, fail, or roll the whole transaction back and fail) and `Hooks::upload_batch` (holds a
  batch before its commit, or fails the commit); `ObjectLocks::stripe_of` lets tests pick
  objects on separate stripes, since an upload whose stripe is held waits for that upload's
  whole batch.

**Tests** (`server/tests/upload_batches.rs`): `no_upload_is_answered_before_its_batch_commits`
(no answer and no visible row while a batch waits before its commit; three uploads that queued
meanwhile share one commit), `a_refused_row_takes_nothing_of_the_others_with_it` (its file,
budget charge, pending bytes and new folder go, the other rows commit),
`a_row_whose_transaction_sqlite_rolled_back_ends_the_batch_with_nothing_stored` and
`a_failed_statement_ends_the_batch_with_nothing_stored` (the failing row second of three: no
201 without a row, all three 500 without rows or files, the next upload stored),
`a_leader_whose_client_left_still_commits_its_batch`,
`a_leader_that_panics_leaves_its_batch_unknown_and_blocks_nothing`,
`a_refusal_for_one_account_keeps_the_row_of_another_in_the_same_batch`,
`an_account_at_its_folder_limit_is_refused_without_ending_the_batch_of_another`,
`a_failed_commit_answers_every_upload_with_an_error_and_keeps_the_files` (and a retry stores the
object), `the_quota_holds_inside_a_batch`,
`the_device_budget_holds_inside_a_batch_and_raises_its_notice`,
`the_upload_rate_holds_for_uploads_committed_together`, and the unit tests
`an_abandoned_batch_keeps_held_rows_and_refuses_the_others` and
`a_lost_transaction_leaves_stored_rows_unknown_and_keeps_the_others`. Checked by mutation,
each making tests fail: every helper error counted as failed, answering before the commit,
keeping a failed row's savepoint, removing files after a failed commit, savepoints through
`begin` with a failed statement treated as a refusal, a held row refused when the batch is
abandoned, stored rows refused after a lost transaction, a lost leader answered as refused,
the upload without its own task, `MAX_BATCH` of 1, no budget charge in the batch, no quota
check in the batch. The existing tests of `server/tests/upload_throughput.rs` pass unchanged.

**Measured** ([[upload-group-commit-measurement]], `server/tests/upload_bench.rs`, objects a
second, three runs each on Windows):

| Uploads at once | Windows before | Windows after | WSL2 median before | WSL2 median after |
| --- | --- | --- | --- | --- |
| 1 | 105 to 186 | 173 to 200 | 50 | 70 |
| 8 | 456 to 656 | 705 to 751 | 283 | 296 |
| 16 | 521 to 623 | 773 to 858 | 273 | 352 |

A single upload is unchanged; at 8 and 16 uploads at once Windows stores 1.4 to 1.5 times as
many (means 1.38 and 1.42, medians 1.54 and 1.42), and the p99 latency at 16 falls from 145 to
56 ms; on WSL2 only width 16 stands out of the spread. Nothing measured got slower.

**Open.** A native Linux host and the NAS, a real network and reverse proxy, and a new run of
the whole first sync (`crates/hangar-drive-sync/tests/throughput_bench.rs`). The file and
directory flush of each upload remain one each per object.

**Evidence.** [[upload-group-commit-measurement]].

## Amendment 2026-12-03: Explorer context menu (step 0) and the plan for files on demand

**Context.** The Explorer integration should show synced items in the app and reach their
history from Explorer, and in the long run show a status per file. The research
([[cfapi-explorer-research]]) sets out what each step costs: status icons exist only for Cloud
Files placeholders in a registered sync root, overlay handlers need HKLM, and the Windows 11
menu needs a signed package. The item "Files on demand, stage 1 only" above and the reparse rule
of section 7 keep real placeholders out until a spike and an ADR of their own.

**Options.**

1. Classic static verbs under `HKCU\Software\Classes` with `AppliesTo` per synced folder: no
   admin, no signing, no DLL; on Windows 11 under "Show more options".
2. The modern Windows 11 menu (`IExplorerCommand` in a COM DLL, sparse package): needs real code
   signing ([[windows-explorer-integration]]).
3. A classic `IContextMenu` handler DLL (Nextcloud's way): code in every process with a file
   dialog, the crash risk of an in-process extension.
4. Status icons through overlay handlers: HKLM only, out of reach for the per-user installer,
   and not run below a Cloud Files sync root.

**Decision (step 0 done).** Option 1, in `src-tauri/src/explorer/`: "Show in Hangar Drive" for
files and folders, "Earlier versions" for files, both only below a synced folder. The app writes
the verbs at start, on every change of the folder list and of the language, and removes them
when no folder is left; the uninstaller removes them too (not on an update). Debug builds never
write them. The arguments Explorer passes are untrusted (any program of the same user can send
them to the running app): one known switch and one checked path inside a synced folder, before
and after it is made canonical; the window gets only the folder's id and the relative path, and
shows the folder or opens the existing history dialog. Details and the checks that only work by
hand: [[windows-explorer-integration]].

**Open planning, not decided.** The research recommends, smallest useful step first:

1. **cfapi spike (one to two weeks):** one test folder registered as a sync root unpackaged and
   without admin rights (`StorageProviderSyncRootManager.Register` against `CfRegisterSyncRoot`),
   existing files converted in place and kept hydrated; check status icons, the verbs Windows
   adds, the engine's scan and watcher, virus scanners, Explorer deletes, uninstall cleanup
   (`Unregister`) and a crash of the app. Ends in an ADR that replaces the reparse rule for such
   folders, or drops the plan.
2. **"Status symbols" mode per folder (four to six weeks):** no dehydration; the engine accepts
   placeholders as files, keeps a local state per item and never hashes a dehydrated file; in
   sync and custom states (conflict and error need a COM DLL of their own, a separate sub-step).
3. **Real files on demand (three to four months):** dehydration, `FETCH_DATA` served from the
   transfer lanes, the pin menu; only after step 2 has proven stable. macOS (File Provider) and
   Linux are separate projects.

**Owner decisions before step 1.**

- Accept that status icons mean converting synced folders into a Cloud Files sync root
  (reparse points, the minifilter, other programs behaving differently there), and that the app
  then has to run for dehydrated files to open; replace the "no placeholders" non-goal with an
  ADR after the spike.
- Code signing and an MSIX or sparse package: not needed for steps 0 to 2 except for the modern
  Windows 11 menu and a manifest-declared custom state handler; signing the installer is
  advisable anyway (SmartScreen), separately.
- Per-user installer (today) or per machine: overlays and HKLM registration need admin rights.
- A test matrix of machines or VMs (Windows 10 1809 and 22H2, Windows 11 24H2 and 25H2) with
  common virus scanners.

**Evidence.** [[cfapi-explorer-research]], [[shell-verb-appliesto-docs]].

## Amendment 2026-12-03: the setup's folder step survives the account

**Context.** The confirmed check group creates the account (ux-concept 4.2.1). The snapshot said
`setup: "done"` from then on, so the window left the setup right after step 2, and step 3 (the
first folder, with its native question before files already in it are uploaded) never showed.

**Decision.** The snapshot's `setup` has three values: `needed` (no account), `folder` (this
device created a new account through the setup and has added no folder yet) and `done`
(`SetupState` in `crates/hangar-drive-sync/src/api.rs`). The engine stores
`first_folder_pending` with its state: set when `confirm_recovery_group` creates the account,
cleared by the first folder this device attaches, by any command (`EngineCore::attach`), and
gone with the account. The window shows step 3 for `folder`, also after a reload or a restart.

**Consequences.**
- Pairing and the recovery have their own folder steps and never set the note: they are `done`
  once they joined, with or without a folder.
- State written by an earlier version reads `false` (`#[serde(default)]`): a device that made
  its account under the old rule and has no folder stays `done` instead of landing in the setup
  after an update.
- A folder another program hands over (ADR 0004) is taken in the `folder` state as on a set-up
  device, after its own native question; as the first folder it ends the setup.

**Evidence.** `crates/hangar-drive-sync/tests/setup_state.rs` (needed, folder, done across a
restart; an account folder ends the step; a paired device; state of an earlier version),
`src/setup/SetupFlow.test.tsx` ("folder step").

## Amendment 2026-12-03: a minimum app version, and removing old Git data

Status: proposed. Two follow-ups of the amendment "Git repositories are never synced" (its open
points "carried entries cost space" and "devices of version 0.1.0 stay exposed"), after 0.2 went
out to every device.

### Minimum app version

**Context.** Devices of version 0.1.0 still sync `.git` both ways. Once every device runs 0.2 or
newer, the operator wants old apps kept away for good, and a later protocol change needs the
same lever.

**Options.** A new header or a version field in every request: needs a client change, and 0.1.0
would never send it. The `User-Agent` every app sends since 0.1.0 (`hangar-drive/X.Y.Z`, reqwest's
builder in `crates/hangar-drive-sync/src/http.rs`): no client change, old apps are recognized.
Chosen: the `User-Agent`.

**Decision.**

- `HANGAR_DRIVE_MIN_CLIENT_VERSION` (`X.Y.Z`, `server/src/config.rs`), **off by default**: a
  server update must never cut off devices the owner has not updated, and 0.1.0 cannot even say
  why it stopped. The operator sets `0.2.0` once every device runs 0.2.0 or newer
  (`docs/self-hosting.md`, "Minimum app version").
- The check (`server/src/service/clients.rs`, called first in `authorize_inner` of
  `server/src/http/mod.rs`) runs before rate limits, the session and the body, on every route
  but the health check, and costs no database read. A request without a recognizable app
  version (a script, curl) is served: the check keeps honest old apps away and is no access
  control, since any client can name any version. A refused app gets a throttled
  `operator warning` in the log.
- Its own error code `client_outdated` with **403**, not 500 and not 426: a 426 response
  requires an `Upgrade` header naming a protocol to switch to (RFC 9110, section 15.5.22,
  `[UNVERIFIED: no wiki source page yet]`), and this is an app update. Versions are parsed by
  `hangar_drive_protocol::version::AppVersion` (strict `X.Y.Z`, a build suffix `-N` or `+N`
  allowed in the `User-Agent`).
- The app maps `client_outdated` to `ErrorKind::UpdateRequired` and shows the existing
  "needs an update" banner (`Warning::UpdateRequired`, texts already in all twelve languages).
  The engine then stops asking: it probes the server once an hour (`UPDATE_PROBE_MS`), never
  at every pass, and goes on by itself once the server serves it again (the operator lowered
  the minimum, or the update came). Every nudge of the shell asks at once
  (`EngineCore::ask_server_now`). The banner offers "Try now" (`common.retry`,
  `retry_connection`) next to "Update now", and alone in a build that cannot update itself, so
  the person asks at once after an update by hand or once the operator lowered the minimum; the
  header shows no "Sync now" while this banner stands (its state is "needs your help"). A first
  version offered only "Update now", which left the hourly probe and a restart as the only ways
  back (manager review 2026-12-03). The state is kept in memory only, so a restart asks once at
  once.
- Apps before 0.3.0 know no `client_outdated` and show no message about it. Read in the code at
  tag `v0.2.2`: the unknown code deserializes to `ErrorCode::Unknown`, which
  `NetError::is_transient` counts as transient, so the engine treats the refusal like a server
  that does not answer, retries at every pass and shows the server as not responding after
  `SILENT_AFTER_MS` (two minutes). Such a device stops syncing and is updated by hand before
  the minimum is set.

**Tests.** `server/tests/min_version.rs` (refused on feed and sign-in challenge, health open,
the versions at and above the minimum and a request without a version served, no minimum:
0.1.0 served), `crates/hangar-drive-sync/tests/min_version.rs` (the real server against this
app's own `User-Agent`; the engine with `MemServer::refuse_all`: banner at once, no call for
the rest of the hour, one probe, recovery, and "try now" asking at once), unit tests in `version`, `config`, `clients`,
`error` and `http`, `server/tests/deploy_files.rs` for Compose, `.env.example` and the docs, and
`src/main/MainWindow.test.tsx` ("asks the server again at once from the update banner", with
and without the update button).

### Removing old Git data from the server

**Context.** The `.git` entries 0.1.0 uploaded stay in the server's trees: every device of 0.2
carries them over so that a device of 0.1.0 does not read their absence as a delete. They count
toward the quota and the tree limit, and no window shows them. With end-to-end encryption the
server sees no names, so only a device can find them and upload their removal.

**Options.** The server deletes them: impossible, it cannot see them. Each device drops them on
its own in its next commit: silent data loss on any device still on 0.1.0, which would delete
its real `.git`. A person's action from the folder menu, as an ordinary commit: chosen.

**Decision.**

- `crates/hangar-drive-sync/src/old_git.rs` finds every entry on or below a Git directory
  (`name::is_git_dir`, every spelling) in the server's tree and sums its files' sizes. The
  snapshot carries the sum per folder (`Folder::old_git_bytes`, kept with the folder's other
  numbers and computed again only when the server's tree changed).
- The folder menu offers "Remove old Git data from the server (1.5 GB)" when the sum is above
  zero. The shell asks natively (`confirm::remove_old_git`) and names the folder, the size as
  an upper bound ("up to": another file may share content), that the files stay as they are
  everywhere and the `.git` folders on devices with version 0.2 or newer, that the space is
  freed once the old versions expire, that a device still on 0.1.0 moves its `.git` folders to
  its trash, and that the operator can set the minimum version 0.2.0 first. The window asks
  nothing before it; after the removal the row says so in one line (`folder.oldGitRemoved`).
- Only while the folder syncs or is paused (`old_git_removable`). Every stop has a reason of
  its own (files that look encrypted, a missing folder, an older state or a removed device's
  heads on the server, a newer version's state), and `publish_tree` may carry a side commit of
  this disk's state past it; there the snapshot reports no old Git data, so the menu offers
  nothing, and the engine refuses. That includes the stop at the tree limit: there the remote
  tree is still the last one taken in while the frontier is the head beyond the limits, so a
  commit of that tree without `.git` would silently drop whatever that head brought (manager
  review 2026-12-03); the way out there stays a restore.
- The removal is one ordinary commit of the server's tree without the entries
  (`FolderSync::remove_old_git`, through `publish_tree`), bound to the preview the person
  answered (`EngineCore::old_git_preview`, `remove_old_git`): refused when the server's head
  moved or the entries grew since. Their versions stay in the history and expire with the
  retention like every replaced version; nothing is deleted on the server at once.
- **No undo.** The removal gives no undo token and leaves no last action behind, so its change
  cannot ride along on the undo of a later restore that takes the last action without a commit
  of its own (a trash restore whose items are back already). An undo could not bring `.git`
  back anyway: every restore and undo carries the server's ignored entries over in place of its
  own (`carry_ignored`), and the server's tree has none left. Test
  `removing_old_git_entries_leaves_nothing_to_undo_and_an_undo_brings_none_back`
  (`crates/hangar-drive-sync/tests/git_dir.rs`).
- Devices of 0.2 or newer never touch their real `.git`: the executor leaves ignored entries
  alone, and the guard for incoming mass deletes counts only real files, so the commit raises
  no question on the other devices.
- **No automatic removal.** It would need proof that no device of 0.1.0 is still active in the
  account. The only witness is the server (which apps it saw), and the server is untrusted in
  this design; a wrong answer deletes a real repository on a device. Besides, nothing is
  deleted without the person's decision. With the minimum app version at `0.2.0`, no device of
  0.1.0 can pull the commit at all, which makes the removal safe.

**Tests.** `crates/hangar-drive-sync/tests/git_dir.rs`
(`removing_old_git_entries_clears_the_server_and_leaves_every_disk_alone`,
`removing_thousands_of_old_git_files_asks_no_incoming_delete_question`), unit tests in
`old_git` and `engine` (the answer bound to head, files and bytes),
`crates/hangar-drive-sync/tests/commands.rs` (refused while stopped for suspicious changes),
`crates/hangar-drive-sync/tests/tree_limits.rs` (neither offered nor run at the tree limit),
`src-tauri/src/confirm.rs`
(question and sizes in every language), `src-tauri/src/commands.rs` (nothing to remove asks
nothing), `src/main/oldGit.test.tsx` (menu entry with size, "no" keeps it).

**Open.** The space a real repository adds is still not measured. The release notes of the
version that ships this (telling owners to update every device, then set the minimum and remove
the old data) are the owner's call.

## Amendment 2026-12-03: large folders planned in steps

**Context.** After the amendment "the window never waits for the engine" the walk and the
hashing of a large folder stop for a waiting command, but the whole-tree work after a scan still
ran in one piece on the engine thread: the plan (0.3 to 0.65 s at 184,000 files), the encoding of
the merged tree (0.9 to 2.7 s, two index reads per file) and the first upload part of a new plan
(the check for stale contents, the ask which objects the server lacks and the queue in read
order, 0.4 to 2.6 s). At 140,000 to 180,000 items a pause, a resume or a snapshot waited 3 to 8 s
([[stepwise-planning-measurement]]: longest wait 8,110 ms). Goal: no command waits much longer
than 100 ms on the engine thread, with the plan's result unchanged and every protection (mass
delete guard, check for suspicious changes, held changes, the delete delay) as before.

**Options.**

1. **A plan made in steps on the engine thread**: keep the merge's state, stop at the budget or
   for a command, and drop it on any change. Rejected for the merge: `merge3` walks the three
   trees in several passes with maps between them; making each pass resumable means a second,
   hand-written state machine for the most delicate code of the engine, for 0.3 to 0.65 s. Taken
   for the encoding, which is a simple bottom-up loop over directories.
2. **The merge on a helper thread from copies (chosen for the merge).** The planner is a pure
   function of the three trees and a few small sets; a copy of a tree of 185,840 items takes
   33 ms. The engine takes the result only while the inputs it was made from are still the
   folder's.
3. **Incremental planning** (amendment "sync throughput and several engines", step 3): plan only
   what changed since the last plan. Rejected for now: it changes what the planner decides from,
   needs its own proof of equality with the plan of the whole trees, and does not help the first
   sync of a folder, where every item is new. Still the way to bound the steady state of a large
   folder.
4. Trees shared between threads (`Arc` with copy on write) instead of copies: rejected, the copy
   is 33 ms and the engine stays the one owner of its state.

**Decision (done).**

- **The merge runs on a planning thread** (`crates/hangar-drive-sync/src/plan_job.rs`,
  `PlanJob`, `PlanRequest`). The request holds owned copies of the remote, synced and local
  trees, the delayed, restored and held back items, the exclusions, the label words, the device
  name and the date. New item IDs (conflict copies, kind changes) come from `SeededIds`: a
  32-byte seed the engine draws from its generator, stretched by SHA-256 with a label and a
  counter, never `ROOT`. The plan is thus a function of its request: on the thread it equals the
  plan made at once from the same request. A panic on the thread is caught and becomes a failed
  plan (`SyncError::Invalid`); a thread that cannot start plans on the engine thread.
- **The engine thread waits in slices of 5 ms** (`PLAN_WAIT_SLICE`) and keeps the job when the
  budget is spent or a command waits (`FolderSync::plan_in_steps`, `PendingPlan`,
  `PlanStage::Merge`). The kept plan is keyed like a pending publish (`PendingKey`: the editions
  of the three trees, the server's head and root, the writable generation) and dropped when any
  of them changed; also by every change the person stores outside a round (`FolderSync::save`),
  a folder that does not run (`release_transfers`), a new place (`discard_partials`),
  `forget_disk` and a re-anchor (`drop_pending_work` in place of `drop_pending_scan`). A
  dropped job's thread finishes alone and its result goes. A plan is never taken from inputs
  that are no longer the folder's.
- **The guards run on the engine thread when the merge is taken**, as in `plan_round`: the mass
  delete guard (when it holds deletes, a second merge on the thread with the first merge's
  delayed deletes and the held ones, as before), the incoming delete guard, the conflict copies
  for the report. The suspicious-change check runs before the plan in every round as before,
  and the sets a plan holds back (`plan_sets`: restored, suspended, delayed) are taken when the
  plan starts; time passing while it is kept only keeps a delete delayed one round longer.
- **The encoding goes on across rounds** (`codec::Encoding::step`, `PlanStage::Encode`): it stops
  after 64 entries (`ENCODE_STEP_ENTRIES`) or a directory node when the budget is spent, or when a
  command waits once it has encoded for the scan's share in the round (`SCAN_YIELD_MS`), so it gets
  on while commands keep coming. `codec::encode` runs the same steps without a stop. The encoding
  now records the generation of each chunk list it read (`Encoded::chunk_generations`), so the
  upload's check for stale contents no longer reads every list again (0.45 s at 184,000 files).
- **A kept plan is finished before the next scan** (`round_inner`): a scan that changes the
  local tree would drop it, and during a long preparation, where nearly every round ends a
  scan, no plan would ever finish and nothing would go up. What the watcher reports meanwhile
  waits in the scan scope for the round after the plan. The executor checks every operation on
  the disk itself, so a file the person changed while the plan was kept is never overwritten or
  deleted; the next scan reads it and the next plan sends it. The round's stop after its scan
  for a waiting command is skipped while a plan is kept: no scan ran, and the plan stops for the
  command itself.
- **The first upload part of a new plan goes on across rounds too** (`FolderSync::build_job`,
  `JobBuild`, `QueueBuild`): the ask in queries of the protocol's size (`MAX_MISSING_QUERY`),
  then the queue in read order in slices of 512 items, stopping between them when the upload
  phase is spent or a command waits. A job made in parts is kept for the same root, generation
  and candidates and dropped once a publish is done; one made across rounds asks once more
  before the upload reports done (`asked_round` 0), since the server may have dropped uploads
  meanwhile. The ask before an upload reports done goes on across rounds the same way
  (`UploadJob::check`). The queue's order is unchanged: chunks the disk cannot produce first,
  then by path and chunk index, sealed objects last.
- **The end of a scan builds the local tree as its changes** against the old one instead of a
  second tree of every item (0.3 to 0.7 s at 184,000 items, now 0.1 to 0.3 s): an item whose
  node is unchanged is not inserted again.

**What stayed in one piece after the first step.** The identification of a fresh scan's items
with its hash jobs (0.5 to 1.3 s at 184,000 items), the end of a scan (building the local tree
and storing it in one transaction) and the index entries of uploaded objects
(`codec::remember_uploaded`: 27.5 s for 185,841 objects, one row at a time, on the engine thread
in the commit). The second step below takes all three apart. Still in one piece: the hourly
cache pruning (it encodes two trees) and the pull, re-anchoring and restores, as before.

**Second step (done, same day).**

- **The identification runs on a thread of its own** (`crates/hangar-drive-sync/src/identify.rs`,
  `identify`, `IdentifyRequest`, `Identified`; `FolderSync::begin_identify`, `identify_step`,
  `finish_identify`, `ScanStage::Identify`). The engine thread first does what needs the disk or
  changes the folder's state: held directories leave the scan, a file ID found at two paths is
  read again (now with sorted pairs instead of a map of lists), the entries that cannot sync
  are noted. The thread gets copies of the three trees, the file IDs, the partial hashes, the
  rehash set and the walk's entries and returns the items, the moves, the hash jobs and the
  findings by item. The engine takes the result while the pending scan's key (`ScanKey`: the
  three trees' editions and the generation) is unchanged, and while the hold of large transfers
  and the rehash set are the ones it began with; otherwise the scan starts afresh with its paths
  reported again (`IdentifyEnd::Stale`). The person's change drops it as any kept scan. Then the
  engine notes the findings, and asks the index for the chunk lists of changed files in slices
  of 256 (`COMPARE_STEP_FILES`), stopping between two.
- **New item IDs of a scan have a common prefix** (`identify::ScanIds`): 64 bits stretched by
  SHA-256 from a seed the engine draws, then a counter of 32 bits, then 32 bits stretched from
  the seed and the counter (the last part since the review fixes below); never the root, never
  an ID a tree holds. One scan's new items are next to each other and in the order they are
  made in the index, whose rows are ordered by item ID. With IDs at random a piece of 4,096 new
  items touched a page per row: 300 to 470 ms a piece while uploads ran, 52 to 89 ms with the
  prefix ([[stepwise-planning-measurement]]). Two scans share a prefix with a chance of 2^-64.
- **The end of a scan builds the new local tree on a thread**
  (`crates/hangar-drive-sync/src/rebuild.rs`, `build`, `BuildRequest`, `Built`;
  `FolderSync::begin_end`, `end_step`, `finish_end`, `ScanStage::End`, `Ending`) from a copy of the
  old tree, and names the new items that may be **stored ahead** of it: those whose directory is in
  the stored tree or stored ahead before them (parents first), and whose name no item of the old
  tree holds in that directory (comparison key without case). The engine stores them in transactions
  of 4,096 (`SAVE_STEP_ITEMS`, with their file IDs), at least one a round, and takes the tree once
  all are stored; the save after the scan writes the rest (changed and removed items, the meta
  data). The tree marks the rows stored ahead as saved (`Tree::mark_saved`). **Crash safety:** after
  any piece the index holds the old tree plus new leaves and subtrees: no item without its
  directory, no two items of one name in a directory; the full scan after a restart takes it as the
  disk at the last scan. Only a tree with nothing unsaved gets rows stored ahead. **A dropped end**
  (a change of the person, a changed key, a write error) leaves its stored rows to
  `FolderSync::stray_rows`, which the next write removes, before any new piece is stored, so a scan
  made afresh never meets them.
- **Small folders keep the order of a round**: below 20,000 items (`THREAD_ITEMS`) the plan, the
  identification and the new tree are made at once, without a thread (`Job::ready`). Before, a
  command that waited from a round's start left even a tiny folder's plan for the next round
  when the thread was not through within its first wait slice of 5 ms, which happened under load
  (`a_waiting_command_stops_a_large_download_between_chunks` in `tests/large_transfers.rs`
  failed once in WSL). A command that comes while a large scan hashes goes before its end
  (the copies of the trees take 50 ms at 184,000 items, more under load).
- **Index entries of uploads** are written per round, for the objects that landed in it
  (`FolderSync::remember_landed`, `FolderSync::remembered`, kept by the cache pruning, dropped
  once a publish is done); the commit writes only the rest. `Store::put_uploaded` and
  `Store::mark_committed_all` write a batch in one transaction with prepared statements:
  185,841 entries 2.9 to 3.1 s instead of 27.5 s, a round's 200 in 28 to 33 ms; all contents
  marked committed 175 to 198 ms. An entry written before its commit is what the commit did as
  well: it wrote them before it sent.
- `plan_job::Job<T>` is the thread job of all three, with `JobGate` for tests that need a job
  still at work (the plan's threads have a gate of their own, `FolderSettings::plan_gate`); a gate
  that can close (`JobGate::closed`) exists only in tests and with the `test-support` feature.

**Tests.** `plan_job.rs`: `a_plan_made_on_the_thread_equals_the_plan_made_at_once` (with
conflict copies that need new IDs; equal to `plan` with the same IDs),
`seeded_ids_are_distinct_and_never_the_root`, `a_job_reports_running_until_its_plan_is_made`,
`a_dropped_job_lets_its_thread_finish_alone`. `codec.rs`:
`an_encoding_stopped_at_every_point_equals_the_encoding_at_once` (also fresh, with objects known
to the index), `an_encoding_stops_at_its_deadline_and_goes_on` (2 ms deadline, 20,000 files: the
small form of the large measurement). `folder.rs`:
`a_queue_made_in_steps_equals_the_queue_made_at_once`. `tests/engine_budget.rs`:
`a_waiting_command_stops_the_plan_and_the_next_passes_go_on_with_it` (nothing sent while the
plan is kept; the folder gets up to date with a command in every pass),
`a_persons_change_drops_a_kept_plan_and_nothing_is_lost`,
`files_changed_while_a_plan_is_kept_go_up_as_they_are_now` (a second device gets the new bytes,
a file deleted meanwhile is gone there). Checked by mutation: a kept plan never taken up again
fails the first, a pause that keeps the plan fails the second, the plan in one piece fails all
three. The large measurement: `command_latency` in `tests/throughput_bench.rs` and
`measure_the_whole_tree_steps_of_a_large_first_sync` in `tests/perf_paths.rs` (both
`#[ignore]`).

**Measured** ([[stepwise-planning-measurement]], a command a second, 184,000 files):

| | Before | After (two runs) |
| --- | --- | --- |
| Median wait | 16 ms | 26 ms, 28 ms |
| p90 | 734 ms | 610 ms, 962 ms |
| Longest wait | 8,110 ms (plan and encoding) | 1,138 ms, 1,929 ms (identification) |
| Commands over 1 s | 5 of 51 | 2 of 60, 8 of 82 |
| Preparation | 75 s | 69 s, 99 s (other builds ran) |

**Tests of the second step.** `identify.rs`: `the_order_of_the_walk_does_not_change_the_items`,
`a_scans_new_ids_share_a_prefix_and_end_in_bits_no_other_id_tells`. `rebuild.rs`:
`only_new_items_that_fit_the_stored_tree_go_ahead`. `tests/engine_budget.rs`:
`items_identified_on_their_thread_across_passes_are_the_items_identified_at_once` (the thread
held by a gate across passes; the folder ends exactly as one identified in one round, a second
device reads the bytes), `a_persons_change_drops_a_kept_identification_and_nothing_is_lost`,
`an_app_that_ends_while_a_scan_stores_its_tree_leaves_a_valid_index` (the app ends between two
pieces: the stored local tree has every item below its directory and no name twice, and the
restart syncs every file once), `a_dropped_scan_end_leaves_nothing_of_its_tree_in_the_index`.
`perf_paths.rs` measures the batch writes and the pieces.

**Measured, second step** ([[stepwise-planning-measurement]], [[stepwise-planning-remeasurement]], a
command a second, 184,000 files, two runs on a machine under parallel load, the second by the
acceptance review): median 26 and 31 ms, p90 68 and 95 ms, longest 225 and 386 ms in two runs; none
of 363 and 1 of 220 commands over 250 ms, 16 and 21 over 100 ms, none over 1 s (before the second
step: longest 1,138 and 1,929 ms).

**Review fixes (2026-12-04).** The security and the acceptance review of the two steps found
the following; each fix has a test that fails without it (checked by undoing the fix).

- **Objects the server dropped are sealed again** (security M1). Nodes and manifests written to
  the index as landed (`remember_landed`) but never committed are dropped by the server after
  24 h (`PENDING_MS`). The upload queue then held an object with neither a sealed blob nor a
  source on the disk, stopped as if the disk had changed, scanned the whole folder and met the
  same object again, without end. Now such objects (`FolderSync::lost_objects`: queued, no chunk,
  not sealed now) leave the index (`Store::forget_uploaded`) and the round ends as a changed
  disk; the next plan seals them again.
  Test: `an_upload_whose_objects_the_server_dropped_after_a_day_goes_up_after_a_restart`.
- **Rows stored ahead carry the check for suspicious changes** (security M2). The end of a scan
  judges the scan's files (`suspicious_verdicts`) before the new tree is built, and the files it
  flags or holds already (`held_back` of `BuildRequest`) are not stored ahead; they wait for the
  save after the scan with their verdict. Before, an app that ended between two pieces left a
  file that looks encrypted in the index without its hold, and the restart sent it.
  Tests: `a_file_that_looks_encrypted_stays_held_when_the_app_ends_while_its_scan_stores_its_tree`,
  `a_held_back_file_waits_for_the_save_after_the_scan`.
- **A change of the person takes a dropped end's rows out in its own write** (security N1):
  `FolderSync::save` outside a round drops the kept work first and removes its stray rows in the
  same transaction. Test:
  `a_persons_change_takes_the_rows_of_a_dropped_scan_end_out_in_its_own_write`.
- **At most one thread at work per folder and kind** (security N2, `plan_job::JobLane`): a dropped
  job keeps its kind's lane until its thread is through; a job started meanwhile waits for the lane,
  and one dropped before its turn ends without working, its copies with it. At 1,000,000 files (100
  a directory, names of 24 characters) a copy of a tree takes 303 MiB (314 bytes an item), the file
  IDs 33 MiB and the walk of every file 189 MiB (`tests/perf_memory.rs`, release build,
  [[scan-ids-and-job-memory-measurement]]): a plan's thread holds about 0.9 GiB, an identification's
  or a new tree's about 1.1 GiB. At most two jobs **of one kind** per folder (the one at work, the
  one that waits) hold them at a time; the lanes of the plan, the identification and the new tree
  are separate and may all be busy at once, so a folder holds up to six such sets: about 6.2 GiB
  at 1,000,000 files (2 x 0.9 + 2 x 1.1 + 2 x 1.1 GiB). In the usual course far fewer run: the
  identification and the new tree of one scan follow each other, and a kept plan is finished
  before the next scan; the six need dropped jobs of every kind still at work. One lane for all
  three kinds would bound it at two sets, but a dropped plan's thread (0.6 s at 184,000 files)
  would then hold back the next scan's identification, which the latency measurement does not
  cover; not done. Tests: `a_dropped_job_keeps_its_lane_until_its_thread_is_through`,
  `a_job_dropped_before_it_began_never_works`.
- **The lower half of a scan's IDs is no plain counter** (security N3): 32 bits of it are stretched
  from the seed, so an ID does not tell the next one. The review asked for all 64 lower bits
  stretched; measured at 184,000 items on an idle disk, that scatters the pieces of the stored tree
  again: 269 and 274 ms a piece of 4,096 (longest 449 and 634 ms), against 8 and 10 ms with a
  counter and 11 ms with the counter of 32 bits before 32 stretched bits
  (`measure_the_whole_tree_steps_of_a_large_first_sync`, [[scan-ids-and-job-memory-measurement]]).
  Test: `a_scans_new_ids_share_a_prefix_and_end_in_bits_no_other_id_tells`.
- **A plan is kept only in a round with a budget** (acceptance N1): a round without one (an
  undo, a restore) plans at once and drops a kept plan, so it never waits for a plan of before.
  Test: `an_undo_while_a_plan_is_kept_scans_first_and_lets_the_plan_go`.
- **A kept plan dropped again and again does not starve the scan** (acceptance N2): a plan
  dropped for a changed key in a round that did not scan ends the round, so the next one scans;
  from the second drop in a row on (`PLAN_DROPS_AT_ONCE`) the plan is made at once. Before,
  another device that committed in every pass kept this device from ever scanning. Test:
  `a_plan_dropped_by_another_devices_commits_in_every_pass_still_lets_a_file_go_up`.
- **A continued upload job stops after a slice** (acceptance N3): the queue's step looks at its
  stop also in a round that asked the server nothing. Test:
  `a_continued_upload_job_stops_after_a_slice_of_its_queue`.
- **The IDs of uploads are kept when their plaintexts do not fit** (acceptance N5):
  `Store::put_uploaded` commits the IDs in one transaction and the plaintexts of the cache in a
  second one whose failure is no error; a full volume may roll back the whole transaction a
  statement fails in (SQLite's `SQLITE_FULL`). Tests:
  `a_full_index_keeps_the_ids_of_an_upload_without_its_plaintexts`,
  `forgotten_uploads_leave_only_their_ids`, `batch_writes_store_what_single_writes_store`.
- **Tests that were missing** (acceptance N4):
  `an_identification_made_before_a_hold_switched_on_is_dropped_and_nothing_is_lost`
  (`IdentifyEnd::Stale`: every file goes up exactly once),
  `landed_objects_are_in_the_index_before_the_commit_and_the_next_plan_seals_none_again`.
- **A scan that fails part way keeps the files it was told of** (follow-up of the acceptance
  review): a thread that failed or a piece the index refused ends the round with an error, and
  the paths the scan took are gone with it; the engine makes the next scan of a failed round a
  full one (finding E2E-2), so those files go up in the next rounds, not with the hourly scan.
  No change was needed. Test: `a_piece_the_index_refuses_leaves_the_reported_paths_for_the_next_scan`
  (fails once the full scan after a failed round is taken out).

**Open.** Waits of 100 to 386 ms remain at the end of a large scan: the copies of the trees
for the new one and taking it (dropping the old tree), which grow with the folder and with the
machine's load. While a first sync of 40,000 files uploads, commands waited a median of 244 ms
and up to 8.7 s (measured before the second step, cause not measured). The steady state of a
large folder, where incremental planning would also save the copies and the merge.

**Evidence.** [[stepwise-planning-measurement]], [[stepwise-planning-remeasurement]],
[[scan-ids-and-job-memory-measurement]].

## Amendment 2026-12-03: storage overview

The owner asked for a storage overview with three parts: the account's use on the server, split
into current files, earlier versions and trash, and what is free up to the quota; the folders
and files that take the most; and a way to free earlier versions of a folder or file early, but
only if that is safe. The first two are built; the third is decided against, and the overview
says when the space comes free by itself instead.

### No early freeing of earlier versions

Section 5 stays as it is: no client API deletes commits or objects, and retention is the
operator's alone (`HANGAR_DRIVE_RETENTION_DAYS`, `HANGAR_DRIVE_RETENTION_MIN_COMMITS`, the CLI
purge). Every protective layer considered fails on the same point, that a compromised device holds the
same keys and session as an honest one:

- **A purge call for the person's devices** is the ransomware's call as well. Earlier versions
  are the way back after malware encrypted or deleted files on a device (section 5); a device
  that can shorten their window can take the way back first.
- **A delayed purge with a cancel window** (free in N days unless another device objects) is
  either shorter than the retention window, which only weakens the guarantee, or as long, which
  frees nothing earlier than the window does today.
- **"Only versions older than X days"** is a shorter retention window under another name.
- **A native question on the device** protects against a hijacked webview, not against malware
  that calls the API directly with the device's session.
- **The recovery code as a second factor** would be typed on the possibly compromised device and
  then be known to the malware, which defeats the code's purpose for recovery.
- **What the person gains is nothing:** retained bytes do not count against the quota
  (section 5, "Quota and retained storage"). Only the operator's disk gains, and the operator has
  the CLI purge and the retention settings.
- **A per file purge cannot be checked:** the server knows no names, and one chunk can belong to
  an earlier version of one file and the current version of another (content addressing), so
  the server could not tell what a purge "of this file" may delete.

Instead the overview names the window ("Dein Server hebt sie 30 Tage auf"), what comes free in
the next seven days, the day by which everything with a date is free, the part held without a
date (the newest states up to the minimum count, anomaly pins), and a "why" in plain words. From
the largest files a button opens the file's earlier versions in the restore view.

### What the server reports: `GET /api/v1/account/usage`

`ApiCall::GetUsage`, reply `AccountUsage` of `hangar-drive-protocol`; only for a regular
device's session and only for the session's own account, which comes from the session alone.
Recovery sessions are refused. Rate limit `Scope::UsageAccount`: 12 per minute per account (the
engine reads at most once a minute; the limit keeps a looping client from making the server
walk its tables). Per folder of the account that holds live or retained bytes:

- `live_bytes`: the folder's live counters (padded sizes; data and directory nodes);
- `retained_bytes`: declared objects no current head holds, in folders that are not retired,
  plus every object of a retired folder (live 0 there);
- `frees`: day steps (`FREE_STEP_MS`, at most `MAX_FREE_STEPS`, the tail merged into the last
  step) of when those bytes leave the window by the rules of `service::retention`: the window
  starts when the last head that held a group of objects was superseded, or at the side commit
  that holds it if that is later; for a retired folder at its retirement. Ended windows count to
  the current day (the next GC run takes them);
- `kept_bytes`: retained bytes without a date, held by one of the newest heads up to the minimum
  count or by an admitted anomaly pin.

The account adds `quota_bytes`, `live_bytes`, `retention_days` and `min_commits`. The report is
read only; it changes no row. Tests: `server/tests/usage.rs` (a replaced file is retained until
its window ends and then the GC takes exactly it; the newest heads keep bytes without a date; a
retired folder is retained whole until its window ends; a pinned tree is kept; only the own
account and never a recovery session; one report per account at a time; a report whose client
went away keeps its slots until its reads end; two reports on the whole server, a third waits
and is refused after its wait), unit tests of the day steps and of the tally per folder in
`service/usage.rs`.

**Load (security review M1).** Each report reads every retained object of the account, so the
rate limit alone does not bound the work. An account makes one report at a time
(`OwnedReportSlot`; a second is refused at once with `rate_limited`, `Retry-After` 2), and the
whole server makes at most `REPORTS_AT_ONCE` (2, a semaphore); a report that finds both in use
waits up to 10 seconds and is then refused with `rate_limited`. The reads run in a task of their
own that holds both slots until they end, also when the client goes away: SQLite finishes a
statement under way and keeps its pooled connection until then, so slots tied to the request
would be free while the work goes on. The connection goes back to the pool before the tally,
and the tally per folder runs on a blocking thread. Reports are not cached on the server, so a
folder just removed or filled is never shown as it was. The operator's view of these limits is
in `docs/self-hosting.md`.

**What the server learns:** nothing new. It computes the report from the counters, refs,
commits and pins it keeps anyway; the call tells it only that someone looked.

**Trust:** only the display depends on it, as for the last seen times. A malicious server can
show wrong numbers; it cannot use the report to delete anything, and no sync or retention rule
of the client reads it.

### Earlier versions and trash are one figure

The server sees objects, not files: an object that left the current tree because its file was
replaced and one that left because its file was deleted look the same, and one chunk can be
both. Telling them apart on the client would mean downloading and decrypting every retained
tree of every folder. So the overview shows "Frühere Versionen und Papierkorb" as one figure.

### What the client computes: names and the largest files

The engine (`crates/hangar-drive-sync/src/storage.rs`, `EngineCore::storage_overview`) joins the
report with what only the client knows: folder names, where each folder is (on this device, on
other devices only, deleted and still restorable) and the ten largest files of the folders on
this device. The files come from each folder's current tree as the server holds it (the
`remote` tree, so the list matches the server and every listed file has versions), with ignored
entries left out. One walk per tree keeps only the winners in a bounded heap; its result is
cached per folder with the tree's edition and a fingerprint of the exclusion rule
(`Excluded::fingerprint`; a count of exclusions would miss one place swapped for another,
security review L2), so opening the overview again walks no tree that did not change
(`walks_on_this_thread` in the tests). The server's report is read at most once a minute, only
while the server answers and never during a setup or a recovery; while the server does not
answer, the last answer is shown for ten minutes after it was read (`USAGE_STALE_MS`), so no
free space or date that may have passed is shown as current. A `rate_limited` reply is asked
once, without the retries of other calls that would hold the engine's thread for their waits;
it counts as an answer: the last report stays and the next read waits 15 seconds
(`USAGE_RETRY_MS`). Without an earlier report the overview says the server is busy
(`StorageReach::Busy`), not unreachable. Until the next read is due, opening the overview again
repeats how the server answered the last read (`UsageReach`), so a read that failed for the
network does not turn into fresh looking numbers a moment later. Without the report (an older
server, or offline) the overview shows the sizes from this device and says so. The snapshot's
`retention_days` takes the server's value once a report was read.

**Days left of a deleted folder (security review L1).** The operator may keep deleted data
shorter or longer than the 30 days this app assumes, so once a report was read the days a
folder deleted everywhere can still come back follow it (`storage::days_left`): the day the last
of the retired folder's bytes with a date comes free, else the reported window counted from the
deletion. Only without a report do the 30 days count. The overview and the list of deleted
folders in the snapshot use the same rule (`EngineCore::deleted_days_left`).

### Open

- Tidying local data (quarantine, conflict copies), named in the amendment of 2026-11-29, is not
  part of this step.

## Amendment 2026-12-04: ignore file per folder

Builds on the amendment "generated directories excluded per device" and keeps its per-device rule.
The owner decided (2026-12-04) that a folder also gets one rule for the whole account: a file
`.hangarignore` at its root, written like a `.gitignore` and synced with the folder, so a rule
written on one device holds on every device. Together with quiet exclusions (below) this removes
the two questions "Ausnehmen?" and "Sollen sie auch auf deinen anderen Geräten verschwinden?" for
build output. Code in `crates/hangar-drive-sync/src/ignore_file.rs` (rules, bounds, which text
holds), `folder/ignore.rs` (reading, the first file, quiet exclusions), `exclusions.rs`,
`ignored.rs`, `folder.rs`, `engine.rs`; shell `src-tauri/src/ignore_list.rs` and the commands
`edit_ignore_file`, `resolve_ignore_change` and `set_auto_exclude_generated`; window
`src/main/FolderList.tsx`, `src/main/BannerArea.tsx` (`generatedExcluded`, `ignoreChanged`,
`ignoreHeld`), `src/settings/SettingsDialog.tsx`. The security review of the feature (findings
M1, M2, N1 to N4, and the follow-up R1 to R6, below) changed it before its release.

### The rules

- **Only the file at the root counts** in this version; a `.hangarignore` deeper down is an
  ordinary file. Names compare without regard to case, so a folder decides the same on Windows,
  macOS and Linux.
- **Syntax** of `.gitignore`, parsed by the `ignore` crate (`ignore::gitignore`; Unlicense OR
  MIT, used under MIT; maintained with ripgrep; pulls `globset`, `bstr`, `crossbeam-deque`,
  `crossbeam-epoch`, all MIT or Apache-2.0; rust-version 1.88, below the workspace's). The
  alternative, a parser of its own over `globset`, would repeat the anchoring, `**`, directory
  and `!` rules that the crate already gets right and tests. As in Git, nothing below an ignored
  directory can be taken back by a `!` line.
- **What a match means:** it is ignored exactly like a `.git`: never scanned, uploaded,
  downloaded, written, renamed or deleted here. What the server holds there already stays as it
  is: it is carried over unchanged, and deleting it here never goes out and never counts towards
  the delete question. Deletes below a directory this device excludes never count either (tested
  with 150 files below each). A delete question that is open when a rule comes and names what
  the rule covers now is dropped: that delete never goes out anyway (`plan_round`).
- **What no rule reaches:** the root, the file itself and the reserved `.hangar-drive`. A path is
  always below the root, so no pattern names anything outside it; a name with a backslash (a
  Linux name Windows cannot hold) matches no pattern, so every platform decides the same.
- **A rule taken back** brings the entries back as new: what is no longer ignored leaves the
  synced tree and the list of deletes seen, and a full scan follows, so it is uploaded or
  downloaded like any new entry and nothing is read as deleted. Where both sides hold a different
  version, both are kept (a conflict copy); the notice below says so.
- **Renames, parking and unparking** (finding N4) ask the rules with the kind the disk holds at
  the source (`refuse_at` in `folder.rs`): a pattern for directories only (`cache/`) refuses a
  directory and lets a file of that name pass, both for the source and the target of a rename.
  When the source cannot be read, the move is refused if either kind would be.

### A change is never silent

The file comes from every device of the account, so one device that is not the person's (a
stolen laptop before its removal, a device with a hostile build) could write `*`: every other
device would stop uploading while that device deletes on the server. Finding M1 of the review;
code in `folder/ignore.rs` (`IgnoreChange`, `IgnoreNotice`, `HeldIgnore`).

- **Named:** a change that takes files off the sync, or brings ignored ones back, is named in a
  banner (`ignoreChanged`, calm tone) with both numbers and the device that wrote it when the
  timeline since the last applied version names exactly one other device. Buttons
  "Ignorier-Liste öffnen" and "Verstanden"; only "Verstanden" acknowledges. Several changes
  before that add up in one notice. The numbers count files, not directories, in the synced tree
  and in the local tree, so a file not uploaded yet counts too (follow-up R1; an entry of both
  counts once).
- **Every change of another device is named** (follow-up R1), also one that takes no file there
  now: `/*` with a `!` line for every name at the root changes nothing for what exists and stops
  every new file there. The banner then says "Für Dateien, die es schon gibt, ändert sich
  nichts. Neue Dateien, die zur Liste passen, werden nicht synchronisiert." A change of this
  device that changes no file stays unnamed.
- **Held:** a change that came down from the server and would take many files off the sync
  (`hold_deletes`, the bound of the delete question: at least 1000, or at least 100 and at least
  25 %), or whose patterns match practically everything (`matches_everything`: a file or a
  directory with a name nobody uses matches), is not put in effect; the second holds whatever it
  counts (follow-up R1). Like the delete question, the bound sums the changes of other devices
  within 24 hours, against the fewest files the folder
  held over that time (`IgnoreChange::recent`, follow-up R2), so a change cut into pieces below
  the bound waits once the pieces add up. Only the end of the window or the native yes to a held
  change starts the sum again; "Verstanden" does not (follow-up R5), since a compromised window
  could otherwise empty the sum with a call that asks nothing natively. The old rules
  hold and uploads go on, and a banner (`ignoreHeld`, attention tone) names the folder, the
  number, and the device with the date it joined the account (as the incoming delete question,
  security review L5). "Bisherige behalten" is the primary button: it writes the text in effect
  back into the file (an empty file where there was none, so a missing file cannot read as "take
  the defaults"), which every device syncs. "Übernehmen" asks natively with the number first
  (`confirm::ignore_held`) and then applies the text. Each held change has a revision, and an
  answer to an older one changes nothing (`stale`), so a newer text is never accepted by a
  click on an older banner. A held change survives a restart (`ignore_change` in the meta).
  A newer version of another device that does not wait replaces a held one at once, also while
  it waits for its minute, and "Übernehmen" reads the disk again and applies only when it still
  holds the text the banner named (follow-up R3).
- **Own and foreign:** a text written on this disk is the person's own (an editor, "Ignorier-Liste
  bearbeiten", a checkout) and holds at once, still with the notice. Only a round that downloads a
  new version of the root file (`note_ignore_download`, before the plan is applied; any part of
  the version counts, a new time alone too) marks the file as another device's. The first read
  after it stores the text that came down (`IgnoreChange::downloaded`, kept over a restart).
  Only a text that differs from it and from the held one is the person's own; their edit while a
  change waits then replaces it and holds at once (follow-up R3). A file written again with the
  same text stays the other device's: a new time sent by that device, the person saving the
  held list unchanged, a backup or virus scanner writing it anew (follow-up R4; before, any new
  stamp counted as an own edit and let a held `*` through).
- **At most one change a minute** (finding N1, `IGNORE_REAPPLY_MS`): each one scans in full and
  may join entries back with conflict copies, so a file switched back and forth waits, and the
  text on disk when the minute is over holds. `next_due_in` wakes the engine for it. The check
  for a held change comes first (follow-up R3): a large change of another device waits for the
  person at once, not for the clock.
- **Work kept across rounds follows the rules:** a scan and a plan made in steps (amendment
  "large folders planned in steps") are kept only while their key matches, and a rule change
  that matches only what the server holds changes none of the trees in those keys. A counter of
  rule changes (`IgnoreState::epoch`) is part of both keys, so a kept scan starts again and a
  kept plan goes once the rules change, and neither is taken under rules it did not begin with.
  For the same reason the storage overview's cache of a folder's largest files (amendment
  "storage overview") keys on a hash of the rules' lines as well (`Excluded::fingerprint`).

### Which text holds

Every device takes the rules from its own disk. While the file is missing here, the rules stay as
they were as long as the synced tree still holds it (a delete not gone out yet, an editor that
saves by delete and write); the defaults hold while the file is on its way down from the server;
none once it is gone everywhere. A file that cannot be read now keeps the rules as they were.
Such a read, a file missing while the synced tree still holds it, and a text that does not
compile are no answer (`read_decides`): the folder reads again next round and settles nothing on
them, so a held change stays held and the same text afterwards stays the other device's
(follow-up R6; before, such a read counted as "back to the rules in effect" and dropped the held
change). The
text in effect is stored with the folder (`ignore_rules` in the folder's meta), so after a restart
the rules are the same before the disk is read again. A file is read again only when its size,
time or file id changed.

**Bounds** for a file that comes from other devices: at most 64 KiB and 1000 lines are read, a
line longer than 512 bytes is skipped, as is a line that is no pattern. The patterns compile to
finite automata (`regex-automata` through `globset`), which match in time linear in the path;
a unit test runs a pattern of 60 wildcards against a name of 200 characters that almost
matches.

### The first file

- Made when a folder is added (every path through `attach`), when it is missing; one that is there
  is never replaced. Folders added before this version get it once, at their next round; the
  folder's meta remembers that (`ignore_file_seeded`), so a file the person deleted stays deleted,
  also after a restart. Before writing, the round looks at the disk, the server's tree and the
  synced tree; a file on its way down is never answered by a new one.
- Two devices that make it at the same time make the same bytes; the merge takes equal new files
  as one (`same_content`), so no conflict copy is made (tested).
- **Content:** an English comment header and only names that are generated beyond doubt:
  `node_modules/`, `__pycache__/`, `.venv/`, `.pytest_cache/`, `.mypy_cache/`, `.ruff_cache/`,
  `.tox/`, `.gradle/`, `.next/`, `.nuxt/`, `.svelte-kit/`, `.turbo/`, `.parcel-cache/`. Not
  `target/`, `build/` or `dist/`: people give their own work these names, and a Cargo `target`
  is found by its `CACHEDIR.TAG` anyway. Office and LibreOffice lock files are on the built-in
  list already.
- **Why `__pycache__/` is in the list although detection avoids it:** detection asks about a
  directory per device and stays silent where a signal could be a person's own folder. The file is
  a visible rule of the account that the person can read and change in one place, so a name that
  is generated beyond doubt belongs there even where detection would not ask.

### Quiet exclusions

Detection (amendment of 2026-11-30) stays per device. New setting "Erzeugte Ordner automatisch
ausnehmen" (`auto_exclude_generated` in the shell's settings, on by default): a finding that was
never synced (`held`, still only on this disk) is excluded without a question and named once in a calm banner (`generatedExcluded`) with "Wieder
synchronisieren" (one entry) or "Ansehen" (several), and "Verstanden" (the same word as every
acknowledgement of the ignore list). Off, the question of 2026-11-30
comes back. Turning it on answers the open findings at once. A finding the ignore file covers is
never asked or excluded on its own: the file decides, and an exclusion the file makes needless
is dropped. A full list of exclusions (1024) leaves findings open as questions.
A finding in a directory that already syncs stays a question also with the setting on (finding
M2): another device could otherwise put a `CACHEDIR.TAG` into a synced directory and take it off
the sync on this device without anyone being asked. On the device that receives such a tag
nothing happens at all: a signal that came from the sync is never a finding (amendment of
2026-11-30, "a signal from another device is no signal"); only the device where the tag appeared
on disk asks (tested in `tests/ignore_file.rs`). The setting is
changed without a native confirmation: it only decides whether this device asks, and every
exclusion is taken back in one click.

### Editing

"Ignorier-Liste bearbeiten" in the folder's menu calls `edit_ignore_file(folder_id)`. The window
names only the folder; the shell resolves its root from the engine's snapshot, makes the file
with the defaults when it is missing (never replacing one), and opens it only when it is a regular
file right at the root: no link, no reparse point, no directory, nothing that resolves elsewhere,
and on Linux and macOS not executable (an opener may offer to run a script). The same check runs
once more right before the editor starts (`ignore_list::recheck`, finding N3), so a file swapped
in between is not opened. No platform opener picks a program for the file itself (finding N2/N3):

- **Windows:** the program registered for `.txt` (`AssocQueryStringW` with
  `ASSOCSTR_EXECUTABLE`), started with the file as its argument, when it is an existing `.exe`;
  otherwise, and when that start fails, `%SystemRoot%\System32\notepad.exe`, also as an argv.
  On the development machine the lookup names the packaged Notepad under `WindowsApps`
  (Windows 11, `the_registered_text_editor_is_found`).
- **Linux:** `xdg-mime query default text/plain`, then `gio launch <desktop file> <path>`, both
  as argument lists; the desktop file is looked for in `XDG_DATA_HOME` and `XDG_DATA_DIRS` and
  must be a plain `.desktop` name. Without a text editor only the folder opens.
- **macOS:** `open -t`, which opens in the default text editor.

No plugin permission for the window. A hint below the list says that the file applies as soon as
it is saved.

### Performance

Measured with `crates/hangar-drive-sync/tests/perf_paths.rs`,
`measure_ignored_items_with_the_ignore_file` (release build, Windows, 162,200 items, three runs):
`ignored_items`, which the planner runs several times a round, took 16 to 17 ms without the file
and 22 to 24 ms with the defaults; with a pattern on a path and a `!` line 88 to 90 ms. The first
build through the matcher's case-insensitive mode took 828 to 1243 ms: that mode compiles every
pattern to a regular expression. Patterns and names are lowered instead, a pattern that is one
plain name is looked up in a set, a pattern without a `/` is matched against the name alone, and
only a file with a pattern on a path or a `!` line is walked from the root down with whole paths.
For scale: the planner itself takes about 600 ms on 160,000 items
(`measure_the_planner_on_large_trees`).

### Older versions

A device on a version before 0.3.0 does not know the file. It syncs the file like any other and
everything the file names: it uploads its own `node_modules` and downloads what the server holds
there. Newer devices are not harmed by that (they carry the entries over unchanged), but the
security gain of the file holds only once every device of the account runs 0.3.0 or later.

### Tests

`crates/hangar-drive-sync/tests/ignore_file.rs` (both devices share one file; a deleted file stays
deleted also after a restart; a file that is there is never replaced; an existing folder gets it
once and the server keeps what it has; what the file matches never comes down; a rule taken back
syncs the entries again; the file itself always syncs; deletes below ignored or excluded
directories never ask; quiet exclusions; an open question the file covers goes away; a held
delete the file now covers is no question any more; a directory the file covers is never
excluded on its own; a file that comes down holds in the same round; a synced directory with a
new cache tag stays a question; a foreign rule that takes much off the sync waits, survives a
restart, ignores a stale answer and is kept by writing the old text back; a held rule the person
takes over holds; a small foreign change is named with its device and a rule for everything
waits; a second change within a minute waits; a foreign rule that takes no file now is never
silent; foreign changes in pieces wait once they add up; a held change gives way to newer
versions and to the person's own; a large foreign change waits at once also within the minute;
a newer version that waits for its minute replaces a held one; a held change stays held when
only the file is written again, also after a restart; a held change survives a failed read and
a file missing for a moment), `tests/engine.rs` (quiet
exclusions named once), `tests/engine_budget.rs` (a plan begun under old rules is not taken
under new ones; a scan kept under old rules starts again),
unit tests in `ignore_file.rs` (rules, bounds, linear time, which text holds, both walks agree),
`folder/ignore.rs` (counts of a change in both trees, practically everything), `folder.rs`
(renames and parks
by the kind on disk), `src-tauri/src/ignore_list.rs` (made, kept, directory and link refused,
executable refused on Unix, checked again before the start), `platform.rs` (the opener's argv,
desktop entry names and their order, the Notepad fallback), `commands.rs` (the native question
before applying a held change), and vitest for the banners, the menu, the setting and the
command names. Each fix of the review has a test that fails without it (checked by undoing the
fix).

### Open points

- **Nested files** (`sub/.hangarignore`) are not read; a later version may add them.
- **"Remove from the server"** for what a rule matches is not offered: the server keeps it until a
  device without the rule deletes it, by design of decision 3 (nothing on the server is touched).
- `[UNVERIFIED]` whether a packaged editor's program under `WindowsApps` always starts when
  called directly; a refused start takes the Notepad fallback, which was not tried by hand.
- `[UNVERIFIED]` whether `gio` is installed on every Linux desktop that has `xdg-mime`; without
  it the start fails with an error in the window instead of opening the folder.
- **Counts of a held change** are taken against this device's synced and local trees; a device
  that is far behind may count fewer files than another one.
- **A download and an own edit in the same moment:** the first read after the apply stands for
  the download, so an edit that lands before that read counts as the other device's change
  (it may then wait for the person instead of holding at once). With the text stored, a restart
  no longer adds to this.
- **Performance** of a file with path patterns on very large folders: 90 ms per walk at 160,000
  items; measure again when a real folder of that size uses one.

## Amendment 2026-12-05: uploads longer than a day

Finding of the security check of 2026-12-04, present since the first server: an upload no commit
had named yet was deleted 24 hours after its own upload. Section 5 ("Garbage collection",
"Retention classes") and "Disk sizing" are updated in place.

**Problem.** A client commits only whole files: an intermediate commit names files whose every
chunk is on the server ("intermediate commits", `stage_ready`), so the chunks of one file stay
unnamed until its last chunk is up. The collection kept an unnamed upload only while
`uploaded_ms` was younger than `PENDING_MS` (`server/src/service/retention.rs`, "Young uploads
without a commit"), counted from the first upload of each chunk. A file whose upload took longer
than a day lost its first chunks before its commit could name them. The client noticed: its ask
before the commit (`objects/missing`, `FolderSync::upload_part`) found them missing and sent them
again, but by then the next chunks had expired, so a file that needed more than a day never
finished. That is not only a slow line: with the default device budget of half the account
budget, a file larger than half the quota cannot go up within a day at any speed.

**Decision.**

- **Kept while the device makes progress:** an unnamed upload stays if it is younger than 24
  hours (`PENDING_MS`), or if it is younger than M days and its uploading device stored an
  upload (named or not) in the last 25 hours (`IDLE_MS`). A device that stores nothing for 25
  hours loses its unnamed uploads; another device's progress keeps none of them, nor does
  progress of a device with the same ID in another account; rows without an uploader (from
  before migration 0004) keep the 24 hour rule. One statement in the collection step; the activity
  lookup is a non-correlated subquery over the index `objects_pending (folder_pk, declared,
  uploaded_ms)`, written `declared IN (0, 1)` so the time is a range on that index.
- **25 hours, not 24** (acceptance review 2026-12-05): the device budget is a rolling 24 hours
  (`usage::BUDGET_WINDOW_MS`). A device that spends its budget in one burst may upload again
  only once that window has passed; with an activity window of exactly a day, a collection step
  between the budget's end and the device's next upload found no progress and took every part.
  `IDLE_MS` is the budget window plus an hour, which covers the retry after `Retry-After` and a
  collection step in between.
- **M, the age limit:** `HANGAR_DRIVE_PENDING_UPLOAD_DAYS`, default 7, from 1 to 365
  (`config::DEFAULT_PENDING_UPLOAD_DAYS`). 1 restores the former rule exactly: the longer
  activity window then keeps nothing beyond the 24 hours. Seven days carry a file of a full
  quota at the default device budget, and about 75 GB over 1 Mbit/s. The largest single file a
  device can upload is about `min(Q, M × device budget)` (`Limits::largest_upload`); the server
  logs an operator warning at start when that is below the quota.
- **Nothing else changes:** unnamed uploads count against the uploading device's quota share
  (`device_pending`) and its budgets as before, removing a device still deletes them at once,
  and the client already asks before every commit which candidates the server lacks and sends
  only those again (the job's queue keeps its place; the other chunks are not sent twice). No
  wire change and no migration: old clients get the longer keep without knowing it, and a new
  client against an old server behaves as before.
- **Disk bound:** the extra day of `B × (W + 1)` covered uploads made before the window and
  named in it; with the age limit those can be M days old, so the term is `B × (W + M)`. With the
  defaults the bound grows from `35 × Q + 3 × H + R` to `41 × Q + 3 × H + R`; an operator who
  needs the old bound sets M to 1 (`docs/self-hosting.md`, "Disk sizing").

**Not chosen.**

- **Refreshing `uploaded_ms` when `objects/missing` asks about a held object:** the client asks
  about everything only before its commit, so chunks uploaded more than a day earlier were gone
  by then; making it ask periodically would need a client change and still fail against old
  clients. Any device of the account could also keep another device's garbage alive by asking.
- **A heartbeat call:** a wire change, and a sign of life without progress would keep garbage
  alive just as well; a stored upload is progress the budgets already pay for.
- **No age limit, only a byte cap per account:** a device could then keep up to a quota of
  unnamed bytes stored for ever with one small upload a day. The age limit keeps the disk bound a
  sum of budgets.

**Residual.** A compromised device can keep up to its share of the quota unnamed for M days
instead of one, paid from its budgets, and only for itself (the upload check counts only its own
unnamed bytes). Across the account, N devices keep at most `min(N × (Q + H - live), M × B)`
unnamed, which `B × (W + M)` of "Disk sizing" already contains. An honest device's cancelled or
left-behind uploads likewise hold its share of the quota for up to M days while it keeps
uploading other files. A file that needs more than M days, or an upload paused for more than
25 hours, still starts over; the operator can raise M.

**Tests** (`server/tests/retention.rs`):
`an_upload_longer_than_a_day_keeps_its_parts_while_its_device_makes_progress` (four chunks 20
hours apart, a collection step before each, the commit of all four after 60 hours passes; it
failed before the fix at the second step with one chunk deleted),
`an_idle_devices_uploads_go_after_25_hours_and_another_devices_progress_keeps_none` (B's upload
stays until a minute before 25 hours and goes a minute after, although A keeps uploading; A's go
25 hours after A's last upload),
`an_upload_without_a_commit_goes_at_its_age_limit_even_while_its_device_uploads` (M = 3 days, a
chunk every 12 hours: nothing goes until a minute before M, then only the first chunk),
`a_device_the_budget_holds_back_for_a_day_keeps_its_parts` (two chunks spend the device budget,
the device retries every five minutes, an hourly collection deletes nothing, the commit passes),
`a_collection_between_the_budget_end_and_the_retry_keeps_the_parts` (the collection 30 s after
the budget frees, the retry 30 s later; with an activity window of 24 hours it deleted both
chunks: `left: 2, right: 0`),
`with_an_age_limit_of_one_day_an_upload_goes_after_a_day_as_before` (M = 1: the device's
progress keeps nothing beyond 24 hours), `a_named_upload_counts_as_progress` (the device's only
upload in the last 25 hours is named at once; red with `declared = 0` in the activity lookup),
`an_upload_without_an_uploader_keeps_the_rule_of_one_day` (a row without an uploader goes after
24 hours, a row of the same age with one stays), `progress_in_one_account_keeps_nothing_in_another`
(the same device ID in two accounts; red without the account filter of the activity lookup).
`superseded_trees_stay_for_the_window_and_uploads_without_commit_for_a_day` now expects its
upload without a commit to go `IDLE_MS` after the device's last upload, and so does
`m4_uncommitted_bytes_are_a_running_counter` (`server/tests/security_review.rs`). Unit tests in
`config.rs`: the default, reading the variable, 0 and 366 refused, and `largest_upload`.

**Measured** (Python's SQLite 3.50.4 on Windows 11, the schema of all migrations, 200,000 objects
in five folders of one account, 50,000 of them unnamed, upload times spread over 40 days, four
devices; median of five runs of the keep statement, with an activity window of 24 hours; 25
hours changes only a bound): 0.30 ms before, 10.05 ms after, once per
account and collection step (hourly by default). `EXPLAIN QUERY PLAN` uses `objects_pending`
with `(folder_pk=? AND declared=? AND uploaded_ms>?)` for both the outer rows and the activity
list, which SQLite builds once (`LIST SUBQUERY`).

## Amendment 2026-12-05: global ignore file

Builds on "ignore file per folder" (2026-12-04), which is not released yet (0.3.0), so nothing
below has legacy to carry. The owner's wish: "the constant deleting, correcting and excluding is
a nuisance; make it more user friendly and automatic: one global ignore file of the app's own,
made automatically, like a `.gitignore`, with the most common entries, changeable in the
settings". The per folder file stays, for rules that should hold on every device of the account.

### What is decided

- **One list per device, in the app's configuration folder.** `global-ignore.txt` next to the
  settings file (`settings::config_dir`, separate for a development build), never inside a synced
  folder, so it is not synced and every device has its own. It holds in every folder of the
  device. Same syntax and bounds as the folder's file (64 KiB, 1000 lines, 512 bytes a line, each
  layer by itself, so a long global list never pushes the folder's lines out).
- **Made at the first start, never replaced.** `ignore_list::open_global` runs before the engine
  starts and makes the file with `create_new`: a file that is there, also an empty one, is kept
  untouched. A deleted file is made again at the next start; the file's comments say so, and that
  emptying it switches the list off. No "reset to defaults" button: one more control for
  something a comment explains in one line. Making or checking the file may fail (a directory, a
  link or a locked file in its place): it is only logged, and the engine's handle
  (`GlobalIgnore::file`) always points at the path (review M2).
- **A layer of its own, which the folder's file cannot lift** (review M1).
  `IgnoreRules::parse_layers(global, own)` keeps the two as separate layers: an entry is ignored
  when the places this device excludes, or the global list, or the folder's file ignore it
  (`places || global || folder`). A `!` line works within its own file only. The folder's file
  comes from other devices, and one that is not the person's (a stolen laptop, a hostile build)
  could otherwise write `!.env` and upload what the person keeps home; the first version of this
  amendment let the folder's file come after the global lines and take entries back, which the
  security review found. Everything downstream is unchanged: the rules are the same
  `IgnoreRules`, so a match is never scanned, uploaded, downloaded, written, renamed or deleted,
  no question comes (a delete there never counts for the delete question, an open finding it
  covers goes away, an exclusion made without a question that it covers is dropped), and what
  the server holds stays as it is. A folder that wants a name in the global list synced again
  removes the line from the global list; one that wants more ignored adds a line to its own file.
- **A change reaches kept work.** The text in effect is stored per folder
  (`FolderMeta::global_ignore_rules`), so a change made while the app was off is found at the first
  round (the entries it frees leave the base and join as new, the ones it takes off the sync leave
  the local tree, a full scan follows) exactly like a change of the folder's file
  (`FolderSync::set_rule_texts`). Both guards of the 2026-12-04 amendment fire: the counter of
  rule changes (`IgnoreState::epoch`, part of `PendingKey` and `ScanKey`) is raised, so a kept
  plan goes and a kept scan starts again, and the digest (of both layers; comments and blank
  lines are no rules and left out) is part of `Excluded::fingerprint`, so the storage overview's
  cache of the largest files is walked again.
- **Looked at every pass.** The engine's pass asks `FolderSync::note_global_ignore` for every
  folder (no watcher reports a file outside the folders, and a quiet folder skips its rounds): a
  changed text asks for a full scan, and the round takes it in at its start
  (`take_global_ignore`). `GlobalIgnore` (`global_ignore.rs`) stats the file and reads it again
  only when its size or time changed.
- **Known or unknown** (review M2). `GlobalIgnore::text` answers `Known(text)` or `Unknown`, and an
  unknown answer changes nothing: the folder keeps the text stored in its meta, also after a
  restart, so a start with the file gone, a directory, a file nobody may read now, or text that
  does not compile never switches the list off (before, such a start read as "no rules", freed
  every ignored entry and sent it up). A link to a regular file is read like the file; the link
  check (`ignore_list::checked`) guards the editor start only.
- **A change waits for the file to settle** (reviews B1, N1, L1, L2, H1, H3). The file is read at
  every look; its stamp is size, modification time and a hash of the content, so a change of the
  same size within the same clock tick is seen too. A text that differs from the one that holds
  waits until the same stamp is still there after `global_ignore::SETTLE` (two seconds) has
  passed on the monotonic clock since it was first seen; the file's time is only part of the
  stamp and never compared with the clock, so a file dated an hour ahead settles like any other.
  A program that truncates the file and writes it again, or a person half way through typing,
  never switches the list off for a moment. **Only rules added** (every rule line of the holding
  text is still there, in the same order, and no new line is a `!` line) hold at once: nothing is
  freed by them. A rule that goes, a new `!` line or lines in another order wait; the order
  counts because the last matching line decides (`*.log` moved below `!keep.log` frees
  `keep.log` without a line gone, found in the acceptance review). The unit tests measure the
  settle time on a clock they move by hand, never by sleeping, so a slow machine cannot turn
  them red. The first text of a new handle (a start) holds at
  once only when the file is older than the settle time or the app made it in this very start
  (`GlobalIgnore::file_made`, which `open_global` uses when the file was not there); a file that
  was there and is brand new (freshly emptied, written by something else) is unknown until it
  has settled, and the text stored with each folder holds meanwhile. There is still no hold for
  the person and no one-minute rule: the file belongs to this device alone, so the protections
  of a folder's file from other devices (security review M1, N1, R1 to R6) do not apply.
- **One calm notice at the first take** (review N2). When a folder takes the list in for the first
  time (the update that brought it) and that takes files that synced before off the sync, the
  window names the number once (`ignoreChanged`, no question, "Verstanden" closes it). The notice
  carries where it came from (`global`, set only by the take of the global list; kept when
  several changes add up only if every part is global): the window then says "Ignorier-Liste für
  alle Ordner gilt jetzt in ..." and its button opens the global list (`editGlobalIgnoreFile`,
  with the settings row's hint) instead of the folder's own (review N2). Later changes of the list
  are the person's own and are not named back to them.
- **The comments speak the device's language** (review B2). The patterns are the same in every
  language (`GLOBAL_BUILD_PATTERNS` and the other lists in `ignore_file.rs`); the comments come
  from the shell's texts (`globalIgnore.file.*`, 12 languages), with the names of the folder
  menu entry and of the settings from the same keys the window uses (`folder.menu.ignoreFile`,
  `settings.ignoreList`, `settings.autoExcludeGenerated`), wrapped at 76 characters. Comments are
  no rules, so every language gives the same rules and the same digest (a test per language).
  The folder's own file stays English.

### The defaults

The list starts with comments and then: build output and dependencies (`node_modules/`,
`.venv/`, `__pycache__/`, `*.pyc`, the tool caches `.pytest_cache/`, `.mypy_cache/`,
`.ruff_cache/`, `.tox/`, `.gradle/`, `.next/`, `.nuxt/`, `.svelte-kit/`, `.turbo/`,
`.parcel-cache/`), leftovers of editors and the system (`.DS_Store`, `Thumbs.db`, `desktop.ini`,
`*.tmp`, `*.swp`, `*.swo`) and the lock files of Office and LibreOffice (`~$*`, `.~lock.*#`). The
names the built-in list ignores anyway say so in the file, so removing their line is not read as
taking them back.

- **`target/`, `build/` and `dist/` are commented examples, not rules** (the first version of this
  amendment had them active; the review changed it). People give their own work these names, and
  an active entry would silently stop a folder with real work from being backed up, with nothing
  that tells the person. The owner named them as examples of what the list may hold, not as a
  decision to ignore them. Real build folders are found by their markers (`CACHEDIR.TAG` of a
  Cargo `target`, a `package.json` beside `node_modules`, the layout of a Python environment) and
  excluded by "Erzeugte Ordner automatisch ausnehmen"; the comments in the file say so and show
  the three names with a `#` to remove. The 2026-12-04 amendment's reasoning for leaving them out
  therefore stands.
- **No `.idea/workspace.xml`.** A pattern with a `/` is matched on whole paths, which makes the
  walk of a tree four times as slow (88 to 90 ms against 22 to 24 ms at 162,200 items,
  measurement of 2026-12-04); every default is a name, and a unit test keeps it so. A folder that
  needs it writes the line in its own file.

### Moved out of the folder

- **The folder's file is no longer made on its own.** `FolderSettings::make_ignore_file`,
  `FolderMeta::ignore_file_seeded` and `FolderSync::seed_ignore_file` are gone. The file appears
  when someone opens "Ignorier-Liste bearbeiten" in a folder's menu: with only a comment header
  (`folder_default_content`), since the common names are in the global list, and never replacing
  one that is there. Before, every folder of every device got a copy of the defaults, which two
  devices made at the same time and the merge had to take as one. There is no legacy: the seeding
  was in 0.3.0, which is not released.
- **`next_text`** no longer answers "the defaults" while the folder's file is on its way down:
  the global list holds meanwhile, so no folder is unprotected, and the parameter `remote_holds`
  is gone.
- **`matches_everything`** (the hold of a foreign list) looks at the folder's text by itself, as
  before; the counts of the hold compare the layered rules.
- **The folder's header** says that nothing in the file takes back what the global list ignores.

### Fewer questions

Reviewed in `src-tauri/src/confirm.rs` and the window. Silent now, because nothing is lost or
because a list decided it already:

- **What a list covers** (the folder's file, the global list) never asks, never uploads, never
  counts for a delete (above), and is no "cannot be stored here" notice either:
  `FolderSync::unlisted_cannot_sync` leaves out an entry the rules cover, so a file whose name
  Windows refuses and that `*.tmp` matches is nobody's question. Only the marked entries and
  their ancestors are checked against the rules (review B3), never the whole tree, which the
  banner's count asks for at every snapshot.
- **"Sync again" of an excluded directory** no longer asks natively when files there differ
  (`confirm::include_excluded`, the keys `excluded.includeAsk` and `excluded.includeCopies` are
  gone). Both versions stay, the local one as a conflict copy: nothing is lost, and the copies
  show in the folder's conflicts like any others. The calm line afterwards names how many
  entries both sides hold there (`excluded.includedCopies`, review N3): that is the most copies
  that can come of it, since equal files are taken once, and the exact number only exists once
  the next rounds have merged. The command still binds the call to what the engine saw
  (`IncludePreview`), which refuses when the directory changed in between.

Kept, because a wrong click loses data or lets a foreign device decide: the native questions
before deleting many files on the other devices or here (`mass_delete`, `incoming_delete`), before
sending or taking back files that look encrypted, before taking over a foreign ignore list that
takes many files off the sync (`ignore_held`), before removing old Git data from the server,
before resetting a folder, a device or the account, and the question for a generated directory
that sits in a directory which syncs already (finding M2: another device could otherwise put a
cache tag there and take it off this device's sync). The calm notices (`generatedExcluded`,
`ignoreChanged`) are no questions and stay.

### In the window

Settings, General: "Ignorier-Liste für alle Ordner" (`IgnoreListRow`), one row with a help line and
one button ("Bearbeiten") that opens the list in the person's text editor through
`edit_global_ignore_file`, the way "Edit ignore list" does for a folder: no argument, the shell
knows the one file, the same checks before the editor starts (a regular file right in its folder,
no link, not executable on Unix, again right before the start). A line below says that saving
applies it. Texts in all 12 languages (`settings.ignoreList*`), the changelog point of 0.3.0 is
rewritten.

### Not chosen

- **A global layer that the folder's file can take back (the first design):** it let a foreign
  `!.env` upload a file the person keeps home (review M1).
- **Syncing the global list between devices:** the folder's file already is the list that holds
  on every device; a second synced list would bring back the questions of a foreign change (M1) for
  a file the person does not look at. A list per device is also what `.gitignore`'s global file is.
- **Writing the defaults into the folder's file at join time:** this was the 2026-12-04 design;
  a copy per folder cannot follow a change of the defaults and shows up as a file in every folder.
- **A notice for the person's own change of the global list:** the person just made it; the
  counts would be shown right after they saved.
- **An editor inside the app, a reset button:** more controls for what a text editor and one line
  of the file's header do.

### Tests

`crates/hangar-drive-sync/tests/ignore_file.rs`: the list holds on both devices with no ignore
file in any folder and the usual question without it
(`the_global_list_holds_without_an_ignore_file_in_any_folder`); each device's list is its own
(`the_global_list_is_per_device`); the folder's file adds to it and never takes an entry back,
its own `!` line still works on its own lines, another folder is unaffected
(`a_folders_own_file_adds_to_the_global_list_and_never_takes_it_back`); a foreign `!.env` does
not upload what the global `.env` keeps home, and does where there is no such entry
(`a_foreign_negation_does_not_upload_what_the_global_list_keeps_home`); a restart with a
directory, a link or a locked or missing file in the list's place keeps every stored rule and
nothing goes up
(`a_start_with_a_directory_a_link_or_an_unreadable_file_keeps_the_stored_rules`); the first take
names the files it takes off the sync, a list that takes nothing and a later change name none
(`the_first_take_of_the_list_names_the_files_it_takes_off_the_sync`); a name a list covers is no
name issue, with marks set directly, and all four are questions without the list
(`a_name_a_list_covers_is_no_name_issue`); deleting a parent with an ignored subtree of 150
files still asks for the real files
(`deleting_a_parent_with_an_ignored_subtree_still_asks_for_the_real_files`); one
list for every folder of a device, with a device with another list as the counter-check
(`one_list_holds_in_every_folder_of_the_device`); a list that comes later leaves what the server
holds and is stored (`a_global_list_that_comes_later_leaves_what_the_server_holds_as_it_is`); a
change made while the app was off
(`a_change_made_while_the_app_was_off_is_found_after_the_restart`);
no delete question below what the list matches, the same delete elsewhere asks
(`deletes_below_what_the_global_list_matches_never_ask`); an open question the list covers goes
away and a directory it covers is never excluded on its own (the two tests of 2026-12-04, now with
the list). `tests/engine_budget.rs`: a kept plan and a kept scan go under a changed list, and stay
under an unchanged one (`a_plan_begun_under_the_old_global_list_is_not_taken_under_a_new_one`,
`a_scan_kept_under_the_old_global_list_starts_again_under_a_new_one`; red without the counter in
the keys). Unit tests: `ignore_file.rs` (layers, bounds per layer, digest, the defaults stay on
names), `global_ignore.rs` (read again on change, known and unknown, a link to a file is read,
a locked file is unknown, a new state holds only once settled and a truncated file never
switches the list off, a file dated ahead settles, a change of the same size and time is seen,
only added rules in the same order hold at once, a fresh file at the start is unknown unless the
app made it, bounds, `set` only without a file), `exclusions.rs` (the fingerprint
sees the global layer), `src-tauri/src/ignore_list.rs`
(made also in a missing folder, never replaced, an empty file stays empty, a directory in its
place refused, the comments in every language with the same rules and digest, the handle points
at the file when making it failed). Vitest: the settings row opens the list, shows the hint only
after, shows an error instead of the hint, and names no folder (`settings.test.tsx`,
`tauriBackend.test.ts`).

### Open points

- `[UNVERIFIED]` by hand on a running app: the Windows editor start from the settings row (same
  code path as the folder menu's) and the first-start creation in `%LOCALAPPDATA%\Hangar Drive`;
  no dev instance was started for this change.
- The name-issue filter is tested with marks set directly (`mark_cannot_sync`), since the
  in-memory file system never refuses a name; a real refusal on Windows is `[UNVERIFIED]` by hand.
- A person who adds `build/` or `dist/` to the list stops a folder with real work in it from
  syncing without a word; the commented examples and their note say so, and the person reads all
  of it in one place.
- The hint in the file's comments, in the device's language, says not to link the file into a
  synced folder; the link check guards the editor start only, and a link is read like the file.
- The quiet period needs a monotonic clock, so a start never trusts the time of a file that is
  newer than two seconds (see above); a file that is older holds as it is.

## Amendment 2026-12-15: recovery with the server address and the code

The owner's decision: whoever lost every device recovers the account with the server address and
the recovery code alone. Until now a recovery needed the sheet's link as well, and the server
offered no way to look an account up.

### Why the earlier decision changed

The link carries what a person cannot type: the account ID, the genesis anchor and the tag. People
keep the code on paper and lose the link, and then had a valid code and no way in. A lookup was
left out because the link made it unnecessary and because a server's answer proves nothing by
itself. The second reason stays true, so the code now proves the answer.

### What is decided

- **Find by device ID and signing key.** `POST /api/v1/recovery/find` takes the recovery device's ID
  and public signing key, both derived from the code alone, and answers server ID, account ID,
  genesis anchor and the tag, if one is stored. 128 bits that cannot be guessed or derived back to
  the code; neither the code nor a secret of it is sent. Own limits per address and network, no IDs
  in logs.
- **The tag is the version 4 sheet tag**, unchanged. The app rebuilds the sheet from the answer,
  the address **as the person typed it** and no pin, and checks it with the code. From there the
  recovery is the one with the link (`EngineCore::recover_with_sheet`).
- **Code version 2.** New codes carry version byte 2 and promise a tag: without a valid one the
  recovery stops (`needsFile`). The byte is inside the code's checksum and typed by the person, so
  a server cannot turn version 2 into version 1 by keeping the tag back. Form, keys and device ID
  are those of version 1.
- **Version 1 stays usable.** Nobody can make a tag for a code that only exists on paper, so a
  missing tag does not stop it: the result says `verified: false` and the window asks the person
  to check the address. A tag that does not fit counts as a missing one for version 1: it says no
  more than that, since a dishonest server could simply leave it out, and refusing would only help
  whoever wants to take the code out of use. For version 2 it stays `wrongSheet`.
- **Older apps refuse version 2 codes.** An app before 0.3.2 knows only version 1 and answers a
  version 2 code with `OtherApp`, with the sheet's link as well. The person needs a current app to
  recover; a version 1 code keeps working in both.
- **Upload by the loop.** The app keeps the tag (no secret) with the device ID in its state and
  sends it after the code is in the log, never inside the setup or a renewal: one attempt, after a
  failure again in 15 minutes, with an older server once a day. `PUT /api/v1/account/recovery-tag`
  takes it only for a current recovery device of the session's own account, only from the device
  that issued the log entry listing it, and keeps the first one. The first version took it from
  any regular device and claimed that a stolen device could not spoil the tag of a code in use.
  That was wrong: until the right tag had arrived, every paired device could store another one and
  take the code out of use for good. The issuer made the code and is trusted with it anyway. If it
  leaves the account before its upload, the tag stays missing until the code is renewed.
- **Server table `recovery_devices`** (migration 0008), filled with every accepted log entry in
  its transaction and once at the server's start from the logs it already has. Removed recovery
  devices stay findable, or a used code would read as unknown.
- **The same device ID in two accounts.** The ID stands in the account's log, so whoever has read
  that log can list a copy of it in an account of their own. No append fails for it, but the search
  asks for the signing key as well, and the log admits a key only with a proof of possession over
  its own account, which takes the code. A copy therefore has another key and is never the answer
  to the owner, whichever account is older. Letting the oldest row answer by the ID alone was the
  first version; for logs read at the first start the order across accounts is not known.
- **A key nobody saved is named** (`renewKey`, reason `notSaved`). A recovery puts its new code
  into the log at once, since the old one is used up, and the person saves it afterwards. The app
  therefore notes account and recovery device (never the code) before the append and deletes the
  note with the group check. The warning stands from the append on: the setup screen shows no
  banner, and a window that reloaded or an app that ended in between asks for a new code.
  An attempt whose answer was lost is read from the log first and its code replaced.
- **A key bound to another server is named** (`renewKey`, reason `serverChanged`). Tag and link
  name the address and the pin. A device that takes another one, by a pairing offer or by the
  server number, notes the newest code as outdated and drops a tag still waiting for the old
  address. The same address and pin change nothing. Every device changed this way says so.
- Both notes count only while the log's newest recovery device is the noted one, so a newer code
  from any device settles them. One warning at most: `noRecoveryCode` first, then `notSaved`,
  then `serverChanged`. None can be hidden.
- **An older server** answers an unknown path with the same `not_found` as a server that knows no
  such device. The health check therefore names the ability (`recovery_find`), and the app reports
  `serverTooOld`.

### Threat model and remaining risks

- **A malicious server or mirror, version 2:** it can refuse or answer nonsense, not redirect. The
  tag needs the code's 128 bits and covers account, genesis anchor, server ID and address.
- **A malicious operator, version 1 without a tag:** can present a forged account that lists the
  recovery device (see "recovery link bound to the code"). The recovering device would join it,
  and files put in afterwards would be readable to the operator. The person's check of the address
  keeps foreign servers out, not the operator of the right one. A renewed code ends the risk.
- **A compromised device that is still in the account** can store a wrong tag only for a code it
  made itself, and it knows that code anyway. A version 2 code then answers `wrongSheet`; the link
  still works.
- **Whoever guesses nothing learns nothing:** finding needs the device ID and key, which only the
  code and the account's log contain. Who knows it learns account ID and genesis anchor, no name or
  file.
- **Moved and pinned servers:** the tag names the address, so after a move the code alone answers
  `wrongSheet` until it is renewed. A self-signed server needs the pin, which only the sheet
  carries: no tag is uploaded for it and the app answers `needsFile`.
- **Who knows of a move:** a device cannot see for which address another device made a code. One
  that moves after the code was already renewed elsewhere, with that renewal in its log, asks once
  too often; one paired only after the move does not ask at all, the moved devices do.
- A used version 2 code whose tag never reached the server answers `needsFile` instead of `used`.

### Tests

`server/tests/recovery_find.rs` (find, unknown, backfill, a copied ID in an older account, only the
issuer stores the tag, limit), `crates/hangar-drive-sync/tests/recovery_key.rs` (both code versions,
wrong tag, other address, errors, a declined recovery that is dropped, a resumed one that keeps its
server, a key not confirmed, a changed address and pin, upload after a failure and a restart, older
and pinned server), `tests/http.rs` (unknown against older server, certificate error, one attempt)
and `the_address_and_the_code_recover_the_account` in `tests/e2e_server.rs` against the real server.
Vector `recovery.code_v2`, recomputed by `crates/hangar-drive-crypto/test_vectors.py`.

## Amendment 2026-12-17: an invite is always at hand

Section 6 says an account needs an invite the operator makes on the server. On a NAS without a
terminal that worked for the first account only, from the log, and each restart ended the link.
The owner's requirement: inviting must be absolutely simple.

- **One standing invite.** While it runs, the server keeps one unused invite in
  `invite-link.txt` in its data folder (`service/invites.rs`), checks it every minute and replaces
  it once it is used, has less than seven of its 14 days left, or does not match the public URL.
  An ageing link stays valid until it expires, because somebody may just have been sent it; one
  for an old public URL ends at once.
- **The log** shows the same link while no account exists. With the first account every link that
  stood in the log ends, also an unused one, because logs are kept and copied.
- **Threat model.** The file holds the invite in the clear, while the database holds hashes. Who
  reads it can create an account within the quota and reads no one's files; nothing else in the
  data folder allows that. The folder is private to the server's user (0700, the file 0600), the
  documented backup leaves the file out, and an invite expires after at most 14 days.
- **The `/join` page** shows two steps in the browser's language (the app's 12) and links to the
  public download. It still loads nothing from elsewhere and its policy is unchanged.
- **Rejected:** creating invites in the app (needs an operator role the server does not know) and
  a first account without an invite (whoever reaches a new server first would own it).

Tests: `server/tests/first_invite.rs`.

## Amendment 2026-12-24: small uploads share a log

**Context.** On a NAS with a RAID of spinning disks (about 40 ms per flush) the server stored 5 to
11 small files' objects a second. After "uploads committed together" (2026-12-02) the rows shared
a flush, but each object still paid for its own: the staged file, its directory, and up to four
parents for new directories. This amendment replaces the flushes described in "upload throughput
of the server" (2026-11-28) for small objects, and the global lock around new directories for all.
The promise stays: an upload is confirmed only once content and row survive a power failure, and
a committed row always has its file.

**Options.**

1. `synchronous = NORMAL`, answering before the commit, waiting for a timer: refused before.
2. `syncfs` for many files at once: flushes unrelated files, reports write errors only since Linux
   5.8, and a FUSE mount may answer without flushing what lies below [UNVERIFIED].
3. Small objects in the database: they would share its flush, but grow the WAL and the file that
   every query and backup reads, and need a migration in both directions.
4. **A log of incoming objects (chosen)**, a write ahead log beside the object store.

**Decision (done).** `server/src/store/intake.rs` (the log), `server/src/store.rs` (paths, settling,
replay), `<data>/intake/<number>.log`.

- **Install.** An object of at most 256 KiB is appended to the active segment, waits for the
  flush, and only then is renamed into place, without another flush. Whoever finds no group under
  way writes everything waiting and flushes once (no timer; an upload alone goes at once). Then
  the row joins its batch as before. Larger objects take the direct way: file, missing parents,
  rename, directory. All flushes now belong to `ObjectStore::install`, so the handler no longer
  flushes the staged file and a refused upload costs none.
- **Segments** are filled with zeros 4 MiB ahead. On ext4 a file that grows with every flush needs
  a journal commit each time, which queued the log and the database behind each other (measured).
  A segment is replaced after 64 MiB, 4096 records or 60 s, and the next one is made and flushed in
  the background before it takes records.
- **A failed write or flush** fails every install of the group and ends the segment; what it
  confirmed before stays protected. Until the background work made a new one, objects go directly.
- **Settling.** 45 s after its replacement a segment's files are flushed on four threads (a missing
  file was deleted: fine), then their directories and every parent not flushed yet, then the
  segment is deleted and that deletion flushed. A failed flush keeps the segment until the next
  start (see "Security review" below).
- **Start.** Only the serving process, under the lock of the data folder, reads what is left before
  it takes requests. Every record whose object has a row is written again, never trusting the
  file; records without a row are skipped. No flush per file: the segments are settled later.
  Admin commands do not touch the log.
- **Damage.** Each record names how far its segment was flushed. What cannot be read below that
  point was confirmed once: an `operator warning`, the rest is written, and the segment stays as
  `<number>.log.damaged`. Above it lies the torn end of a write nobody confirmed. A read error or a
  newer format stops the start. A damaged last group cannot be told from a torn one by the log
  alone, as no later record names it; the start checks the files of the youngest rows for that.
- **Back pressure.** At 256 MiB on the disk (the zeros written ahead included) or 32,768 records in
  all segments, objects take the direct way. If segments kept after a failed flush use up the limit
  alone, no further one is made until the next start; records that must go into the log (`Forget`)
  then stay in the active one.
  Past half of it, segments are settled without the 45 s wait. One account may hold half of either
  limit; beyond that only its own objects take the direct way.

**Found while building, beyond the first design.**

- A segment could be settled between a record's flush and its rename: the file not there yet would
  have counted as deleted. A guard (`Placing`) holds the segment until the file is in place.
- An object deleted and stored again by the direct way would have been overwritten at the next
  start by its older record. It now gets a `Forget` record first. For the same reason segments go
  strictly from the oldest on.
- Uploaded content could imitate a record when the scan looks for the next one after damage. The
  header checksum includes a random salt of the segment and the record's own offset.

**Interplay.**

- *Garbage collection, orphan sweep, purge:* rows decide. A record without a row is never written
  again, and a row is only committed after its record. Admin `gc` and `purge` run without the
  server and leave the log; the next start skips what they removed. Encrypted content of a deleted
  object stays in the log until its segment is settled, usually some minutes, and in a `.damaged`
  file for 30 days, longer only if it may hold the only copy of an object.
- *Stripe locks:* held across the install as before. The direct way's file flush now lies under
  them too, so it delays only uploads and removals of the same stripe.
- *Abandoned requests:* the store task runs on as before; a record without a row is harmless.
- *Shutdown:* nothing is settled; the next start takes it up. The server waits for the background
  work before it releases the data folder.
- *Backup:* `intake/` belongs to the copy (`docs/self-hosting.md`).
- *Older image:* ignores `intake/`; the files are in place. A later new image reads the old
  segments again; rows and sizes are checked, and an object ID always names the same content.
- *Permissions:* `intake/` is private to the server's user (0700, files 0600).

**Security review, same day.** It found two ways to lose a confirmed upload (H1, M1). All findings
are fixed, each with a test.

- **H1, a failed flush is not repeated.** After a flush of a file failed, Linux reports the next one
  of the same file as done although the data is not on the disk (source: security review,
  reproduced on ext4 in WSL: first EIO, then success). Settling tried again after 30 s and then
  deleted the segment. Now a segment with a failed flush is never deleted by this process, with an
  `operator warning`; the next start writes its files anew. Other segments are still settled from
  the oldest on, except those that name an object of a kept one: without them the older record
  would win at that start. A shutdown in the middle of settling is not a failure.
- **Directories, beyond the finding:** the same holds for them, so a directory whose flush failed
  once is not trusted again by this process; one `operator warning` names it. Until a restart,
  uploads written directly into it are refused (large ones, or all once the log is full); small ones
  still go through the log. If it is `intake/` itself, no further segment is made, and once the
  current one is full small uploads take the direct way.
- **M1, two segments made at once** could become active in the wrong order, and the older record
  won at the next start. One lock (`rotating`, taken before `state`) now covers the number, the
  file and the takeover, and the reason for a new segment is asked again under it.
- **M2, `intake/` grew with every restart.** A start deletes segments that never took a record; a
  segment that could not be made leaves no file. The certificate is loaded and the port bound
  before the log is touched. The socket starts to listen only once everything is written again, so
  nobody connects earlier.
- **M3, a full disk stopped the start.** Without room for a segment the server now starts and takes
  the direct way until one can be made. An error while reading or writing again still stops it.
- **N1, a damaged header of the last confirmed record** looked like a torn end. If segments were
  left, the start compares size and first byte of the youngest rows' files: from 4096 rows below
  the oldest row the log names, at most 32,768; without such a row 4096 per segment. A mismatch
  gives an `operator warning` and keeps the segment as `.damaged`. Reused row numbers do no harm:
  SQLite takes the highest plus one, so they follow the order of insertion. Rows go before their
  files, so a pending deletion raises no alarm.
- **N2, `.damaged` files** are deleted 30 days after they were set aside, checked at the start and daily, unless a row
  they name has no whole file or part of them cannot be read; then a daily hint stays.
- **N3, one account could fill the log** for all others: see "Back pressure".
- **Upload limit:** the default rises from 1200 to 3000 uploads a minute. Settling manages about 100
  objects a second on ext4 with 40 ms per flush for the whole server, and one account now gets
  half of that. The limit for all calls of a device follows (4800 instead of 3000). Counting at
  least 4096 bytes per object against the quota, and a reserve of inodes, are left for later.

**Tests.** `server/tests/intake_log.rs`, the unit tests in `store/intake.rs`, and
`an_admin_command_leaves_uploads_in_flight_alone` in `server/tests/admin_beside.rs`, extended to the
log. The code came before the tests, so they were checked by mutation. Each of these made tests
fail: no log flush, a failed flush reported as success, no `Forget`, unflushed parents skipped by
the direct way, file flush errors ignored or files skipped while settling, the guard released
early, admin commands replaying the log. No existing test was weakened: the one that counts
directory flushes tests the direct way and passes unchanged.

For the review the tests came first and failed on the old code. Three needed more: the directory
test did not reach the old fault at first and was sharpened, then checked by mutation; the port
half was checked with the old order put back; the shutdown test guards behavior that was right
already and fails if a stop counts as a failure. One loop of an older test expected a second try
after a failed flush, which is the fault H1; the new tests replace it.

**Measured** ([[intake-log-measurement]]), 40 ms per flush, objects a second:

| Uploads at once | ext4 before | ext4 after | btrfs before | btrfs after |
| --- | --- | --- | --- | --- |
| 1 | 6 | 12 | 5 | 12 |
| 4 | 11 | 31 | 9 | 16 |
| 8 | 12 | 58 | 10 | 31 |
| 16 | 12 | 91 | 11 | 58 |

The 45 s wait pays on btrfs only (settling 4000 objects: 18.1 s at once, 0.1 s later); on ext4 it
takes 40.1 s either way. Uploads over 385 s did not slow down while segments were settled. On
Windows nothing changed at 1 and 4 uploads at once, beyond the spread. After the fixes of the
security review, ext4 with 40 ms at 4 uploads at once was measured again: 32 objects a second (1200
objects, p50 123.6 ms, p99 239.8 ms).

**Open.**

- The NAS itself is not measured. dm-delay runs flushes side by side; spinning disks may not, so
  settling could take more from uploads there. `syncfs` for settling only remains an option.
- More than 4 uploads at once in the app are the next step (done 2026-12-25, see below).
- Quota and inodes: many tiny objects take more of the disk than the quota counts (settled by the
  amendment "what a tiny object counts for").
- Known limit: if a disk error turns the only record of a segment into zeros, the segment looks like
  one that never took a record, and the start deletes it without a warning. The check of the
  youngest rows notices the loss only if other segments are left.
- Linux may lose a write error of a file whose inode left the cache before the later flush
  [UNVERIFIED]; the settled file would then be damaged unnoticed until it is read.

**Evidence.** [[intake-log-measurement]].

## Amendment 2026-12-25: more small uploads at once

**Context.** Small uploads share a flush since 2026-12-24, so the number in flight sets their rate
on a slow disk: at 40 ms per flush the server stored 30, 96 and 140 objects a second at 4, 16 and
32 at once on ext4. The app sent 4, and the server took 8 per account.

**Options.**

1. A higher width for every object: 16 chunks of 4 MiB are 64 MiB in the app's memory and fill the
   line, and large uploads gain nothing.
2. A budget in bytes: exact, but two numbers to tune and nothing the server's limit can count.
3. A new field in the server's answers that names its limit: a protocol change, and the servers
   that need it are the ones that do not send it.
4. **Two caps by size, and adapting to refusals (chosen).**

**Decision (done).** `crates/hangar-drive-sync/src/upload.rs` (`UploadGate`, `Lane`),
`crates/hangar-drive-sync/src/http.rs`.

- **Widths.** 16 objects at once, of them at most 4 larger than 256 KiB (the server's limit for
  its shared log). One gate per account connection holds both caps over all folders; a lane holds
  the second one as well, so large chunks are not sealed ahead. The queue keeps its order: small
  objects behind a fifth large one wait.
- **All slots taken** (`Retry-After` of at most 2 s or none): the gate goes to 4 at once, so an
  older server with 8 slots keeps room for a second device. It tries the full width again after 1
  minute, then 2, 4 and so on up to an hour while it is refused again soon.
- **Upload rate used up** (a longer `Retry-After`): the gate sends nothing until then, at most 60
  s, instead of one refusal after another. So that the two cannot be confused, the server tells
  an upload its limit refuses at least 3 s (`MIN_UPLOAD_RETRY_AFTER_S` in
  `server/src/http/ratelimit.rs`), also when the window ends sooner. Before, a window used up in
  its last 2 s looked like taken slots: at 51 uploads a second against the limit of 3000 a
  minute, the review measured the app alternating between about 50 and 13 a second, 33 on
  average. The shortest fallback stays a minute, the length of a window: a limit no longer
  causes one.
- **Server.** 32 uploads per account by default (two devices at full width; half of the threads
  for file work) and 128 connections per address. The staging buffer is no larger than the
  upload, and a connection reads at most 64 KiB ahead.

**Other devices and older versions.** An older app sends 4 and finds room on either server. A new
app on an older server is refused once per burst and goes on with 4 (measured: 75.8 s for 600
files, the old app 72.3 s).

**Memory** (measured, [[upload-width-measurement]]). Heap the server holds for 32 uploads in
flight (`server/tests/upload_memory.rs`): 0.80 MiB each at 4 MiB and 0.38 MiB at 250 KiB, so up
to about 26 MiB for an account. Before the read buffer was bounded it was 1.16 and 0.71 MiB (the
review measured 1.41 and 0.51 on the same code): hyper read up to about 400 KiB ahead and
tokio's file kept a buffer as large as the largest piece it was given. Of the 1 GiB of
`docker-compose.yml`, four commits of the largest size take about 0.7 GiB and the database's page
caches 128 MiB at most; about 180 MiB are left, so about four accounts can upload large files at
full width with room to spare, and not more than six. `docs/self-hosting.md` says to lower the
limit per account or raise the memory beyond that. The process's resident memory in the container
is not measured. With the smaller read buffer the server alone took uploads of 4 MiB up to about 8%
slower in the quiet runs of our own measurement; the review could not confirm it, and both samples
are small.

**Upload limit.** The default stays 3000 a minute. At full width a first sync of small files
reaches it on a slow disk already and is then bound by it.

**Tests.** Unit tests of the gate in `upload.rs`,
`small_files_go_wide_while_large_chunks_keep_their_cap` in
`crates/hangar-drive-sync/tests/parallel_uploads.rs`, and
`crates/hangar-drive-sync/tests/upload_width.rs` against a stand-in server (two devices at full
width, an older server, a second device beside it, a used up rate, also shortly before its
window ends), and on the server
`a_refused_upload_is_never_told_to_wait_as_briefly_as_for_a_slot` in `ratelimit.rs`.

**Measured** ([[upload-width-measurement]]), first sync, server data on a disk with 40 ms per
flush, seconds:

| Data set | Before | After |
| --- | --- | --- |
| 600 small files, btrfs | 72.3 | 23.6 |
| 600 small files, ext4 | 40.8 | 14.1 |
| 4500 small files, ext4 | 396.5 | 182.1 |
| 512 MiB in one file, btrfs, means of three runs each | 17.9 | 17.9 |

**Commands during an upload** (test `engine_budget`, debug build). Without load a pause is taken
as fast as before. **Under load it is slower** in the debug build: the review measured it slower
in 7 of 8 pairs with 12 or 32 busy processes, mostly about twice, once 1126 ms (the old code
failed the same test under that load too, with 625 ms; in release builds no clear difference).
One run on Windows beside other builds took 718 ms. On one core, six runs each, alternating, a
pause took 9 to 54 ms before and 93 to 226 ms after. The cause is the queue before the sealing
threads, as long as the width: a round ends only when everything in it is sealed, now up to 16
objects. Handing an object over only once a sealer is free brought the pause to 57 to 76 ms, but
large uploads then lost intermediate commits in
`a_budget_cut_with_parallel_workers_goes_on_where_it_stopped` (every run on Linux), and so did a
queue of 4; neither is in. The test's bound of 500 ms is unchanged.

**Known limits.**

- The server names no reason in a refusal. A server older than 0.4.0 tells a used up rate 1 or
  2 s at the end of its window, which looks like taken slots: with more than 8 uploads allowed per
  account the app then sends 4 at once for a while.
- A worker that waits for the end of a rate window still sends its object after its folder was
  paused: at most 60 s later, longer if it is refused again (up to four tries). A pause is taken
  at once all the same.

**Open.** The NAS itself, spinning disks, a real network, and the server's resident memory.

**Evidence.** [[upload-width-measurement]].

## Amendment 2026-12-25: what a tiny object counts for

**Problem.** Quota and budget counted an object's bytes only. On the disk a file takes at least
one block, mostly 4 KiB, and an inode. An account full of objects of a few hundred bytes took many
times its quota, and the disk reserve looked at bytes only, so a file system could run out of
inodes with bytes still free. The amendment of 2026-12-24 left both open.

**Decision.**

- **The charge.** An object counts its padded size, but at least 4096 bytes
  (`usage::MIN_OBJECT_CHARGE`): for the quota, the headroom, a device's share, the budgets, the
  allowance, the retention caps, the storage overview and `status`. The length itself (`size`)
  stays what integrity checks and logs use.
- **Charge and release cannot differ.** The least charge is stored in the object's row
  (`min_charge`), and the generated column `charged` (`MAX(size, min_charge)`) is the only thing
  sums and triggers read. A later change of the constant leaves stored objects as they were charged.
- **Existing accounts.** Migration `0009_object_charge.sql` adds the two columns; rows from before
  it have `min_charge` 0 and go on counting their size. No counter changes and no row is
  rewritten, so nobody is over the quota because of the update. The new charge arrives with new
  uploads: an account near its limit with many small files reaches it earlier as they change.
- **Inodes.** Below 1% of all inodes, at most 10,000, uploads are refused like below
  `HANGAR_DRIVE_DISK_RESERVE`, with an `operator warning` of its own, also at the start. File
  systems that report no total (btrfs says 0) and Windows have no such number and are never held
  back. A `HANGAR_DRIVE_DISK_RESERVE` of 0 switches this off as well.
- **Deleting at a full quota costs more.** A deletion uploads one new directory object per level of
  the path, each now at least 4096 bytes. The headroom (1% of the quota, at least 64 MiB) pays for
  them: at the least about 16,000 such objects at a time. That matters only for small quotas with
  very many folders; the operator can raise `HANGAR_DRIVE_HEADROOM`, and the self-hosting page says so.
- **No way back without a backup.** sqlx refuses a database with a migration it does not know, so
  from migration 0009 on (version 0.4.0) an older server no longer starts with it. The self-hosting page
  asks for a backup before every update and names it as the only way back.
  This replaces the way back to an older image that the amendment of 2026-12-24 describes.

**Not chosen.** Recounting existing objects: it could put an account over its quota overnight and
stop its devices. Rounding every size up to whole blocks: closer to the disk, but the block size is
the operator's, and above one block the difference is at most a block per object. An own
setting for the inode reserve: one more number nobody would set.

**Tests.** `server/tests/object_charge.rs` (upload, commit, drop, collection, device removal, rows
from before, the migration on a filled database, the inode reserve) and unit tests in
`server/src/disk.rs`. Limits and expected sums in older tests follow the new charge.

**Open.** The disk bound of the self-hosting page counts charges; what an object above one block
wastes in its last block, and the file system's own data, come on top.

## Amendment 2026-12-25: leftover uploads go early

**Problem.** Objects no commit named stay until their device paused for 25 hours or they are
`HANGAR_DRIVE_PENDING_UPLOAD_DAYS` old (default 7). A device that gave up a large upload and goes on
with other files never pauses, so the leftovers take its share of the quota for a week, and new
uploads can be refused though the account has room.

**Decision.** The device says when it needs none of them, and the server removes them.

- **The call.** `POST /folders/{folder}/uploads/release`, in two steps. Without a round the server
  raises the device's round in this folder and returns it with what is open. With that round it
  deletes the device's own objects in this folder that no commit named and that were last
  confirmed in an earlier round. Any round but the current one does nothing, so a late or repeated
  second step is harmless.
- **Invariant: what the server confirmed as held is not taken away.** Each such answer (an upload,
  a repeated upload, `objects/missing`) claims the object first: for its uploader it moves to the
  current round, for any other device it becomes shared, which exempts it for good. Claim and
  release are both write transactions, so one is first: a claim after a release finds nothing and
  the device uploads the object.
- **Commits.** A commit checks under the write lock that all its objects are held and declares them
  in the same transaction. A release before that makes it answer `missing_objects` as a whole; a
  release after it finds nothing to delete.
- **The app** asks once a folder is in sync after uploads and once per run, at most every ten
  minutes. It does not ask while a commit is unanswered or files are waiting, locked or not read
  yet. Before the call it forgets which objects it takes for stored. A failed call never fails the
  round; it is tried again later. The index may still list a released object as uploaded: the
  commit then names it as missing and it goes up again.
- **Progress stays on record.** An upload that takes longer than a day lives on its device having
  stored something in the last 25 hours. The released objects may be the only sign of that for an
  upload in another folder, so the release notes when the newest of them arrived
  (`upload_rounds.active_ms`), and the garbage collection counts it; an empty folder
  without a commit stays until that record is too old to count.
  A time more than an hour ahead does not count: it comes from a clock that was wrong, and the next
  release replaces it.
- **The budget stays paid.** Otherwise a device could upload and release without end.
- **Bounded work (security review).** At most 60 calls per account and minute
  (`Scope::ReleaseAccount`). A refused folder stays in sync and asks again after its ten minutes; with
  1024 folders on one device that takes about six hours. The partial index `objects_leftover` lets the
  second step, which holds the write lock, read only the rows it deletes. A claim looks its objects up
  by ID; the first form of the query read every upload without a commit in the folder, also under
  the write lock. `objects/missing` claims at most 256 objects per transaction, since a full list held
  up the uploads of all accounts. Its answer comes from one look at the whole list after the last
  part: what was released in between, or is there without a claim, is reported as missing.
- **Compatibility.** An older app never asks and keeps the old rules. An older server answers
  `not_found`; the app asks it again after a day.
- **Database.** Migration `0010_upload_rounds.sql` adds the table `upload_rounds` and the columns
  `upload_round` and `shared`. Rows from before count as shared, since nobody recorded who was told
  about them; they go by the old rules. An older server does not start with it (see the amendment
  above).

**Not chosen.** One step that deletes everything open: an upload or answer on its way at the same
moment would lose its object. A list of objects to delete: long, and the server would still have to
know who else counts on them. A shorter age limit: it hits devices that are only slow.

**Tests.** `server/tests/leftover_uploads.rs` (permissions, shared objects, a late second step, a
release beside answers and commits, one between the two checks of a commit, a long upload in
another folder, rows from before),
`crates/hangar-drive-sync/tests/leftover_uploads.rs` (an upload given up, files that come back, also
after a restart, other folders and devices, lost answers, an old server) and one run against the
real server in `tests/e2e_server.rs`.

**Open.** Folders that are paused or never get in sync, for example because of a file that stays
locked, keep their leftovers for as long as before, and so do shared objects. That includes a
folder whose new uploads are refused because the leftovers fill the device's share. Asking about
every object still needed between the two steps would allow a release there as well; the server
supports that, the app does not do it yet.

## Amendment 2026-12-25: share links, format and protocol

First two steps of the share links for single files that the amendment of 2026-11-29 allowed: the
crypto format (`crates/hangar-drive-crypto/src/share.rs`, with the byte layouts) and the wire types
(`crates/hangar-drive-protocol/src/share.rs`). The server, the page behind the link and the app
follow; until then nothing uses them. **Preview:** the external crypto review has not
happened (Consequences), and the app and the docs call share links a preview until it has.

**In short.** Every link has a secret `S` of 32 random bytes that stands behind the `#`. HKDF-SHA-256
derives from it a public share ID, an access token and one key each for the head and the parts. The
file is encrypted anew, padded with Padmé and cut into parts of 4 MiB. The server stores ciphertext,
the SHA-256 of the token, and a note it cannot read, from which the owner's devices show the link
again.

**Decisions.**

- **AES-256-GCM for head and parts**, against the rule of one cipher (section 4): browsers bring it
  along (WebCrypto, [[webcrypto-browser-docs]]). ChaCha20-Poly1305 is only a proposal there, and
  XChaCha20-Poly1305 would need crypto code of our own in the page. The note never reaches a browser
  and stays with XChaCha20-Poly1305.
- **Random nonces, not the part number.** A part that is sealed again after its file changed would
  use a counted nonce twice with one key, which breaks GCM. The keys belong to one link. A share has
  at most 2^18 parts, and retries seal some of them again; up to 2^20 seals a collision stays below
  2^-56.
- **The head decides.** A part opens only at its own place, with the part count of the head and under
  the SHA-256 of the very head it was sealed for. The count must follow from the exact size. The page
  takes size and part count from the head and never from the server, so swapped, repeated, left out
  or cut parts fail. The hash came with the security review: 9 and 10 bytes are padded alike, and a
  part sealed for the one opened under a head for the other.
- **Every change gets a new kind.** A change to a derivation, the head or the parts takes a new
  character for the kind of the link, never a silent change under `1`.
- **The kind of a link is part of the key derivation.** `1` is a link without a password; `2` is
  reserved and refused. Without this, `2` changed to `1` could make a page skip the password. A
  password link needs a slow derivation and a commitment to the key, which GCM does not give; both
  belong to its own design.
- **Lengths.** Every head has the same length (names padded to 1024 bytes). The note is padded to
  blocks of 1 KiB and not with Padmé, which is nearly exact for short texts and would show the server
  the length of name and path that the head hides. The size of the file shows to its Padmé step.
- **Opening the note derives the share ID from `S` again**, so a note never leads to another share's
  link.
- **Links only for `https`** (or the local machine): browsers offer WebCrypto only in
  a secure context ([[webcrypto-browser-docs]]).
- **Protocol.** Five calls below `/api/v1/account/shares` for list, create, part, finish and end,
  all under `ApiCall::ManageShares`, which a recovery session does not have; two public ones,
  `look` for the head and `open` for one part, with the token in the body. No new record kind.
  `ServerInfo.shares` carries the operator's limits (days, size) and is left out while share links
  are off, so old apps and old servers see nothing new. The number of parts is not sent: it
  follows from the padded size.
- **An ended share ID never comes back.** Whoever held the link knows `S` and could create a share
  with the same ID and another file. The server therefore keeps the IDs of ended shares.

**Dependency `aes-gcm` 0.11 (MIT or Apache-2.0).** RustCrypto, the project of `chacha20poly1305`, on
the same `aead` 0.6 (checked with `cargo tree`), without a second version of any crypto crate. New in
the tree: `aes-gcm`, `ctr`, `ghash`, `polyval`; `aes` was there on Linux through `keyring`. The
feature `zeroize` wipes round keys; its own random numbers are off. Maintained: 0.11.0 is from
2026-06-28, 0.11.1 from 2026-08-21 (its `CHANGELOG.md`). NCC Group reviewed the crate for MobileCoin
(report of 2020-02-12, linked in the crate's `README.md`: "no significant findings"). That was in the
time of version 0.3; version 0.11 with its new `aes`, `polyval` and `aead` has not been reviewed
as far as we know, so the audit does not replace the external review of this format. Alternative
`ring`: C and assembly, no wiping. No new license exception.

**Limits, to be said in the app and the docs as well.**

- **The page comes from the server.** A malicious operator, or whoever takes over the server, can
  change it so that it sends away the secret or the file. The encryption protects a shared file
  from a stolen disk or database and from a server that only reads, not from one that lies to the
  recipient's browser. Whoever does not trust the operator must not use share links.
- **The link is the key.** Whoever gets it (forwarded, from the history of a browser or a chat) can
  open the file until the share ends. What was downloaded cannot be called back.
- **No proof of who made it.** Everything is symmetric: a recipient who works together with the
  operator can put another file behind the same link.
- **Removed devices.** Every device with the folder key can read the notes, so a removed device may
  know the links that existed until then. The app has to offer to end them when a device is removed.
  A removed device that works together with the operator could also slip in notes under an old
  generation; notes are not signed.
- **What the server sees:** which folder a share is from, size to the Padmé step, times, addresses
  and number of the downloads. Folder, padded size and time together often point to the one file that
  was uploaded there with this size. A very long path shows in the number of blocks of the note.

**Duties of the server.**

- The rules in the module documentation of the protocol's `share.rs`: one answer for unknown,
  unfinished, expired, ended and wrong token; comparison in constant time; the first upload of a
  part stays.
- **Creating again** is a repeat only from the same account, with the same request and while the
  share has not ended. Everything else for a known ID is `AlreadyExists`.
- **Ended IDs** stay blocked for the whole server and without end, as the bare ID without a foreign
  key to account or folder. At its end or expiry everything else of a share is deleted.
- **Turning share links off ends every share for good.** Otherwise links nobody remembers would
  work again when the operator turns them on.
- **After a restore from a backup** shares that ended since then would be back, and their IDs not
  blocked. An admin command ends all shares; the restore instructions name it. A second command
  ends one ID, for a report of abuse.
- Expiry holds at once in every call, not only after the job that cleans up. Shares end with their
  folder and their account.
- Uploading a part, finishing and ending exclude each other (row lock or conditional update).
  Finishing succeeds only once every part is durably stored.
- On creation: `padded_len_fits`, the operator's limits, a ceiling for the sum of all shares and a
  rate per account. An unfinished share is removed a fixed time after its last part.
- Public calls: rate limits, a limit for downloads at the same time and for bandwidth.

**Duties of the page.**

- Strict Content-Security-Policy without foreign sources and with `connect-src 'self'`,
  `Cross-Origin-Opener-Policy`, no referrer. A host name of its own is recommended.
- The fragment is taken out of the address bar once read, and `hashchange` is handled, so a second
  link pasted into the same tab does not show the first file. `S` and the keys are never stored or
  logged; the keys are imported as not extractable.
- Every check of the Rust reader: part count from the size, exact lengths, zero padding, UTF-8 with
  `fatal` and `ignoreBOM`, sizes as `BigInt` and at most 2^40, Padmé without 32-bit operators. The
  vectors `share.layout.*` are there for this.
- The name only as text, with direction and control characters made visible, and cleaned for the
  file name of the download as well. The type is always `application/octet-stream`; nothing is ever
  shown as a page.
- The download starts only on a click. Nothing is handed over as complete before the last part is
  checked. A browser that cannot stream to disk gets a size limit with a clear message.

**Duties of the app.**

- `S` is never stored in the clear on the device, also not for resuming an upload: the kept
  request holds the sealed note, which gives `S` back.
- One `S` for one state of the file and one creation. A file that changes ends the share; the next
  try takes a new `S`. The creation request is kept byte for byte until the share is finished: a
  repeat must be equal, and the parts belong to exactly this sealed head.
- **No links for a server with a pinned self-signed certificate.** The recipient has no pin and
  could only click a browser warning away, and then anyone on the way could change the page.
- Shares whose note does not open are shown and can be ended. New shares of one device show on the
  others.
- The operator's limits are cut by the app itself to 1 to 30 days and the largest share.
- The link is never logged and goes to the clipboard only when the person asks for it.

**Tests.** Swapped, repeated, cut and foreign parts, a foreign head, a wrong part count, every
changed byte of a small part and a head, a part under another head with the same count, padding that
is not zero; sizes 0, 1, 4 MiB minus 1, exactly
and plus 1; nothing secret in `Debug`; a property test and a fuzz target (`open_share`, checked by
the compiler, not run), which also seals its bytes itself to reach the readers behind the ciphers.
Fourteen fixed vectors, five of them for the layout at the limits of 32 bits and of a share, recomputed in `test_vectors.py`, which now has
AES-256-GCM written from the specification and checked against FIPS 197 C.3 and test case 16 of the
GCM specification. Link, derivation, head and part of the vectors were also opened once with the
WebCrypto of Node 26 ([[webcrypto-share-vectors-measurement]]); a permanent test of that comes with
the page. Not measured in a browser.

## Amendment 2026-12-25: an intermediate commit goes on across passes

**Problem.** During a first upload a command waited up to 4.4 s at 40,000 files
([[staged-upload-latency-measurement]]). `publish_stage` encoded the whole tree of the stage in
one piece, and the upload of its new directory nodes gives way to a waiting command after one
object. The next pass then built and encoded the stage again, sealed the nodes not yet
uploaded a second time and got a few nodes further. After a stage the committed head's
reachable set was read from the index again, object by object.

**Decision (done).**

- The stage (tree and encoding) is kept until it is committed (`PendingStage`), valid for the
  same key as a pending publish plus the root of that publish's encoding, and dropped where a
  pending plan is dropped. The next pass goes on with it before anything else of that publish.
- Its encoding runs in steps (`codec::Encoding::step`) and stops for a waiting command or the
  pass's budget, like the encoding of a plan.
- The reachable set of the last head asked about, or just committed, is kept while a publish is
  under way (`FolderSync::reached`). A root's ID names its content, so the set cannot change.
- The order of upload, commit and local bookkeeping is unchanged, and nothing is stored: a
  restart makes the stage afresh.
- Both are freed once nothing needs them: with the publish that succeeds, with a plan that has
  nothing to publish (a lost commit reply, everything deleted), and with a folder that does not
  run.

**Memory.** Between passes a folder with an unfinished publish now also holds the stage's tree
and encoding and the head's reachable set, on top of the kept plan. Estimate, not measured:
about 0.5 to 0.8 KiB per file, 20 to 30 MiB at 40,000 and 100 to 160 MiB at 200,000 files.
> [!question] Unverified
> The memory figures are an estimate from the sizes of the types.

**Rule.** Work on a whole tree that a waiting command can cut must be kept and gone on with,
never made again from the start in the next pass.

**Open.** `stage_ready` still picks a stage's files in one piece (up to 1.3 s under load once).
A side commit still reads its base's objects and replaces the kept head set.

**Evidence.** [[staged-upload-latency-measurement]].

## Amendment 2026-12-25: entries that stop being syncable

A synced file or directory can turn into something that never syncs: a symbolic link or junction,
a cloud placeholder (another sync program takes the folder over), a system file, a FIFO or a
socket. The scan named such an entry in the list of entries never synced but did not count it as
found, so it read as deleted, and the delete went to the server and every other device. Only the
mass delete threshold stopped large numbers.

**Rule.** An item the merge base holds, at whose place such an entry now is, is held, not
deleted, and so is everything the base holds below it.

- The place is the path as the last scan knew it, also for a move that never went out. A synced
  file moved into a new directory which then becomes a link is held with that directory: the
  server keeps the file at its old place, and the new directory does not go out. New files in it
  that no other device has are not held; nothing tells what became of them.
- On a disk that takes two spellings for one name (case, normalization), a link `D` stands at the
  place of `d`. The disk is asked, by a look at the other spelling, so where both can exist side
  by side one says nothing about the other.
- An item the scan found elsewhere moved. It is not held, and what is missing below it was
  deleted: a directory renamed with a link left at its old name is a move with all that follows.
- The item stays in the index at its place, also when the directory above it is renamed or cannot
  be read. A delete still waiting for its delay is taken back when the entry turns up.
- Nothing of it is published. Changes and deletes from other devices, and files they add below
  it, stay on the server and are not applied here: no write or delete goes through or over the
  entry. A directory another device removed stays as long as it holds such an item. A directory
  removed here that the server keeps only for a held item stays away until another device puts
  something else into it.
- An item another device puts at the place itself (it renamed the held directory and gave its
  name to a new one) has no room on this disk. It is listed among the entries this device cannot
  hold and arrives once the entry is gone. The same goes for a new item under the old name of a
  file another device moved below the held directory: that file cannot follow here and keeps its
  name. It also goes for a new directory under the name of a deleted one that stays here for a
  held item.
- None of these items counts against "in sync" or as work left.
- The person sees the path in the list of entries never synced, as before. Nothing below a held
  directory is listed.
- A link a person makes on purpose in place of a synced entry counts the same: the other devices
  keep the last synced version. To delete it everywhere, remove the link.
- Back as a normal file or directory, it is the same item again, and the other devices' changes
  and the local ones merge as usual. Back as `D` on a disk that takes `d` and `D` for one name,
  it is that item renamed.

The scan names the held items once, by item ID, when it builds the new local tree
(`rebuild::Built::occupied`). The plan, the apply, the re-anchor and the "in sync" check all read
that one set.

**Limits.** Renaming such an entry itself leaves nothing at the old path, so the item there is
deleted. A file or directory moved and replaced by a link before any scan saw the move cannot be
told from a delete: the file system shows neither the old entry nor where it went.
A folder taken back to an older server state that lacks a held item ends the hold: the server no
longer has the item, so there is nothing to keep. A device that still has it as a file publishes
it again.

The same scan also keeps what it knew below a directory that cannot be read when the directory
above it was renamed; it looked for the old contents at the new path before. A note of a link goes
once its directory is gone, so it no longer holds what another device puts there later.
