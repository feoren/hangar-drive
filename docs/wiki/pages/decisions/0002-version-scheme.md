---
title: "ADR 0002: Version scheme Major.Minor.Revision-Build"
type: decision
status: accepted
superseded_by:
tags: [release, version, updater, windows]
sources: ["[[version-number-wikipedia]]", "[[tauri-version-handling-code-reading]]", "[[tauri-nsis-uninstall-code-reading]]"]
created: 2026-11-26
updated: 2026-12-25
---

# ADR 0002: Version scheme

## Context
Hangar Drive belongs to the Hangar family, and the family uses one version scheme: `N.N.N-NNNN`,
for example `0.12.224-1548`. Following [[version-number-wikipedia]], the parts are the major
version, the minor version, the revision and a build number that is never reset; with version
control, a number that identifies the source state is a common choice for the build number.

Technical constraints:
- Tauri, Cargo and npm read the version as SemVer. In SemVer, `0.1.0-12` is a pre-release that
  sorts before `0.1.0`, and `0.1.0+12` carries `12` as build metadata.
- Tauri's NSIS bundler turns numeric build metadata into the four-part Windows file version:
  `0.1.0+12` becomes `0.1.0.12`, while `0.1.0-12` becomes `0.1.0.0`
  ([[tauri-version-handling-code-reading]]).
- A `+` is awkward in download URLs: in query strings and form data it stands for a space.
- The repository starts with its own history; there is no earlier history whose commits would have
  to be counted.

## Options
Not recorded separately; the constraints leave the split into an internal and a displayed form,
the same choice the sister desktop app made in its own ADR 0002.

## Decision
- **Meaning of the parts:** X for fundamental or incompatible changes (while X is 0, Y may also
  jump further), Y for new features, Z for bug fixes ([[version-number-wikipedia]]).
- **Internally** (`tauri.conf.json`, `Cargo.toml`, `package.json`, later `latest.json`): `X.Y.Z+B`,
  for example `0.1.0+12`. All packages of the Cargo workspace (app, crates, server) carry the same
  version as the app.
- **Displayed and in file names:** `X.Y.Z-B`, for example `0.1.0-12`, because a `+` breaks download
  URLs. NSIS makes the Windows file version `X.Y.Z.B` from the internal `+B`.
- **Build number B** = `buildNumberBase` from `package.json` plus the number of commits in the built
  state (`git rev-list --count HEAD`). It grows with every commit and is never reset. Hangar Drive
  has no earlier history, so `buildNumberBase` is `0`. The commit of build `B` is
  `git rev-list --reverse HEAD | sed -n <B minus base>p` on `main`.
- **Every release raises X, Y or Z.** Two releases must never differ only in their build number:
  SemVer precedence ignores build metadata, so tools that follow it treat them as the same version.
- **The code always carries the upcoming version.** `tauri.conf.json`, `package.json` and the
  `Cargo.toml` files state the version that will be released next, not the last published one. It is
  also the highest entry in `src/changelog.json`, with texts in all 12 UI languages and
  `"date": null` until the release. Right after a release the next version is set. Reason: the
  sister app once showed the last release in the window while What's New already collected changes
  under the next version.
- **Push once at the end** of a release, after the owner's yes.

> [!warning] Contradiction
> The sister app's ADR 0002 first stated that the Tauri updater ignores build metadata when
> comparing and gave that as the reason for "every release raises X, Y or Z"; it corrected that
> reason on 2026-11-26. The code reading of
> `tauri-plugin-updater` 2.14.1 with `semver` 1.0.28 shows the opposite for the default comparator:
> `release.version > current_version` uses the derived `Ord` of `semver::Version`, which compares
> build metadata ([[tauri-version-handling-code-reading]]). The rule stays, with the reason above;
> it does not depend on which of the two is right. A real update between two builds of one version
> was not tried.

> [!question] Unverified
> "SemVer precedence ignores build metadata" is taken from the SemVer 2.0.0 specification as cited by
> the `semver` crate's `cmp_precedence` documentation; the specification itself is not filed as a
> source here yet.

## Consequences
- `src/version.ts` reads and formats versions: `formatVersion` shows `X.Y.Z+B` as `X.Y.Z-B`,
  `withBuild` adds the build number of a development build. `vite.config.ts` injects that number as
  `__HANGAR_DRIVE_BUILD__` (`src/buildInfo.ts`); the settings dialog shows `Version X.Y.Z-B`.
- `src/versionSync.test.ts` (Vitest) requires the same version in `package.json`,
  `src-tauri/tauri.conf.json` and every member of the Cargo workspace, requires it to be the highest
  entry in `src/changelog.json` and requires every changelog item in all 12 UI languages. The Rust
  test in `src-tauri/src/lib.rs` checks the crate version against `tauri.conf.json`, `package.json`
  and the highest changelog entry, and that it follows `X.Y.Z` or `X.Y.Z+B`.
- **Follow-up: release script.** A later `tools/release.py`, modeled on the sister app's, sets
  `X.Y.Z+B` in all files, builds only from a clean working tree (so that B really identifies the
  source state) and refuses a version that is not above the last release (highest dated changelog
  entry or published release). After the release it sets the next version and adds an undated, empty
  changelog entry. Until the script exists, these steps are manual.
- The Windows installer's file version carries the build number only if the internal form uses `+`.

## Signed updates (amendment 2026-11-26, app shell security review)

The app updates itself only through `tauri-plugin-updater`, which installs an update only when its
minisign signature verifies against the public key in `src-tauri/tauri.conf.json`. Without that
key and an endpoint the plugin is not registered and the command `install_update` answers
"updates are off" (`src-tauri/src/updater.rs`). Since 2026-11-29 the public key (key id
`8DB3D376289EFC71`, replaced the same day: the first key had lain in a synced folder) is in
`plugins.updater.pubkey`, so builds from then on offer updates; 0.3.3 replaced it with a new key
(amendment 2026-12-22 below). The private key is not in the repository.

**Making the key (owner, once, on the release machine):**

1. `pnpm tauri signer generate -w "%USERPROFILE%\.tauri\hangar-drive.key"` in cmd, or
   `pnpm tauri signer generate -w "$env:USERPROFILE\.tauri\hangar-drive.key"` in PowerShell, with
   a strong password. PowerShell does not expand `%USERPROFILE%`: there the first form writes the
   key into a folder named `%USERPROFILE%` below the current directory (seen on 2026-11-29, the key
   then had to be moved out of the repository before anything was committed). The private key
   stays in `%USERPROFILE%\.tauri\hangar-drive.key`: never in the
   repository, never in a synced or cloud folder (OneDrive, Dropbox, the Hangar Drive folders),
   backed up offline (for example on a USB stick in a safe). A lost key means no update can reach
   the installed apps any more; a leaked key means anyone can ship one.
2. Put the public key (`hangar-drive.key.pub`, one line) into `plugins.updater.pubkey` of
   `tauri.conf.json`. Everything else of that block is in place already (amendment 2026-11-29
   below); with the key, the next build registers the plugin and offers updates.
3. At release time only the signer gets the key, never the build, and the key and its password
   are never set in the release shell: the signer child process gets both through its own,
   reduced environment, as in the sister app. See the amendment below.

**Update delivery (amendment 2026-11-29):**

- **Endpoint:** only the public GitHub release of this repository,
  `https://github.com/feoren/hangar-drive/releases/latest/download/latest.json`, no second
  host while Hangar Drive has no download page. `releases/latest` follows the newest regular
  (not pre-) release, so a test build never reaches installed apps.
- **`requireSignedVersion: true`:** the signature's trusted comment must name the announced
  version, so a crafted `latest.json` cannot pair a newer version number with an older signed
  installer (downgrade). Possible from the first release on, since no older unversioned
  signature has to stay valid. `windows.installMode` is `passive` (a progress window, no
  questions; the NSIS installer starts the app again).
- **No `createUpdaterArtifacts`, signing as a step of its own:** for NSIS the update artifact is
  the setup `.exe` itself, so `tauri build` runs without any key in its environment (no build
  script or dependency ever sees it). Afterwards `tools/update_manifest.py --sign` asks for the
  password on the terminal and runs `tauri signer sign --app-version <X.Y.Z+Build> <installer>`
  through node.exe and the CLI's `tauri.js` (no `.cmd` shim, no shell, no input) as the only
  process that gets the key's content (`%USERPROFILE%\.tauri\hangar-drive.key`, or
  `HANGAR_DRIVE_SIGNING_KEY`) and the password, in a reduced environment without Node settings.
  It refuses to sign while `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` is set in the shell, and the
  password is always passed, since without it the signer assumes an empty one (the sister app's
  finding with Tauri CLI 2.12.4). This is the sister app's `tools/release.py` way. Linux and macOS bundles, once they ship, are built unsigned in CI (the
  key never reaches CI), downloaded and signed on the release machine and entered as
  `linux-x86_64-appimage` and `darwin-*` (tauri-plugin-updater 2.14.1 looks for
  `linux-x86_64-<bundle type>` first).
  `tools/update_manifest.py` builds `src-tauri/examples/verify_update_sig.rs` itself before the
  key is used (`cargo build --locked --offline --message-format=json`, the path from Cargo's
  report, its SHA-256 checked before every run), takes the installer's SHA-256 right after the
  build (`--hash`) and demands it before and after the signer and before latest.json is written,
  checks that the new signature's key id is the shipped one, verifies the exact signature text
  latest.json gets as strictly as the plugin (no white space around key or signature), and only
  then writes `latest.json`, which is uploaded as the release's last file. node and cargo are
  taken from PATH only outside the working folder and the repository. A shipped test keeps the block as
  described (`src-tauri/src/updater.rs`, `the_shipped_updater_configuration_points_at_the_public_release_only`).
- **Release clone outside of every sync root (amendment 2026-11-29, security review):** build,
  verifier and signature run in a fresh clone of the tested commit with its own
  `pnpm install --frozen-lockfile` and its own `target`, outside of every Hangar Drive sync root.
  A synced working copy shares `node_modules/` and `target/` with every device of the account
  without git seeing them, so one compromised device could swap the Tauri CLI that gets the key,
  or a compiled library, and ship a validly signed update to every user.
  `tools/update_manifest.py` refuses every step but `--hash` when the repository or a folder above
  it holds `.hangar-drive` (`refuse_sync_root`).
- **Window:** the window never talks to the plugin; `check_update` and `install_update` are app
  commands, the capability grants no plugin permission. It looks 5 s after the start and then every
  6 hours (a setting, on by default, never in a development build), silently; the menu item
  "Check for updates" and Settings say what they found. Installing always asks natively first,
  reports the download as `updateProgress` events and then restarts the app. On Windows the
  plugin ends the process itself (`std::process::exit(0)` after its `on_before_exit` hook, which
  runs `cleanup_before_exit`); the engine has no shutdown of its own beyond that, the same as the
  normal Quit (`app.exit(0)`), and the copied secret is cleared before the download. The restart
  passes on the start arguments, so a `hangar-drive://` link the app was started with is handed
  over once more; the window only asks, never acts on a link by itself.

> [!note] Checked 2026-11-29 against the installed CLI (tauri-cli 2.12.6)
> `node node_modules/@tauri-apps/cli/tauri.js signer sign --help` lists
> `--app-version <APP_VERSION>` ("Bind the signature to this app version"). Not yet run for a
> Hangar Drive release; the first signed release shows it end to end, and `update_manifest.py`
> refuses a signature without the version.

> [!note] Checked 2026-11-26 against the installed CLI (tauri-cli 2.12.6)
> `pnpm tauri signer generate --help` lists `-w, --write-keys`; the CLI's changelog documents
> `TAURI_SIGNING_PRIVATE_KEY` (a path or the key itself for `build`) and
> `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. Check again after a major CLI update. Since the amendment
> of 2026-11-29 the build never sees them; only the signer process gets both, set by
> `tools/update_manifest.py --sign` in its own reduced environment, never in the release shell.

**Authenticode (installer signature, owner):** the updater's signature protects updates, not the
first download. The NSIS installer and the app's `.exe` should carry an Authenticode signature too,
so SmartScreen and the person can tell them from a copy:

- a code signing certificate (OV or EV) kept on a hardware token or in a cloud HSM, never as a
  `.pfx` in the repository or in a synced folder;
- `bundle.windows.signCommand` in `tauri.conf.json` calling `signtool sign /fd sha256 /tr
  <RFC 3161 timestamp URL> /td sha256 ...` (or the HSM vendor's tool), so the bundler signs the
  `.exe` and the installer; the timestamp keeps the signature valid after the certificate expires.

The certificate does not exist yet; it is the owner's step.

## New updater key with 0.3.3 (amendment 2026-12-22)

The previous updater key can no longer be used for signing, so 0.3.3 ships with a new key (id
`A606D96E351987A8`, before `8DB3D376289EFC71`). Apps up to 0.3.2 trust only the old key and refuse
every update signed with the new one: they need 0.3.3 installed by hand once, over the old version.
A bridge release, signed with the old key and carrying the new one, was not possible without the old
key. The README, the changelog and the release notes say so.

## Release checklist: manual checks (amendment 2026-11-26)

Checks no automated test can make, done by a person on a Windows test machine (or a throwaway
Windows user) before every release; record them in the release checklist. Never on a machine whose
Credential Manager or `%LOCALAPPDATA%` holds an account that matters.

**Installer upgrade, downgrade and uninstall** (amendment "Installer upgrade keeps the device keys"
in [[0001-foundation]], [[tauri-nsis-uninstall-code-reading]]):

1. Install the previous release (for the first check: a build of the current version with a lower
   patch number), set up or join an account, let a folder sync.
2. Note the Credential Manager entries of the service `hangar-drive` (`device-identity`, `epoch-N`)
   and the index and `settings.json` in `%LOCALAPPDATA%\Hangar Drive`.
3. Run the new installer interactively and keep the default choice "Vor der Installation
   deinstallieren"; in the old uninstaller leave "App-Daten und Geräteschlüssel dieses PCs löschen"
   unticked. Expected: the entries and the index are still there, and the app starts as the same
   device of the account, without a new setup.
4. The same with a downgrade (an older installer over the new version). Expected as in step 3.
5. Uninstall from Windows settings without the tick. Expected: program files and shortcuts gone,
   Credential Manager entries, index and settings kept, synced files untouched.
6. Reinstall, check that the device is still set up, uninstall again with the tick. Expected: the
   `hangar-drive` entries are gone from the Credential Manager, index and settings are gone, the
   folder `%LOCALAPPDATA%\Hangar Drive` is removed once empty, synced files untouched; the device
   still shows in the account's device list until another device removes it.
7. Optional: `uninstall.exe /S` (silent) keeps everything, like step 5.

After a Tauri CLI update, also compare `src-tauri/windows/German.nsh` and `English.nsh` with the
CLI's built-in language files before running these checks.

## Which part goes up (amendment 2026-12-25)

0.2.1, 0.2.2, 0.3.1 and 0.3.2 brought new features but raised only the revision, although the
meaning of the parts above asks for a new minor version. The cause: after a release the upcoming
version was set to the next revision and stayed there when features followed. From now on:

- After a release the next revision is only a placeholder. The first commit with a new feature
  raises the upcoming version to the next minor version, with the revision back at 0.
- Before every release the commits since the last public tag decide: a new feature raises Y, bug
  fixes, speed, docs and upkeep alone raise Z, a fundamental or incompatible change raises X
  (while X is 0, Y). The build number never goes back.
- Published versions keep their numbers: installed apps compare against them for updates.

## Evidence
- [[version-number-wikipedia]], [[tauri-version-handling-code-reading]], [[tauri-nsis-uninstall-code-reading]].
- Code: `src/version.ts`, `src/buildInfo.ts`, `vite.config.ts`, `src/changelog.json`; tests
  `src/versionSync.test.ts`, `src/version.test.ts`, `src-tauri/src/lib.rs`.
