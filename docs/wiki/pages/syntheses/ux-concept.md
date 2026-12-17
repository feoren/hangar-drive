---
title: UX concept of the desktop app
type: synthesis
tags: [ux, ui, onboarding, tray, conflicts, restore, devices, settings, accessibility, i18n, plurals, re-anchor, ignore-list]
sources: ["[[threat-model-and-crypto-design]]", "[[sync-prior-art-research]]", "[[recycle-bin-measurement]]"]
created: 2026-11-26
updated: 2026-12-17
---

# UX concept of the desktop app

The owner's requirement, verbatim: "Es muss 100% benutzerfreundlich werden, extrem einfach zu
bedienen." This page turns that into flows, screens, a tray state model and the complete UI copy
for version 1 of the desktop app. It builds on [[0001-foundation]] and on sections 2 and 4 of
[[threat-model-and-crypto-design]]. It is a concept: no code exists for any of it yet.

**Markers.** Every rule carries its origin:

- **[ADR]** follows from [[0001-foundation]] (section number given) or from the threat model.
  Changing it means changing the decision first.
- **[Design]** is a design decision of this concept. It can change without touching the ADR.
- **[Backend]** is a design decision that needs something from the sync core, the protocol or the
  server that the ADR does not name yet. These are collected under "Handover" at the end.

## 1. Principles

1. **Nothing to understand before it works.** [Design] A person who has never heard of
   encryption, servers or sync finishes the setup with one link, one code to keep and one click.
   Technical terms never appear in the interface (see the vocabulary in section 2).
2. **Invisible when everything is fine.** [Design] Like OneDrive, the app lives in the tray and in
   Explorer. The window is for looking, not for working. No notification ever says that something
   went well.
3. **Nothing is ever lost silently.** [ADR 3, 5] Conflicts keep both versions, a change beats a
   delete, a missing folder pauses, mass deletions ask, the server keeps every version for the
   retention window. The interface says so in plain words, because that promise is what lets
   people stop worrying.
4. **One question at a time, with a safe default.** [Design] A problem that needs a decision
   shows one sentence, one recommended button and at most one alternative. The recommended button
   is the one that loses nothing.
5. **Say what happened and what to do now.** [Design] Every problem text has exactly two parts:
   the situation in the person's words, then the next step. No error codes in the main text; they
   go into the diagnostic report.
6. **Calm over alarm.** [Design] Being offline on a laptop is normal and shown in grey, not as a
   problem. Red is reserved for "your data is at risk unless you act".
7. **Honest about limits.** [ADR Consequences] The app does not pretend to delete what only the
   operator can delete, and it says that synced files lie unencrypted on this computer.
8. **Everything reachable by keyboard and screen reader, at 640 × 420.** [Design] See section 12.
9. **The Hangar family look.** [Design] Tokens, dialog shape and settings layout come from the
   sister app (`src/styles.css` here, taken from there). No new colors, no new radii.

## 2. Vocabulary

The interface uses the left column only. Internal terms stay in code and docs.

| Users see (de / en) | Internal term | Note |
| --- | --- | --- |
| Ordner / folder | sync root, folder with key ring | [Design] |
| Gerät / device | device identity, device log entry | [Design] |
| Einladungslink / invite link | invite token plus server URL, server ID, optional SPKI pin | [Design]; the invite itself is [ADR 6] |
| Kopplungslink, Kopplungscode / pairing link, pairing code | pairing offer, pairing secret P | [Design]; offer [ADR 4] |
| Sicherheitsnummer / safety number | 30 digit safety number over the device key | [Design]; the term is the sister app's |
| Ordnernummer / folder number | folder safety number over the frontier | [ADR 4]; shown like the safety number (8.6, 8.7) |
| Servernummer / server number | server key number over the server's SPKI | [ADR 6]; shown like the safety number (8.3), only as a row of numbers to compare |
| Schlüssel / key | recovery device secret (recovery code) | [Design, owner 2026-12-15]; the one thing called "key" in the interface |
| Schlüsseldatei / key file | saved or printed recovery sheet with server address, code, server ID, account ID, genesis anchor, optional pin and the link `hangar-drive://recover#...` (which alone also carries the code's anchor tag) | [ADR 4]; version 3 (4.4) |
| Version, früherer Stand / version, earlier state | commit | [Design] |
| Papierkorb / trash | files dropped by retained commits | [ADR 5] |
| zwei Fassungen / two versions | conflict copy | [Design]; the word "Konflikt" appears only in the file name |
| dein Server, der Betreiber / your server, the operator | sync server, operator | [Design] |

Never shown: commit, head, epoch, encryption key (the person's one "Schlüssel" is the recovery
code), token, hash, frontier, chunk, manifest, SPKI, sync root, protocol version. "Verschlüsselt" /
"encrypted" appears exactly twice: in the first setup step ("Nur deine Geräte können deine Dateien
lesen") and in the "About" area.

## 3. Shell: tray, window, background

- **Background first.** [Design] The app starts with the OS sign-in, minimized to the tray.
  Autostart is on by default and can be switched off in the settings (section 11). The first start
  after installing opens the setup window.
- **Closing the window keeps it running.** [Design] The close button hides the window. The first
  time, a one-time notification says "Hangar Drive läuft im Infobereich weiter." Quitting is in the
  tray menu only. Quitting never asks, because nothing is lost: files are local and sync resumes on
  the next start.
- **Tray click.** [Design] A left click opens the main window (or brings it to the front). A
  right click opens the tray menu. Windows hides new tray icons in the overflow area; the end of the
  setup shows a one-line hint how to pin it. [Backend]
- **Explorer.** [Design] The default folder is added to the Explorer navigation pane and Quick
  Access, like OneDrive, so people find their files where they already look. [Backend]

> [!question] Unverified
> The navigation pane entry (a shell namespace extension registered per user) and pinning to
> Quick Access are assumed to work without a packaged app on Windows 10 1809 and later. Check
> before committing to it; without it, the folder is still reachable through the tray menu.

- **Window size.** [Design] Default 1040 × 850 (the owner's working size, 2026-12-02; before:
  720 × 520), centered and limited to the monitor's work area at creation, minimum 640 × 420,
  resizable. Position and size are not remembered: every start opens at the default size in the
  middle of the primary monitor; closing only hides the window, so a size changed by hand lasts
  until the app quits. Tauri 2.12 does not limit a window to its monitor by itself;
  `prevent_overflow()` shrinks it to the work area of the primary monitor once, at creation
  (`tauri-runtime-wry` 2.12.5, `create_window`), so a laptop at 150 % scaling gets a window that
  fits (`src-tauri/src/lib.rs`, `build_main_window`). One window only; every dialog is a modal
  inside it (the sister app's `Dialog` pattern with focus trap and Escape).

## 4. First start

### 4.1 Welcome

```text
+--------------------------------------------------------------+
|                                                              |
|                         [app mark]                           |
|                  Willkommen bei Hangar Drive                 |
|    Deine Dateien auf allen deinen Geräten, auf deinem        |
|    eigenen Server. Nur deine Geräte können sie lesen.        |
|                                                              |
|            [ Mit Einladungslink starten ]   (primary)        |
|            [ Ich nutze Hangar Drive schon auf                |
|              einem anderen Gerät ]          (secondary)      |
|                                                              |
|             Ich habe nur noch meinen Schlüssel               |
|                                                (link)       |
+--------------------------------------------------------------+
```

Three doors, because there are exactly three situations. [Design] The third is a quiet link: it
is rare, and it must not tempt first-time users.

### 4.2 New account: three steps

A step indicator "Schritt 1 von 3" sits above the title; the steps really are a sequence.
"Zurück" is available in step 2 until the key is saved: going back makes a new account with a new
key, so a saved file would open nothing (see 4.2.1). [Design, 2026-12-17]

#### Step 1: connect to the server

```text
+--------------------------------------------------------------+
| Schritt 1 von 3                                              |
| Mit deinem Server verbinden                                  |
| Füge den Einladungslink ein, den du vom Betreiber deines     |
| Servers bekommen hast.                                       |
|                                                              |
|  Einladungslink                                              |
|  [ https://drive.example.org/join#...            ] [Einfügen] |
|                                                              |
|  (after a valid link:)                                       |
|  ✓ Verbunden mit drive.example.org                           |
|                                                              |
|                                         [ Weiter ]           |
+--------------------------------------------------------------+
```

- **One link is enough.** [Design] The operator's invite is a single link of the form
  `https://<server>/join#<invite>`. It carries the server address, the server ID, the single-use
  invite [ADR 6] and, for self-signed setups, the SPKI pin [ADR 6]. Nobody types a URL.
- **Three ways in, all the same field.** [Design]
  1. Paste: the "Einfügen" button reads the clipboard only on that click (no silent clipboard
     reading). Pasting with Ctrl+V into the field works too. The shell hands over only a link or
     code of the app (security review L2); for anything else, as for an empty clipboard, the field
     says calmly, without error colour, "In der Zwischenablage ist kein Link von Hangar Drive."
  2. Click in a browser or mail: the server serves a small static page at `/join` in the browser's
     language with exactly two steps, "Herunterladen" and "In Hangar Drive öffnen", which opens
     `hangar-drive://join#<invite>`; the app receives it and fills the field. Below them one line
     and "Link kopieren" for a browser that opens nothing. [Backend, 2026-12-17]
  3. QR code: the operator can show the same link as a QR code. A desktop rarely has a camera, so
     scanning is offered only when one exists ("Mit Kamera scannen"). [Design]
- **An invite is always at hand.** [Design, owner, 2026-12-17] The server keeps one unused link in
  `invite-link.txt` in its data folder and replaces it after use, so nobody needs a terminal, and
  a restart never makes a link worthless. The texts for a used or expired invite name the file.
- **Out of a mail.** [Design, 2026-12-17] People paste the whole mail, not only the link. Pasting
  or typing text that holds one complete invite takes just that invite out of it
  (`findInvite` in `src/domain/links.ts`): a token of 22 characters, optionally "." and 32 hex
  characters, optionally "." and 43 characters, or the form `hangar-drive://join#...@https://...`,
  with punctuation and brackets around it cut off. A link broken over lines still works as one
  link. Ctrl+V takes the invite from the pasted text as it was (a text field drops line breaks),
  "Einfügen" from what the shell hands over, which filters the same way.
- **The invite stays in the fragment** after `#`, so it does not land in proxy or access logs.
  [Design, in the spirit of ADR 6]
- **Link formats.** [ADR 6, sync engine `links.rs`] The invite is
  `https://<server>[/<base>]/join#<token>[.<server ID>[.<pin>]]` or, from the `/join` page,
  `hangar-drive://join#<invite>@<server URL>`. Pairing is `hangar-drive://pair#<offer>`, the
  sheet `hangar-drive://recover#<sheet>`. Every link field of the app recognizes all of them by
  their shape (`src/domain/links.ts`); white space inside a link is removed while the person
  types or pastes (the caret stays after the same character), so it never reaches the backend,
  whose parsers refuse it: a link never contains any, and a copied or printed link often breaks
  over lines or is typed in groups of four. A link
  of another kind is named in words ("Das ist ein Kopplungslink von einem deiner Geräte.") with a
  button that opens its own door, the link filled in; it is never sent as the wrong kind. Links the
  OS hands to the app arrive as the event `openLink` and open the matching door the same way; on a
  device that is already set up they show "Dieses Gerät ist schon eingerichtet" (`link.notNeeded.*`),
  except a pairing link while the server identifies itself differently (8.3) or after this device
  was removed (8.8), which fills the field of that flow. Nothing is sent before the person presses
  the button of the flow. [Design] A link belongs to the view it came to: once that view is gone (the
  setup ended, or "Dieses Gerät zurücksetzen" brought the setup back), it is spent and never
  opens a door again (`App.tsx`, found 2026-12-17).
- **A pinned invite (N3).** When the invite carries a pin, the server has no certificate from a
  public authority and the device will trust the key the link names. Below "Verbunden mit {host}"
  a calm notice in the banner's warn tone says so and advises to accept the link only straight from
  the operator (`setup.connect.pinnedTitle`, `setup.connect.pinned`). It asks for no extra click:
  the operator of a self-hosted server is usually the person or someone they know, and the advice
  is what protects. [Design]
- **Hosts in punycode (N2).** Every host the window shows comes from the backend in the ASCII
  form the client connects to, so an internationalized name appears as `xn--...` and letters
  that look alike cannot hide another server. [Design, Backend]
- **Validation happens while typing**, not on "Weiter". A recognised link shows the server's host
  name with a check mark. The app contacts the server at once to check the invite, so an expired
  or used link is reported in step 1, not after the key. [Design]
- **Device name.** [Design, 2026-12-17] No question: the device takes the computer's name, as in
  the recovery (4.4), and can be renamed later under Devices. The field "Name dieses Geräts"
  appears, focused, only when the backend refuses that name (blank, or white space at the edge)
  or the system gives none.
- **Try again.** [Design, 2026-12-17] When the server did not answer ("Der Server aus dem Link
  antwortet nicht.") or the check itself failed, the main button says "Erneut versuchen"
  (`common.tryAgain`) and checks the same link again; pasting the same link again does too.
- **Feedback while it works.** "Weiter" announces "Einladung wird geprüft …" as a status line until
  the backend answered. [Design]
- **No way into the Settings.** [Design, 2026-12-17] Setup has no Settings, so an unexpected error
  there says `error.unexpectedSetup` ("Etwas ist schiefgegangen. Versuch es noch mal.") instead of
  `error.unexpected`, and a server that cannot be reached (`offline` from the backend) says
  `error.server.unreachable`.
- **What "Weiter" does:** it checks the invite and creates the device identity locally. The
  invite is redeemed only after step 2, because the recovery device must be in the log from the
  start (4.2.1). [Backend]

#### Step 2: the key

```text
+--------------------------------------------------------------+
| Schritt 2 von 3                                              |
| Dein Schlüssel                                               |
| Wenn du alle Geräte verlierst, holt nur dieser Schlüssel     |
| deine Dateien zurück.                                        |
|                                                              |
|   +------------------------------------------------------+   |
|   |  D7KQ  M2XP  9H4T  RW8C  ZB3N  F6JA  Q1VE  K5SY       |   |
|   +------------------------------------------------------+   |
|                                                              |
|   > Andere Wege        (folded: Drucken, Kopieren, keep-safe |
|                         sentence, server, account, link)     |
|                                                              |
|  [ Zurück ]                          [ Schlüssel speichern ] |
+--------------------------------------------------------------+
```

Saving the file is the whole step: the next one opens by itself, with "Einen Moment …" as a status
line while the saved group is confirmed. "Schlüssel speichern" is the only large button; everything
else waits folded under "Andere Wege" (`recovery.otherWays`). [Design, 2026-12-17] After "Drucken"
the link "Ich habe ihn gedruckt" appears next to the main button and leads to:

```text
| Kurz prüfen                                                  |
| Tippe die 5. Gruppe deines Schlüssels ab.                    |
|   Gruppe 5  [ ____ ]                                         |
|                                         [ Bestätigen ]       |
|                         Schlüssel noch mal ansehen (link)    |
```

- **Format.** [ADR 4] 128 random bits, Crockford base32 with checksum, the sister app's structure:
  32 characters in 8 groups of 4. On screen the groups are separated by spaces and the code is set
  in the monospace token, large (20 px), selectable. [Design]
- **Print** produces the recovery sheet, version 3 [ADR 4, threat model 2.3]: in the clear the
  server address, the code, the server ID, account ID, genesis anchor, the pin when there is one,
  the link `hangar-drive://recover#...`, the date, the device that created it, and four plain
  sentences (4.4, "The sheet, version 3"). [Design] The QR code on the sheet holds the link only,
  never the code, which is always typed. [ADR 4]
- **Save key** is the main button [Design, owner 2026-12-15] and writes a short text file with the
  same content. The save dialog proposes the Documents folder; choosing a place inside a synced
  folder is refused with a reason ("recovery.savedInSync"), because the code must not travel to the
  server next to the data it opens. [Design, same reasoning as the sister app's repository check]
- **Copy** puts the code on the clipboard and clears it after one minute, with that said in the
  feedback text. [Design, sister app pattern]
- **After saving, no typing and no second click.** [Design, owner 2026-12-15 and 2026-12-16] The
  file proves that the key is kept, so the app answers the group check by itself
  (`confirmRecoveryGroup` with the asked group) and goes on. Only when that call fails does the
  step stay, with the place of the file and "Weiter" to try the call again without saving twice. A
  refused place or a cancelled save dialog does not count as saved.
- **Copying alone does not count.** [Design, owner 2026-12-16] The clipboard is cleared after a
  minute, so a key that was only copied is lost. "Kopieren" stays for a password manager, but the
  only ways on are the saved file and the printed sheet.
- **Typing one group back** [ADR 4], when the key was printed: the group is chosen at random, never
  group 1 (people copy the first group from memory). Input ignores case and spaces, and maps `O` to
  `0`, `I` and `L` to `1` (Crockford). A wrong group says so without revealing the right one; after
  it, a link shows the code again. [Design]
- **The step holds the setup.** [Design, 2026-12-17] While the key is on screen, the setup holds
  itself (`onHold`, as in 4.3), so a link the OS hands over meanwhile does not replace a key that
  may already be saved. The hold ends with the step, whichever way it is left. Once the file is
  saved, "Zurück" is gone.
- **This step cannot be skipped.** [Design] The owner asked for "extremely simple", but a skipped
  key turns a lost laptop into lost data with no way back, which is the opposite of simple. The step
  costs one click and a place for the file and is the only place where the app asks for attention.
- **Code prefix.** [Design] Drive codes should start with a fixed letter (proposal: `D`, through
  the version byte), so the recovery screen can say "Das ist ein Schlüssel für ... Hier gehört
  der Schlüssel für Hangar Drive hin" when someone types a sister app code. [Backend]

#### Step 3: choose the folder

```text
+--------------------------------------------------------------+
| Schritt 3 von 3                                              |
| Wo sollen deine Dateien liegen?                              |
|                                                              |
|   [folder]  Hangar Drive                                     |
|             %USERPROFILE%\Hangar Drive          [ Ändern ]   |
|                                                              |
|   Alles, was du in diesen Ordner legst, ist auch auf deinen  |
|   anderen Geräten. Weitere Ordner kannst du später           |
|   hinzufügen.                                                |
|                                                              |
|                                    [ Fertig ]                |
+--------------------------------------------------------------+
```

- **Default.** [Design] `%USERPROFILE%\Hangar Drive`, like OneDrive. The full path is shown, so
  nobody wonders where the files went.
- **"Ändern"** opens the OS folder picker. Refused with a reason, live: a network drive
  [ADR 2], a drive root, a system folder (Windows, Program Files, the user profile itself), a
  folder inside or around another synced folder, the app's own data folder. [Design]
- **An existing, non-empty folder** is accepted; the line below changes to "Der Ordner enthält
  schon {count} Dateien, die hochgeladen werden." (`folder.setup.existing`, plural forms per
  section 13). Nothing is on the server yet, so nothing can clash. [Design] A non-empty folder
  for a folder that already has files on the server is a different case: section 6.5.
- **The proposed place cannot be read.** [Design, 2026-12-17] The step shows the error with
  "Erneut versuchen" and "Ändern" instead of loading forever.
- **Asked once more, natively (security review 2026-12-03).** A first folder that holds files
  when "Fertig" is pressed (the default place after "Dieses Gerät zurücksetzen", or a folder from
  the picker) is added only after the shell's native question, which names the number of files,
  the place and the server: title `merge.title` ("In diesem Ordner liegen schon {count}
  Dateien"), the path, `setup.folderAsk.body` ("Alles darin wird verschlüsselt auf {host}
  hochgeladen und ist dann auch auf deinen anderen Geräten."), buttons
  `setup.folderAsk.confirm` ("Hochladen") and "Abbrechen". "Abbrechen" changes nothing: no
  folder is added, the window stays in step 3, and "Fertig" or "Ändern" work as before. An
  empty folder asks nothing. (`finish_setup` in `src-tauri/src/commands.rs`, which now answers
  `confirmed` or `declined`.) The folder "Ändern" picks here is bound to the setup (`pickFolder`
  with `{ kind: "setup" }`): its token works only in `finishSetup`, never in `addFolder`, so the
  first folder never reaches the server past this question. Likewise a folder picked for an
  account folder only joins that folder, and `addFolder` takes only a folder picked as
  `{ kind: "new" }`.
- **"Fertig"** creates the folder, writes the root marker [ADR 5], shows a short done screen
  ("Alles bereit") with "Ordner öffnen" (primary) and the tray pin hint, then closes into the tray
  after the person clicks or after leaving the window. [Design]

#### 4.2.1 Where the account comes into being

Steps 1 and 2 must not leave a half account if the person closes the window in step 2. [Backend]
Proposal: the invite is checked in step 1 but redeemed only when the group in step 2 is
confirmed, together with the first device entry and the recovery device. Until then nothing
exists on the server, and closing the window means starting step 1 again with the same link.

**Step 3 after the account exists (fix 2026-12-03).** The confirmed group creates the account,
so the setup is not over with it: its last step, the first folder, is still open. The engine
keeps a note of that (`first_folder_pending` in its stored state, so it holds across a restart)
and the snapshot says `setup: "folder"` (`SetupState::Folder` in
`crates/hangar-drive-sync/src/api.rs`) until this device adds its first folder, whichever way
(`finishSetup`, "Hierher holen", a folder another program hands over). [Backend]
- The window stays in the setup for `"needed"` and `"folder"`; a window that opens with
  `"folder"` (reload, restart) shows step 3 at once, without "Zurück" and without opening
  another door for a link. The setup state alone keeps step 3 on screen, not a hold of the
  window: a first folder that comes another way while step 3 is open (handed over by another
  program, ADR 0004) ends the setup, and the window shows the main view instead of a step 3
  that would add a second folder. The window holds the setup only for "Alles bereit" after
  "Fertig". [Design]
- Before this fix the snapshot said `"done"` as soon as the account existed, the window left the
  setup right after step 2, and step 3 with its question about existing files was never shown;
  the mock set `"done"` only in `finishSetup`, so no test saw it.
- Only the new account's setup sets the note. Pairing (4.3) and the recovery (4.4) have their
  own folder steps and are `"done"` once they joined. A device of an earlier version with an
  account and no folder never wrote the note and stays `"done"`: it was set up under the old
  rule, and pulling it back into the setup after an update would be a surprise.
- The tray shows "Einrichtung noch nicht fertig" for `"folder"` as for `"needed"`.

### 4.3 Additional device: two steps

Chosen with "Ich nutze Hangar Drive schon auf einem anderen Gerät". There is no recovery code
step, because the account already has one. [Design]

The engine stores the joined account when the other device says yes, before the devices check
(N2) and the folders, and the snapshot then says `"done"`. The setup holds itself on screen from
the pairing request on (`onHold`), and lets go after a failed or cancelled pairing and after "Nein,
abbrechen" in the devices check; without that, the window would switch to the main window and
skip both steps. [Design, found 2026-11-27]

**Step 1: pair.**

```text
+--------------------------------------------------------------+
| Schritt 1 von 2                                              |
| Mit deinem anderen Gerät koppeln                             |
| Öffne Hangar Drive auf dem anderen Gerät und wähle dort      |
| Geräte > Gerät hinzufügen. Füge dann hier den Kopplungslink  |
| ein.                                                         |
|                                                              |
|  Kopplungslink  [ hangar-drive://pair#...      ] [Einfügen]  |
|                                                              |
|  [ Mit Kamera scannen ]  (only with a camera)                |
|  Kein Kopieren möglich? Code abtippen (link)                 |
|                                                              |
|  Name dieses Geräts  [ Arbeitslaptop                      ]  |
|  So erkennst du es später in der Geräteliste.                |
+--------------------------------------------------------------+
```

- **Name of this device.** [Design, security review N5] The same field as in 4.2, filled with the
  computer's name. It goes with the pairing (`startPairing(input, deviceName)`, trimmed), so the
  other device asks "„{device}“ möchte dazukommen." with the name the person chose. A blank name is
  refused at the field before anything is sent; the backend's own refusal is shown there too.
  A link the OS hands over skips this form and uses the computer's name.

- **Link or QR.** [ADR 4] The pairing offer (server address, optional pin, server ID, account ID,
  device ID, account log head, 128 bit secret, expiry) is one link, also shown as a QR code. On a
  desktop the realistic paths are copying it through anything the person already uses between
  their computers (a message to themselves, a password manager, a USB stick) or scanning with a
  webcam. [Design]
- **Typing path.** [ADR 4: "the person types the full-entropy code or compares safety numbers"]
  Two fields: the server address (as shown on the old device) and the pairing code (26
  characters, shown in groups). Without the log head from the offer, the new device cannot anchor
  the account log, so this path always requires the safety number comparison on both sides.
  [ADR 4] No short code: [ADR 4] forbids short codes until there is a PAKE.
- **Server question before sending (N2).** [Design, security review N2] A pasted, scanned or
  opened pairing link is first read offline (`inspectLink`). The window then shows "Mit diesem
  Server verbinden?" with the server's host in punycode and the account ID in groups of four,
  says where the other device shows both (`pair.check.body`; the offer screen of section 5 now
  names "Server {host}, Konto {account}"), and adds the calm pin notice when the offer pins the
  server. "Zurück" has the focus; "Verbinden" holds back clicks for 1 s like every confirm button
  of a comparison. Only "Verbinden" sends the link. The typed path needs no question: the person
  typed the server.
- **Waiting, link or QR.** [ADR 4, Design] The offer already carries the secret and the account
  log head, so the person only has to approve on the other device. The new device shows
  "Bestätige jetzt auf deinem anderen Gerät." (`pair.new.waitingLink`) and a collapsed
  "Zahlen anzeigen" (`pair.numbers.show`) with its safety number, for people who want to compare
  anyway.
- **Waiting, typed code.** [ADR 4] The new device shows "Bestätige jetzt auf deinem anderen
  Gerät. Dort steht dieselbe Zahlenreihe:" (`pair.new.waiting`) with its safety number open, because
  on this path the comparison is required (section 5).

**After joining: "Das sind deine Geräte?" (N2).** [Design, security review N2] Before any folder
is chosen, the new device lists the account's devices (`listDevices`), this one marked "Dieses
Gerät", with "Kennst du die Geräte nicht, brich ab: Dann wird es wieder getrennt, bevor Dateien
übertragen werden." "Ja, das sind meine" goes on to step 2; "Nein, abbrechen" disconnects this
device (`disconnectThisDevice`) and returns to step 1 with "Abgebrochen. Dieses Gerät ist wieder
getrennt, es wurden keine Dateien übertragen." A link that leads to a stranger's account shows
strangers here, before anything of this device reaches it. A list that cannot be read shows the
error with "Erneut versuchen". [Design, 2026-12-17]

**Step 2: choose folders.**

```text
| Schritt 2 von 2                                              |
| Welche Ordner sollen auf dieses Gerät?                       |
|   [x] Hangar Drive      12,4 GB   %USERPROFILE%\Hangar Drive  |
|   [x] Fotos             48,0 GB   %USERPROFILE%\Fotos         |
|   Auf diesem Computer sind 120 GB frei.                      |
|                                    [ Fertig ]                |
```

- All folders are checked by default, each with a proposed place in the user profile (same name)
  that "Ändern" in the row menu can change. [Design] Sizes are approximate (padded sizes from the
  server are close enough for a space check). [Backend]
- If the checked folders do not fit, the free space line turns into a warning and "Fertig" stays
  available: downloads simply stop when the disk is full (section 8.5). [Design]
- If a chosen place already holds files, "Fertig" first shows the merge question of section 6.5
  for that folder. [Design] A proposed place is always made as a new folder when "Fertig" is
  pressed, so it holds nothing to ask about (see "Proposed places are made new" in section 11).
- **No folders yet.** [Design, 2026-12-17] An account without folders says "In deinem Konto gibt es
  noch keine Ordner. Du kannst später welche hinzufügen." (`pair.folders.empty`) and "Fertig"
  finishes. A list that cannot be read shows the error with "Erneut versuchen".
- **Errors while waiting.** A failed "Abbrechen" during the wait for the other device shows its
  error in the waiting view. [Design, 2026-12-17]

### 4.4 Getting the files back with the key

Chosen with "Ich habe nur noch meinen Schlüssel". [ADR 4, threat model 2.3] The owner's
requirement (2026-12-15), verbatim: "es muss absolut einfach werden". The server address and the
key are enough; everything else the app does itself.

1. **Address and key**, one screen, "Dateien zurückholen": the fields "Adresse deines Servers" and
   "Schlüssel" (8 groups of 4, one field that accepts the whole key pasted, spaces and dashes
   ignored, with a readable preview), one sentence that the old devices are removed and the old key
   stops working, and one button, "Dateien zurückholen". [Design]
   - **The saved file fills both.** "Gespeicherte Datei öffnen", dropping the file anywhere in the
     window, or pasting its whole text into either field. Files of earlier versions work too
     (`src/domain/keyFile.ts`). The file is read in the window only, up to 64 KiB. [Design]
   - **The link goes first.** Only the sheet's link names the account and carries the pin of a
     server with a certificate of its own. When a valid `hangar-drive://recover#...` is there (file,
     paste, handed over by the OS, scanned), the window calls `recoverAccount(link, key, name)`, and
     the address shown is the link's. Once the person types another address, or without a link, it
     is `recoverWithKey(address, key, name)`. [Design, Backend]
   - **No question for the device name.** The computer's name is taken; the field appears only when
     the backend refuses that name. [Design]
   - **An older key** cannot tell whether the server is the right one (`verified: false`). Only then
     a short question follows: "Stimmt die Adresse?" with the host, "Ja, weiter" and "Zurück", which
     keeps the fields. [Design]
   - **New reasons.** `badAddress`, `serverTooOld` (the operator has to update the server) and
     `needsFile` (the key alone is not enough here, the saved file is needed). `wrongSheet` without
     a file or link has its own text, `error.recovery.wrongServer`: the key does not belong to this
     address; the address field is marked and gets the focus.
2. **The old devices go without a screen.** The window calls `finishRecoveryCleanup` with all of
   them at once; the native question names them and is the only question. This device joins, the old
   devices and the used recovery device are removed, in one step. [ADR 0001, amendment "the engine
   on the recovery in one piece"; ADR 4] Only after a "no", or when the call did not go through, the
   list "Alte Geräte entfernen" appears to choose from, with "Abbrechen" (back to the welcome
   screen) and "Dateien zurückholen".
3. **The new key**, the same screen as setup step 2: the used key stops working. [ADR 4]
4. **Choose folders**, as in 4.3 step 2.

The step line counts three steps: address and key with everything that may follow it, the new key,
the folders. [Design]

**The list of old devices in detail.** [ADR 0001, amendment "the engine on the recovery in one
piece", Design]
- **Devices without names.** Before this device joins, the recovery can read the account's log but
  not the sealed device names, so a device is listed as "Gerät, hinzugefügt am {date}" (the long
  date in the UI language; with the time as well when two were added on the same day). A blank name
  is never shown as an empty line. The native question that follows (follow-up check N-2) names
  the chosen devices the same way, with the date as `YYYY-MM-DD` in local time, because the backend
  has no locale date format (`recover.cleanup.device`, `src-tauri/src/confirm.rs`).
- **Everything checked at first.** Who recovers has usually lost the devices, and a device left in
  the account keeps reading it; a device that turns up while the person chooses starts checked as
  well. Keeping devices is one click per device; keeping all of them still renews the code, since
  the used code always stops working.
- **Nothing happens before "Dateien zurückholen" is confirmed natively.** The account does not exist
  on this device until then, and the snapshot says `setup: "needed"`, so the window stays in the
  setup and does not start it over. Once the step succeeds, the snapshot says `"done"`; the setup
  holds itself on screen (`onHold`, as the new account does for its "Fertig" screen) until the
  folders are chosen, so the new code is never skipped.
- **When the step does not go through** (`RecoveryCleanupError`):

  | Reason | Screen |
  | --- | --- |
  | `listChanged`: the account's devices changed in between; nothing was written | the list, never another automatic try, with "Die Geräte deines Kontos haben sich gerade geändert. Prüfe die Liste noch einmal." |
  | `unreachable` | the same screen with the choice kept and the server text; the button now says "Erneut versuchen" and runs the same step |
  | `used`, `unknown`, `insecure`: the code stopped working in between (another device removed its recovery device), it does not belong to the account, or the server is not the sheet's | "Die Wiederherstellung ist nicht abgeschlossen. Starte sie noch einmal." plus the reason from step 1, and "Abbrechen" / "Von vorn beginnen", which opens step 1 with the address (and the link, if there was one) kept and the key empty |
  | any other error | the general error text; the choice stays, and "Erneut versuchen" runs the same step again (before the append the engine kept the choice, after it the pending recovery is completed) |

  The reasons come from the engine's typed errors only (`RecoveryListChanged`, `RecoveryCodeUsed`,
  `RecoveryCodeUnknown`, and the network errors for `unreachable` and `insecure`), never from an
  error text (`RecoveryCleanupError::of` in `src-tauri/src/commands.rs`). [ADR 0001, amendment "a
  recovery survives every failure after its append"]

**A pending recovery.** [ADR 0001, amendment "a recovery survives every failure after its append",
Design] When the append went out but this device could not join yet (no connection, the app ended
in between), the snapshot still says `setup: "needed"` and carries the warning `recoveryPending`.
The engine tries again by itself about every minute; typing the code again finishes it as well.
- The welcome screen is replaced by a calm notice: "Wiederherstellung wird abgeschlossen …" and
  "Hangar Drive fügt dieses Gerät deinem Konto hinzu, sobald dein Server erreichbar ist. Das
  geschieht von selbst, du musst nichts tun." (`role="status"`, the syncing mark). Its one action
  is the quiet "Schlüssel erneut eingeben", which opens step 1 of the recovery; "Zurück" there comes
  back to the notice.
- The other doors (new account, pairing) are not offered while the recovery is pending, and a link
  the OS hands over opens only when it is a recovery sheet's link.
- **A way out, behind a warning.** [ADR 0001, amendment "follow-up review of the recovery after its
  append", LOW 7] Below "Schlüssel erneut eingeben" a second quiet link, "Wiederherstellung
  verwerfen …", opens an inline warning (`role="alert"`): "Die Wiederherstellung ist noch nicht
  abgeschlossen" and "Setzt du dieses Gerät jetzt zurück, geht die begonnene Wiederherstellung
  verloren. Hast du kein anderes Gerät mehr, kommst du dann vielleicht nie mehr an dein Konto." with
  "Abbrechen" (focused) and the danger button "Trotzdem zurücksetzen". That button calls
  `resetDeviceDiscardingRecovery`, which asks natively first ("Wiederherstellung verwerfen und
  zurücksetzen?", the same text, "no" as the default button); "no" keeps everything. Without this
  way out, a recovery whose server is gone for good would lock the device in this screen.
- **Where a reset can start.** Only "Dieses Gerät zurücksetzen" in the settings of the main window
  and the link above; the tray has no reset. The settings need an account, and the engine shows
  `recoveryPending` only without one, so there the case is a safeguard: `resetDevice` answers
  `ResetOutcome` (`confirmed`, `declined`, `recoveryPending`); with `recoveryPending` the shell
  asked nothing and the engine refused the plain reset (`SyncError::RecoveryPending`), and the
  settings show the same inline warning.
- Typing the key again lets the pending device join inside `recoverAccount` or `recoverWithKey`, so
  the account can come into being in step 1: the setup holds itself on screen from that call on (as
  it does at "Dateien zurückholen"), and the person goes on with the new key and the folders.
- When the engine finishes the join by itself, the window switches to the main window; if the app
  ended before the new code was added, the banner below takes over.
- Not a native notification and not "needs you" in the tray: nothing waits for the person.

**No valid recovery code.** [ADR 0001, same amendment, L1; Design] An account without a current
recovery device (the app ended between a recovery's join and its new code) shows the warning
`noRecoveryCode` in the main window: title "Kein gültiger Schlüssel", body "Erstelle
einen neuen. Ohne ihn kommst du nicht mehr an deine Dateien, wenn du alle Geräte verlierst.", one
button "Neuen Schlüssel erstellen". It opens the dialog of 10.3 (`renewRecoveryCode`,
then the group check with `confirmRecoveryGroup`) with the intro "Dein Konto hatte keinen gültigen
Schlüssel. Dieser hier gilt, sobald du ihn bestätigt hast." The banner cannot be hidden (the engine
answers `dismiss_warning` with `Invalid`); it goes once the new code is confirmed. Tone
"attention", so the tray shows "needs you"; no native notification, because nothing is urgent.
It ranks after the missing folder and before the storage banners.

**A new key needed.** [Design] The warning `renewKey` looks and works like `noRecoveryCode`, right
after it in rank, with the same button and dialog; the dialog keeps its default intro, since the new
key replaces another one. Its `reason` picks the text: `notSaved` (the newest key was never kept)
"Sichere deinen Schlüssel", `serverChanged` (the key belongs to the server as it was before) "Neuer
Schlüssel nötig" (13.9). It cannot be hidden and goes once a new key is confirmed.

**Folders not readable after the recovery.** [ADR 0001, amendment "follow-up review of the
recovery after its append", LOW 2; Design] After this device's own recovery, the key of some
folders may not open yet, and the folder list may have had to start empty. The warning
`foldersUnreadable` (`folders`: names, `folderList`: bool) is one calm banner (tone "info",
`role="status"`, the tray stays calm, no native notification), ranked after `recoveryPending` and
before the two-versions banner:
- With folders: title "Noch nicht erreichbar: {folders}" (the names as one list in the UI language,
  `Intl.ListFormat`, isolated like every name), body "Dieser Ordner ließ sich nach der
  Wiederherstellung noch nicht öffnen. Sobald dein Server oder ein anderes Gerät ihn liefert, ist er
  von selbst wieder da." or the plural sentence; no button, it goes when the keys open (the engine
  refuses to hide it).
- With the folder list: the sentence "Die Liste deiner Ordner ließ sich nach der Wiederherstellung
  nicht lesen und wurde leer neu begonnen. Ordner, die dir fehlen, kannst du neu hinzufügen." is
  added; alone it has the title "Ordnerliste neu begonnen" and the button "Ausblenden"
  (`dismissSuspect`), since waiting brings nothing back.
- A warning with neither is not shown.

**Unknown warnings.** The window decodes warnings and server notices of a kind it does not know
by leaving them out, so a newer engine never empties the window; a known kind with a wrong shape
still fails the snapshot (`knownArray` in `src/backend/tauri/decode.ts`).

**The sheet, version 3.** [ADR 4, Design] Print and "Schlüssel speichern" lay out the same document,
worded by the window in the UI language (`sheet.*`, `RecoverySheetDocument`): the server address and
the code at the top, the two things the recovery asks for, then the server ID, account ID, the
account's check value (genesis anchor), the server's check value (pin, only when there is one), the
link to paste, the date and the device that made it, then four plain sentences (what the code does,
that it is full access together with the server, that without it and without a device the data is
gone, and how a recovery goes). The printed sheet carries a QR code of the link, never of the code.
On screen, the code step keeps the code in front and folds the rest under "Andere Wege". Since version 3 the link also carries the code's anchor tag over account and genesis anchor
(ADR 0001, amendment "Recovery link bound to the code"); it is not printed as a field of its own,
because nobody types it: the person opens the file or pastes the link. A link that the code was not
made for (another sheet's link, or one somebody sent) is refused with `error.recovery.wrongSheet`
("Die Datei oder der Link passt nicht zu deinem Schlüssel. Nimm beides aus derselben Datei. Hat dir
jemand die Datei oder den Link geschickt, nutze sie nicht."), in all twelve languages.

## 5. Adding a device, seen from the existing device

Devices > "Gerät hinzufügen":

```text
+--------------------------------------------------------------+
| Neues Gerät hinzufügen                                       |
| 1. Installiere Hangar Drive auf dem neuen Gerät.             |
| 2. Wähle dort „Ich nutze Hangar Drive schon auf einem        |
|    anderen Gerät“.                                           |
| 3. Scanne diesen Code oder füge den Link dort ein.           |
|                                                              |
|      +-----------+                                           |
|      |  QR CODE  |     [ Link kopieren ]                     |
|      +-----------+     (an image of the backend's SVG)       |
|                                                              |
|   Gültig bis 14:42, nur für ein Gerät.                       |
|   Kein Kopieren möglich? Code zum Abtippen zeigen (link)     |
|                                              [ Abbrechen ]   |
+--------------------------------------------------------------+
```

- **Expiry** [ADR 4: single use, 10 minutes] is a fixed time, not a ticking countdown: a running
  timer creates pressure for no benefit. After expiry the QR is replaced by "Dieser Code ist
  abgelaufen" and "Neuen Code erzeugen". [Design]
- **Copying the link** clears the clipboard after one minute, as for the recovery code. [Design]
- **Confirmation** [ADR 4, threat model 2.2 step 2]: when the new device has answered, the dialog
  changes. Its shape depends on how the new device got the offer.

  **Link or QR (the usual path):** one question, two buttons. [Design]

```text
| „Arbeitslaptop“ möchte dazukommen.                           |
|                                                              |
|   > Zahlen vergleichen (collapsed)                           |
|                                                              |
|                       [ Ablehnen ]   [ Hinzufügen ]          |
```

  **Typed code:** the numbers are shown and cannot be collapsed. [ADR 4]

```text
| „Arbeitslaptop“ möchte dazukommen.                           |
| Danach fragt dein System noch einmal nach und zeigt diese    |
| Zahlenreihe. Sag nur Ja, wenn das neue Gerät dieselbe zeigt. |
|                                                              |
|      48213  90577  12846                                     |
|      66031  27419  85502                                     |
|                                                              |
|                       [ Ablehnen ]   [ Hinzufügen … ]        |
```

- **The question itself is native.** [security review L2, 2026-11-26] "Hinzufügen …" leads to
  the operating system's own dialog, which the shell shows with the device's name, the sentence
  `pair.confirm.body` and the safety number, and the buttons "Ja, gleiche Zahlen, hinzufügen" and
  "Nein, abbrechen". A page that was taken over cannot click it. The window does not ask the same
  question first: two identical questions in a row teach people to click through both. The
  window's step only shows who wants to join (`pair.request.body` on both paths) and offers
  "Ablehnen", which declines at once without the native dialog. "Nein" in the native dialog
  declines too and shows the mismatch text below; it is not an error.

- **Why the comparison is optional on the link path.** [ADR 4] The link or QR code carries the
  128 bit secret and the account log head, so only the device that received it can answer. The
  numbers add nothing a person must check there; asking for them anyway teaches people to tap
  "same" without looking, which is exactly the habit the typed path cannot afford. The collapsed
  "Zahlen vergleichen" (`pair.numbers.compare`) shows the same rows as the typed path, with the
  sentence `pair.confirm.body`.
- **The confirm button waits a moment on both paths.** [ADR 6, threat model R8] "Hinzufügen …"
  takes no click for 1 s after the dialog appears or changes
  (the sister app's arm delay for number checks), so a click meant for what was there before
  cannot add a device. The button looks disabled during that second and its accessible name stays
  the same. "Ablehnen" works at once.
- **Plain language for the safety number.** [Design] The word "Sicherheitsnummer" is the label;
  the sentence is about what to do: compare two rows of numbers. Six groups of five digits, the
  same layout on both screens, so the eye can compare group by group. The screen reader reads the
  groups one by one ("Gruppe 1: 4 8 2 1 3").
- **Declined or mismatch** ("Ablehnen", "Nein"): "Dann füge das Gerät nicht hinzu. Starte auf dem
  neuen Gerät noch mal von vorn. Passiert das wieder, sprich mit dem Betreiber deines Servers."
  No talk of attackers. [Design]
- **After confirming**, both devices show a short success line; the existing device returns to
  the device list, where the new device appears at the top. [Design]

## 6. Everyday

### 6.1 Tray state model

The tray shows one state for the whole app, the most urgent across all folders. [Design]

| Priority | State | Tray dot on the logo | Window mark shape (never color alone) | Tooltip (de) | Entered when | Left when |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | **Braucht dich** (problem) | red | cloud with exclamation mark, error color | Hangar Drive: Braucht deine Hilfe | a decision is pending (mass deletion), a folder is stopped for safety (missing folder, older state, suspected attack), this device was removed, the server refuses this device or needs an update, the disk or the server storage is full | the cause is gone or decided |
| 2 | **Angehalten** (paused) | gray | cloud with two bars | Hangar Drive: Angehalten bis {time} | the person paused | the pause ends or "Fortsetzen" |
| 3 | **Offline** | gray | cloud outline with a slash, muted | Hangar Drive: Offline. Änderungen werden später synchronisiert. | no network, or the server has not answered for 2 minutes | the server answers |
| 4 | **Synchronisiert** (syncing) | none | cloud with two arrows | Hangar Drive: {count} Dateien werden synchronisiert (`tray.state.syncing`, one and other form) | there is work for more than 2 s | no work for 3 s |
| 5 | **Aktuell** (up to date) | green | cloud with check mark | Hangar Drive: Alles aktuell, or "Alles andere ist aktuell" while files wait (below) | nothing else applies | |
| | **Einrichtung offen** | none | cloud outline | Hangar Drive: Einrichtung noch nicht fertig | setup not finished | setup done |

- **Waiting files are not work.** [Design] Files held back by a metered network or by the
  server's daily upload budget (8.4) do not count for state 4: the icon would otherwise show
  arrows for up to a day while nothing moves. The state follows the table without them, and the
  status shows one muted second line that says why they wait (`tray.metered`, `budget.line`;
  `tray.energySaver` when the energy saver holds the large files, by the snapshot's
  `waitingReason`).
  When nothing else is pending, the sentence is "Alles andere ist aktuell"
  (`tray.state.restUpToDate`), so the tray never claims "Alles aktuell" while files wait. The
  tooltip carries both lines.

- **Five, not four states.** [Design] The brief names four. Offline is split from "problem" on
  purpose: a laptop on a train is offline every day, and an icon that cries for help every day
  teaches people to ignore it. A server that stays unreachable for 24 hours is promoted to
  "Braucht dich" with its own text (section 8.3).
- **No animation.** [Design] The syncing icon is static. A spinning tray icon is seen all day and
  flickers in screenshots and screen recordings; the arrows say enough.
- **Hysteresis** (2 s in, 3 s out) keeps the icon from blinking when small files change. [Design]
- **Tray icon: the logo with a state dot.** [Design] The tray shows the app logo (the folded D of
  `src-tauri/app-icon.svg`) with a small filled dot in the bottom right corner, inside a ring of
  the logo tile `#141a24` that cuts it free from the D and from light and dark taskbars. Green
  `#3fb950` when up to date (deeper and more saturated than the logo's `#4fd1a5`, so the dot does
  not read as a piece of the D), red `--error` `#ff9491` when something needs the person, gray
  `--muted` `#8592a3` when paused or offline (nothing moves, nothing is wrong). Syncing has no
  dot: it passes between two other states, and a dot that came and went with every saved file
  would draw the eye all day. Setup has none either: it is also the icon at start, before
  anything is known. The tooltip names the state, so the dot's color is never the only signal.
  The window's status mark keeps the cloud shapes of the table (6.3).
- **Icon set:** one variant for every taskbar (the logo brings its own dark tile), rasterized by
  `src-tauri/build.rs` from `app-icon.svg` at 16, 20, 24 and 32 px, chosen by the display scale.
  Below 24 px the logo's two cream squares are left out, because they blur into a gray smudge at
  that size (judged by rendering every size on a light and a dark taskbar). macOS shows the icon
  in color, not as a template image, which would flatten logo and dot into one silhouette.
  High contrast has no variant of its own yet. [Design]

### 6.2 Tray menu

```text
  Alles aktuell                         (status line, not clickable)
  Zuletzt: Bericht.docx, vor 2 Min.     (muted, not clickable)
  ----------------------------------
  Ordner öffnen                         (default item, bold)
  Hangar Drive öffnen
  ----------------------------------
  Pausieren                         >   Für 1 Stunde
                                        Bis morgen
                                        Bis ich fortsetze
  ----------------------------------
  Beenden
```

- When there is a problem, a first item "Problem ansehen" appears above "Ordner öffnen" and
  becomes the default. [Design]
- When paused, "Pausieren" turns into "Fortsetzen". [Design]
- **"Ordner öffnen"** opens the default folder; with several folders it is a submenu with one
  entry per folder. [Design]
- **Pause durations** auto-resume, so nobody forgets a pause for a week. "Bis morgen" means 06:00
  local time. [Design]
- Nothing else: no settings, no devices, no restore in the tray. Those live in the window.

### 6.3 Main window

```text
+------------------------------------------------------------------+
| [≡] (logo) Hangar Drive                    (check) Alles aktuell |
+------------------------------------------------------------------+
|  (banner area, only when there is something to decide)           |
|                                                                  |
|  Ordner 12      [Ordner suchen] [list|grid] [+ Ordner hinzufügen] |
|  Alle  Arbeit  Familie  +                     (sticky head)      |
|  [] Hangar Drive  %USERPROFILE%\...  1.234 Dateien · 2,4 GB  ● Aktuell  … |
|  [] Fotos  D:\Fotos           18.406 Dateien · 86,3 GB  ↑ Lädt hoch · 120 … |
|                                                                  |
|  {used} von {quota} auf deinem Server belegt  (only above 80 %)  |
+------------------------------------------------------------------+
```

- **Header.** [Design, owner 2026-11-27, as in Hangar] Only three things: the main menu button
  ("≡", `main.menu`) before the logo (the folded D of `src-tauri/app-icon.svg`, in its own colors
  in both themes, spanning two lines), the app's name in bold with the version below it in small
  muted text, and on the right the compact status. The version comes from `getAbout` (with the
  build number, as in the settings) and carries the outlined `version.beta` badge in the accent
  color while the major version is 0, the same rule as Hangar (`versionParts`). Its line keeps its
  height before the answer arrives or if it never does, so the name never moves.
- **Traffic line.** [Design, owner 2026-11-28, after Hangar's system bar] Right of the status, at
  the header's right edge, always shown: two small tiles, "↑" upload and "↓" download, each with the
  sparkline of the last minute as its background and the current rate on top ("↑ 5,2 MB/s",
  decimal units through `Intl.NumberFormat` with `megabyte-per-second` and so on, cached per
  language and precision, `src/main/traffic.ts`). Upload is drawn in `--traffic-up` (the app's
  green), download in `--traffic-down` (the blue of Hangar's accent); the arrows tell them apart
  as well, so color is never alone. Both sparklines share one scale (at least 100 kB/s, so a
  trickle stays low), the newest reading at the right edge, sliding in over the second like in
  Hangar. The tooltip holds both rates and the totals since the start
  (`traffic.session`); screen readers get the group name `traffic.label` and the same three
  sentences, never a live region. A minute in which both directions stay below 1000 B/s
  (`QUIET_RATE`, the event stream's keep-alive and the feed poll stay below it) draws no line: an
  idle connection shows both tiles at the zero rate ("↑ 0 Byte/s") without a sparkline, so the
  header does not shift when traffic starts or stops (owner, 2026-11-28; before, the tiles hid
  while idle). The tiles have minimum widths for the same reason. Only the setting "Netzwerkanzeige
  in der Kopfzeile" (§11, `showTraffic`) hides them; hidden, they are not mounted, so the window
  does not listen to the readings either.
  Data path: `HttpServer` counts the payload bytes of every request body sent and every response
  body read, also the event stream's, on a shared `TrafficCounter` of two atomics
  (`crates/hangar-drive-sync/src/traffic.rs`, `engine::counted_server_factory`); headers are not
  counted, contents and paths never reach it. A sampler thread of the shell
  (`src-tauri/src/traffic.rs`) reads the counter once a second, without the engine thread, keeps
  the last 60 rates (`TrafficMeter`) and sends `{tick, up, down, sent, received}` on its own
  channel `hangar-drive://traffic` to the main window, only while the window is visible and not
  minimized and the last minute was not quiet. The window keeps the readings outside React state
  (`src/main/trafficStore.ts`, `useSyncExternalStore`), so only the line renders for them; a
  reading whose tick does not follow the last one (the window was hidden, or the shell stayed
  silent through a quiet minute) fetches the last minute with `get_traffic` instead of guessing
  the gap.
- **Main menu.** [Design, owner 2026-11-27] The same component and behaviour as Hangar's app
  menu (`src/ui/AppMenu.tsx`, keyboard logic in `src/ui/menuNav.ts`): a panel below the button
  with "Datei", "Ansicht" and "Hilfe" (`menu.file`, `menu.view`, `menu.help`), each opening a
  submenu to its right ("›"). Datei: "Ordner hinzufügen", "Geräte", "Einstellungen", a separator
  and "Hangar Drive beenden" (`menu.quit`, the tray's quit, no question). Ansicht: "Liste" and
  "Kacheln" as `menuitemradio` (the current one bold with a check mark, the same stored view as
  the switch above the folders), a separator and "Letzte Aktivitäten". Hilfe: "Hilfe". There is
  nothing to edit, so no "Bearbeiten", and no "Über Hangar Drive" while "About" is only a section
  of the settings. Keys follow the WAI-ARIA menu pattern: opening (click or Down arrow on the
  button) focuses "Datei" without opening a submenu; Up and Down move, Right, Enter or Space opens
  a submenu and focuses its first entry, Left or Escape closes it and returns to its entry, Home
  and End jump, a first letter jumps, Escape at the top or Tab closes everything and returns the
  focus to the button. With the mouse a submenu opens on click or once the pointer moves onto its
  entry. Choosing an entry closes the menu and puts the focus back on the button first, so a
  dialog opened from it returns there. Shortcuts are shown next to their entries
  (`aria-keyshortcuts` as well); F1, Ctrl+, and Ctrl+Shift+D still open help, settings and
  devices, and the menu has no shortcut of its own.
- **Status.** [Design] The state mark (the cloud shapes of 6.1, tinted green when up to
  date, red when something needs the person) and the state in words, the same as the tray tooltip;
  offline shows the one word `main.status.offline`. The sentence is the button's name, the muted
  line (time of the last sync, bytes left, why files wait) its tooltip and description. Clicking
  it opens a small panel with the sentence, the line and the state's action ("Fortsetzen",
  "Jetzt versuchen", "Jetzt synchronisieren"); Escape closes it. Long words end in an ellipsis,
  below 480 px only the mark stays; the words remain the name and tooltip. For screen readers the sentence is also the page's `h1`
  at the start of the content, and the live region announces state changes.
- **Narrow header.** [Design, 2026-12-02] The menu and the brand keep their width and the status
  words give way with an ellipsis, so they never run under the traffic tiles (seen between 481 and
  560 px). Below 480 px (a zoomed or docked window) the header keeps the menu, the logo, the status
  mark, the update hint's mark and both traffic tiles; the brand's name and version and the update
  hint's words leave (the window title names the app, Help its version, the hint keeps its name
  and tooltip), and the actions keep their own width, which before let the status mark slide under
  the traffic tile at 375 px. Below 360 px the traffic tiles narrow to what a rate needs. Measured
  in the mock (`mixedStates`, headless Edge) at 1000, 640, 560, 520, 481, 480, 375 and 320 px,
  light and dark: nothing overlaps and nothing leaves the window.
- **Banner area.** [Design] At most one banner at a time, the most urgent; further problems are
  counted on it ("Noch 2 weitere Hinweise"). A banner has a title, one sentence and one or two
  buttons. Banners are the only place where problems appear in the window, so the person never
  has to search. When the banner that had the keyboard focus goes (an answer, a decision in its
  dialog, a new recovery code, a call that ended it, stepping on with "Noch 2 weitere Hinweise"),
  the focus goes to the next banner, else to the line below that says how the answer went, else to
  the status `h1` (focusable with `tabindex="-1"`); an answer shown at once parks it on the heading
  and moves it to the line once the engine has answered (`src/main/BannerArea.tsx`
  `focusBannerArea`). Never under an open dialog and never when the person was elsewhere.
- **Many folders.** [Design, owner 2026-11-28: "absolut benutzerfreundlich, einfach und schön ...
  da es viele Ordner werden können"] The folder head (heading with a quiet count, `main.folders.count`,
  "40" or "2 von 40" while searching, a polite status; the search; the view switch; "Neue Gruppe"
  before the first group; the button "+ Ordner hinzufügen" with its words, only the plus below
  a list width of 420 px, where up to a list width of 700 px (2026-12-02, before: 480 px) the tools
  take a line of their own under the heading (see "Total size");
  the group tabs; the state filter and, in the list, the column heads) stays at the top while the list scrolls, and `scroll-padding-top`
  keeps a row reached by the arrow keys out from under it. There is no "Ordner hinzufügen" row or
  card at the end of the list any more: at the end of a long list it was hard to reach, and the
  button in the head is always in sight. An empty folder list keeps its own empty state with its
  button. "Neue Gruppe" has a tab bar with a plus as its icon, so it is not mistaken for adding a
  folder.
- **Folder rows.** [Design, owner 2026-11-28] One line of about 40 px per folder: a small folder
  icon, the name in bold, the path muted after it (cut in the middle with its own folder name
  whole, "E:\…\www.example.com"; only when not even the folder name fits does the path leave the
  line, never as a fragment; the parent folders count as nothing toward its smallest width, since
  otherwise a long path vanished although its folder name had room, seen in the installed app; the name ends in an ellipsis only when
  even it does not fit, and the row's tooltip names the name and the full path, which are also in
  its accessible name),
  the hints, the content ("1.234 Dateien · 2,4 GB") right aligned, then the status in a column of
  its own so the states of all rows line up, and the row menu. Fine dividers start at the name; the
  row under the mouse and the selected row are shaded instead, and the keyboard focus frames the
  whole row. Every state has its own mark next to its words, so color is never alone and the marks
  are drawn with outlines that survive Windows high contrast: a small green dot for "Aktuell" (a
  ring while offline, when nothing can be confirmed), the arrows "↑" and "↓" in the traffic colors
  of the header while uploading and downloading, two bars for paused, a red "!" in a circle for a
  stopped folder. "Aktuell" stays muted; only work and problems stand out. The "…" is faint until
  the mouse or the focus is on the row; a right click on the row opens the same menu, as in
  Explorer. Below a list width of 760 px the words of the hints are left out, so the list shows
  only their marks (two German hints left a name of a few letters in the installed app); below
  600 px the file count goes as well. The full text stays the tooltip, the accessible name and
  the row menu's entry. The name is shown without break opportunities in the list, since they let
  it wrap inside its title line and pushed the path out of sight (cards only, see below).
  The status is a short form ("Lädt hoch · 9.222", `folder.short.uploading` /
  `folder.short.downloading`). The short form names the work and the files left ("Lädt hoch ·
  9.222", `folder.short.uploading` / `folder.short.downloading`) or only a stopped folder's reason
  ("Ordner fehlt", `folder.short.stopped.*`; "Angehalten" in front would not fit a card in Russian
  or Greek; the red tone and the alert shape of the icon, a folder with "!" (`FolderAlertIcon`),
  say stopped, UX 12: never color alone); "Aktuell" and "Angehalten" stay as they are. The full
  sentence (`folder.status.*`) is the tooltip of the status and part of the row's accessible name.
  Both lines never wrap; an ellipsis is only a fallback, since a browser measurement at 640 to
  1400 px, list and grid, all twelve languages, showed every short form whole. Below the status:
  the content line ("1.234 Dateien · 2,4 GB", `folder.files` with the plural forms of each
  language and localized numbers, decimal units through `formatSize`, also at the end of the
  accessible name),
  and a row menu. Each part is left out while unknown (`fileCount` and `bytes` are null before the
  first scan, and an older shell sends no `fileCount`), so a new folder never reads "0 B"; with
  neither known the line is empty. The size is the sum of the file sizes in the engine's local
  tree, the one the scan already holds (`FolderSync::local_bytes`), so the disk is not walked
  again; it counts files only, not the folder's own marker. The file count was left out at first
  (two counts in one row during a sync), and added on the owner's request of 2026-11-28; it sits
  in the muted second line, apart from the status. The state is also a color, never alone: the folder icon and the status are green
  (`--ok`) when the folder is up to date and the server answers, red (`--error`) when it stopped
  (every reason of `folder.reason.*`), neutral while syncing, paused or offline. A segmented
  switch next to "Ordner" (`main.view`, "Liste" and "Kacheln", `aria-pressed`) shows the same rows
  as cards; the choice is kept in the shell's `settings.json` (`folderView`, `set_folder_view`).
- **Cards.** [Design, owner 2026-11-28: "absolut benutzerfreundlich, einfach und schön"] Small
  cards of equal height, as wide as the row allows from 12rem on
  (`repeat(auto-fill, minmax(min(100%, 12rem), 1fr))`), so many fit at once without looking
  cramped. A card holds the folder icon (the folder with "!" for a stopped folder), the name in at
  most two lines, and at its foot the status with its mark and the size alone; the file count is
  in the size's tooltip, the card's accessible name and the list, since the size must never be cut
  in a narrow card (seen in the installed app, 2026-11-28). The name breaks only at spaces and
  after `.`, `_` and `-` (`<wbr>` in the display only, `nameParts`), never inside a word, so
  "www.example.com" reads "www.example." and "com"; a single word that does not fit alone ends in an
  ellipsis. The path is the card's tooltip only. With a mouse the card's "…" appears on hover and
  while the card has the focus; touch and pen (`hover: none` or `pointer: coarse`) always see it,
  and the keyboard opens it with Shift+F10 on the card as in the list. The grid reflows down to one
  column at the minimum width.
- **Hints in the row.** [Design, owner 2026-11-28] A folder's two quiet notes no longer float as
  loose lines under the row, where they read as belonging to no folder. They sit in the row
  itself, after the path on the path line: a mark and a few words, "3 ausgelassen"
  (`names.notSynced.short`, entries that are never synced, 7.2) and "14 Tage ohne Neues"
  (`freeze.short`, 8.7, in the warning tone). The path gives up its parent folders first, so the
  row keeps its height with or without them. The whole sentences (`names.notSynced`,
  `freeze.line`) are their tooltips and part of the row's accessible name. A click opens what the
  hint is about: the list of entries, or the folder number with the whole no-news sentence above
  it. The row is one button, and a button cannot hold another, so the hint is a part of it that
  the row's click handler recognizes; the keyboard reaches the same list through the row menu
  ("3 Einträge werden nicht synchronisiert") and the folder number through "Ordnernummer
  anzeigen". On a card only the most important hint is a small round badge on the corner of the
  folder icon, without words (two badges covered the name); all hints stay in the card's accessible
  name and its menu. Each hint has its own mark, an "i" for the entries left out and a clock for no news, so
  the badges differ by shape and not by color alone (UX 12).
- **Search.** [Design, owner 2026-11-28] A field "Ordner suchen" left of the view switch, exactly
  as high (32 px), filters the folders of the shown tab by name and path, without case and
  accents ("muller" finds "Müller"). Its ✕ and Escape clear it. While a search runs, the count
  says how many folders match, and with no hit a short line says "Kein Ordner passt zu „…“."
  (`search.*`). The search is not kept: a new window starts with all folders.
- **State filter.** [Design, owner 2026-12-01: "eine Filterfunktion, was ist fertig und was wird
  gerade synchronisiert"] From four folders on, a line of quiet buttons below the tabs: "Alle",
  "Wird synchronisiert", "Fertig", "Braucht dich", "Wartet" (`filter.*`), each with a dot in the
  color of its icons and the number of folders it holds among those of the shown tab that match the
  search. The filter is the icon's tone (`folderLook`, `src/main/listRules.ts` `folderState`): green
  is done, blue is at work (also preparing), gray waits (paused, a metered network or energy saver,
  offline, files held back), yellow and red need the person; so the filter never disagrees with the
  row. Pressed buttons (`aria-pressed`) in a labelled group; a second press shows all again. A
  state without folders stays in its place, muted and inactive (`aria-disabled`), so the line never
  shifts under the pointer. The count next to the heading says "4 von 14" while a filter or a
  search narrows the list (its polite status reads it once). A filter that leaves nothing shows its
  own sentence ("Gerade wird kein Ordner synchronisiert.") and "Alle Ordner zeigen", which puts the
  focus on "Alle". Not kept: a new window shows every folder, so no folder is ever hidden by a
  choice made days ago. Below four folders the status column answers the question at a glance and
  there is no filter.
- **Total size.** [Design, owner 2026-12-02: "Füge eine Gesamtkapazitätsanzeige wieviel MB/GB/TB
  die Ordner gesamt sind"] After the count, "14 · 1,2 TB": the folders' sizes added up
  (`src/main/listRules.ts` `sumSizes`, `folderSizeText`) and formatted like the rows
  (`formatSize`). It sums the same folders as the count (the shown tab), so it always describes
  the list below it; while a search or a filter narrows the list it names the part in sight of the
  whole, "120 GB von 1,2 TB" (`main.size.of`), like "3 von 14", so a part is never read as the
  total. A folder not scanned yet (`bytes` null) is left out and the sum says "mindestens 360 GB"
  (`main.size.atLeast`); with no known size in sight there is no sum. The size is outside the
  count's live region, since it changes with every scanned file. Up to a window of about 780 px
  (the folder section's container at 700 px, the smallest window included) the tools take a line
  of their own below the heading, whether a filter is on or not, so neither the size, the count
  nor the search is cut and choosing a filter never moves the chips; measured in the mock
  (`mixedStates`, German, headless Edge) from 320 to 1040 px with and without the filter "Fertig".
  Should a longer language still not fit, the size is cut before the count (its tooltip keeps
  the whole).
- **Column heads and sort.** [Design, owner 2026-12-01] The list (not the cards) has quiet column
  heads in line with the rows: "Name" over the names, "Größe" right-aligned over the sizes,
  "Zustand" over the status column (`sort.*`). A click sorts by the column (names from A, the
  largest first, the folders that need the person first), the second turns it around, the third
  gives back the list's own order; the sorted head shows an arrow. Ties fall back to the name, then
  the path, then the list's own order, so rows with equal values never swap between snapshots; a
  row whose sorted value changes (its state, or its size during a scan) moves to its new place with
  the next snapshot, as the list is sorted live; a size not known yet is last either way; names compare as people read them (`Intl.Collator`, numeric, without case and
  accents). The list is no table, so `aria-sort` would not be exposed: the head's name says the
  order ("Name, sortiert von A bis Z") and a polite status reads the new order once. The choice is a
  convenience of this window, kept in its local storage (`hangar-drive.folderSort`) like the shown
  tab; a value it does not know is ignored. The heads are in reading order for Tab. Below a list
  width of 480 px the size leaves the rows (it stays in the row's name) and its head too, unless it
  sorts the list, so the order is never a secret; below 400 px the status column narrows to 8.5rem.
- **Folder groups as tabs.** [Design, owner 2026-11-28] The person may sort folders into own
  groups, shown as tabs above the list: "Alle" first, then the groups in the order they were made;
  a tab shows only its folders. Before the first group there is no tab bar, only a quiet button
  "Neue Gruppe" next to the search, so the window stays as calm as before for everyone who never
  groups. Afterwards "+" at the end of the tab bar makes another (up to 50). A small dialog asks
  for the name (at most 40 characters; an empty name or one another group has, compared without
  case and accents, is refused in words). The shown group has its own "…" after the tabs, also
  opened by a right click or Shift+F10 on its tab, with "Umbenennen" and "Gruppe löschen".
  Deleting asks nothing, since it removes only the group: its folders stay under "Alle", and a
  line says so with "Rückgängig" (`common.undo`), which brings the group back with its folders
  and shows it again. A folder's row menu gets "In Gruppe verschieben …" once a group exists; a small
  dialog lists "Keine Gruppe" and the groups, the current one checked, and one click moves the
  folder. A folder is in at most one group. An empty group says how to fill it. The tabs are an ARIA tablist (arrow keys, Home and End move and show a
  tab, one tab stop), the list below is its tab panel. More tabs than fit scroll sideways: a thin
  scrollbar, the mouse wheel turned sideways while there is room (at either end it scrolls the
  page), and the shown tab always brought into sight after a click, a key and a restart, instantly
  and never animated (`revealScroll`, `wheelScroll` in `src/main/FolderGroups.tsx`). Groups are per device, since the folders
  are this device's paths: they live in the shell's `settings.json` (`folderGroups`, written whole
  by `set_folder_groups`). The shell checks them on every load and save
  (`settings::sanitize_groups`): ids of letters, digits, `-` and `_`, unique; names trimmed,
  without control characters and without the characters that change how text looks unseen (the
  set of `handover::invisible`: bidi controls, zero width characters, line separators; the zero
  width joiner and the emoji variation selectors stay, a look-alike space becomes a plain one),
  not empty, cut at 40 characters; each folder in the first group
  that names it; at most 50 groups and 2000 grouped folders. A broken entry is dropped on its own
  and never costs the other settings. The window drops folders that no longer exist when it saves
  (the shell does not know the folders when it loads). The shown tab is a convenience of this
  window, kept in its local storage; a tab whose group is gone falls back to "Alle". The rules
  (which folders a tab shows, the search, names, moves) are one pure module,
  `src/main/groupRules.ts`, with its own tests.
- **Row menu.**
  - Im Explorer öffnen (also on double click and Enter)
  - In Gruppe verschieben … (once a group exists)
  - Frühere Versionen
  - Papierkorb
  - Pausieren / Fortsetzen (this folder only)
  - Ordnernummer anzeigen (for comparing with another device, 8.6 and 8.7)
  - "{count} Einträge werden nicht synchronisiert" (only with such entries; the hint's list)
  - "{count} ausgenommene Ordner" (only with exclusions; section "Generated directories")
  - Auf diesem Gerät nicht mehr synchronisieren
- **"Ordner hinzufügen"** offers the folder picker with the rules of setup step 3, or, if the
  account has folders that are not on this device, first a list of those ("Auf deinen anderen
  Geräten gibt es noch: Fotos"). [Design] A new folder that already holds files simply uploads
  them, as in setup step 3. Bringing an existing account folder to a place that already holds
  files asks first (6.5).
- **"Nicht mehr synchronisieren"** keeps the local files and everything on the server and says
  so in the confirmation. [Design]
- **Deleting a folder everywhere** [ADR 5: a retired folder can be brought back within the
  window] is the last row menu item, below a separator: "Auf allen Geräten löschen". The question
  is the operating system's own dialog, which the shell shows with the folder's name
  (`folder.delete.title`, "Überall löschen" or "Abbrechen"; security review L2); the window asks
  no question of its own before it, so the person answers once. "Abbrechen" there changes nothing
  and shows nothing. After a yes, a line below the folders says
  "„{folder}“ ist gelöscht." followed by `folder.delete.body` (the folder disappears from all
  devices and can be brought back for {days} days). Deleted folders appear in "Ordner hinzufügen"
  under "Gelöschte Ordner" with "Zurückholen" until the window has passed. [Design]
- **Activity list.** [Design] Since 2026-11-26 not in the window but its own view from the main
  menu ("Letzte Aktivitäten", a dialog like "Geräte" with "Schließen"). The last 50 events of this
  device, newest first: file name, folder,
  what happened (geändert, neu, gelöscht, umbenannt, von {device}, wiederhergestellt, zwei
  Fassungen), relative time. Many events of one run are grouped ("Fotos: 120 neue Dateien").
  Enter or double click shows the file in Explorer; the row menu has "Frühere Versionen".
- **Storage line** only above 80 % of the quota, because a number that is always there is noise.
  [Design, needs quota from the server: Backend] It ends in the link "Was belegt Platz?", which
  opens the storage overview (8.4.1).
- **Empty states.** [Design] No folder: "Noch kein Ordner. Füge einen hinzu, dann ist er auf allen
  deinen Geräten." with "Ordner hinzufügen". No activity yet: "Hier erscheint, was sich in deinen
  Ordnern ändert."

### 6.4 Notifications

OS notifications only for these, each at most once per cause: [Design]

| Cause | Why it may interrupt |
| --- | --- |
| Many deletions waiting for a decision | sync of deletions stops until answered |
| A folder stopped for safety (missing folder, older state) | the person may not notice for days otherwise |
| Suspected attack (anomaly pin) | [ADR 5] all devices are told |
| A device was added or removed | [ADR Consequences] removal notifications limit a lock out |
| Files with two versions | batched, at most one notification per 10 minutes |
| Storage full (server or disk) | changes stop going out |
| First close of the window | one time, explains that the app keeps running |

Never: "sync finished", "file uploaded", "back online". Clicking a notification opens the window
with the matching banner focused.

### 6.5 The chosen folder is not empty

- **Trigger.** [Design] A folder of the account comes to this device (4.3 step 2, 4.4 step 5, or
  "Ordner hinzufügen" with a folder from the other devices), and the place chosen for it already
  holds files. Entries the built-in ignore list skips [ADR 7] are not counted.
- **What happens.** [ADR 3 "Joining a non-empty local folder"] The local files are merged with
  the folder on the server, by the same rules as every other merge, with an empty base: a file
  with the same name and the same content is taken once, a file that exists only here is
  uploaded, and a file whose content differs keeps the server version under its name while the
  local one becomes a conflict copy (7.1). Nothing is deleted on either side.
- **The question**, once per folder, before anything is uploaded:

```text
| In diesem Ordner liegen schon 214 Dateien                    |
| Sie kommen zu „Fotos“ dazu. Ist eine Datei anders als auf    |
| deinen anderen Geräten, bleiben beide Fassungen erhalten.    |
|                                                              |
|   %USERPROFILE%\Fotos                                        |
|                                                              |
|         [ Anderen Ordner wählen ]   [ Zusammenführen ]       |
```

- **Default.** [Design] "Zusammenführen" is the primary button: it loses nothing, and a person
  who picked that place usually meant it. "Anderen Ordner wählen" opens the picker again with the
  same rules. Escape goes back to the screen before, nothing is uploaded.
- **Count first.** [Design] The number of local files is the one fact that tells a person whether
  they picked the right place ("214 Dateien" in an empty-looking `Fotos` is a sign of the wrong
  folder). Until the count is known the line says "Dateien werden gezählt …" and
  "Zusammenführen" waits.

## 7. Conflicts and names

### 7.1 Two versions of one file

- **Rule.** [ADR 3] Both versions are kept. The version that reached the server first keeps the
  name; the local version of the merging device becomes `<name> (conflict <device> <date>).<ext>`.
  A change beats a delete. The date in the name is only a label; the list names device and
  time for both versions, and only the one answer below goes by the time of the change.
- **No dialog, no decision required.** [Design] Both versions are there already, so the question
  below can wait. The person gets one batched notification and an activity entry:
  "Bericht.docx wurde auf zwei Geräten geändert. Beide Fassungen sind da."
- **One question for all of them.** [Owner, 2026-12-14] The quiet banner "2 Dateien gibt es in
  zwei Fassungen" asks "Was soll bleiben?" and has two answers, "Neueste behalten" and "Beide
  behalten", each for every conflict of every folder (`settleConflicts`, called again while some
  are left and it got on). "Newest" goes by the modification time, the original wins a tie. It
  decides only between versions the server holds exactly as they are on this disk, so what goes
  stays under "Frühere Versionen", and takes them away to the recycle bin; others wait and the
  banner stays with their number. A conflict link alone proves nothing, since any device can set
  it on any file (security review, 2026-12-14): only a file next to the original with the name
  of a conflict copy of it is decided by time, everything else (a forged link, an
  original renamed since, a name shortened to fit) stays as a file of its own. The
  banner counts copies, and the answer never removes more than it showed. The deletes count as
  decided, so the mass delete guard of this device does not ask again; other devices keep their
  guard. A stopped folder is neither counted nor touched: the server may no longer hold what
  this device remembers. There is no undo in the banner.
- **Equal copies are no question.** [Owner, 2026-12-14] When every version of a conflict has the same
  content, the copies go by themselves after a round in sync, under the same conditions. Nobody
  approved that, so the mass delete guard applies; more than 10 in a folder are asked about, a
  copy that is restored meanwhile loses its link and stays, and folders with a profile are left alone.
- **Looking at them one by one is optional.** [Design] Up to 10 conflicts (`CONFLICTS_TO_VIEW`) the
  banner also has "Ansehen"; beyond that a list would only be scrolled. The list shows per file both versions with device, time and
  size, and three actions: "Beide öffnen", "Diese behalten" (per version) and "Beide behalten"
  (default, closes the entry). The banner is informational: it does not raise the tray to
  "Braucht dich".
- **Grouping by the conflict link, never by the name.** [ADR 3 `conflict_of`] A list entry is one
  original plus every copy whose `conflict_of` names it. No `(Konflikt ...)` in a
  name makes a conflict (the name is only a second condition before a copy is deleted): a file the person happens to call that is a normal file, and a copy written by a
  device in another language is grouped just the same. A copy whose original is no longer in the
  folder (dangling link) is not listed; it is an ordinary file.
- **"Diese behalten"** [ADR 3] writes the chosen content into the original: it keeps the
  original's name and place, and the copy disappears. So the file is where the person and their
  programs expect it, whichever version they chose. The version not chosen stays restorable for
  {days} days through "Frühere Versionen" of the folder: as an earlier state of the original, or
  as the removed copy, which the trash (9.3) also lists like any file that is gone. The feedback
  line says so (`conflict.keptThis`) and offers "Rückgängig".
- **"Vergleichen"** [Design] Texts and images can be looked at before deciding, inside the same
  dialog: both versions side by side (one under the other below 700 px), each with name, device,
  time and size and its own "Diese behalten", which is the action above with its feedback and
  undo. Texts are compared line by line; a line that differs is tinted and carries a bar, so the
  difference never rests on color alone, a line only one side has faces a hatched gap, and one
  sentence counts the differing lines ("4 Zeilen unterscheiden sich."). Images stand at one
  scale: each takes its share of the wider one's width, never enlarged, the taller one fitting
  60 % of the window's height. A group with several copies picks the copy in "Vergleichen mit".
  The focus enters on the view's title; Escape and "Zurück zur Liste" return to the list with the
  focus on the same "Vergleichen". Other files keep the list as it was, without the button.
  Where the engine does not know the writing device, the line of a version names time and size
  only (`conflict.versionSize` with the time), in the list as in the comparison, instead of
  "Fassung von , …".
- **"Diese behalten" in the comparison keeps what was shown** [Backend] (security review of the
  comparison, N1). `compareConflict` sends the SHA-256 of each version's bytes as read
  (`stamps`); "Diese behalten" sends them back with the copy shown and the copies the window
  listed (`keepConflictVersion`'s `expected.compared` and `expected.copies`). The engine checks
  both versions on the disk before it writes, takes the stamp again of the very bytes it copies
  over the original, and writes the original only while it is the very file whose stamp was read:
  the write expects the size, time and file ID of the handle the stamp came from (review R2). A
  version that differs answers `changed`: nothing is written or deleted, the view compares again
  and says so ("Eine Fassung hat sich geändert, seit sie hier angezeigt wurde. …"). In the list as
  in the comparison, the chosen version must be the original or one of the group's own copies.
- **Only the copies the window showed are deleted** [Backend] (review H1). The list sends the copy
  IDs it shows (`expected.copies`, without stamps), the comparison the same with its stamps; a
  copy added to the group since (another round of edits) stays and is listed next time, and one
  not shown cannot be chosen. Once the original holds the kept content, a copy that cannot be
  deleted (open in another program) stays in the group, and the answer is still success with the
  undo token: failing then would hide a change already made and withhold its undo, while the
  copy simply shows up in the list again. Only when nothing changed at all is the error returned.
- **What can be compared** [Backend] is decided by the engine from each file's first bytes, never
  its extension (`crates/hangar-drive-sync/src/compare.rs`): text is valid UTF-8 without a NUL
  byte, up to 1 MiB and 10,000 lines per version; images are PNG, JPEG, GIF or WebP by their
  signature, up to 20 MiB and 50 million pixels as their header declares them (security review
  M1: a few KiB can declare a canvas the window would decode to gigabytes). The size is read the
  way a decoder reads it: PNG's `IHDR`, JPEG's first frame header after the markers before it
  and, on top, every frame header (SOF0 to SOF15 but DHT, JPG and DAC) anywhere in the file, so
  an MPF second picture or a gain map after the first end counts too (review R1), GIF's screen
  and every frame, WebP's `VP8 `, `VP8L` or `VP8X` chunk; a header without a readable size or
  with a side of 0 is not shown. The list carries the kind
  (`ConflictGroup.compare`) from the first 8 KiB of every version and the size it reads there;
  a JPEG frame header past them is decided when the version is read whole.
  `openConflict` ("Beide öffnen") reads no contents, only the original's place.
  `compareConflict` names a listed group and one of its copies, never a path, reads both through the folder's file system with the
  exclusion rule of "Diese behalten", and stops one byte past a limit. A version deleted or grown
  past its limit since the list says so instead ("Eine der beiden Fassungen gibt es nicht mehr.",
  "… zu groß …, Öffne beide …"). Images reach the window as data URLs (`img-src 'self' data:`
  in the CSP, unchanged); texts are text nodes only, never markup.
- **The comparison itself** [Design] runs in the window (`src/domain/lineDiff.ts`): a Myers
  diff on line numbers after the common start and end are taken off, bounded at 2,000 single
  line differences, past which the rest counts as changed as a whole. Two unrelated texts of
  10,000 lines thus cost at most 20,000 x 2,000 steps instead of the square of the lines. CRLF
  and LF count alike, and a leading byte order mark is set aside by the window; the engine sends
  the text exactly as on the disk. "Beide Fassungen haben denselben Text." stands only for the
  same bytes; texts whose lines are all the same say instead that they differ only in their line
  ends, in the mark at the start, or in both, always in one sentence (`conflict.compareLineEnds`,
  `conflict.compareBom`, `conflict.compareBomAndLineEnds`; `difference` in
  `src/domain/textCompare.ts`).
- **Invisible characters** [Design] (security review N2) never reach the page as themselves: C0
  controls but the tab, DEL and C1 controls, U+00AD, U+034F, U+061C, U+180E, U+200B to U+200F,
  U+2028 to U+202E, U+2060 to U+2069, U+FFF9 to U+FFFB, a byte order mark inside the text and the
  tag characters U+E0000 to U+E007F (one code point, two UTF-16 units) are shown as a framed code
  ("U+202E", `src/domain/invisible.ts`), and a sentence above the lines says so
  (`conflict.compareInvisible`). A right-to-left override can thus never make two different lines
  look the same.
- **"Beide behalten"** [ADR 3] ends the pairing for all devices: the copy stays as a normal file
  under its name and the entry leaves the list everywhere.
- **Renaming or moving the copy** [ADR 3] also ends the pairing. The person has decided what the
  file is, so the entry leaves the list without a question. Editing either file, or renaming or
  moving the original, keeps the entry.
- **Change beats delete.** [ADR 3] When a deleted file comes back because another device changed
  it, the activity says "Notizen.txt ist wieder da, weil es auf Laptop geändert wurde."
- **Case-only collisions** [ADR 7] are conflicts too and appear in the same list, with the
  sentence "Zwei Dateien unterscheiden sich nur in Groß- und Kleinschreibung. Windows kann sie
  nicht nebeneinander speichern."

- **Language of the copy's name.** The merging device writes the word in its UI language
  (`conflict.fileWord`), English as the fallback. Decided below ("Decisions on the open
  questions", item 1) and recorded in [[0001-foundation]] section 3.

### 7.2 Names that do not work on Windows

- **Rule.** [ADR 7] Such files are marked "kann auf diesem Gerät nicht synchronisiert werden" and
  never renamed silently.
- **Presentation.** [Design] A banner "1 Datei kann auf diesem Gerät nicht gespeichert werden"
  with "Ansehen". Per file: the name, the reason in words, and the device it came from.

| Reason | Text (de) |
| --- | --- |
| forbidden character | Der Name enthält „{char}“. Das erlaubt Windows nicht. |
| reserved name | „{name}“ ist unter Windows ein reservierter Name. |
| trailing dot or space | Der Name endet mit einem Punkt oder Leerzeichen. Das erlaubt Windows nicht. |
| control character | Der Name enthält ein unsichtbares Steuerzeichen. |

- **One click to fix.** [Design] "Umbenennen" opens a field prefilled with a suggestion (the
  character replaced by a space or removed, the reserved name with `_` appended) and validates
  while typing. The rename is a normal rename for all devices, done because the person asked,
  so it does not contradict "never silently". "Ignorieren" hides the entry on this device; the
  file stays everywhere else.
- **Tray state.** These entries do not raise "Braucht dich": nothing is lost, the file is safe on
  the server and on the other device. [Design]
- **Other entries this device cannot create** [ADR 7], for example an entry that exists locally
  as a symbolic link under the same name, appear in the same list with
  `names.cannotCreate` and only "Ignorieren".
- **What is never synced** [ADR 7: links, junctions, system files, the built-in ignore list] is
  not a problem and raises no banner. The folder's row shows a quiet hint after its path, "{count}
  ausgelassen" (the sentence "{count} Einträge werden nicht synchronisiert" is its tooltip), which
  opens the list with the reason per entry, so nobody wonders why a shortcut is missing on the
  other computer (6.3, "Hints in the row"). [Design]

## 8. Problems

Every problem below has: trigger, where it shows, the copy keys (section 13), the actions, and
which action is the default (focused, primary style).

### 8.1 Many deletions at once

- **Trigger.** [ADR 5] More than 100 local deletions in one run would be sent to the server
  (Nextcloud's default; OneDrive asks above 200, [[sync-prior-art-research]]).
- **Behavior.** [ADR 5, Design] Only the deletions wait; every other change keeps syncing. The
  tray goes to "Braucht dich", a notification appears, and the window shows a dialog (not only a
  banner, because a decision is required).

```text
+--------------------------------------------------------------+
| 342 Dateien gelöscht                                         |
| In „Fotos“ wurden 342 Dateien gelöscht. Sollen sie auch auf  |
| deinen anderen Geräten verschwinden?                         |
|                                                              |
|   Urlaub 001.jpg, Urlaub 002.jpg, Urlaub 003.jpg             |
|   und 339 weitere   Liste ansehen (link)                     |
|                                                              |
|   Im Papierkorb bleiben sie {days} Tage lang erhalten.       |
|                                                              |
|          [ Wiederherstellen ]   [ Ja, löschen ]              |
+--------------------------------------------------------------+
```

- **Default.** [Design] "Wiederherstellen" has the initial focus because it loses nothing; it
  brings the files back into the folder from the last synced state. "Ja, löschen" is the danger
  style. Escape closes the dialog without deciding; the banner stays.
- **No "do not ask again".** [Design] The threshold is the whole point of the guard.
- **Incoming deletions, few.** [Design] Deletions another device made below the threshold below
  do not ask. Files deleted locally because another device deleted them go to the Windows recycle
  bin, not into nothing. The activity shows "Fotos: 342 Dateien auf Laptop gelöscht" with
  "Wiederherstellen".
- **Incoming deletions, many.** [ADR 0001, amendment "incoming mass deletes"] Once the files
  another device deleted in a folder since the last decision, within a day, reach 1,000, or 100
  and a quarter of the folder (the fewest files it held that day), they stay here and the same
  dialog asks in its incoming variant. A folder of fewer than 100 files never asks; moves,
  directories and files that only arrived that day are not counted, so tidying up a few files a
  day or removing part of a new project stays quiet.
  Everything else of the folder keeps syncing, further deletions while the question is open wait
  too, and a file changed here meanwhile simply stays (and goes back to the other devices). The
  tray goes to "Braucht dich", a notification appears, the dialog opens once by itself and the
  banner stays until the person decides.

```text
+--------------------------------------------------------------+
| Laptop hat 342 Dateien in „Fotos“ gelöscht                   |
| Laptop ist seit 3. Okt. 2026 in deinem Konto.  (muted)       |
| Hier liegen sie noch. Sollen sie auch hier gelöscht werden?  |
|                                                              |
|   Urlaub 001.jpg, Urlaub 002.jpg, Urlaub 003.jpg             |
|   und 339 weitere   Liste ansehen (link)                     |
|                                                              |
|          [ Ja, hier löschen ]   [ Wiederherstellen ]         |
|                 Die Dateien kommen auf allen Geräten zurück. |
+--------------------------------------------------------------+
```

  - Without a device the verified history names alone: "Ein anderes Gerät hat 342 Dateien in
    „Fotos“ gelöscht", and no second line.
  - The quiet second line names since when the device is in the account, from the verified
    device log, the date the device list shows: a device can take another one's name, not this
    date (security review L5).
  - "Wiederherstellen" has the focus and is the safe default: the files come back on every
    device as a new version, from the copies still here. The hint below it says so and is its
    description for screen readers.
  - "Ja, hier löschen" is the danger style and asks once more natively ("342 Dateien in „Fotos“
    auch hier löschen?" / "Auf diesem Gerät kommen sie in den Papierkorb."). It deletes exactly
    what the question showed; deletions that arrived since ask again.
  - Escape closes without deciding; the banner stays.

- **Where they go.** [Backend, measured on Windows, [[recycle-bin-measurement]]] Windows:
  `IFileOperation` with `FOFX_RECYCLEONDELETE`, the plain path (the shell refuses `\\?\` paths).
  Where the shell would delete for good instead (a path beyond `MAX_PATH`, a `subst` drive, a
  drive without a recycle bin), the file goes to the folder's quarantine
  `.hangar-drive/trash/<item ID>/` for 30 days. macOS: the Finder trash
  (`trashItemAtURL`); Linux: the XDG trash; both untested so far.

### 8.2 Missing folder

- **Trigger.** [ADR 5] The root marker file is missing (folder deleted, renamed, moved, external
  drive unplugged).
- **Behavior.** The folder pauses; nothing is deleted anywhere. [ADR 5] When the marker shows up
  again (drive plugged back in), the folder resumes by itself and the banner disappears. [Design]
- **Banner.** "„Fotos“ ist nicht mehr da" / "Hangar Drive hat den Ordner angehalten. Auf dem
  Server und auf deinen anderen Geräten ist nichts gelöscht."
- **Actions.** "Ordner suchen" (default; picks the new place if it was moved or renamed and
  checks the marker), "Neu herunterladen" (to the old place), and in the row menu "Auf diesem
  Gerät nicht mehr synchronisieren".

### 8.3 Server not reachable

Three cases, three tones: [Design]

| Case | Detection | Tray | Text |
| --- | --- | --- | --- |
| no network | OS reports offline | Offline | "Offline. Deine Dateien sind hier, Änderungen gehen später raus." |
| server silent | no answer for 2 minutes | Offline | "Dein Server antwortet gerade nicht. Hangar Drive versucht es weiter." with "Jetzt versuchen" |
| server silent for 24 hours | as above | Braucht dich | "Dein Server antwortet seit gestern nicht. Sag dem Betreiber Bescheid." with "Fehlerbericht kopieren" |
| certificate does not match | TLS or pin failure | Braucht dich | "Dein Server weist sich anders aus als sonst. Zu deiner Sicherheit verbindet Hangar Drive nicht. Frag den Betreiber, ob er etwas geändert hat." with the two ways below |

- There is no button to accept an unknown certificate. [ADR 6]
- Local work continues in every case; the text says so, because that is the main worry. [Design]

#### The server identifies itself differently

[ADR 6 "Pin rotation"] The device never takes a new server identity from the server itself. The
banner (`server.identity`) offers exactly two ways back, as two buttons:

1. **"Code von einem anderen Gerät scannen"** (`server.fix.scan`), shown first when the account
   has another device. The dialog says: "Öffne {app} auf einem Gerät, das noch verbindet, und
   wähle dort Geräte und dann Gerät hinzufügen. Scanne den Code oder füge den Link hier ein."
   (`server.fix.scanBody`). It is the same field as in 4.3 (paste button, camera when present).
   An offer of this account only brings the new server identity along; this device does not pair
   again and keeps its name and folders. [ADR 6] Success: "Verbunden. Alles läuft wieder."
   (`server.fix.done`). An offer from another account: `error.server.otherAccount`. The other
   device's "Gerät hinzufügen" dialog simply expires; nothing joins.
2. **"Mit dem Betreiber vergleichen"** (`server.fix.compare`), the only way when no other device
   trusts the new identity, for example on the first device after the change. The dialog:

```text
| Servernummer vergleichen                                     |
| Bitte den Betreiber, auf dem Server diesen Befehl            |
| auszuführen: hangar-drive-server server-key-number           |
| Stimmen alle Zahlen mit diesen hier überein?                 |
|                                                              |
|      30417  88265  10394                                     |
|      57721  64008  29153                                     |
|                                                              |
|   [ Nein, nicht verbinden ]  [ Ja, gleiche Zahlen, verbinden ] |
```

- **Same shape as the safety number.** [ADR 6] Six groups of five digits, the layout people know
  from pairing, read group by group by the screen reader. The label is "Servernummer" /
  "server number" (`server.number.label`); it is always a row of numbers to compare, never a technical term.
- **The confirm button waits 1 s** after the dialog appears or the numbers change, as in
  section 5. [ADR 6]
- **Asked once more by the system.** [Security review L2] "Ja, gleiche Zahlen, verbinden" asks
  again in the operating system's dialog with the same numbers, as accepting a pairing does, so a
  click the person never made trusts no key. "Nein" there trusts nothing and shows the mismatch
  line below (`confirmServerNumber` answers `declined`).
- **Mismatch** ("Nein"): "Dann verbinde nicht. Sag dem Betreiber, dass die Zahlen nicht passen.
  Deine Dateien hier bleiben, wie sie sind." (`server.fix.mismatch`). The banner stays.
- **The command** in the text is a placeholder `{command}` filled by the app, so the CLI can be
  named once [Backend: the exact command of ADR 6].
- **Public certificates** (for example Let's Encrypt) need none of this: a renewal changes
  nothing the person sees. [ADR 6]

### 8.4 Server storage full

Four server limits, each with its own words, because each has a different remedy. The server
reports them through the feed `notice` kinds or as a refused upload or commit; the text is
always the app's own [ADR 5, ADR 3 change feed].

| Case | Trigger | Tray | Text and remedy |
| --- | --- | --- | --- |
| account quota | upload refused, live bytes at the quota [ADR 5] | Braucht dich | `quota.title`, `quota.body`: delete what you no longer need; earlier versions and the trash do not count; or ask the operator for more space |
| quota and headroom used up | even the small uploads a delete needs are refused [ADR 5 headroom] | Braucht dich | `quotaFull.title`, `quotaFull.body`: deleting does not work either now; only the operator can make room. Action "Fehlerbericht kopieren" |
| upload budget | this device or the account made its daily budget live [ADR 5] | no state of its own: the state follows 6.1 without the waiting files, with `budget.line` as the muted second line | nothing to do; the rest follows within a day |
| server disk reserve | the server refuses all uploads [ADR 5] | Braucht dich | `serverDisk.title`, `serverDisk.body`: only the operator can help |

- **Behavior.** Uploads stop, downloads continue, local files stay. Deletes still go through at a
  full quota, because the ADR gives them a small headroom, and the text says so: deleting is the
  way to free space. [ADR 5, Design] Restores that bring back bytes count against the quota and
  the budget (9.2).
- **Headroom used up.** [ADR 5] The headroom is small (default 1 % of the quota, at least
  64 MiB) and is only used up in rare cases, for example many deletes in many folders while the
  quota is full. Then the app stops offering deletion as the remedy and says plainly that only
  the operator can help. Local deletes stay pending, nothing is lost, and they go out by
  themselves once there is room. [Design]
- **Budget is calm.** [Design] Reaching the daily budget is normal after a large first upload. It
  is never "Braucht dich", never a notification and never "wird synchronisiert": the files wait
  and the muted line says until when, as for metered networks (6.1).
- **Action.** "Fehlerbericht kopieren" for the operator cases. No fake "empty trash" button
  (section 9.3). [ADR 5, Design]

#### Quiet notices from the server

[ADR 3 change feed `notice`, ADR 5] Besides the anomaly pin (9.4), the server sends notices that
need no decision from the person. Each one is a muted line under the storage line of the main
window (6.3) and in Settings, Konto, never a banner, a notification or a tray state, and it
disappears when the server stops sending it. [Design]

| Notice kind | Text (de) | Why it is quiet |
| --- | --- | --- |
| retained bytes above the quota | `notice.retained`: Frühere Versionen belegen auf deinem Server gerade viel Platz. Der Betreiber weiß Bescheid. Du musst nichts tun. | old versions do not count against the quota; only the operator's disk is affected |
| budget of another device | `notice.budgetDevice`: „{device}“ hat heute sehr viel hochgeladen. Warst du das nicht, schau unter Geräte nach. | usually a large first upload; the anomaly pin (9.4) covers the dangerous case |
| minimum count cap reached | `notice.minCount`: Dein Server hebt frühere Versionen jetzt nur noch {days} Tage auf, auch in Ordnern, die sich selten ändern. Der Betreiber weiß Bescheid. | versions within the window are not affected; only very old versions of rarely changed folders expire earlier than before |
| live bytes at 90 % of the quota | `notice.quota`: Dein Speicher auf dem Server ist fast voll. Lösch Dateien, die du nicht mehr brauchst, oder frag den Betreiber nach mehr Platz. The storage line (6.3) shows the numbers of the notice. | nothing stops yet; a full quota is the `quota` banner |
| account upload budget reached | `notice.budgetAccount`: Deine Geräte haben heute sehr viel hochgeladen. Weitere Änderungen gehen raus, sobald das Tageslimit deines Servers es zulässt. Warst du das nicht, schau unter Geräte nach. | changes wait and go out by themselves; the anomaly pin (9.4) covers the dangerous case |
| server below its disk reserve | `notice.serverDisk`: Auf deinem Server wird der Platz knapp. Neue Änderungen bleiben auf deinen Geräten, bis wieder Platz ist. Der Betreiber weiß Bescheid. | the device whose upload was refused shows the `serverDisk` banner; the others only need to know |

The budget of this device is not a notice line; it is `budget.line` (6.1).

#### 8.4.1 Storage overview

"Ansicht › Speicherplatz", the link of the storage line (6.3) and the button "Was belegt Platz?"
of the `quota` banner open one dialog that answers "what takes the most" and nothing else. It
only reads; it has no delete button. [ADR amendment 2026-12-03 "storage overview"]

1. **The account.** "{used} von {quota} belegt" with "{free} frei" beside it and a thin bar (a
   `meter` for screen readers, warning color from 90 %).
2. **Frühere Versionen und Papierkorb**, one figure, on a quiet panel: "Diese zählen nicht zu
   deinem Speicher. Dein Server hebt sie {days} Tage auf und gibt den Platz danach von selbst
   frei." Below it, only when they apply: what comes free in the next 7 days, the part without a
   fixed date (the newest states of each folder, states after suspicious changes), and the date
   by which everything else is free. The disclosure "Warum kann ich frühere Versionen
   nicht selbst löschen?" says that a device which could delete them could do so under malware
   too. One figure, because the server cannot tell an earlier version from a deleted file.
3. **Ordner**, the ten largest by what they take on the server, each with where it is (on this
   device, on the other devices, deleted with its days left), its earlier versions and a thin
   two-tone bar against the largest; "Und {count} weitere Ordner" for the rest.
4. **Größte Dateien**, the ten largest files of the folders on this device, with folder and
   directory, and the button "Versionen" (accessible name "Frühere Versionen von {name}"), which
   opens 9.1 at that file.

Without the server's numbers the dialog says why ("Dein Server ist gerade nicht erreichbar." or
"Dein Server zeigt noch nicht, was frühere Versionen belegen.") and that the sizes below come
from this device; a deleted folder is then not listed. A server that refused its first report
for now (`rate_limited`, for example when two devices open the overview at once) answered, so
the dialog says "Dein Server ist gerade ausgelastet." instead of calling it unreachable; opened
again after 15 seconds, it asks the server again. A report it gave earlier stays. Texts:
`storage.*` in `src/i18n.ts`.

### 8.5 Disk full on this computer

- **Banner.** "Auf diesem Computer ist der Speicher voll" / "Hangar Drive lädt weiter herunter,
  sobald wieder {size} frei sind." Uploads continue. [Design]
- **Action.** "Speicher anzeigen" opens the OS storage settings. [Design]

### 8.6 The server shows an older state

- **Trigger.** [ADR 4, threat model 3.4] The server's answer does not descend from the frontier
  this device has verified, or a fork is detected.
- **Behavior.** Only that folder stops; local files stay and can still be edited; they sync when
  the server is consistent again. Tray "Braucht dich". [ADR 4, Design]
- **Banner.** "„Fotos“ ist angehalten" / "Dein Server zeigt einen älteren Stand, als dieses Gerät
  schon kannte. Meist hat der Betreiber eine Sicherung zurückgespielt. Deine Dateien hier sind
  sicher." (`older.title`, `older.body`)
- **Actions.** "Fortsetzen …" (`older.resume`, default) opens the dialog below; "Jetzt noch mal
  prüfen" (`older.check`). The check also repeats by itself every 15 minutes; if the server
  shows the newer state again, the banner disappears and nothing else happens. [Design]
- **Never automatic.** [ADR 4 "Re-anchor"] The folder stays paused until the person confirms on
  this device. The same dialog serves the rare case in which the server lost the record of an
  old version after a long offline period [ADR 4 "Long offline"].

#### Continuing with the server's state (re-anchor)

The dialog has one decision per screen. [ADR 4 "Re-anchor" step 1, Design]

**Screen 1: compare.**

```text
| Erst mit einem anderen Gerät vergleichen                     |
| Öffne {app} auf einem anderen Gerät und wähle beim Ordner    |
| „Fotos“ Ordnernummer anzeigen. Stimmen die Zahlen mit        |
| diesen hier überein?                                         |
|                                                              |
|      71530  04482  93127                                     |
|      18865  50213  66790                                     |
|                                                              |
|   [ Nein, sie sind anders ]   [ Ja, gleiche Zahlen ]         |
|                                                              |
|   Kein anderes Gerät da? (link)                              |
```

- **What the numbers are.** [ADR 4] This device shows the folder number of the state the server
  now presents. The other device shows the number of what it knows: its own state if the folder
  runs there, or also the server's state if the folder is paused there too. In both cases equal
  numbers mean both devices see the same server. The row menu of every folder therefore has
  "Ordnernummer anzeigen" (`folder.menu.number`). [Design]
- **Always current.** [ADR 4 "Re-anchor" step 1] Before a running device shows its number, it
  checks with the server once, so a device that has not synced since the backup was restored
  does not show an outdated number and cause a false "anders". Without a connection it shows
  `folder.number.offline` instead of a number.
- **"Ja, gleiche Zahlen"** waits 1 s before it takes a click, as in section 5. [ADR 6, threat
  model R8]

**Screen 2: confirm.** After "Ja, gleiche Zahlen":

```text
| „Fotos“ fortsetzen?                                          |
| Deine Dateien auf diesem Gerät werden mit dem Stand auf dem  |
| Server zusammengeführt. Weicht eine Datei ab, bleiben beide  |
| Fassungen erhalten.                                          |
| Frühere Versionen aus der Zeit nach der Sicherung gehen      |
| dabei verloren. Was nur in solchen Zwischenständen war, ist  |
| danach nicht mehr da.                                        |
|                                                              |
|                       [ Abbrechen ]   [ Fortsetzen ]         |
```

- **Honest about the result.** [ADR 4 "Re-anchor" steps 3 and 4, "What the history loses"] The
  text promises neither "nothing is lost" nor "only newer files are uploaded". What happens: the
  local state is merged with the server's state by the normal rules, so differing files become
  two versions (7.1), and the versions between the restored backup and what this device knew are
  gone from "Frühere Versionen". A file that existed only in such a version (changed again later,
  or deleted later) cannot be brought back.
- **"Fortsetzen"** waits 1 s, then merges and syncs. Success line: "„Fotos“ läuft wieder."
  (`older.done`). If the account has other devices, a second line follows: "Ist der Ordner auf
  einem anderen Gerät auch angehalten, bestätige es dort genauso." (`older.donePerDevice`),
  because every device confirms for itself and none follows another. [ADR 4]

**No other device.** "Kein anderes Gerät da?" leads to a confirmation without comparing:

```text
| Ohne Vergleich fortsetzen?                                   |
| Ohne zweites Gerät kann {app} nicht prüfen, ob dein Server   |
| wirklich nur eine Sicherung zurückgespielt hat. Mach das nur,|
| wenn der Betreiber es dir bestätigt hat.                     |
| (then the two paragraphs of screen 2)                        |
|                                                              |
|               [ Abbrechen ]   [ Ohne Vergleich fortsetzen ]  |
```

- The button waits 1 s, like every confirmation in this flow. [ADR 4 "Residual risk"] The extra
  sentence is the whole cost of skipping the comparison, in words a person can act on: ask the
  operator first.

**Different numbers.** After "Nein, sie sind anders":

```text
| Dann setze nicht fort                                        |
| Deine Geräte sehen gerade nicht denselben Stand deines       |
| Servers. Sag dem Betreiber Bescheid und schick ihm den       |
| Fehlerbericht. Deine Dateien hier bleiben, wie sie sind.     |
|                                                              |
|                 [ Fehlerbericht kopieren ]   [ Schließen ]   |
```

- The folder stays paused and the banner stays. No talk of attackers; this is the fork case of
  [ADR 4 "Forks"], and the comparison just showed it. [Design]

### 8.7 No news from the other devices (freeze)

- **Trigger.** [ADR 4] This device has seen no new commit from any sibling device for 14 days
  while it was online, and the account has more than one device. [Design for the threshold]
- **Presentation.** Not a problem state, a quiet hint in the folder's row, after its path and in
  the warning tone: "14 Tage ohne Neues" (`freeze.short`), with the sentence "Seit 14 Tagen nichts
  Neues von deinen anderen Geräten. Wenn du dort etwas geändert hast, vergleiche die Ordnernummer."
  as its tooltip. A click opens the folder number with that sentence above it, in the same six
  groups of five as the pairing screen (6.3, "Hints in the row"). [Design]

### 8.9 Changes from a removed device

- **Trigger.** [ADR 4 "A resumable job", security review H1] A device's delta check finds saved
  states of a device that the account log has removed, without the barrier the removing device
  writes after a removal. The engine does not take them in; the folder stops
  (`StopReason::RemovedHeads`), the warning `removedHeads` appears and the event `removedHeads`
  asks the window to put the question in front. This is a strong sign of a malicious server or a
  leaked key, so the question comes as a dialog, opened once by itself like 8.1, and the tray goes
  to "Braucht dich".
- **Text.** One sentence, no technical terms: "In „Fotos“ sind Änderungen von „Alter Laptop“
  angekommen, obwohl das Gerät nicht mehr zu deinem Konto gehört." When the name is unknown or
  several devices are involved: "... von {count} Geräten ..., die nicht mehr zu deinem Konto
  gehören." Below, muted: "Am sichersten machst du sie rückgängig. Bis du dich entscheidest,
  wartet der Ordner." (`heads.*`)
- **Two ways, one default.** "Ansehen und rückgängig machen" (primary, focused) takes the changes
  in (`acceptRemovedHeads`) and opens the earlier versions at the last state before the first of
  them, labelled "Vor den Änderungen von „Alter Laptop“": this is "Undo a device" of 9.4, and the
  reset works as there. "Übernehmen" takes them in and says "Übernommen. „Fotos“ wird wieder
  synchronisiert." with "Doch rückgängig machen" as the way back. Both take the changes in, so
  both hold back clicks for 1 s after the dialog appears. [Design]
- **Deciding later.** Escape closes the dialog without deciding: the folder stays stopped
  ("Angehalten: Änderungen eines entfernten Geräts"), the banner stays with "Entscheiden", and the
  focus goes to the banner. A new `removedHeads` event brings the question back. [Design]

### 8.8 This device was removed, or the app is too old

| Case | Text | Actions |
| --- | --- | --- |
| removed by another device | "Dieses Gerät wurde von „{device}“ entfernt. Deine Dateien bleiben hier, werden aber nicht mehr synchronisiert." | "Wieder koppeln" (opens 4.3), "Das war ich nicht" (explains setting up again with the key) |
| removed, the remover unknown (the server answers `deviceRemoved` at sign-in) | "Dieses Gerät wurde aus deinem Konto entfernt. Deine Dateien bleiben hier, werden aber nicht mehr synchronisiert." | as above |
| the server needs a newer app | "Hangar Drive braucht ein Update, um weiter zu synchronisieren." | "Jetzt aktualisieren"; the result shows as a line ("Version {version} ist installiert. …" or "Es gibt noch keine neuere Version. …") |
| the same, in a build that cannot update itself (no updater key, `About.updates` false or `installUpdate` refused with "updates are off") | "Hangar Drive braucht ein Update, um weiter zu synchronisieren. Installiere die neue Version, dann geht es von selbst weiter." | none: the button is hidden, no error is shown |
| the server refuses this device | "Dein Server lässt dieses Gerät nicht mehr herein." | "Wieder koppeln", "Fehlerbericht kopieren" |

[ADR 6 for revocation, Design for the texts]

## 9. Restore

All restore views open from a folder row ("Letzte Änderungen", "Frühere Versionen",
"Papierkorb") or from an activity entry. They are one view with three tabs ("Änderungen",
"Versionen", "Papierkorb", 9.5, 9.1 and 9.3), so there is one place to learn. [Design] Left and
Right move between the tabs and wrap around, Home and End jump to the first and the last.

### 9.1 Earlier versions of a folder (timeline)

```text
+------------------------------------------------------------------+
| Frühere Versionen von „Hangar Drive“           [Versionen|Papierkorb] |
+-------------------------+----------------------------------------+
| Heute                   | Stand von heute, 11:20                 |
|  > 14:31 Arbeitslaptop  |  Gegenüber jetzt: 3 Dateien anders,    |
|    3 Dateien geändert   |  1 Datei fehlt                         |
|    11:20 Laptop         |                                        |
|    12 Dateien neu       |  [folder] Projekte                     |
| Gestern                 |     Bericht.docx      anders  [Wiederh.] |
|    18:02 Laptop         |     Plan.xlsx                          |
|    1 Datei gelöscht     |  Notizen.txt          fehlt   [Wiederh.] |
| 23. November            |                                        |
|    ...                  |  [ Ganzen Ordner auf diesen Stand      |
|                         |    zurücksetzen ]                      |
| Versionen bleiben       |                                        |
| {days} Tage erhalten.   |                                        |
+-------------------------+----------------------------------------+
```

- **A list, not a slider.** [Design] The timeline is a vertical list grouped by day: a slider
  cannot be read by a screen reader in any useful way, is fiddly at 640 px, and hides the "who and
  what" that people need to recognize a moment. The list is a listbox: arrow keys move, the right
  side updates at once.
- **Sessions, not commits.** [Design] Commits of one device less than 10 minutes apart form one
  entry ("14:31 Arbeitslaptop, 3 Dateien geändert"). The entry shows the time of its last commit.
- **Right side.** [Design] The folder as it was at that moment, as a tree, with each file's
  difference to now (anders, fehlt jetzt, neu seitdem). A filter "Nur Unterschiede" is on by
  default.
- **Reset the whole folder.** [Design] "Ganzen Ordner auf diesen Stand zurücksetzen"
  asks once: "„Hangar Drive“ wird auf den Stand von heute, 11:20 zurückgesetzt. Der jetzige Stand
  bleibt als Version erhalten, du kannst also auch das rückgängig machen." [ADR 5: a restore is a
  new commit on the current head; nothing in the history is removed]
- **Expired versions.** [ADR 5] Versions whose tree the server no longer holds cannot be
  restored, and the server no longer keeps their time, so they cannot be placed under a day. The
  list ends with one muted line for all of them, "{count} ältere Versionen sind nicht mehr
  verfügbar" (`restore.expiredOlder`, one and other form), followed by the retention line.
  [Design]
- **After a re-anchor** (8.6). [ADR 4 "What the history loses"] The version a device wrote when
  it continued with the server's state carries a muted marker line below its entry: "Hier hat
  dein Server einen älteren Stand zurückgespielt. Zwischenstände von davor fehlen."
  (`restore.reanchored`). It appears on every device, so nobody searches for a version that no
  longer exists. The marker comes from bit 0 of the signed commit `flags` [ADR 4 "Re-anchor
  mark"].
- **Retention line.** "Versionen bleiben {days} Tage erhalten. Das legt dein Server fest." The
  value comes from the server. [ADR 5, Backend]
- **When a restore must wait or is refused.** [ADR 5 "Only while retained", "Quota and retained
  storage"] Bringing back an old version makes its bytes count again, so the server can hold it
  back. The app never shows a technical refusal; the line appears next to the button that started
  the restore:

| Situation | What the app does | Text (key) |
| --- | --- | --- |
| the daily upload budget is used up | keeps the restore as a pending job and runs it by itself once the budget allows, at the latest within a day; the line has "Abbrechen" | `restore.waitBudget`: Wartet: Heute wurde schon sehr viel hochgeladen. Das Wiederherstellen läuft von selbst, spätestens morgen. |
| the quota would be exceeded | does nothing, because waiting for space can last for ever | `restore.noSpace`: Dafür ist auf deinem Server kein Platz. Lösch Dateien, die du nicht mehr brauchst, oder frag den Betreiber nach mehr Platz. Es wurde nichts verändert. |
| the version expired meanwhile | does nothing; the entry turns into the expired line | `restore.expired`: Diese Version ist nicht mehr verfügbar. Es wurde nichts verändert. |
| network or server error | does nothing | `error.restore.failed` |

  A pending whole-folder reset is computed again when it runs, on the then current state, so
  whatever changed in the meantime stays as a version too. [ADR 5, Design]

### 9.2 One file from an earlier version

- From the tree on the right, from an activity entry, or from the trash. [Design]
- **"Wiederherstellen"** puts that version back under its name. No confirmation: the current
  version becomes a version itself, and a feedback line near the button says "Wiederhergestellt.
  Die vorherige Fassung ist unter Frühere Versionen." with "Rückgängig". [Design]
- **Name taken.** [ADR 5] If a different file now holds the name, the restored one becomes
  `<name> (restored <date>).<ext>`, with the word in the device's UI language
  (`restore.fileWord`), and the feedback line says so.
- **"Als Kopie speichern"** in the row menu writes the old version under that same
  `(restored <date>)` pattern next to the current file, so there is one pattern to learn.
  [Design]
- **Versions of one file**: the row menu "Alle Versionen dieser Datei" filters the timeline to
  the entries that hold a new state of that file, by its path: not those that changed only other
  files, and not the one that deleted it. After a rename the list starts at the new name; the
  versions under the old name are in the full list ("Alle Versionen zeigen"). [Design, ADR 0001
  amendment "recent changes per folder"]
- **Waiting or refused.** The same cases and texts as in 9.1 apply, shown in the feedback line of
  the row. While a restore waits, the row shows "Wartet" (`restore.file.waiting`) and the file
  keeps its current content. The trash (9.3) uses the same line. [ADR 5, Design]

> [!question] Unverified
> An Explorer context menu entry "Frühere Versionen in Hangar Drive" would be the most natural
> entry point. On Windows 11 the modern context menu needs `IExplorerCommand` and package identity
> (a sparse package). Not in version 1 until checked.

### 9.3 Trash

```text
| Papierkorb von „Hangar Drive“      [ Suchen ...          ]    |
|  Notizen.txt     Projekte\       gelöscht gestern, Laptop  [Wiederherstellen] |
|  Alt.pdf         (Ordner)\       gelöscht 20. Nov.         [Wiederherstellen] |
|  Gelöschte Dateien bleiben {days} Tage, dann entfernt dein    |
|  Server sie. Endgültig löschen kann nur der Betreiber.        |
```

- **Content.** [ADR 5, threat model 4.1] Every file that exists in a retained version but not in
  the current state, with its last path, deletion time and device. Multiple selection with Shift
  and Ctrl; "Wiederherstellen" restores to the old path (and recreates missing parent folders).
- **No "empty trash" button.** [Design] The ADR makes "empty trash" only a request the server
  ignores until the window has passed. A button that seems to delete but does not is dishonest
  and, for private files, harmful. The trash says plainly who can delete for good. [ADR 5]
- **Search** filters by name as one types. [Design]

### 9.4 Suspected ransomware

- **Trigger.** [ADR 5] The server's anomaly pinning fires: a burst of replaced or dropped objects,
  attributed to the device that signed those commits. It pins the last commit before the burst
  for up to 90 days and tells all devices. A pin can lapse earlier when the account's pin cap is
  full (ADR 5 "Pin cap, a lasting invariant"); the version then stays for the normal retention
  window, which the banner states as the guaranteed minimum.
- **Presentation** on every device: notification, tray "Braucht dich", and a red banner (the only
  red one):

```text
| Auf „Arbeitslaptop“ wurden sehr viele Dateien verändert       |
| Das kann ein Schadprogramm sein. Der Stand davor ist gesichert |
| und bleibt mindestens {days} Tage erhalten.                   |
|                 [ Was jetzt? ]   [ Das war ich ]              |
```

- **"Was jetzt?"** opens a guided dialog with three numbered steps, because order matters:
  1. "Trenne „Arbeitslaptop“ vom Netz oder entferne ihn hier." with "Gerät entfernen" (section
     10.2). Restoring first would be undone by the infected device. [Design]
  2. "Prüfe das Gerät mit deinem Virenschutz." (text only)
  3. "Hol den Stand von davor zurück." with "Stand vor den Änderungen ansehen", which opens the
     timeline (9.1) preselected on **the last version before the first commit of that device in
     the burst** [ADR 5 "Undo a device", threat model 4.2], labelled "Vor den Änderungen von
     „Arbeitslaptop“". Reset works as in 9.1, except that it normally does not wait for the daily
     budget, because the pinned version is exempt from it within the pin restore allowance [ADR 5
     "Upload budgets"].
- **"Das war ich"** (for example after re-saving a photo library) hides the banner on this device
  only. [ADR 5 "No shared dismissal"] Every other device keeps its banner until the person chooses
  "Das war ich" there too; otherwise a hijacked device could silence the one warning about itself
  everywhere. The feedback line says so: "Ausgeblendet auf diesem Gerät. Auf deinen anderen
  Geräten siehst du den Hinweis noch." (`suspect.meDone`). The pin stays on the server until its
  90 days end, it lapses under the pin cap, or the operator lifts it. `{days}` in the banner is the
  retention window the server reports, the minimum it guarantees.
- **Which device.** [Design, security review MEDIUM 1] The pin notice names only the folder, the
  pinned commit and the pin's end. The device is the writer of the first commit after the pinned
  one in this device's own verified history, so the server cannot blame a device of its choice.
  A device that does not sync the folder (or has not pulled the burst yet) cannot tell: the
  banner and the notification then name the folder (`suspect.titleFolder`, "In „{folder}“ wurden
  sehr viele Dateien verändert"), step 1 reads `suspect.step1Unknown` with "Geräte ansehen"
  (`suspect.devices`, opens the device list), and step 3 reads `suspect.step3Elsewhere` ("Hol
  den Stand von davor auf einem Gerät zurück, auf dem „{folder}“ synchronisiert wird.") without
  the timeline button, because the timeline needs the folder on this device.
- **Lapsed pin.** [ADR 5 "Pin cap, a lasting invariant"] When the pin cap lets a pin go, the
  server sends the pin notice again with its end set to now. The banner keeps its body and adds
  `suspect.lapsed`: "Die längere Aufbewahrung ist vorzeitig zu Ende, weil auf deinem Server der
  Platz dafür voll ist. Hol den Stand bald zurück, wenn du ihn brauchst." A pin is kept on the
  device (also across restarts) until its end plus the retention window has passed or until
  "Das war ich"; the feed tells each pin only once.
- **Manual path** without a server alert [ADR 5 "Undo a device"]: the timeline has an action
  "Stand vor Änderungen von ..." with two fields, the device and "ab" (a date, default the oldest
  retained version). It selects the last version before the first one after that date that
  contains a change by that device, and shows the same advice to remove the device first.
  [Design for the two fields]

### 9.5 Recent changes of a folder

```text
| Letzte Änderungen in „Hangar Drive“   [Änderungen|Versionen|Papierkorb] |
|  Bericht.docx      Projekte\                          [Frühere Fassung]  |
|                    geändert · heute, 11:20 · Arbeitslaptop               |
|  Notizen.txt       gelöscht · gestern, 18:02 · Laptop [Wiederherstellen] |
|  Plan 2.xlsx       Projekte\                                             |
|                    umbenannt, vorher „Plan.xlsx“ · gestern, 18:02 · Laptop |
|  [ Ältere Änderungen laden ]                    12 Änderungen angezeigt  |
|  Versionen bleiben {days} Tage erhalten. Das legt dein Server fest.     |
```

- **Why.** [Design, board card "Kürzlich gelöscht und letzte Änderungen"] The timeline (9.1)
  says "3 Dateien geändert" but not which ones, and its tree compares with now. The activity list
  of the main window knows only this device's running session. The person asks "what happened
  here, and who did it": this tab answers it file by file. [ADR 0001, amendment "recent changes
  per folder"]
- **Content.** One row per file that was added ("neu"), changed ("geändert"), deleted
  ("gelöscht"), renamed ("umbenannt, vorher „{name}“") or moved ("verschoben, vorher in {dir}",
  "verschoben, vorher ganz oben" from the top level; moved and renamed at once keeps the old
  name, "verschoben und umbenannt, vorher „{name}“ in {dir}" or "... ganz oben"), and per
  directory renamed or moved; newest
  first, with the time in the timeline's words ("heute, 11:20") and the device's name from the
  verified device list ("unbekanntes Gerät" for one no longer in the account). The folder path
  sits below the name, as in the trash. [ADR 0001, Design]
- **One click back.** A deleted file that is still gone has "Wiederherstellen": the trash's
  restore, at the old place, with the trash's feedback line and "Rückgängig" (9.3). A file that
  is back already says "wieder da" and has no button. A changed file has "Frühere Fassung",
  which opens the "Versionen" tab on the version before that change; there "Wiederherstellen"
  works as in 9.2. Nothing in this tab replaces a file by itself. [ADR 5, Design]
- **Long histories.** The list loads 100 rows at a time; "Ältere Änderungen laden" adds the
  next ones below and keeps the focus on the button; the line beside it ("12 Änderungen
  angezeigt", `changes.shown`, a polite live region) tells screen readers that rows came.
  Versions the server no longer holds end the list with `restore.expiredOlder`, followed by the
  retention line. [Design, ADR 0001 amendment "recent changes per folder"]
- **Keyboard.** The rows are a plain list; Tab reaches each button, whose name carries the
  file's name ("„Notizen.txt“ wiederherstellen", "Frühere Fassung von „Bericht.docx“"). [Design]

### 9.6 Files on this device that suddenly look encrypted

```text
| In „Hangar Drive“ wirken 214 Dateien plötzlich verschlüsselt              |
| Hangar Drive hat sie zurückgehalten, keine davon wurde hochgeladen. Auf   |
| dem Server und deinen anderen Geräten sind sie noch wie vorher. Das kann  |
| ein Schadprogramm sein.                                                   |
|            [ Stand vom Server zurückholen ]   [ Was jetzt? ]              |
```

- **Trigger.** [ADR 0001, amendment "suspicious local changes"] The engine itself, before any
  upload: a file of one folder on this disk looks encrypted, judged old against new (a
  document, picture or text file whose new bytes are random from the first byte and carry no
  known file signature, or a new copy `Bericht.docx.locked` next to or instead of
  `Bericht.docx`). Each such file is held back on its own for a day while the rest of the
  folder syncs on; even a slow attack puts none of them on the server. From 20 such files within
  a day the folder stops; nothing is pulled, uploaded or applied.
- **Below the threshold** there is no banner and no question, but the folder is not shown as
  up to date either: its row says "{count} ausgelassen" in place of "Aktuell" (full status
  "Aktuell, 2 Dateien zurückgehalten"), and a click on it opens the list of entries that are not
  synced (7.2), where each held file reads "Wirkt verschlüsselt, wird bis {time}
  zurückgehalten." The list offers no decision: the files go out by themselves at that time,
  and the decision belongs to the stop. 9.4 is the
  server's view of an attack after the fact; this one keeps the attack from leaving the device.
- **Presentation.** Notification ("In „{folder}“ wirken {count} Dateien plötzlich
  verschlüsselt"), tray "Braucht dich", the folder row "Verdächtige Änderungen", and a red banner,
  the second red one besides 9.4 and the first in the order, since data on this device is at
  risk right now. It cannot be hidden, only decided.
- **"Stand vom Server zurückholen"** (primary, in the banner and in the dialog) asks once more
  natively, like every weighty decision: "{count} Dateien in „{folder}“ vom Server
  zurückholen?" / "Die verschlüsselt wirkenden Fassungen kommen in den Papierkorb, der Stand
  vom Server tritt an ihre Stelle." [Ja, zurückholen] [Abbrechen]; "Abbrechen" leaves the
  banner and the dialog as they are (security review before 0.2.2, low finding). After the
  yes, exactly the files that looked encrypted get their version from before
  back; their encrypted versions and the new encrypted copies go to the recycle bin first, so
  even a false alarm loses nothing, and originals the attack deleted come back as well. Every
  other change since the last sync stays on the disk and syncs as usual. Feedback: "{count}
  Dateien kommen vom Server zurück.", with the real number. The folder syncs again. After that
  the dialog offers "Einen früheren Stand wählen", the versions tab (9.1), for damage that
  reached the server another way.
- **"Was jetzt?"** opens a dialog (role alertdialog, the focus on "Stand vom Server
  zurückholen") with two numbered steps: 1. "Trenne dieses Gerät vom Netz und prüfe es mit
  deinem Virenschutz." 2. "Hol die Dateien vom Server zurück. Die verschlüsselt wirkenden
  Fassungen kommen in den Papierkorb, gerade gelöschte Originale kommen wieder." with the
  button. Below them "Das war ich" and "Schließen".
- **"Das war ich"** (for example after encrypting files on purpose) asks once more natively:
  "{count} Dateien aus „{folder}“ an deine anderen Geräte senden?" / "Die Dateien wirken
  verschlüsselt. Sende sie nur, wenn du sie selbst so verändert hast. Der Stand davor bleibt auf
  dem Server erhalten." [Ja, senden] [Abbrechen]. "Ja, senden" lets exactly the stopped changes
  go; feedback "Der Abgleich läuft weiter." Files that look encrypted afterwards count anew.
- **Nobody answers.** The folder stays stopped, across restarts, with the banner; the other
  folders keep syncing. Nothing of these files is lost by waiting: the server and the other
  devices keep their versions from before. [ADR 0001, amendment "suspicious local changes"]
- **A newer version's stop.** A folder that a newer version of the app stopped for a reason
  this one does not know shows "Aktualisierung nötig" in its row and "Angehalten: Grund
  unbekannt, aktualisiere Hangar Drive" as its full status; it does nothing until the app is
  updated. A folder whose stored state on this device does not read shows "Zustand beschädigt"
  ("Angehalten: gespeicherter Zustand nicht lesbar"). Neither row menu offers "Auf diesem
  Gerät nicht mehr synchronisieren" or "Auf allen Geräten löschen": both would throw away a
  state this version cannot read.
- **Download again** (8.2) is refused while files of the folder are held for looking
  encrypted; the person decides on them first.

## 10. Devices

### 10.1 The list

```text
| Deine Geräte                                  [ Gerät hinzufügen ] |
|  [laptop] Arbeitslaptop   Dieses Gerät        seit 26. Nov.   [...] |
|  [pc]     Büro-PC         zuletzt vor 3 Std.  seit 2. Nov.    [...] |
|  [pc]     Alter Laptop    zuletzt vor 3 Monaten                [...] |
|                                                               |
|  Dein Schlüssel           erstellt am 26. Nov.  [ Neu erzeugen ] |
```

- Rows: name, "Dieses Gerät" or last seen, added date. Row menu: "Umbenennen" (for every device,
  because all are the person's own), "Sicherheitsnummer anzeigen", "Entfernen".
  [Design]
- Last seen is relative ("zuletzt vor 3 Std."). The server keeps it to the hour only, so the last
  hour reads "zuletzt in der letzten Stunde" and never shows minutes; a device without a time
  shows no line. [Design]
- A device not seen for 30 days (the retention window, ADR 0001 amendment "held transfers wired,
  last seen in the app, recovery sheet reminder") gets a muted hint "Lange nicht gesehen. Entferne es, wenn du es
  nicht mehr hast." [Design]
- The recovery device of the account log is not shown as a device but as the row "Dein Schlüssel".
  [Design]

### 10.2 Removing a device

```text
| „Alter Laptop“ entfernen?                                    |
| Danach kann dieses Gerät nichts mehr synchronisieren und     |
| keine neuen Dateien mehr lesen.                              |
| Was schon darauf liegt, bleibt dort: Hangar Drive kann auf   |
| einem anderen Gerät nichts aus der Ferne löschen.            |
| Verloren oder gestohlen? Dann entferne es jetzt.             |
|                              [ Abbrechen ]  [ Entfernen ]    |
```

- **What happens** [ADR 4, threat model 2.4]: a remove entry in the account log, the server
  revokes the device's sessions at once, the account epoch rotates, every folder gets a new key
  generation. The person sees none of these words; the dialog states the two effects that matter
  (no more sync, no new files) and the one limit (existing copies stay).
- **Re-encrypting old content** [ADR 4: optional, off by default] is not offered in this dialog.
  It only helps against a removed device that never downloaded the data, and a checkbox with that
  explanation would confuse almost everyone. [Design, see open questions]
- **Default** is "Abbrechen"; "Entfernen" is danger style. [Design]
- **Removing this device** is "Dieses Gerät trennen" in its row menu: "Deine Dateien bleiben in
  den Ordnern, werden aber nicht mehr synchronisiert. Du kannst das Gerät später wieder koppeln."
  [Design]
- **Removing the last device** is refused while no other device exists: "Das ist dein einziges
  Gerät. Ohne Gerät kommst du nur noch mit deinem Schlüssel an deine Dateien." with
  "Trotzdem trennen" behind a second confirmation. [Design]

### 10.3 A new key

- **When.** After a recovery (mandatory, 4.4), and whenever the person thinks the code was seen or
  lost. [ADR 4]
- **Flow.** The same screen as setup step 2, introduced by: "Der neue Schlüssel ersetzt den alten.
  Der alte funktioniert danach nicht mehr. Wirf ihn weg." The old recovery device is removed only
  after the group check succeeds (answered by itself once the key is saved as a file), so closing
  the dialog midway leaves the old code valid. The file name carries date and time, so a renewed
  key never replaces the file of the old one, and a confirmation that failed can be repeated with
  the same key. [Design, Backend]
- **The native question** after the group check: "Den neuen Schlüssel übernehmen?"
  with the intro above. An account without a valid code (banner `noRecoveryCode`) has no old code
  to replace, so the question says instead: "Für dein Konto gilt gerade kein
  Schlüssel. Mit diesem kommst du wieder an deine Dateien, wenn kein Gerät mehr da
  ist." (`confirm::renew_code`, decided from the snapshot).
- **Reminder of the sheet.** When the engine reports the reminder due (`getRecoveryReminder`: an old
  sheet from before version 4, or six months since the last reminder or new code, never in the first
  week of a device), the banner area shows it as the last and calmest banner (info tone,
  `role="status"`, never "needs you" in the tray). Two buttons, the expected answer first and
  primary ("Neu erstellen" for an old sheet, "Ich habe ihn noch" for the periodic reminder): "Ich
  habe ihn noch" (confirms; the reminder counts from now; feedback "Danke. Bewahre ihn weiter sicher
  auf.") and "Neu erstellen" (the flow above, with its default intro, since the new code replaces a
  working one). Texts per reason: old sheet "Neuer Schlüssel empfohlen" / "Dein Schlüssel ist von
  einer älteren Version von {app}. Ein neuer schützt dich besser, weil er auch festhält, zu welchem
  Server er gehört."; periodic "Hast du deinen Schlüssel noch?" / "Ohne Gerät holt nur er deine
  Dateien zurück. Ist er weg oder hat ihn jemand gesehen, erstelle einen neuen." The window asks
  when it starts, after every dialog closes (a new code in Devices ends the reminder too) and once a
  day, since the app runs in the tray for weeks; a failed read shows nothing. [Design]

## 11. Settings

As few as possible; every entry needs a reason that holds against "just pick a good default".

| Setting | Default | Why it exists |
| --- | --- | --- |
| **Beim Anmelden starten** / Start at sign-in | on | The owner wants autostart on by default. A switch is still needed: people who sync only now and then, shared computers, and the expectation from every OS that background apps can be stopped from starting. [Design] |
| **Netzwerkanzeige in der Kopfzeile** / Network activity in the header | on | The tiles move every second; someone who finds that distracting, or who works on a metered or watched connection and does not want to be reminded, can switch them off. Off, the header holds only the status. [Design, owner 2026-11-28] |
| **Sprache** / Language | System | Twelve languages [project rules]; the system language is not always the one a person reads best, and the sister app has the same picker. [Design] |
| **Ort für neue Ordner** / Place for new folders | `Hangar Drive` in the home folder | The home folder sits on a small system drive on many computers, while the files belong on a data drive. A person who keeps everything on `D:` would otherwise pick the place again for every folder that comes from the account. [Design, owner 2026-12-03] |

**Place for new folders** (2026-12-03). [Design] One row: title, the help line "Hier legt {app}
die Ordner an, die du aus deinem Konto auf dieses Gerät holst. Bestehende Ordner bleiben, wo sie
sind.", the current path below it (truncated in the middle like every path), and at the right
"Ändern …" plus, only while a place is chosen, "Zurücksetzen". Both buttons are described by the
title, so a screen reader hears what they change.

- **What it decides.** The place is where the shell proposes new folders: the account folders
  this device takes in (setup of an additional device and recovery, "Hierher holen" in the main
  window; each a new folder below the place, as in 4.3) and the first folder of a new
  account. The place is a container: with a chosen place the first folder is a new folder
  `Hangar Drive` in it (numbered, `Hangar Drive (2)`, if the name is taken), never the place
  itself, so choosing a data folder such as `D:\Daten` never uploads what it holds already
  (security review 0.3.0). Only the default stays the first folder itself, as
  `%USERPROFILE%\Hangar Drive` always was. Folders that already sync never move; the help line
  says so.
- **Proposed places are made new (security review 2026-12-03).** The shell creates a proposed
  folder only when it is used ("Fertig", "Hierher holen"), with one atomic create that fails
  when the name exists (`std::fs::create_dir`, `create` in `src-tauri/src/folder_location.rs`).
  A name that is taken by then, by a folder, a file or a link another account on the computer put
  there, is never taken over: the next free number is used (`Docs (2)`), checked like the first,
  and nothing is asked. The folder made is checked once more and refused if it is a link or a
  junction. Only the default first folder `%USERPROFILE%\Hangar Drive` may exist already (only
  the person can write in their home folder); it is taken only as a plain folder, never as a
  link or junction, and its files lead to the native question of 4.2 step 3. A folder made this
  way that does not sync after all (any error after it was made, or a "no") is removed again
  while it is empty (`FreshFolder` in `src-tauri/src/folder_location.rs`).
- **Only through the native dialog.** "Ändern …" opens the shell's folder dialog
  (`chooseFolderLocation`); the window never sends a path, so a compromised page cannot point new
  folders anywhere (as security review L2 for picked folders).
- **Checks.** The rules of a picked folder (4.2 step 3: no drive root, no system folder, not the
  user profile itself, no other cloud's folder, no shell junction on the way), plus: not inside a
  synced folder or a reserved `.hangar-drive`, and the place must take a new folder (the shell
  creates and removes an empty probe folder). Holding synced folders is fine; that is what the
  place is for. A refusal shows below the row and keeps the place before it; a place inside a
  synced folder has its own sentence ("Dieser Ort liegt in deinem Ordner „{folder}“ …").
- **A place that is gone.** A chosen place that is not there later (a drive that is not
  attached) stays chosen; proposals use the default until it is back, and the row says so below
  the path ("„{path}“ ist gerade nicht erreichbar. Bis es wieder da ist, legt {app} neue Ordner in
  „{fallback}“ an."). Nothing fails and nothing is created on the missing drive.
- **A place the checks refuse now.** The kept place passes the checks again at every use, the
  write probe aside, against the folders that sync then (those of the newest snapshot the engine
  sent, so the row never waits on an engine busy with a long round); the settings file is not
  trusted. A
  place that lies in a folder that syncs since, or one a hand-edited file names (a drive root, a
  `.hangar-drive`), stays chosen but is not used: proposals use the default, and the row says
  so in the tone of the notice above ("„{path}“ geht nicht mehr, etwa weil es jetzt in einem
  synchronisierten Ordner liegt. Bis du einen anderen Ort wählst, legt {app} neue Ordner in
  „{fallback}“ an."). "Ändern …" or "Zurücksetzen" ends it.
- **Kept** in `settings.json` (`folderLocation`, absolute path; anything else reads as the
  default), per device, in its resolved form (links and junctions followed, shown like the
  dialog shows a path, without the Windows `\\?\` prefix; a network path keeps the dialog's
  form). Written through the shell's numbered settings writes, so a quicker later change of
  another setting is never written over; the folder dialog is not one of the window's queued
  settings changes (`saveSetting`), so a dialog left open never holds the language back, and the
  row takes one action at a time.

Plus one switch for updates (below). The window shows five groups, each a card of rows with the
name and at most one line of help on the left and the control on the right; title and "Schließen"
stay in place while only the groups scroll. A narrow window or large text puts the control under
its text. [Design, owner 2026-11-29: "absolut benutzerfreundlich, einfach und schön"]

1. **Allgemein:** the four settings above.
2. **Updates:** "Version X.Y.Z-B" with the update status below it and one button ("Nach Updates
   suchen", or "Jetzt aktualisieren" when an update waits, with its progress in the same row), and
   the switch "Automatisch nach Updates suchen" (on). Without an updater key only the version and
   where new versions come from.
3. **Konto:** label and value pairs: Server, Speicherplatz (with a thin bar), Frühere Versionen
   ("30 Tage aufbewahrt"); below them the account notes and the two honest notes "Auf dem Server
   sind deine Dateien verschlüsselt." and "Deine Dateien liegen auf diesem Computer
   unverschlüsselt. Schalte die Laufwerksverschlüsselung deines Systems ein." [ADR Consequences]
4. **Hangar-Familie:** the sister apps Hangar and Hangar Note, each a row with its logo (28 px,
   decoration), its name, one line on what it is for, and one button: "Öffnen" when it is
   installed, else "Mehr erfahren", which opens its product page in the browser. The button's
   accessible name carries the app's name ("Hangar öffnen", "Mehr erfahren über Hangar Note"); a
   failure shows under its row, and the row then turns to "Mehr erfahren" if the app is gone.
   Whether an app is installed is read anew when the settings open and when the window gets the
   focus back, from the sister's own `install.json` alone (no registry, no search); the window
   names an app, never a path or an address, and the product pages are fixed in the shell.
   A sister whose program lies in a synced folder, or on a path that other users of the computer
   may change (the program or any folder above it, such as a data drive where Authenticated
   Users have Modify), counts as not installed and shows "Mehr erfahren"; the default per-user
   install in the local app data folder passes. [Security review MEDIUM] On Windows that means
   since 2026-12-03 (`src-tauri/src/family_os.rs`): the program and every folder above it are
   owned by this user, SYSTEM, the administrators or TrustedInstaller (`owner_trusted`; the
   owner may always change the permissions, and CREATOR OWNER is never a real owner), and no
   allowing entry of anyone else grants a write: on a folder adding or deleting files, its
   attributes or extended attributes, on the program its data, attributes or extended
   attributes, and on both deleting or changing permissions or owner. A callback entry counts
   like a plain allowing one, an allowing entry of a kind the check cannot read refuses the app,
   denying entries and entries only handed down are skipped (`ace_lets_others_write`).
   [Security review of the allow list, M1, L1, L2]
   Placed after Konto and before Bei Problemen: it is no setting of this app and is used rarely,
   so it follows the app's own groups, and starting over stays the last thing, set apart. Without
   an answer from the shell the group is left out. [Design, owner 2026-11-29: every app of the
   family introduces its sisters]
5. **Bei Problemen:** "Fehlerbericht" with the button "Speichern …" (a text file with versions,
   states and error codes, never file names or keys, previewed in the row before saving); set
   apart below it in a red-edged card "Dieses Gerät zurücksetzen" (security review L1): the
   account is forgotten on this device, the files stay; the native question with "Abbrechen" as
   default comes first, then the welcome (4.1). [Design]

The former groups "Über Hangar Drive" (the version moved to Updates, the notes to Konto) and the
heading "Hilfe" over the reset (it read as if reset were help) are gone. [Design, 2026-11-29]

Deliberately left out, with the default that replaces them: [Design]

| Left out | Replaced by |
| --- | --- |
| Theme | follows the OS light or dark mode |
| Notifications on or off | the strict notification policy (6.4) and the OS's own per-app switch |
| Bandwidth limits | sync runs at low I/O and network priority; open question for metered networks |
| Ignore patterns | the built-in list of [ADR 7]; user-defined patterns are a non-goal [ADR 2] |
| Mass deletion threshold | fixed at 100 [ADR 5] |
| Device name | Devices, where it belongs |
| Moving a synced folder | row menu of the folder ("Place for new folders" moves nothing) |
| Update channel | one stable channel; signed updates, the automatic check is a switch (ADR 0002) |

## 12. Accessibility

- **Minimum window 640 × 420.** [Design] At that size the main window is one column; the restore
  view stacks the timeline above the tree, with the timeline collapsed to the selected entry
  plus "Andere Version wählen". Nothing scrolls horizontally. Text is never truncated without the
  full text being the accessible name and the tooltip.
- **Text scaling.** Layout holds at the Windows text size setting of 200 %; spacing uses the
  `--space-*` tokens, sizes are in `rem` against the 13 px root. [Design]
- **Keyboard.** [Design]
  - Tab order follows reading order: banner, folder view switch, folder list, then the header
    (menu button, status) last (they are the least used).
  - Lists are single tab stops with arrow keys inside (roving tabindex); Enter opens, Shift+F10 or
    the context menu key opens the row menu.
  - Every dialog traps focus, Escape closes it without deciding, focus returns to the element that
    opened it (the sister app's `Dialog`).
  - Global shortcuts inside the window only: F1 opens help, Ctrl+, opens the settings. No
    Ctrl+letter alone where a text field needs it. [project rules]
  - The tray menu is reachable with Win+B, then arrow keys, Enter and the context menu key.

> [!question] Unverified
> Win+B focusing the notification area, and the tray icon opening its menu with the context menu
> key, are assumed for Windows 10 1809 and 11. Check with Narrator on both.
- **Screen reader.** [Design]
  - The status sentence is the page's heading and a `role="status"` region; it announces only
    state changes (up to date, syncing, paused, offline, needs you), never per file progress.
  - Banners that need a decision use `role="alert"`; informational banners use `role="status"`.
  - Folder and activity rows have one accessible name each: "Fotos, D:\Fotos, 120 Dateien werden
    hochgeladen".
  - Codes are read group by group ("Gruppe 3: 9 H 4 T"); the code box has a "Vorlesen" pattern
    through `aria-label` with spaced characters.
  - The tray tooltip always contains the state in words.
- **Colors.** [Design, owner 2026-11-26] The accent is the green of the logo (`#4fd1a5`); in light
  mode the same hue at OKLCH lightness 0.50 (`#097559`) for 4.5 : 1. "Done" (`--ok`) and the
  primary buttons use the same green (dark text on it in dark mode, white in light mode). The
  error red has the green's OKLCH lightness at the full chroma of that lightness, so both marks
  weigh the same and differ only in hue: `#ff9491` dark, `#bb022a` light. The tray's "needs you"
  glyph uses the same red (src-tauri/build.rs, a test keeps both equal); the tray never used the
  accent, its other glyphs stay neutral. Syncing (`tone-active`) is no longer accent colored but
  `--text`, so green keeps its one meaning. `src/styles.test.ts` checks all of this.
- **Contrast** of the tokens, measured with the WCAG formula on 2026-11-26 (accent, ok, error and
  primary again after the switch to the logo green) [Design]:

| Pair | Dark | Light |
| --- | --- | --- |
| `--text` on `--bg` / `--panel` / `--panel-raised` | 13.8 / 12.8 / 11.7 | 15.8 / 14.5 / 15.8 |
| `--muted` on the same | 6.0 / 5.5 / 5.1 | 6.1 / 5.6 / 6.1 |
| `--accent` and `--ok` on the same | 9.9 / 9.2 / 8.4 | 5.7 / 5.2 / 5.7 |
| `--warn` on the same | 6.7 / 6.2 / 5.7 | 4.9 / **4.5 (4.46)** / 4.9 |
| `--error` on the same | 8.9 / 8.2 / 7.5 | 6.7 / 6.1 / 6.7 |
| `--on-primary` on `--primary` (hover) | 9.9 (11.4) | 5.7 (6.8) |
| tray "needs you" on a dark / light taskbar (#202020 / #f3f3f3) | 7.7 | 6.0 |
| white on `--danger` | 5.9 | 5.4 |
| `--border` on `--bg` | 1.4 | 1.5 |

  Two consequences: warning text in light mode must not sit on `--panel` (use `--bg` or
  `--panel-raised`, or darken `--warn` slightly), and `--border` is below the 3 : 1 needed for the
  outline of inputs and the code box, so those use `--muted` for their outline. State is never
  shown by color alone: every state has a shape and a word.
- **Forced colors** (Windows high contrast): icons use `currentColor`, banners keep a visible
  border, focus rings use `Highlight`. [Design]
- **Reduced motion.** The base styles already zero transitions. The only motion in this concept is
  the dialog and banner entrance (opacity plus 4 px, 200 ms, `--ease-out`); nothing moves on its
  own. [Design]
- **Targets.** Buttons and row actions at least 32 px high with 8 px between them in this desktop
  app; the row menu button is 32 × 32 px. [Design]

## 13. UI text catalog

German is the source and uses "du"; English is the fallback. The other ten languages follow in
the i18n module [project rules]. Placeholders in braces are identical in all languages. The
existing keys `empty.title` and `empty.body` are replaced by `main.empty.*`; `app.name` stays.

The tables match `src/i18n.ts` for German and English (aligned on 2026-11-26, again after the
sync engine flows). The recovery sheet's texts (`sheet.*`) are part of the window's module now:
the window words the sheet and the backend only lays it out (4.4).

### Plural forms

Every text with a number in it exists in the plural forms of each language, because "1 Dateien"
is the kind of small mistake that makes an app feel careless. [Design]

- **Mechanism.** The category comes from `Intl.PluralRules` for the current UI language:
  `new Intl.PluralRules(locale).select(count)`. The i18n module stores one key per category, as
  the base key plus a suffix: `.one`, `.other` and, where the language uses them, `.few` and
  `.many` (also `.zero` and `.two`, if one of the twelve languages reports them). The lookup is
  `t("names.banner", { count })`; the caller never picks the suffix.
- **Which number decides.** The placeholder `{count}`, or `{days}` in texts about days. A text
  with two numbers (`restore.diff`) is built from one plural key per number, put into a frame key
  with named slots, never by joining strings in code.
- **The number itself** is formatted with `Intl.NumberFormat` for the same locale (`1.234` in
  German, `1,234` in English), after the category is chosen from the raw number.
- **German and English** need `.one` and `.other`; the tables below give both. Languages such as
  Polish, Czech or Russian also need `.few` and `.many`; the translator fills exactly the
  categories that `resolvedOptions().pluralCategories` lists for the language.
- **Tests.** A unit test checks, for every language, that each plural key has exactly the
  categories the language reports, that `.other` always exists, and that every form contains the
  same placeholders. A missing form falls back to `.other` of that language, then to English.
  [project rules: every UI text in the i18n module]
- **Zero** is never shown as a count. A banner, line or badge whose count drops to 0 disappears,
  and empty states have their own texts (`main.empty.*`, `trash.empty`).

### 13.1 Welcome and setup

| Key | de | en |
| --- | --- | --- |
| `welcome.title` | Willkommen bei {app} | Welcome to {app} |
| `welcome.body` | Deine Dateien auf allen deinen Geräten, auf deinem eigenen Server. Nur deine Geräte können sie lesen. | Your files on all your devices, on your own server. Only your devices can read them. |
| `welcome.invite` | Mit Einladungslink starten | Start with an invite link |
| `welcome.pair` | Ich nutze {app} schon auf einem anderen Gerät | I already use {app} on another device |
| `welcome.recover` | Ich habe nur noch meinen Schlüssel | I only have my key left |
| `setup.step` | Schritt {step} von {total} | Step {step} of {total} |
| `setup.back` | Zurück | Back |
| `setup.next` | Weiter | Continue |
| `setup.done` | Fertig | Done |
| `setup.connect.title` | Mit deinem Server verbinden | Connect to your server |
| `setup.connect.body` | Füge den Einladungslink ein, den du vom Betreiber deines Servers bekommen hast. | Paste the invite link you got from the person who runs your server. |
| `setup.connect.label` | Einladungslink | Invite link |
| `setup.connect.paste` | Einfügen | Paste |
| `setup.connect.scan` | Mit Kamera scannen | Scan with camera |
| `setup.connect.checking` | Einladung wird geprüft … | Checking the invite … |
| `setup.working` | Einen Moment … | One moment … |
| `setup.connect.ok` | Verbunden mit {host} | Connected to {host} |
| `setup.connect.pinnedTitle` | Privat eingerichteter Server | A privately set up server |
| `setup.connect.pinned` | Dieser Server weist sich nicht über eine öffentliche Stelle aus. {app} vertraut ihm, weil der Link festlegt, woran es ihn erkennt. Nimm den Link nur an, wenn er direkt vom Betreiber deines Servers kommt. | This server does not prove who it is through a public authority. {app} trusts it because the link states how to recognize it. Only accept the link if it comes straight from the person who runs your server. |
| `link.isInvite` | Das ist ein Einladungslink. Damit richtest du ein neues Konto ein. | This is an invite link. It sets up a new account. |
| `link.isPair` | Das ist ein Kopplungslink von einem deiner Geräte. | This is a pairing link from one of your devices. |
| `link.isRecover` | Das ist der Link aus deiner Schlüsseldatei. | This is the link from your key file. |
| `link.toInvite` | Neues Konto einrichten | Set up a new account |
| `link.toPair` | Stattdessen koppeln | Pair instead |
| `link.toRecover` | Dateien zurückholen | Get your files back |
| `link.needPair` | Hier gehört ein Kopplungslink hin. | This needs a pairing link. |
| `link.notNeeded.title` | Dieses Gerät ist schon eingerichtet | This device is already set up |
| `link.notNeeded.body` | Hier brauchst du den Link nicht. Öffne ihn auf dem Gerät, das du neu einrichten willst. | You do not need this link here. Open it on the device you want to set up. |
| `setup.deviceName.label` | Name dieses Geräts | Name of this device |
| `setup.deviceName.help` | So erkennst du es später in der Geräteliste. | This is how you will recognize it in your device list. |
| `recovery.title` | Dein Schlüssel | Your key |
| `recovery.body` | Wenn du alle Geräte verlierst, holt nur dieser Schlüssel deine Dateien zurück. | If you lose all your devices, only this key gets your files back. |
| `recovery.otherWays` | Andere Wege | Other ways |
| `recovery.print` | Drucken | Print |
| `recovery.save` | Schlüssel speichern | Save key |
| `recovery.printed` | Ich habe ihn gedruckt | I have printed it |
| `recovery.saveElsewhere` | Anderen Ort wählen | Choose another place |
| `recovery.copy` | Kopieren | Copy |
| `recovery.copied` | Kopiert. Er wird nach 1 Minute aus der Zwischenablage entfernt. | Copied. It will be removed from the clipboard after 1 minute. |
| `recovery.saved` | Gespeichert: {path} | Saved: {path} |
| `recovery.keepSafe` | Bewahre ihn auf wie einen Haustürschlüssel: Wer ihn hat, kann deine Dateien lesen. | Keep it like a house key: whoever has it can read your files. |
| `recovery.check.title` | Kurz prüfen | Quick check |
| `recovery.check.body` | Tippe die {group}. Gruppe deines Schlüssels ab. | Type group {group} of your key. |
| `recovery.check.label` | Gruppe {group} | Group {group} |
| `recovery.check.confirm` | Bestätigen | Confirm |
| `recovery.check.wrong` | Das passt nicht. Schau noch mal auf deinen Schlüssel. | That does not match. Check your key again. |
| `sheet.title` | {app}: dein Schlüssel | {app}: your key |
| `sheet.serverId` | Server-Kennung | Server ID |
| `sheet.accountId` | Konto-Kennung | Account ID |
| `sheet.anchor` | Prüfwert des Kontos | Account check value |
| `sheet.pin` | Prüfwert des Servers | Server check value |
| `sheet.link` | Link zum Einfügen | Link to paste |
| `sheet.date` | Erstellt am | Created on |
| `sheet.device` | Gerät | Device |
| `sheet.note.what` | Mit Adresse und Schlüssel holst du deine Dateien zurück, wenn du alle Geräte verloren hast. | With the address and the key you get your files back if you lose all your devices. |
| `sheet.note.access` | Wer den Schlüssel hat, kann alle deine Dateien lesen. Bewahre ihn auf wie einen Haustürschlüssel. | Whoever has the key can read all your files. Keep it like a house key. |
| `sheet.note.gone` | Ohne diesen Schlüssel und ohne eines deiner Geräte lassen sich deine Dateien nicht mehr öffnen, auch nicht über den Betreiber. | Without this key and without any of your devices, your files can no longer be opened, not even through the operator. |
| `sheet.note.how` | So geht es: Installiere {app}, wähle „{door}“ und gib Adresse und Schlüssel ein. Hast du die Datei noch, öffne sie dort einfach. | How it works: install {app}, choose “{door}” and enter the address and the key. If you still have the file, just open it there. |
| `sheet.fileName` | {app} Schlüssel.txt | {app} key.txt |
| `recovery.check.showAgain` | Schlüssel noch mal ansehen | Show the key again |
| `recovery.groupLabel` | Gruppe {index}: {chars} | Group {index}: {chars} |
| `folder.setup.title` | Wo sollen deine Dateien liegen? | Where should your files live? |
| `folder.setup.body` | Alles, was du in diesen Ordner legst, ist auch auf deinen anderen Geräten. Weitere Ordner kannst du später hinzufügen. | Everything you put in this folder is on your other devices too. You can add more folders later. |
| `folder.setup.defaultName` (backend) | Hangar Drive | Hangar Drive |
| `folder.setup.change` | Ändern | Change |
| `folder.setup.existing.one` | Der Ordner enthält schon {count} Datei, die hochgeladen wird. | The folder already contains {count} file. It will be uploaded. |
| `folder.setup.existing.other` | Der Ordner enthält schon {count} Dateien, die hochgeladen werden. | The folder already contains {count} files. They will be uploaded. |
| `merge.title.one` | In diesem Ordner liegt schon {count} Datei | This folder already holds {count} file |
| `merge.title.other` | In diesem Ordner liegen schon {count} Dateien | This folder already holds {count} files |
| `merge.body.one` | Die Datei kommt zu „{folder}“ dazu. Ist sie anders als auf deinen anderen Geräten, bleiben beide Fassungen erhalten. | It is added to “{folder}”. If it differs from the one on your other devices, both versions are kept. |
| `merge.body.other` | Die Dateien kommen zu „{folder}“ dazu. Ist eine Datei anders als auf deinen anderen Geräten, bleiben beide Fassungen erhalten. | They are added to “{folder}”. If a file differs from the one on your other devices, both versions are kept. |
| `merge.counting` | Dateien werden gezählt … | Counting files … |
| `merge.confirm` | Zusammenführen | Merge |
| `merge.chooseOther` | Anderen Ordner wählen | Choose another folder |
| `setup.folderAsk.body` (backend) | Alles darin wird verschlüsselt auf {host} hochgeladen und ist dann auch auf deinen anderen Geräten. | Everything in it is uploaded, encrypted, to {host} and then appears on your other devices too. |
| `setup.folderAsk.confirm` (backend) | Hochladen | Upload |
| `setup.ready.title` | Alles bereit | All set |
| `setup.ready.body` | Leg Dateien in deinen Ordner, den Rest erledigt {app}. | Put files in your folder, {app} does the rest. |
| `setup.ready.open` | Ordner öffnen | Open folder |
| `setup.ready.trayHint` | {app} läuft im Infobereich unten rechts. Zieh das Symbol in die Taskleiste, dann ist es immer zu sehen. | {app} runs in the notification area at the bottom right. Drag its icon onto the taskbar to keep it in view. |
| `app.name` | Hangar Drive | Hangar Drive |
| `name.blank` | Der Name ist leer. Gib einen Namen mit sichtbaren Zeichen ein. | The name is empty. Enter a name with visible characters. |
| `name.edgeWhitespace` | Der Name darf nicht mit einem Leerzeichen beginnen oder enden. | The name cannot start or end with a space. |
| `setup.pasteNoLink` | In der Zwischenablage ist kein Link von {app}. | There is no {app} link on the clipboard. |
| `recovery.codeLabel` | Schlüssel, 8 Gruppen | Key, 8 groups |
| `setup.ready.continue` | Zum Fenster | Go to the window |

### 13.2 Pairing

| Key | de | en |
| --- | --- | --- |
| `pair.new.title` | Mit deinem anderen Gerät koppeln | Pair with your other device |
| `pair.new.body` | Öffne {app} auf dem anderen Gerät und wähle dort Geräte und dann Gerät hinzufügen. Füge den Kopplungslink dann hier ein. | Open {app} on the other device and choose Devices, then Add device. Then paste the pairing link here. |
| `pair.new.label` | Kopplungslink | Pairing link |
| `pair.new.typeInstead` | Kein Kopieren möglich? Code abtippen | Cannot copy? Type the code instead |
| `pair.new.serverLabel` | Serveradresse | Server address |
| `pair.new.codeLabel` | Kopplungscode | Pairing code |
| `pair.new.waiting` | Bestätige jetzt auf deinem anderen Gerät. Dort steht dieselbe Zahlenreihe: | Now confirm on your other device. It shows the same numbers: |
| `pair.new.waitingLink` | Bestätige jetzt auf deinem anderen Gerät. | Now confirm on your other device. |
| `pair.numbers.show` | Zahlen anzeigen | Show numbers |
| `pair.numbers.compare` | Zahlen vergleichen | Compare numbers |
| `pair.folders.title` | Welche Ordner sollen auf dieses Gerät? | Which folders should be on this device? |
| `pair.folders.free` | Auf diesem Computer sind {size} frei. | {size} free on this computer. |
| `pair.folders.tooBig` | Das sind {size} mehr, als frei ist. Die Downloads halten an, wenn der Speicher voll ist. | That is {size} more than is free. Downloads stop when the disk is full. |
| `pair.add.title` | Neues Gerät hinzufügen | Add a new device |
| `pair.add.step1` | Installiere {app} auf dem neuen Gerät. | Install {app} on the new device. |
| `pair.add.step2` | Wähle dort „Ich nutze {app} schon auf einem anderen Gerät“. | Choose “I already use {app} on another device” there. |
| `pair.add.step3` | Scanne diesen Code oder füge den Link dort ein. | Scan this code or paste the link there. |
| `pair.add.copyLink` | Link kopieren | Copy link |
| `pair.add.copied` | Link kopiert. Er wird nach 1 Minute aus der Zwischenablage entfernt. | Link copied. It will be removed from the clipboard after 1 minute. |
| `pair.add.validUntil` | Gültig bis {time}, nur für ein Gerät. | Valid until {time}, for one device only. |
| `pair.add.showCode` | Kein Kopieren möglich? Code zum Abtippen zeigen | Cannot copy? Show a code to type |
| `pair.add.expired` | Dieser Code ist abgelaufen. | This code has expired. |
| `pair.add.renew` | Neuen Code erzeugen | Create a new code |
| `pair.confirm.title` | „{device}“ möchte dazukommen. | “{device}” wants to join. |
| `pair.confirm.add` | Hinzufügen … | Add … |
| `pair.confirm.decline` | Ablehnen | Decline |
| `pair.confirm.body` | Auf dem neuen Gerät steht jetzt eine Zahlenreihe. Stimmt sie mit dieser hier überein? | The new device now shows a row of numbers. Does it match this one? |
| `pair.confirm.yes` | Ja, gleiche Zahlen, hinzufügen | Yes, same numbers, add it |
| `pair.confirm.no` | Nein, abbrechen | No, cancel |
| `pair.request.body` | Danach fragt dein System noch einmal nach und zeigt diese Zahlenreihe. Sag nur Ja, wenn das neue Gerät dieselbe zeigt. | Your system then asks once more and shows this row of numbers. Only say yes if the new device shows the same one. |
| `pair.request.lookAlike` | Es gibt schon ein Gerät, das so heißt: „{device}“. Prüfe die Zahlen besonders genau. | There is already a device with this name: “{device}”. Check the numbers especially carefully. |
| `pair.notAdded.title` | „{device}“ wurde nicht hinzugefügt | “{device}” was not added |
| `pair.notAdded.body` | War das ein Versehen, starte auf dem neuen Gerät noch mal von vorn. Haben die Zahlen nicht gepasst, sag dem Betreiber deines Servers Bescheid. | If that was a mistake, start over on the new device. If the numbers did not match, tell the person who runs your server. |
| `pair.added` | „{device}“ ist jetzt dabei. | “{device}” has been added. |
| `pair.joined` | Gekoppelt. Gleich geht es weiter. | Paired. Just a moment. |
| `pair.check.title` | Mit diesem Server verbinden? | Connect to this server? |
| `pair.check.body` | Vergleiche Server und Konto mit deinem anderen Gerät. Dort stehen sie unter Geräte, dann Gerät hinzufügen. | Compare server and account with your other device. It shows them under Devices, then Add device. |
| `pair.check.server` | Server | Server |
| `pair.check.account` | Konto | Account |
| `pair.check.connect` | Verbinden | Connect |
| `pair.check.pinned` | Dieser Server weist sich nicht über eine öffentliche Stelle aus. {app} vertraut ihm, weil der Link festlegt, woran es ihn erkennt. | This server does not prove who it is through a public authority. {app} trusts it because the link states how to recognize it. |
| `pair.add.target` | Server {host}, Konto {account} | Server {host}, account {account} |
| `pair.devices.title` | Das sind deine Geräte? | Are these your devices? |
| `pair.devices.body` | Dieses Gerät ist jetzt mit dem Konto verbunden. Kennst du die Geräte nicht, brich ab: Dann wird es wieder getrennt, bevor Dateien übertragen werden. | This device is now connected to the account. If you do not know these devices, cancel: it is then disconnected before any files move. |
| `pair.devices.yes` | Ja, das sind meine | Yes, these are mine |
| `pair.devices.aborted` | Abgebrochen. Dieses Gerät ist wieder getrennt, es wurden keine Dateien übertragen. | Cancelled. This device is disconnected again, and no files were moved. |
| `safety.label` | Sicherheitsnummer | Safety number |
| `safety.group` | Gruppe {index}: {digits} | Group {index}: {digits} |
| `pair.new.linkInstead` | Doch lieber den Link einfügen | Paste the link after all |
| `pair.new.connect` | Koppeln | Pair |
| `pair.folders.none` | Wähle mindestens einen Ordner. | Choose at least one folder. |
| `pair.folders.empty` | In deinem Konto gibt es noch keine Ordner. Du kannst später welche hinzufügen. | Your account has no folders yet. You can add some later. |
| `pair.add.qrLabel` | QR-Code mit dem Kopplungslink | QR code with the pairing link |
| `pair.add.codeServer` | Serveradresse: {host} | Server address: {host} |

### 13.3 Getting the files back with the key

| Key | de | en |
| --- | --- | --- |
| `recover.title` | Dateien zurückholen | Get your files back |
| `recover.note` | Deine alten Geräte werden dabei entfernt. Der alte Schlüssel gilt danach nicht mehr, du bekommst einen neuen. | This removes your old devices. The old key stops working then, and you get a new one. |
| `recover.addressLabel` | Adresse deines Servers | Address of your server |
| `recover.codeLabel` | Schlüssel | Key |
| `recover.openFile` | Gespeicherte Datei öffnen | Open saved file |
| `recover.dropHint` | Oder zieh sie in dieses Fenster. | Or drag it into this window. |
| `recover.filled` | Adresse und Schlüssel sind eingetragen. | Address and key are filled in. |
| `recover.filledAddress` | Die Adresse ist eingetragen. Jetzt fehlt nur noch dein Schlüssel. | The address is filled in. Now only your key is missing. |
| `recover.filledKey` | Der Schlüssel ist eingetragen. Jetzt fehlt nur noch die Adresse. | The key is filled in. Now only the address is missing. |
| `recover.trust.title` | Stimmt die Adresse? | Is the address right? |
| `recover.trust.body` | Dein Schlüssel ist älter. {app} kann damit nicht prüfen, ob der Server echt ist. Ist {host} die Adresse deines Servers? | Your key is an older one. With it, {app} cannot check whether the server is the real one. Is {host} the address of your server? |
| `recover.trust.yes` | Ja, weiter | Yes, continue |
| `recover.cleanup.title` | Alte Geräte entfernen | Remove old devices |
| `recover.cleanup.body` | Diese Geräte gehören noch zu deinem Konto. Entferne alle, die du nicht mehr hast oder nicht kennst. | These devices still belong to your account. Remove every one you no longer have or do not know. |
| `recover.cleanup.device` (also backend) | Gerät, hinzugefügt am {date} | Device, added on {date} |
| `recover.cleanup.note` | Erst mit „{button}“ kommt dieses Gerät in dein Konto. Dein alter Schlüssel gilt danach nicht mehr. Brichst du vorher ab, bleibt alles, wie es war. | This device joins your account only with “{button}”. Your old key stops working then. If you stop before, nothing changes. |
| `recover.cleanup.confirm` | Dateien zurückholen | Get files back |
| `recover.cleanup.changed` | Die Geräte deines Kontos haben sich gerade geändert. Prüfe die Liste noch einmal. | The devices of your account just changed. Check the list again. |
| `recover.ended` | Die Wiederherstellung ist nicht abgeschlossen. Starte sie noch einmal. | The recovery did not finish. Start it again. |
| `recover.restart` | Von vorn beginnen | Start again |
| `recover.newCode` | Der alte Schlüssel gilt nicht mehr. Hier ist dein neuer. | The old key no longer works. Here is your new one. |
| `recover.cleanup.remove` | „{device}“ entfernen | Remove “{device}” |
| `recover.cleanup.ask.one` (backend) | {count} Gerät aus deinem Konto entfernen? | Remove {count} device from your account? |
| `recover.cleanup.ask.other` (backend) | {count} Geräte aus deinem Konto entfernen? | Remove {count} devices from your account? |
| `recover.cleanup.askBody` (backend) | Danach können diese Geräte nichts mehr synchronisieren und keine neuen Dateien mehr lesen. | These devices can then no longer sync or read new files. |

### 13.4 Tray

| Key | de | en |
| --- | --- | --- |
| `tray.state.upToDate` | Alles aktuell | Up to date |
| `tray.state.restUpToDate` | Alles andere ist aktuell | Everything else is up to date |
| `tray.state.syncing.one` | {count} Datei wird synchronisiert | Syncing {count} file |
| `tray.state.syncing.other` | {count} Dateien werden synchronisiert | Syncing {count} files |
| `tray.state.paused` | Angehalten bis {time} | Paused until {time} |
| `tray.state.pausedOpen` | Angehalten | Paused |
| `tray.state.offline` | Offline. Änderungen werden später synchronisiert. | Offline. Changes will sync later. |
| `tray.state.attention` | Braucht deine Hilfe | Needs your help |
| `tray.state.setup` | Einrichtung noch nicht fertig | Setup not finished |
| `tray.metered` | Große Dateien warten auf ein Netz ohne Datenlimit | Large files are waiting for an unmetered network |
| `tray.energySaver` | Große Dateien warten, bis der Energiesparmodus aus ist oder das Gerät am Strom hängt | Large files are waiting until energy saver is off or the device is plugged in |
| `tray.syncNow` | Jetzt synchronisieren | Sync now |
| `tray.tooltip` | {app}: {state} | {app}: {state} |
| `tray.last` | Zuletzt: {name}, {time} | Last: {name}, {time} |
| `tray.showProblem` | Problem ansehen | Show problem |
| `tray.openFolder` | Ordner öffnen | Open folder |
| `tray.openApp` | {app} öffnen | Open {app} |
| `tray.pause` | Pausieren | Pause |
| `tray.pause.hour` | Für 1 Stunde | For 1 hour |
| `tray.pause.tomorrow` | Bis morgen | Until tomorrow |
| `tray.pause.manual` | Bis ich fortsetze | Until I resume |
| `tray.resume` | Fortsetzen | Resume |
| `tray.quit` | Beenden | Quit |
| `tray.stillRunning` | {app} läuft im Infobereich weiter. | {app} keeps running in the notification area. |

### 13.5 Main window

| Key | de | en |
| --- | --- | --- |
| `main.devices` | Geräte | Devices |
| `main.settings` | Einstellungen | Settings |
| `main.status.lastSync` | Zuletzt synchronisiert um {time} | Last synced at {time} |
| `main.status.remaining` | Noch {size} | {size} left |
| `main.folders` | Ordner | Folders |
| `main.addFolder` | Ordner hinzufügen | Add folder |
| `main.addFolder.remote` | Auf deinen anderen Geräten gibt es noch: | Your other devices also have: |
| `main.activity` | Letzte Aktivitäten | Recent activity |
| `main.menu` | Menü | Menu |
| `menu.file` | Datei | File |
| `menu.view` | Ansicht | View |
| `menu.help` | Hilfe | Help |
| `menu.quit` | {app} beenden | Quit {app} |
| `version.beta` | beta | beta |
| `main.status.offline` | Offline | Offline |
| `traffic.label` | Netzwerkverkehr | Network traffic |
| `traffic.up` | Hochladen: {rate} | Upload: {rate} |
| `traffic.down` | Herunterladen: {rate} | Download: {rate} |
| `traffic.session` | Seit dem Start: {sent} hochgeladen, {received} heruntergeladen | Since start: {sent} uploaded, {received} downloaded |
| `folder.files` | {count} Datei / {count} Dateien | {count} file / {count} files |
| `main.view` | Ansicht | View |
| `main.view.list` | Liste | List |
| `main.view.grid` | Kacheln | Grid |
| `search.placeholder` | Ordner suchen | Search folders |
| `search.clear` | Suche leeren | Clear search |
| `search.empty` | Kein Ordner passt zu „{query}“. | No folder matches “{query}”. |
| `groups.all` | Alle | All |
| `groups.label` | Ordnergruppen | Folder groups |
| `groups.new` | Neue Gruppe | New group |
| `groups.name` | Name | Name |
| `groups.create` | Anlegen | Create |
| `groups.rename` | Umbenennen | Rename |
| `groups.renameTitle` | Gruppe umbenennen | Rename group |
| `groups.delete` | Gruppe löschen | Delete group |
| `groups.deleted` | „{group}“ ist gelöscht. Die Ordner bleiben unter „Alle“. | “{group}” is deleted. Its folders stay under “All”. |
| `groups.empty` | In dieser Gruppe ist noch kein Ordner. Verschiebe einen über sein Menü „…“ hierher. | No folder in this group yet. Move one here from its “…” menu. |
| `groups.nameEmpty` | Gib einen Namen ein. | Enter a name. |
| `groups.nameTaken` | Eine Gruppe mit diesem Namen gibt es schon. | A group with this name already exists. |
| `groups.moveTitle` | „{folder}“ verschieben | Move “{folder}” |
| `groups.none` | Keine Gruppe | No group |
| `main.moreNotices.one` | Noch {count} weiterer Hinweis | {count} more notice |
| `main.moreNotices.other` | Noch {count} weitere Hinweise | {count} more notices |
| `main.storage` | {used} von {quota} auf deinem Server belegt | {used} of {quota} used on your server |
| `main.empty.title` | Noch kein Ordner | No folder yet |
| `main.empty.body` | Füge einen hinzu, dann ist er auf allen deinen Geräten. | Add one and it will be on all your devices. |
| `main.activity.empty` | Hier erscheint, was sich in deinen Ordnern ändert. | Changes in your folders will appear here. |
| `folder.status.upToDate` | Aktuell | Up to date |
| `folder.status.uploading.one` | {count} Datei wird hochgeladen | Uploading {count} file |
| `folder.status.uploading.other` | {count} Dateien werden hochgeladen | Uploading {count} files |
| `folder.status.downloading.one` | {count} Datei wird heruntergeladen | Downloading {count} file |
| `folder.status.downloading.other` | {count} Dateien werden heruntergeladen | Downloading {count} files |
| `folder.status.paused` | Angehalten | Paused |
| `folder.status.stopped` | Angehalten: {reason} | Stopped: {reason} |
| `folder.short.uploading` | Lädt hoch · {count} | Uploading · {count} |
| `folder.short.downloading` | Lädt herunter · {count} | Downloading · {count} |
| `folder.short.stopped.missing` | Ordner fehlt | Folder missing |
| `folder.short.stopped.olderState` | Älterer Serverstand | Older server state |
| `folder.short.stopped.removedHeads` | Gerät entfernt | Device removed |
| `folder.short.stopped.treeLimit` | Stand zu groß | Version too large |
| `folder.short.stopped.tooLarge` | Ordner zu groß | Folder too large |
| `folder.menu.open` | Im Explorer öffnen | Show in Explorer |
| `folder.menu.move` | In Gruppe verschieben … | Move to group … |
| `folder.menu.versions` | Frühere Versionen | Earlier versions |
| `folder.menu.trash` | Papierkorb | Trash |
| `folder.menu.pause` | Pausieren | Pause |
| `folder.menu.resume` | Fortsetzen | Resume |
| `folder.menu.number` | Ordnernummer anzeigen | Show folder number |
| `folder.number.offline` | Gerade keine Verbindung zum Server. Die Ordnernummer erscheint, sobald {app} ihn erreicht. | No connection to the server right now. The folder number appears once {app} reaches it. |
| `folder.menu.stop` | Auf diesem Gerät nicht mehr synchronisieren | Stop syncing on this device |
| `folder.stop.title` | „{folder}“ nicht mehr synchronisieren? | Stop syncing “{folder}”? |
| `folder.stop.body` | Die Dateien bleiben in diesem Ordner und auf deinem Server. Du kannst den Ordner später wieder hinzufügen. | The files stay in this folder and on your server. You can add the folder again later. |
| `folder.stop.confirm` | Nicht mehr synchronisieren | Stop syncing |
| `folder.menu.delete` | Auf allen Geräten löschen | Delete on all devices |
| `folder.delete.title` | „{folder}“ auf allen Geräten löschen? | Delete “{folder}” on all devices? |
| `folder.delete.body.one` | Der Ordner verschwindet von allen deinen Geräten. {days} Tag lang kannst du ihn unter Ordner hinzufügen zurückholen. | The folder disappears from all your devices. For {days} day you can bring it back under Add folder. |
| `folder.delete.body.other` | Der Ordner verschwindet von allen deinen Geräten. {days} Tage lang kannst du ihn unter Ordner hinzufügen zurückholen. | The folder disappears from all your devices. For {days} days you can bring it back under Add folder. |
| `folder.delete.confirm` | Überall löschen | Delete everywhere |
| `folder.deleted.section` | Gelöschte Ordner | Deleted folders |
| `folder.deleted.restore` | Zurückholen | Bring back |
| `folder.deleted.done` | „{folder}“ ist gelöscht. | “{folder}” has been deleted. |
| `folder.deleted.back` | „{folder}“ ist zurück. Mit „Hierher holen“ kommt er auf dieses Gerät. | “{folder}” is back. Choose “Bring here” to put it on this device. |
| `activity.changed` | geändert | changed |
| `activity.added` | neu | new |
| `activity.deleted` | gelöscht | deleted |
| `activity.renamed` | umbenannt | renamed |
| `activity.fromDevice` | von {device} | from {device} |
| `activity.restored` | wiederhergestellt | restored |
| `activity.twoVersions` | zwei Fassungen | two versions |
| `activity.group.one` | {folder}: {count} neue Datei | {folder}: {count} new file |
| `activity.group.other` | {folder}: {count} neue Dateien | {folder}: {count} new files |
| `activity.remoteDeleted.one` | {folder}: {count} Datei auf {device} gelöscht | {folder}: {count} file deleted on {device} |
| `activity.remoteDeleted.other` | {folder}: {count} Dateien auf {device} gelöscht | {folder}: {count} files deleted on {device} |
| `activity.cameBack` | {name} ist wieder da, weil es auf {device} geändert wurde. | {name} is back because it was changed on {device}. |
| `common.cancel` | Abbrechen | Cancel |
| `common.close` | Schließen | Close |
| `common.undo` | Rückgängig | Undo |
| `common.retry` | Jetzt versuchen | Try now |
| `common.tryAgain` | Erneut versuchen | Try again |
| `common.copyReport` | Fehlerbericht kopieren | Copy error report |
| `common.reportCopied` | Fehlerbericht kopiert. Schick ihn dem Betreiber deines Servers. | Error report copied. Send it to the person who runs your server. |
| `main.status.attention` | Sieh dir den Hinweis unten an. | Take a look at the notice below. |
| `main.addFolder.new` | Anderen Ordner wählen … | Choose another folder … |
| `main.addFolder.bring` | Hierher holen | Bring here |
| `main.rowMenu` | Aktionen für „{name}“ | Actions for “{name}” |
| `folder.reason.missing` | Ordner nicht gefunden | folder not found |
| `folder.reason.olderState` | älterer Stand auf dem Server | older state on the server |
| `folder.reason.removedHeads` | Änderungen eines entfernten Geräts | changes from a removed device |
| `folder.reason.tooLarge` | zu groß für einen Ordner | too large for a folder |
| `folder.number.title` | Ordnernummer von „{folder}“ | Folder number of “{folder}” |
| `folder.number.body` | Vergleiche diese Zahlen mit der Ordnernummer auf deinem anderen Gerät. Sind sie gleich, sehen beide Geräte denselben Stand. | Compare these numbers with the folder number on your other device. If they are the same, both devices see the same state. |
| `folder.deleted.daysLeft.one` | noch {days} Tag | {days} day left |
| `folder.deleted.daysLeft.other` | noch {days} Tage | {days} days left |
| `common.undone` | Rückgängig gemacht. | Undone. |
| `common.save` | Speichern | Save |
| `common.saved` | Gespeichert: {path} | Saved: {path} |
| `common.loading` | Wird geladen … | Loading … |

### 13.6 Conflicts and names

| Key | de | en |
| --- | --- | --- |
| `conflict.notice` | {name} wurde auf zwei Geräten geändert. Beide Fassungen sind da. | {name} was changed on two devices. Both versions are there. |
| `conflict.noticeMany.one` | {count} Datei wurde auf zwei Geräten geändert. Beide Fassungen sind da. | {count} file was changed on two devices. Both versions are there. |
| `conflict.noticeMany.other` | {count} Dateien wurden auf zwei Geräten geändert. Beide Fassungen sind jeweils da. | {count} files were changed on two devices. Both versions of each are there. |
| `conflict.banner.one` | {count} Datei gibt es in zwei Fassungen | {count} file exists in two versions |
| `conflict.banner.other` | {count} Dateien gibt es in zwei Fassungen | {count} files exist in two versions |
| `conflict.ask` | Was soll bleiben? Ältere Fassungen findest du unter „{versions}“. | What should stay? You can find older versions under “{versions}”. |
| `conflict.keepNewest` | Neueste behalten | Keep the newest |
| `conflict.keptNewest` | Erledigt. Die neueste Fassung ist geblieben. | Done. The newest version stayed. |
| `conflict.keptAll` | Erledigt. Alle Fassungen bleiben als eigene Dateien. | Done. All versions stay as separate files. |
| `conflict.someLeft` | Einige Dateien sind noch in Benutzung oder nicht fertig synchronisiert. Versuch es gleich noch mal. | Some files are still in use or not fully synced. Try again in a moment. |
| `conflict.view` | Ansehen | View |
| `conflict.version` | Fassung von {device}, {time} | Version from {device}, {time} |
| `conflict.versionSize` | {version}, {size} | {version}, {size} |
| `conflict.openBoth` | Beide öffnen | Open both |
| `conflict.keepThis` | Diese behalten | Keep this one |
| `conflict.keepBoth` | Beide behalten | Keep both |
| `conflict.keptThis.one` | Erledigt. Die andere Fassung findest du {days} Tag lang unter Frühere Versionen. | Done. You can find the other version under Earlier versions for {days} day. |
| `conflict.keptThis.other` | Erledigt. Die andere Fassung findest du {days} Tage lang unter Frühere Versionen. | Done. You can find the other version under Earlier versions for {days} days. |
| `conflict.fileWord` | Konflikt | conflict |
| `conflict.caseOnly` | Zwei Dateien unterscheiden sich nur in Groß- und Kleinschreibung. Windows kann sie nicht nebeneinander speichern. | Two files differ only in upper and lower case. Windows cannot store them side by side. |
| `names.banner.one` | {count} Datei kann auf diesem Gerät nicht gespeichert werden | {count} file cannot be stored on this device |
| `names.banner.other` | {count} Dateien können auf diesem Gerät nicht gespeichert werden | {count} files cannot be stored on this device |
| `names.from` | Von {device} | From {device} |
| `names.char` | Der Name enthält „{char}“. Das erlaubt Windows nicht. | The name contains “{char}”. Windows does not allow that. |
| `names.reserved` | „{name}“ ist unter Windows ein reservierter Name. | “{name}” is a reserved name on Windows. |
| `names.trailing` | Der Name endet mit einem Punkt oder Leerzeichen. Das erlaubt Windows nicht. | The name ends with a dot or a space. Windows does not allow that. |
| `names.control` | Der Name enthält ein unsichtbares Steuerzeichen. | The name contains an invisible control character. |
| `names.rename` | Umbenennen | Rename |
| `names.renameHelp` | Der neue Name gilt auf allen deinen Geräten. | The new name applies on all your devices. |
| `names.cannotCreate` | Das lässt sich hier nicht anlegen, weil an dieser Stelle schon eine Verknüpfung oder Systemdatei liegt. | This cannot be created here because a shortcut or system file is already in its place. |
| `names.notSynced.one` | {count} Eintrag wird nicht synchronisiert | {count} entry is not synced |
| `names.notSynced.other` | {count} Einträge werden nicht synchronisiert | {count} entries are not synced |
| `names.notSynced.short.one` | {count} ausgelassen | {count} skipped |
| `names.notSynced.short.other` | {count} ausgelassen | {count} skipped |
| `names.notSynced.link` | Verknüpfungen und Links werden nicht synchronisiert. | Shortcuts and links are not synced. |
| `names.notSynced.system` | Systemdateien werden nicht synchronisiert. | System files are not synced. |
| `names.ignore` | Ignorieren | Ignore |
| `names.ignoreHelp` | Die Datei bleibt auf deinen anderen Geräten und auf dem Server. | The file stays on your other devices and on the server. |
| `conflict.title` | Dateien in zwei Fassungen | Files in two versions |
| `conflict.keptBoth` | Erledigt. Beide Dateien bleiben, wie sie sind. | Done. Both files stay as they are. |
| `conflict.allDone` | Alles aufgeräumt. | All tidied up. |
| `conflict.compare` | Vergleichen | Compare |
| `conflict.compareTitle` | Fassungen vergleichen | Compare the versions |
| `conflict.compareWith` | Vergleichen mit | Compare with |
| `conflict.compareBack` | Zurück zur Liste | Back to the list |
| `conflict.compareDiff.one` | {count} Zeile unterscheidet sich. | {count} line differs. |
| `conflict.compareDiff.other` | {count} Zeilen unterscheiden sich. | {count} lines differ. |
| `conflict.compareSame` | Beide Fassungen haben denselben Text. | Both versions have the same text. |
| `conflict.compareLineEnds` | Die Fassungen unterscheiden sich nur in den Zeilenenden. | The versions differ only in their line endings. |
| `conflict.compareBom` | Die Fassungen unterscheiden sich nur in einer unsichtbaren Markierung am Dateianfang (BOM). | The versions differ only in an invisible mark at the start of the file (BOM). |
| `conflict.compareBomAndLineEnds` | Die Fassungen unterscheiden sich nur in den Zeilenenden und in einer unsichtbaren Markierung am Dateianfang (BOM). | The versions differ only in their line endings and in an invisible mark at the start of the file (BOM). |
| `conflict.compareInvisible` | Die Texte enthalten unsichtbare Zeichen. Hier stehen sie als Code, etwa U+202E. | The texts contain invisible characters. They are shown here as codes, such as U+202E. |
| `conflict.compareChanged` | Eine Fassung hat sich geändert, seit sie hier angezeigt wurde. Nichts wurde behalten oder gelöscht. Der Vergleich zeigt jetzt den neuen Stand. | A version changed after it was shown here. Nothing was kept or deleted. The comparison now shows the new state. |
| `conflict.compareGone` | Eine der beiden Fassungen gibt es nicht mehr. | One of the two versions is no longer there. |
| `conflict.compareTooLarge` | Eine der Fassungen ist zu groß, um sie hier zu zeigen. Öffne beide, um sie zu vergleichen. | One of the versions is too large to show here. Open both to compare them. |
| `conflict.compareUnsupported` | Diese Fassungen lassen sich hier nicht zeigen. Öffne beide, um sie zu vergleichen. | These versions cannot be shown here. Open both to compare them. |
| `names.title` | Dateien, die hier nicht gespeichert werden können | Files that cannot be stored here |
| `names.newName` | Neuer Name | New name |
| `names.renamed` | Umbenannt in „{name}“. | Renamed to “{name}”. |

### 13.7 Problems

| Key | de | en |
| --- | --- | --- |
| `deletes.title.one` | {count} Datei gelöscht | {count} file deleted |
| `deletes.title.other` | {count} Dateien gelöscht | {count} files deleted |
| `deletes.body.one` | In „{folder}“ wurde {count} Datei gelöscht. Soll sie auch auf deinen anderen Geräten verschwinden? | {count} file was deleted in “{folder}”. Should it disappear from your other devices too? |
| `deletes.body.other` | In „{folder}“ wurden {count} Dateien gelöscht. Sollen sie auch auf deinen anderen Geräten verschwinden? | {count} files were deleted in “{folder}”. Should they disappear from your other devices too? |
| `deletes.sample.one` | und {count} weitere | and {count} more |
| `deletes.sample.other` | und {count} weitere | and {count} more |
| `deletes.list` | Liste ansehen | Show list |
| `deletes.kept.one` | Im Papierkorb bleiben sie {days} Tag lang erhalten. | They stay in the trash for {days} day. |
| `deletes.kept.other` | Im Papierkorb bleiben sie {days} Tage lang erhalten. | They stay in the trash for {days} days. |
| `deletes.restore` | Wiederherstellen | Restore |
| `deletes.confirm` | Ja, löschen | Yes, delete |
| `deletes.restored.one` | {count} Datei ist wieder da. | {count} file is back. |
| `deletes.restored.other` | {count} Dateien sind wieder da. | {count} files are back. |
| `incoming.title.one` | {device} hat {count} Datei in „{folder}“ gelöscht | {device} deleted {count} file in “{folder}” |
| `incoming.title.other` | {device} hat {count} Dateien in „{folder}“ gelöscht | {device} deleted {count} files in “{folder}” |
| `incoming.titleUnknown.one` | Ein anderes Gerät hat {count} Datei in „{folder}“ gelöscht | Another device deleted {count} file in “{folder}” |
| `incoming.titleUnknown.other` | Ein anderes Gerät hat {count} Dateien in „{folder}“ gelöscht | Another device deleted {count} files in “{folder}” |
| `incoming.body` | Hier liegen sie noch. Sollen sie auch hier gelöscht werden? | They are still here. Delete them here too? |
| `incoming.deviceSince` | {device} ist seit {date} in deinem Konto. | {device} has been in your account since {date}. |
| `incoming.restoreHint` | Die Dateien kommen auf allen Geräten zurück. | The files come back on all devices. |
| `incoming.confirm` | Ja, hier löschen | Yes, delete here |
| `incoming.restored.one` | {count} Datei ist wieder da, auf allen Geräten. | {count} file is back on all devices. |
| `incoming.restored.other` | {count} Dateien sind wieder da, auf allen Geräten. | {count} files are back on all devices. |
| `incoming.done.one` | {count} Datei ist jetzt auch hier gelöscht. | {count} file is now deleted here too. |
| `incoming.done.other` | {count} Dateien sind jetzt auch hier gelöscht. | {count} files are now deleted here too. |
| `incoming.ask.one` | {count} Datei in „{folder}“ auch hier löschen? | Delete {count} file in “{folder}” here too? |
| `incoming.ask.other` | {count} Dateien in „{folder}“ auch hier löschen? | Delete {count} files in “{folder}” here too? |
| `incoming.askBody` | Auf diesem Gerät kommen sie in den Papierkorb. | On this device they go to the trash. |
| `missing.title` | „{folder}“ ist nicht mehr da | “{folder}” is gone |
| `missing.body` | {app} hat den Ordner angehalten. Auf dem Server und auf deinen anderen Geräten ist nichts gelöscht. | {app} has paused the folder. Nothing was deleted on the server or on your other devices. |
| `missing.find` | Ordner suchen | Find folder |
| `missing.redownload` | Neu herunterladen | Download again |
| `missing.wrongFolder` | Das ist nicht der Ordner „{folder}“. Wähle den Ordner, in den du ihn verschoben hast. | That is not the folder “{folder}”. Choose the folder you moved it to. |
| `offline.noNetwork` | Offline. Deine Dateien sind hier, Änderungen gehen später raus. | Offline. Your files are here, changes go out later. |
| `offline.server` | Dein Server antwortet gerade nicht. {app} versucht es weiter. | Your server is not answering right now. {app} keeps trying. |
| `offline.serverLong` | Dein Server antwortet seit {since} nicht. Sag dem Betreiber Bescheid. | Your server has not answered since {since}. Let the operator know. |
| `server.identity` | Dein Server weist sich anders aus als sonst. Zu deiner Sicherheit verbindet {app} nicht. Frag den Betreiber, ob er etwas geändert hat. | Your server identifies itself differently than usual. To keep you safe, {app} does not connect. Ask the operator whether they changed something. |
| `server.fix.scan` | Code von einem anderen Gerät scannen | Scan a code from another device |
| `server.fix.scanBody` | Öffne {app} auf einem Gerät, das noch verbindet, und wähle dort Geräte und dann Gerät hinzufügen. Scanne den Code oder füge den Link hier ein. | Open {app} on a device that still connects and choose Devices, then Add device. Scan the code or paste the link here. |
| `server.fix.done` | Verbunden. Alles läuft wieder. | Connected. Everything is running again. |
| `server.fix.compare` | Mit dem Betreiber vergleichen | Compare with the operator |
| `server.fix.compareTitle` | Servernummer vergleichen | Compare the server number |
| `server.fix.compareBody` | Bitte den Betreiber, auf dem Server diesen Befehl auszuführen: {command}. Stimmen alle Zahlen mit diesen hier überein? | Ask the operator to run this command on the server: {command}. Do all the numbers match these? |
| `server.fix.yes` | Ja, gleiche Zahlen, verbinden | Yes, same numbers, connect |
| `server.fix.no` | Nein, nicht verbinden | No, do not connect |
| `server.fix.mismatch` | Dann verbinde nicht. Sag dem Betreiber, dass die Zahlen nicht passen. Deine Dateien hier bleiben, wie sie sind. | Then do not connect. Tell the operator that the numbers do not match. Your files here stay as they are. |
| `server.number.label` | Servernummer | Server number |
| `quota.title` | Dein Speicher auf dem Server ist voll | Your storage on the server is full |
| `quota.body` | Neue Änderungen bleiben auf diesem Gerät, bis wieder Platz ist. Lösch Dateien, die du nicht mehr brauchst, oder frag den Betreiber nach mehr Platz. Frühere Versionen und der Papierkorb zählen nicht mit. | New changes stay on this device until there is room again. Delete files you no longer need, or ask the operator for more space. Earlier versions and the trash do not count. |
| `quotaFull.title` | Dein Speicher auf dem Server ist ganz voll | Your storage on the server is completely full |
| `quotaFull.body` | Auch Löschen geht gerade nicht mehr, weil dafür kein Platz frei ist. Nur der Betreiber kann jetzt Platz schaffen. Schick ihm den Fehlerbericht. Deine Dateien hier bleiben, wie sie sind. | Even deleting does not work right now, because there is no room left for it. Only the operator can make room now. Send them the error report. Your files here stay as they are. |
| `budget.line.one` | {count} Datei wartet, weil heute schon sehr viel hochgeladen wurde. Die Datei geht spätestens morgen raus. | {count} file is waiting because a lot was uploaded today. It goes out by tomorrow at the latest. |
| `budget.line.other` | {count} Dateien warten, weil heute schon sehr viel hochgeladen wurde. Die Dateien gehen spätestens morgen raus. | {count} files are waiting because a lot was uploaded today. They go out by tomorrow at the latest. |
| `notice.retained` | Frühere Versionen belegen auf deinem Server gerade viel Platz. Der Betreiber weiß Bescheid. Du musst nichts tun. | Earlier versions take up a lot of space on your server right now. The operator has been told. You do not need to do anything. |
| `notice.budgetDevice` | „{device}“ hat heute sehr viel hochgeladen. Warst du das nicht, schau unter Geräte nach. | “{device}” uploaded a lot today. If that was not you, check under Devices. |
| `notice.quota` | Dein Speicher auf dem Server ist fast voll. Lösch Dateien, die du nicht mehr brauchst, oder frag den Betreiber nach mehr Platz. | Your storage on the server is almost full. Delete files you no longer need, or ask the operator for more space. |
| `notice.budgetAccount` | Deine Geräte haben heute sehr viel hochgeladen. Weitere Änderungen gehen raus, sobald das Tageslimit deines Servers es zulässt. Warst du das nicht, schau unter Geräte nach. | Your devices uploaded a lot today. Further changes go out as soon as your server’s daily limit allows. If that was not you, check under Devices. |
| `notice.serverDisk` | Auf deinem Server wird der Platz knapp. Neue Änderungen bleiben auf deinen Geräten, bis wieder Platz ist. Der Betreiber weiß Bescheid. | Your server is running out of space. New changes stay on your devices until there is room again. The operator has been told. |
| `notice.minCount.one` | Dein Server hebt frühere Versionen jetzt nur noch {days} Tag auf, auch in Ordnern, die sich selten ändern. Der Betreiber weiß Bescheid. | Your server now keeps earlier versions for {days} day only, also in folders that rarely change. The operator has been told. |
| `notice.minCount.other` | Dein Server hebt frühere Versionen jetzt nur noch {days} Tage auf, auch in Ordnern, die sich selten ändern. Der Betreiber weiß Bescheid. | Your server now keeps earlier versions for {days} days only, also in folders that rarely change. The operator has been told. |
| `serverDisk.title` | Dein Server hat keinen Platz mehr | Your server is out of space |
| `serverDisk.body` | Neue Änderungen bleiben auf diesem Gerät, bis der Server wieder Platz hat. Das kann nur der Betreiber lösen. Sag ihm Bescheid. | New changes stay on this device until the server has room again. Only the operator can fix this. Let them know. |
| `disk.title` | Auf diesem Computer ist der Speicher voll | This computer’s disk is full |
| `disk.body` | {app} lädt weiter herunter, sobald wieder {size} frei sind. | {app} continues downloading once {size} are free again. |
| `disk.open` | Speicher anzeigen | Show storage |
| `older.title` | „{folder}“ ist angehalten | “{folder}” is paused |
| `older.body` | Dein Server zeigt einen älteren Stand, als dieses Gerät schon kannte. Meist hat der Betreiber eine Sicherung zurückgespielt. Deine Dateien hier sind sicher. | Your server shows an older state than this device already knew. Usually the operator has restored a backup. Your files here are safe. |
| `older.resume` | Fortsetzen … | Continue … |
| `older.check` | Jetzt noch mal prüfen | Check again now |
| `older.localOk` | Du kannst in diesem Ordner weiterarbeiten. Deine Änderungen gehen raus, sobald du fortsetzt oder der Server wieder den neueren Stand zeigt. | You can keep working in this folder. Your changes go out once you continue or the server shows the newer state again. |
| `older.compare.title` | Erst mit einem anderen Gerät vergleichen | First compare with another device |
| `older.compare.body` | Öffne {app} auf einem anderen Gerät und wähle beim Ordner „{folder}“ Ordnernummer anzeigen. Stimmen die Zahlen mit diesen hier überein? | Open {app} on another device and choose Show folder number for “{folder}”. Do the numbers match these? |
| `older.compare.yes` | Ja, gleiche Zahlen | Yes, same numbers |
| `older.compare.no` | Nein, sie sind anders | No, they are different |
| `older.noDevice` | Kein anderes Gerät da? | No other device? |
| `older.confirm.title` | „{folder}“ fortsetzen? | Continue “{folder}”? |
| `older.confirm.merge` | Deine Dateien auf diesem Gerät werden mit dem Stand auf dem Server zusammengeführt. Weicht eine Datei ab, bleiben beide Fassungen erhalten. | The files on this device are merged with the state on the server. If a file differs, both versions are kept. |
| `older.confirm.loss` | Frühere Versionen aus der Zeit nach der Sicherung gehen dabei verloren. Was nur in solchen Zwischenständen war, ist danach nicht mehr da. | Earlier versions from the time after the backup are lost. Whatever existed only in those in-between states is gone afterwards. |
| `older.confirm.go` | Fortsetzen | Continue |
| `older.blind.title` | Ohne Vergleich fortsetzen? | Continue without comparing? |
| `older.blind.body` | Ohne zweites Gerät kann {app} nicht prüfen, ob dein Server wirklich nur eine Sicherung zurückgespielt hat. Mach das nur, wenn der Betreiber es dir bestätigt hat. | Without a second device, {app} cannot check whether your server really only restored a backup. Only do this if the operator has confirmed it to you. |
| `older.blind.go` | Ohne Vergleich fortsetzen | Continue without comparing |
| `older.mismatch.title` | Dann setze nicht fort | Then do not continue |
| `older.mismatch.body` | Deine Geräte sehen gerade nicht denselben Stand deines Servers. Sag dem Betreiber Bescheid und schick ihm den Fehlerbericht. Deine Dateien hier bleiben, wie sie sind. | Your devices do not see the same state of your server right now. Let the operator know and send them the error report. Your files here stay as they are. |
| `older.done` | „{folder}“ läuft wieder. | “{folder}” is running again. |
| `older.donePerDevice` | Ist der Ordner auf einem anderen Gerät auch angehalten, bestätige es dort genauso. | If the folder is paused on another device too, confirm there the same way. |
| `freeze.line.one` | Seit {days} Tag nichts Neues von deinen anderen Geräten. Wenn du dort etwas geändert hast, vergleiche die Ordnernummer. | Nothing new from your other devices for {days} day. If you changed something there, compare the folder number. |
| `freeze.line.other` | Seit {days} Tagen nichts Neues von deinen anderen Geräten. Wenn du dort etwas geändert hast, vergleiche die Ordnernummer. | Nothing new from your other devices for {days} days. If you changed something there, compare the folder number. |
| `freeze.short.one` | {days} Tag ohne Neues | No news for {days} day |
| `freeze.short.other` | {days} Tage ohne Neues | No news for {days} days |
| `freeze.compareBody` | Öffne diesen Ordner auf einem anderen Gerät und vergleiche die Zahlen. Sind sie gleich, ist alles in Ordnung. | Open this folder on another device and compare the numbers. If they are the same, everything is fine. |
| `removed.body` | Dieses Gerät wurde von „{device}“ entfernt. Deine Dateien bleiben hier, werden aber nicht mehr synchronisiert. | This device was removed by “{device}”. Your files stay here but no longer sync. |
| `removed.repair` | Wieder koppeln | Pair again |
| `removed.notMe` | Das war ich nicht | That was not me |
| `removed.notMeBody` | Dann hat jemand Zugriff auf eines deiner Geräte. Richte {app} mit deinem Schlüssel neu ein. Dabei werden alle anderen Geräte aus deinem Konto entfernt. | Then someone has access to one of your devices. Set up {app} again with your key. This removes all other devices from your account. |
| `update.body` | {app} braucht ein Update, um weiter zu synchronisieren. | {app} needs an update to keep syncing. |
| `update.now` | Jetzt aktualisieren | Update now |
| `update.bodyManual` | {app} braucht ein Update, um weiter zu synchronisieren. Installiere die neue Version, dann geht es von selbst weiter. | {app} needs an update to keep syncing. Install the new version and it carries on by itself. |
| `update.upToDate` | Es gibt noch keine neuere Version. Versuch es später noch einmal. | There is no newer version yet. Try again later. |
| `update.installed` | Version {version} ist installiert. Starte {app} neu, falls es nicht von selbst neu startet. | Version {version} is installed. Restart {app} if it does not restart by itself. |
| `refused.body` | Dein Server lässt dieses Gerät nicht mehr herein. | Your server no longer lets this device in. |
| `deletes.decide` | Entscheiden | Decide |
| `deletes.done.one` | {count} Datei ist jetzt auch auf deinen anderen Geräten gelöscht. | {count} file is now deleted on your other devices too. |
| `deletes.done.other` | {count} Dateien sind jetzt auch auf deinen anderen Geräten gelöscht. | {count} files are now deleted on your other devices too. |
| `heads.title` | Änderungen von einem entfernten Gerät | Changes from a removed device |
| `heads.body` | In „{folder}“ sind Änderungen von „{device}“ angekommen, obwohl das Gerät nicht mehr zu deinem Konto gehört. | Changes from “{device}” arrived in “{folder}”, although that device no longer belongs to your account. |
| `heads.bodyMany.one` | In „{folder}“ sind Änderungen von {count} Gerät angekommen, das nicht mehr zu deinem Konto gehört. | Changes from {count} device that no longer belongs to your account arrived in “{folder}”. |
| `heads.bodyMany.other` | In „{folder}“ sind Änderungen von {count} Geräten angekommen, die nicht mehr zu deinem Konto gehören. | Changes from {count} devices that no longer belong to your account arrived in “{folder}”. |
| `heads.advice` | Am sichersten machst du sie rückgängig. Bis du dich entscheidest, wartet der Ordner. | Undoing them is the safest choice. Until you decide, the folder waits. |
| `heads.undo` | Ansehen und rückgängig machen | Review and undo |
| `heads.accept` | Übernehmen | Accept |
| `heads.accepted` | Übernommen. „{folder}“ wird wieder synchronisiert. | Accepted. “{folder}” syncs again. |
| `heads.undoLater` | Doch rückgängig machen | Undo after all |
| `removedHeads.title` (notification, backend) | Änderungen des entfernten Geräts „{device}“ in „{folder}“ | Changes from the removed device “{device}” in “{folder}” |
| `server.fix.apply` | Verbinden | Connect |
| `older.stillOlder` | Der Server zeigt noch den älteren Stand. | The server still shows the older state. |

### 13.8 Restore

| Key | de | en |
| --- | --- | --- |
| `restore.title` | Frühere Versionen von „{folder}“ | Earlier versions of “{folder}” |
| `restore.tab.versions` | Versionen | Versions |
| `restore.tab.trash` | Papierkorb | Trash |
| `restore.today` | Heute | Today |
| `restore.yesterday` | Gestern | Yesterday |
| `restore.entry` | {time} {device} | {time} {device} |
| `restore.entry.changed.one` | {count} Datei geändert | {count} file changed |
| `restore.entry.changed.other` | {count} Dateien geändert | {count} files changed |
| `restore.entry.added.one` | {count} Datei neu | {count} new file |
| `restore.entry.added.other` | {count} Dateien neu | {count} new files |
| `restore.entry.deleted.one` | {count} Datei gelöscht | {count} file deleted |
| `restore.entry.deleted.other` | {count} Dateien gelöscht | {count} files deleted |
| `restore.stateOf` | Stand von {when} | State of {when} |
| `restore.diff` | Gegenüber jetzt: {changed}, {missing} | Compared to now: {changed}, {missing} |
| `restore.diffSingle` | Gegenüber jetzt: {part} | Compared to now: {part} |
| `restore.diff.changed.one` | {count} Datei anders | {count} file different |
| `restore.diff.changed.other` | {count} Dateien anders | {count} files different |
| `restore.diff.missing.one` | {count} Datei fehlt jetzt | {count} file missing now |
| `restore.diff.missing.other` | {count} Dateien fehlen jetzt | {count} files missing now |
| `restore.onlyDiff` | Nur Unterschiede | Only differences |
| `restore.file.different` | anders | different |
| `restore.file.missing` | fehlt jetzt | missing now |
| `restore.file.newer` | neu seitdem | new since |
| `restore.file.restore` | Wiederherstellen | Restore |
| `restore.file.copy` | Als Kopie speichern | Save as copy |
| `restore.file.history` | Alle Versionen dieser Datei | All versions of this file |
| `restore.file.done` | Wiederhergestellt. Die vorherige Fassung ist unter Frühere Versionen. | Restored. The previous version is under Earlier versions. |
| `restore.file.doneRenamed` | Wiederhergestellt als „{name}“, weil der Name schon vergeben war. | Restored as “{name}” because the name was taken. |
| `restore.file.waiting` | Wartet | Waiting |
| `restore.waitBudget` | Wartet: Heute wurde schon sehr viel hochgeladen. Das Wiederherstellen läuft von selbst, spätestens morgen. | Waiting: a lot was uploaded today already. The restore runs by itself, by tomorrow at the latest. |
| `restore.noSpace` | Dafür ist auf deinem Server kein Platz. Lösch Dateien, die du nicht mehr brauchst, oder frag den Betreiber nach mehr Platz. Es wurde nichts verändert. | There is no room for this on your server. Delete files you no longer need, or ask the operator for more space. Nothing was changed. |
| `restore.expired` | Diese Version ist nicht mehr verfügbar. Es wurde nichts verändert. | This version is no longer available. Nothing was changed. |
| `restore.expiredOlder.one` | {count} ältere Version ist nicht mehr verfügbar | {count} older version is no longer available |
| `restore.expiredOlder.other` | {count} ältere Versionen sind nicht mehr verfügbar | {count} older versions are no longer available |
| `restore.reanchored` | Hier hat dein Server einen älteren Stand zurückgespielt. Zwischenstände von davor fehlen. | Here your server went back to an older state. Some in-between versions from before are missing. |
| `restore.fileWord` | wiederhergestellt | restored |
| `restore.beforeDevice.device` | Gerät | Device |
| `restore.beforeDevice.from` | ab | from |
| `restore.beforeDevice.advice` | Entferne dieses Gerät zuerst, sonst ändert es die Dateien gleich wieder. | Remove this device first, or it will change the files again right away. |
| `restore.folder` | Ganzen Ordner auf diesen Stand zurücksetzen | Reset the whole folder to this state |
| `restore.folder.confirm` | Zurücksetzen | Reset |
| `restore.folder.ask` (backend) | „{folder}“ auf allen Geräten auf diesen Stand zurücksetzen? | Reset “{folder}” to this state on all devices? |
| `restore.folder.askGone.one` (backend) | Dabei verschwindet {count} Datei, die es damals noch nicht gab. | {count} file that did not exist then will disappear. |
| `restore.folder.askGone.other` (backend) | Dabei verschwinden {count} Dateien, die es damals noch nicht gab. | {count} files that did not exist then will disappear. |
| `restore.folder.askNoneGone` (backend) | Dabei verschwindet keine Datei. | No file will disappear. |
| `restore.folder.askBody` (backend) | Geänderte Dateien bekommen ihren damaligen Inhalt. Der jetzige Stand bleibt als Version erhalten, du kannst das also rückgängig machen. | Changed files get their content from then. The current state stays as a version, so you can undo this. |
| `restore.folder.done` | „{folder}“ ist auf dem Stand von {when}. | “{folder}” is back to the state of {when}. |
| `restore.retention.one` | Versionen bleiben {days} Tag erhalten. Das legt dein Server fest. | Versions are kept for {days} day. Your server sets this. |
| `restore.retention.other` | Versionen bleiben {days} Tage erhalten. Das legt dein Server fest. | Versions are kept for {days} days. Your server sets this. |
| `restore.otherVersion` | Andere Version wählen | Choose another version |
| `restore.beforeDevice` | Stand vor Änderungen von … | State before changes from … |
| `restore.beforeDeviceEntry` | Vor den Änderungen von „{device}“ | Before the changes from “{device}” |
| `restore.beforeDevice.finding` | Wird gesucht … | Searching … |
| `trash.title` | Papierkorb von „{folder}“ | Trash of “{folder}” |
| `trash.search` | Suchen | Search |
| `trash.deleted` | gelöscht {when}, {device} | deleted {when}, {device} |
| `trash.restore` | Wiederherstellen | Restore |
| `trash.restored.one` | {count} Datei wiederhergestellt | {count} file restored |
| `trash.restored.other` | {count} Dateien wiederhergestellt | {count} files restored |
| `trash.info.one` | Gelöschte Dateien bleiben {days} Tag, dann entfernt dein Server sie. Endgültig löschen kann nur der Betreiber. | Deleted files stay for {days} day, then your server removes them. Only the operator can delete them for good. |
| `trash.info.other` | Gelöschte Dateien bleiben {days} Tage, dann entfernt dein Server sie. Endgültig löschen kann nur der Betreiber. | Deleted files stay for {days} days, then your server removes them. Only the operator can delete them for good. |
| `trash.empty` | Der Papierkorb ist leer. | The trash is empty. |
| `suspect.title` | Auf „{device}“ wurden sehr viele Dateien verändert | Very many files were changed on “{device}” |
| `suspect.body.one` | Das kann ein Schadprogramm sein. Der Stand davor ist gesichert und bleibt mindestens {days} Tag erhalten. | This may be malware. The state before is saved and kept for at least {days} day. |
| `suspect.body.other` | Das kann ein Schadprogramm sein. Der Stand davor ist gesichert und bleibt mindestens {days} Tage erhalten. | This may be malware. The state before is saved and kept for at least {days} days. |
| `suspect.what` | Was jetzt? | What now? |
| `suspect.me` | Das war ich | That was me |
| `suspect.meDone` | Ausgeblendet auf diesem Gerät. Auf deinen anderen Geräten siehst du den Hinweis noch. | Hidden on this device. Your other devices still show the notice. |
| `suspect.step1` | Trenne „{device}“ vom Netz oder entferne es hier. | Disconnect “{device}” from the network or remove it here. |
| `suspect.step2` | Prüfe das Gerät mit deinem Virenschutz. | Check that device with your antivirus. |
| `suspect.step3` | Hol den Stand von davor zurück. | Bring back the state from before. |
| `suspect.view` | Stand vor den Änderungen ansehen | View the state before the changes |
| `suspect.titleFolder` | In „{folder}“ wurden sehr viele Dateien verändert | Very many files were changed in “{folder}” |
| `suspect.lapsed` | Die längere Aufbewahrung ist vorzeitig zu Ende, weil auf deinem Server der Platz dafür voll ist. Hol den Stand bald zurück, wenn du ihn brauchst. | The longer hold ended early because the space for it on your server is full. Bring the state back soon if you need it. |
| `suspect.step1Unknown` | Schau unter Geräte nach, welches Gerät das war, und trenne es vom Netz oder entferne es. | Check under Devices which device it was, then disconnect it from the network or remove it. |
| `suspect.devices` | Geräte ansehen | View devices |
| `suspect.step3Elsewhere` | Hol den Stand von davor auf einem Gerät zurück, auf dem „{folder}“ synchronisiert wird. | Bring back the state from before on a device that syncs “{folder}”. |
| `restore.list` | Versionen, neueste zuerst | Versions, newest first |
| `restore.whenToday` | heute, {time} | today, {time} |
| `restore.whenYesterday` | gestern, {time} | yesterday, {time} |
| `restore.whenDate` | {date}, {time} | {date}, {time} |
| `restore.diffNone` | Gegenüber jetzt: keine Unterschiede | Compared to now: no differences |
| `restore.file.historyOf` | Nur Versionen von „{name}“ | Only versions of “{name}” |
| `restore.file.historyAll` | Alle Versionen zeigen | Show all versions |
| `restore.file.copied` | Gespeichert als „{name}“. | Saved as “{name}”. |
| `restore.none` | Noch keine früheren Versionen. | No earlier versions yet. |
| `restore.noDiff` | Keine Unterschiede zu jetzt. | No differences to now. |
| `restore.beforeDevice.find` | Stand suchen | Find state |
| `restore.beforeDevice.none` | In dieser Zeit hat das Gerät hier nichts geändert. | That device changed nothing here in that time. |
| `trash.restoreSelected.one` | {count} Datei wiederherstellen | Restore {count} file |
| `trash.restoreSelected.other` | {count} Dateien wiederherstellen | Restore {count} files |
| `trash.select` | „{name}“ auswählen | Select “{name}” |
| `trash.noMatch` | Nichts gefunden für „{query}“. | Nothing found for “{query}”. |
| `folder.menu.changes` | Letzte Änderungen | Recent changes |
| `restore.tab.changes` | Änderungen | Changes |
| `changes.title` | Letzte Änderungen in „{folder}“ | Recent changes in “{folder}” |
| `changes.list` | Änderungen, neueste zuerst | Changes, newest first |
| `changes.added` | neu | new |
| `changes.changed` | geändert | changed |
| `changes.deleted` | gelöscht | deleted |
| `changes.renamed` | umbenannt, vorher „{name}“ | renamed, was “{name}” |
| `changes.moved` | verschoben, vorher in {dir} | moved, was in {dir} |
| `changes.movedFromTop` | verschoben, vorher ganz oben | moved, was at the top |
| `changes.movedRenamed` | verschoben und umbenannt, vorher „{name}“ in {dir} | moved and renamed, was “{name}” in {dir} |
| `changes.movedRenamedFromTop` | verschoben und umbenannt, vorher „{name}“ ganz oben | moved and renamed, was “{name}” at the top |
| `changes.line` | {what} · {when} · {device} | {what} · {when} · {device} |
| `changes.unknownDevice` | unbekanntes Gerät | unknown device |
| `changes.earlier` | Frühere Fassung | Earlier version |
| `changes.earlierOf` | Frühere Fassung von „{name}“ | Earlier version of “{name}” |
| `changes.restoreOf` | „{name}“ wiederherstellen | Restore “{name}” |
| `changes.isBack` | wieder da | back again |
| `changes.more` | Ältere Änderungen laden | Load older changes |
| `changes.loadingMore` | Wird geladen … | Loading … |
| `changes.empty` | Noch keine Änderungen. | No changes yet. |
| `changes.shown.one` | {count} Änderung angezeigt | {count} change shown |
| `changes.shown.other` | {count} Änderungen angezeigt | {count} changes shown |

### 13.9 Devices

| Key | de | en |
| --- | --- | --- |
| `devices.title` | Deine Geräte | Your devices |
| `devices.add` | Gerät hinzufügen | Add device |
| `devices.this` | Dieses Gerät | This device |
| `devices.lastSeen` | zuletzt {when} | last seen {when} |
| `devices.lastSeenRecent` | zuletzt in der letzten Stunde | last seen within the past hour |
| `devices.since` | seit {date} | since {date} |
| `devices.stale` | Lange nicht gesehen. Entferne es, wenn du es nicht mehr hast. | Not seen for a long time. Remove it if you no longer have it. |
| `devices.rename` | Umbenennen | Rename |
| `devices.showSafety` | Sicherheitsnummer anzeigen | Show safety number |
| `devices.remove` | Entfernen | Remove |
| `devices.remove.title` | „{device}“ entfernen? | Remove “{device}”? |
| `devices.remove.body` | Danach kann dieses Gerät nichts mehr synchronisieren und keine neuen Dateien mehr lesen. Was schon darauf liegt, bleibt dort: {app} kann auf einem anderen Gerät nichts aus der Ferne löschen. | After that, this device can no longer sync or read new files. What is already on it stays there: {app} cannot delete anything remotely. |
| `devices.remove.lost` | Verloren oder gestohlen? Dann entferne es jetzt. | Lost or stolen? Then remove it now. |
| `devices.name.lookAlike` | Es gibt schon ein Gerät, das so heißt. | There is already a device with this name. |
| `devices.lookAlike.question` (backend) | „{name}“ sieht aus wie „{device}“, ein anderes Gerät in deinem Konto. Trotzdem so nennen? | “{name}” looks like “{device}”, another device in your account. Use this name anyway? |
| `devices.lookAlike.yes` (backend) | Trotzdem so nennen | Use it anyway |
| `devices.removed` | „{device}“ wurde entfernt. | “{device}” was removed. |
| `devices.removedBy` | „{device}“ wurde von „{by}“ entfernt. | “{device}” was removed by “{by}”. |
| `devices.addedBy` | „{device}“ wurde hinzugefügt. | “{device}” was added. |
| `devices.disconnect` | Dieses Gerät trennen | Disconnect this device |
| `devices.disconnect.body` | Deine Dateien bleiben in den Ordnern, werden aber nicht mehr synchronisiert. Du kannst das Gerät später wieder koppeln. | Your files stay in the folders but no longer sync. You can pair this device again later. |
| `devices.lastOne` | Das ist dein einziges Gerät. Ohne Gerät kommst du nur noch mit deinem Schlüssel an deine Dateien. | This is your only device. Without a device, only your key can get you to your files. |
| `devices.lastOne.confirm` | Trotzdem trennen | Disconnect anyway |
| `devices.recovery` | Dein Schlüssel | Your key |
| `devices.recovery.created` | erstellt am {date} | created on {date} |
| `devices.recovery.renew` | Neu erzeugen | Create new |
| `devices.recovery.renewBody` | Der neue Schlüssel ersetzt den alten. Der alte funktioniert danach nicht mehr. Wirf ihn weg. | The new key replaces the old one. The old one stops working. Throw it away. |
| `devices.rename.title` | „{device}“ umbenennen | Rename “{device}” |
| `devices.rename.label` | Name | Name |
| `devices.safety.title` | Sicherheitsnummer von „{device}“ | Safety number of “{device}” |
| `devices.safety.body` | Auf dem Gerät selbst steht dieselbe Zahlenreihe unter Geräte, Dieses Gerät. | The device itself shows the same numbers under Devices, This device. |
| `devices.recovery.renewed` | Der neue Schlüssel gilt. Der alte funktioniert nicht mehr. | The new key is active. The old one no longer works. |
| `renewKey.notSaved.title` | Sichere deinen Schlüssel | Save your key |
| `renewKey.notSaved.body` | Dein neuer Schlüssel wurde noch nicht gesichert. Erstelle einen neuen und speichere ihn. | Your new key has not been saved yet. Create a new one and save it. |
| `renewKey.serverChanged.title` | Neuer Schlüssel nötig | New key needed |
| `renewKey.serverChanged.body` | Dein Server hat sich geändert. Dein bisheriger Schlüssel passt nicht mehr dazu. Erstelle einen neuen. | Your server has changed. Your current key no longer matches it. Create a new one. |
| `recoveryReminder.oldSheet.title` | Neuer Schlüssel empfohlen | A new key is recommended |
| `recoveryReminder.oldSheet.body` | Dein Schlüssel ist von einer älteren Version von {app}. Ein neuer schützt dich besser, weil er auch festhält, zu welchem Server er gehört. | Your key is from an older version of {app}. A new one protects you better because it also records which server it belongs to. |
| `recoveryReminder.periodic.title` | Hast du deinen Schlüssel noch? | Do you still have your key? |
| `recoveryReminder.periodic.body` | Ohne Gerät holt nur er deine Dateien zurück. Ist er weg oder hat ihn jemand gesehen, erstelle einen neuen. | Without a device, only this key brings your files back. If it is lost or someone has seen it, create a new one. |
| `recoveryReminder.keep` | Ich habe ihn noch | I still have it |
| `recoveryReminder.print` | Neu erstellen | Create new one |
| `recoveryReminder.kept` | Danke. Bewahre ihn weiter sicher auf. | Thanks. Keep it somewhere safe. |

### 13.10 Settings

| Key | de | en |
| --- | --- | --- |
| `settings.title` | Einstellungen | Settings |
| `settings.autostart` | Beim Anmelden starten | Start at sign-in |
| `settings.autostartHelp` | Dann bleiben deine Ordner aktuell, ohne dass du daran denken musst. | Keeps your folders up to date without you having to think of it. |
| `settings.showTraffic` | Netzwerkanzeige in der Kopfzeile | Network activity in the header |
| `settings.language` | Sprache | Language |
| `settings.languageSystem` | Wie das System | Same as system |
| `settings.location` | Ort für neue Ordner | Place for new folders |
| `settings.locationHelp` | Hier legt {app} die Ordner an, die du aus deinem Konto auf dieses Gerät holst. Bestehende Ordner bleiben, wo sie sind. | {app} puts the folders you bring from your account to this device here. Existing folders stay where they are. |
| `settings.locationChange` | Ändern … | Change … |
| `settings.locationReset` | Zurücksetzen | Reset |
| `settings.locationUnreachable` | „{path}“ ist gerade nicht erreichbar. Bis es wieder da ist, legt {app} neue Ordner in „{fallback}“ an. | “{path}” cannot be reached right now. Until it is back, {app} puts new folders in “{fallback}”. |
| `settings.locationRefused` | „{path}“ geht nicht mehr, etwa weil es jetzt in einem synchronisierten Ordner liegt. Bis du einen anderen Ort wählst, legt {app} neue Ordner in „{fallback}“ an. | “{path}” no longer works, for example because it is now inside a synced folder. Until you choose another place, {app} puts new folders in “{fallback}”. |
| `settings.locationNested` | Dieser Ort liegt in deinem Ordner „{folder}“. Neue Ordner dürfen nicht in einem synchronisierten Ordner liegen. Wähle einen Ort außerhalb. | This place is inside your folder “{folder}”. New folders cannot go inside a synced folder. Choose a place outside it. |
| `settings.account` | Konto | Account |
| `settings.general` | Allgemein | General |
| `settings.serverLabel` | Server | Server |
| `settings.storageLabel` | Speicherplatz | Storage |
| `settings.storageValue` | {used} von {quota} belegt | {used} of {quota} used |
| `settings.keptFor.one` | {days} Tag aufbewahrt | Kept for {days} day |
| `settings.keptFor.other` | {days} Tage aufbewahrt | Kept for {days} days |
| `settings.problems` | Bei Problemen | Troubleshooting |
| `settings.family` | Hangar-Familie | Hangar family |
| `family.hangar` | Hangar | Hangar |
| `family.hangarNote` | Hangar Note | Hangar Note |
| `family.hangar.line` | Lass KI-Coding-Agenten Seite an Seite arbeiten, als ein Team. | Run AI coding agents side by side, as one team. |
| `family.hangarNote.line` | Deine Hangar-Notizen in einer eigenen App und auf deinem Desktop. | Your Hangar notes, in their own app and on your desktop. |
| `family.open` | Öffnen | Open |
| `family.learnMore` | Mehr erfahren | Learn more |
| `family.openApp` | {name} öffnen | Open {name} |
| `family.learnMoreApp` | Mehr erfahren über {name} | Learn more about {name} |
| `settings.version` | Version {version} | Version {version} |
| `settings.saveReport` | Fehlerbericht speichern | Save error report |
| `settings.report` | Fehlerbericht | Error report |
| `settings.reportButton` | Speichern … | Save … |
| `settings.reportHelp` | Enthält Versionen, Zustände und Fehlercodes. Keine Dateinamen, keine Inhalte, keine Schlüssel. | Contains versions, states and error codes. No file names, no contents, no keys. |
| `settings.localNote` | Deine Dateien liegen auf diesem Computer unverschlüsselt. Schalte die Laufwerksverschlüsselung deines Systems ein. | Your files are stored unencrypted on this computer. Turn on your system’s drive encryption. |
| `settings.serverNote` | Auf dem Server sind deine Dateien verschlüsselt. Der Betreiber sieht weder Namen noch Inhalte. | On the server your files are encrypted. The operator sees neither names nor contents. |
| `settings.reportPreview` | Das steht im Fehlerbericht | What the error report contains |
| `reset.action` | Dieses Gerät zurücksetzen | Reset this device |
| `reset.button` | Zurücksetzen | Reset |
| `reset.help` | Für einen Neuanfang: {app} vergisst dein Konto auf diesem Gerät. Deine Dateien bleiben hier. | To start over: {app} forgets your account on this device. Your files stay here. |
| `reset.question` | Dieses Gerät wirklich zurücksetzen? | Really reset this device? |
| `reset.body` | {app} hört hier auf zu synchronisieren und vergisst das Konto. Danach kannst du ein neues Konto einrichten oder dieses Gerät wieder hinzufügen. | {app} stops syncing here and forgets the account. Afterwards you can set up a new account or add this device again. |
| `reset.confirm` | Zurücksetzen | Reset |
| `help.title` | Hilfe | Help |
| `help.body` | {app} hält deine Ordner auf allen deinen Geräten gleich. Wenn etwas deine Entscheidung braucht, steht es oben im Fenster. | {app} keeps your folders the same on all your devices. When something needs your decision, it shows at the top of the window. |
| `help.keys` | Tastenkürzel | Keyboard shortcuts |
| `help.key.help` | Diese Hilfe öffnen | Open this help |
| `help.key.settings` | Einstellungen öffnen | Open settings |
| `help.key.devices` | Geräte öffnen | Open devices |
| `help.key.close` | Dialog schließen | Close a dialog |
| `help.key.menu` | Aktionen einer Zeile öffnen | Open the actions of a row |
| `keys.ctrl` | Strg | Ctrl |
| `keys.shift` | Umschalt | Shift |
| `keys.alt` | Alt | Alt |
| `keys.escape` | Esc | Esc |

### 13.11 Error texts

Each says what happened and what to do; the technical cause goes into the error report.

| Key | de | en |
| --- | --- | --- |
| `error.invite.notALink` | Das ist kein Einladungslink. Er beginnt mit https:// und enthält ein #. | That is not an invite link. It starts with https:// and contains a #. |
| `error.invite.used` | Diese Einladung wurde schon benutzt. Bitte den Betreiber um eine neue. Auf deinem eigenen Server steht sie in der Datei invite-link.txt. | This invite has already been used. Ask the operator for a new one. On your own server it is in the file invite-link.txt. |
| `error.invite.expired` | Diese Einladung ist abgelaufen. Bitte den Betreiber um eine neue. Auf deinem eigenen Server steht sie in der Datei invite-link.txt. | This invite has expired. Ask the operator for a new one. On your own server it is in the file invite-link.txt. |
| `error.invite.unreachable` | Der Server aus dem Link antwortet nicht. Prüfe deine Internetverbindung oder frag den Betreiber. | The server in the link does not answer. Check your internet connection or ask the operator. |
| `error.insecure` | Dieser Server ist nicht verschlüsselt erreichbar, und {app} verbindet sich nur über https. Bitte den Betreiber deines Servers, https einzurichten. | This server cannot be reached securely, and {app} only connects over https. Ask the person who runs your server to set up https. |
| `error.pair.notALink` | Das ist kein Kopplungslink. Kopiere ihn auf dem anderen Gerät unter Geräte und dann Gerät hinzufügen. | That is not a pairing link. Copy it on the other device under Devices, then Add device. |
| `error.link.damaged` | Der Link ist unvollständig. Kopiere ihn noch einmal ganz. | The link is incomplete. Copy all of it again. |
| `error.recover.notALink` | Das ist nicht der Link aus deiner Schlüsseldatei. Er beginnt mit hangar-drive://recover#. | That is not the link from your key file. It starts with hangar-drive://recover#. |
| `error.recover.noKey` | In dieser Datei steht kein Schlüssel. Öffne die Datei, die du mit deinem Schlüssel gespeichert hast. | There is no key in this file. Open the file you saved with your key. |
| `error.pair.expired` | Dieser Code ist abgelaufen oder wurde schon benutzt. Erzeuge auf dem anderen Gerät einen neuen. | This code has expired or was already used. Create a new one on the other device. |
| `error.pair.typo` | Im Code ist ein Tippfehler. Vergleiche ihn Zeichen für Zeichen. | There is a typo in the code. Compare it character by character. |
| `error.pair.declined` | Das andere Gerät hat abgelehnt. Starte noch mal, wenn das ein Versehen war. | The other device declined. Start again if that was a mistake. |
| `error.pair.tooMany` | Zu viele Versuche. Warte ein paar Minuten und versuch es dann noch mal. | Too many attempts. Wait a few minutes, then try again. |
| `error.server.otherAccount` | Dieser Code gehört zu einem anderen Konto. Nimm einen Code von einem deiner eigenen Geräte. | This code belongs to a different account. Use a code from one of your own devices. |
| `error.recovery.typo` | Im Schlüssel ist ein Tippfehler. Vergleiche ihn Gruppe für Gruppe. | There is a typo in the key. Compare it group by group. |
| `error.recovery.unknown` | Zu diesem Schlüssel gibt es auf diesem Server kein Konto. Prüfe Adresse und Schlüssel. | There is no account for this key on this server. Check the address and the key. |
| `error.recovery.badAddress` | Das ist keine Serveradresse. Richtig ist zum Beispiel: drive.example.com | That is not a server address. It looks like this, for example: drive.example.com |
| `error.recovery.serverTooOld` | Dieser Server muss zuerst aktualisiert werden. Frag den Betreiber, oder öffne deine gespeicherte Datei. | This server has to be updated first. Ask the operator, or open your saved file. |
| `error.recovery.needsFile` | Bei diesem Server reicht der Schlüssel allein nicht. Öffne die Datei, die du mit deinem Schlüssel gespeichert hast. | For this server the key alone is not enough. Open the file you saved with your key. |
| `error.recovery.wrongSheet` | Die Datei oder der Link passt nicht zu deinem Schlüssel. Nimm beides aus derselben Datei. Hat dir jemand die Datei oder den Link geschickt, nutze sie nicht. | The file or the link does not match your key. Take both from the same file. If someone sent you the file or the link, do not use it. |
| `error.recovery.wrongServer` | Dieser Schlüssel passt nicht zu dieser Adresse. Prüfe die Adresse. Ist dein Server umgezogen, frag den Betreiber. | This key does not match this address. Check the address. If your server has moved, ask the operator. |
| `error.recovery.used` | Dieser Schlüssel wurde durch einen neueren ersetzt. Nimm den neueren. | This key was replaced by a newer one. Use the newer one. |
| `error.recovery.otherApp` | Das ist ein Schlüssel für Hangar. Hier gehört der Schlüssel für {app} hin. | That is a key for Hangar. This needs the key for {app}. |
| `error.recovery.savedInSync` | Speichere den Schlüssel nicht in einem synchronisierten Ordner, sonst liegt er neben den Dateien, die er öffnet. Wähle einen anderen Ort. | Do not save the key in a synced folder, or it sits next to the files it opens. Choose another place. |
| `error.recovery.savedInCloud` | Dieser Ordner wird mit einer Cloud synchronisiert. Speichere den Schlüssel lieber an einem Ort, der nur auf diesem Gerät liegt, zum Beispiel in „Downloads“ oder auf einem USB-Stick. | This folder syncs with a cloud. Better save the key somewhere that stays on this device only, for example in “Downloads” or on a USB stick. |
| `error.folder.network` | Netzlaufwerke gehen nicht. Wähle einen Ordner auf diesem Computer. | Network drives do not work. Choose a folder on this computer. |
| `error.folder.root` | Ein ganzes Laufwerk geht nicht. Wähle einen Ordner darauf. | A whole drive does not work. Choose a folder on it. |
| `error.folder.system` | Dieser Ordner gehört zum System. Wähle einen eigenen Ordner. | This folder belongs to the system. Choose a folder of your own. |
| `error.folder.nested` | Dieser Ordner liegt in „{folder}“ oder enthält ihn. Wähle einen Ordner daneben. | This folder is inside “{folder}” or contains it. Choose a folder next to it. |
| `error.folder.noAccess` | {app} darf in diesen Ordner nicht schreiben. Wähle einen anderen. | {app} is not allowed to write to this folder. Choose another one. |
| `error.rename.invalid` | Auch dieser Name geht unter Windows nicht. Probier einen anderen. | This name does not work on Windows either. Try another one. |
| `error.rename.exists` | Eine Datei mit diesem Namen gibt es dort schon. Wähl einen anderen Namen. | A file with this name already exists there. Choose another name. |
| `error.restore.failed` | Das Wiederherstellen hat nicht geklappt. Prüfe die Verbindung und versuch es noch mal. Es wurde nichts verändert. | Restoring did not work. Check the connection and try again. Nothing was changed. |
| `error.locked` | {name} ist gerade in einem anderen Programm geöffnet. {app} versucht es gleich wieder. | {name} is open in another program right now. {app} will try again shortly. |
| `error.lockedFile` | Eine Datei ist gerade in einem anderen Programm geöffnet. Schließ sie und versuch es noch mal. | A file is open in another program right now. Close it and try again. |
| `error.busy` | Gerade beschäftigt. Versuch es gleich noch mal. | Busy right now. Try again in a moment. |
| `error.unexpected` | Etwas ist schiefgegangen. Deine Dateien sind nicht betroffen. Versuch es noch mal. Klappt es wieder nicht, speichere unter Einstellungen einen Fehlerbericht. | Something went wrong. Your files are not affected. Try again. If it keeps happening, save an error report under Settings. |
| `error.unexpectedSetup` | Etwas ist schiefgegangen. Versuch es noch mal. | Something went wrong. Try again. |
| `error.server.unreachable` | Der Server antwortet nicht. Prüfe deine Internetverbindung oder frag den Betreiber. | The server does not answer. Check your internet connection or ask the operator. |
| `error.rename.empty` | Gib einen Namen ein. | Enter a name. |
| `error.notReady` | Das kann diese Version von {app} noch nicht. Installiere Updates, sobald sie angeboten werden. | This version of {app} cannot do that yet. Install updates when they are offered. |

## 14. Open questions

All seven were decided on 2026-11-26; see "Decisions on the open questions" at the end. Items 2
and 3 now follow the rules of [[0001-foundation]] sections 4 and 6.

1. **Conflict file name language** (7.1): localize the word "conflict" per creating device, which
   needs an ADR amendment, or keep the English word everywhere.
2. **Pin rotation** for self-signed servers (8.3).
3. **Recovery from a legitimately restored server backup** (8.6).
4. **Deleting a folder everywhere** (6.3) is one row menu item away. Should it need a second
   step (typing the folder name), or is the {days} day way back enough?
5. **Re-encrypt after device removal** [ADR 4] has no UI in this concept. Proposal: leave it out
   of version 1, or offer it later as a folder action for the stolen device case.
6. **Metered networks**: pause large uploads automatically on metered connections, without a
   setting?
7. **Explorer integration** (navigation pane, context menu, overlay icons): which of these are
   feasible without package identity (marked unverified above).

## 15. Handover

**To the sync core and protocol (Backend):**

- Invite redemption only after the recovery code check, atomic with the first device entry and
  the recovery device (4.2.1).
- `hangar-drive://join` and `hangar-drive://pair` link handlers; a static `/join` page on the
  server that never sends the fragment to the server.
- ~~Account lookup by the recovery device's public key~~: decided otherwise, the account ID
  travels in the sheet's link (4.4). The app shell needs `inspectLink`, `acceptRemovedHeads`,
  the sheet document for printing and saving, and the `openLink` and `removedHeads` events,
  holding a start link until the window listens (`src/backend/types.ts`).
- A distinct version byte for Drive recovery codes, proposal prefix `D` (4.2 step 2).
- Per-account used storage, quota and retention days readable by the client (6.3, 9.1).
- What the timeline needs per commit (9.1): the writing device (from the signed commit body), the
  server time (kept until the tree expires, [ADR 5]), the counts of changed, added and deleted
  files, which the client computes by comparing the commit's tree with its first parent's,
  because a commit has no encrypted part [ADR 4 "Re-anchor mark"], and a fast "tree at commit"
  query.
- The anomaly pin as an event with the suspect device and the first commit of the burst (9.4).
  "Das war ich" is stored only on this device [ADR 5 "No shared dismissal"].
- The join of [ADR 3 "Joining a non-empty local folder"], plus a quick count of the local files
  before it starts (6.5).
- The re-anchor of [ADR 4] as a sync core flow with the confirmation from the UI, and the
  re-anchor bit of the commit `flags` [ADR 4 "Re-anchor mark"] read for the timeline (8.6, 9.1).
- The folder number of the server's current head on a paused device, and of the frontier on a
  running one after one check with the server, behind one call (8.6).
- The exact server CLI command that prints the server key number, passed to the UI as
  `{command}` (8.3).
- Which pending files wait for the upload budget, so the status can count them (6.1, 8.4); a
  pending restore job that runs once the budget allows and can be cancelled (9.1).
- Telling a refused delete at full headroom apart from a refused upload at full quota (8.4).
- Feed `notice` kinds with the parameters the texts need: device for a budget notice, days for
  the minimum count cap (8.4).
- A "last seen" time per device (10.1).
- Recycle bin for incoming deletions (8.1).
- Hysteresis and state aggregation for the tray (6.1) belong in the domain layer as an explicit
  state enum with transitions and tests [project rules], not in React.

**To `hangar-security`:** the recovery file save rules (4.2 step 2), the clipboard clearing, the
error report content (no names, no keys), the typed pairing path (4.3), which must always force
the safety number comparison, the optional comparison on the link and QR path (section 5), the
1 s arm delay on every confirm button of a number check (5, 8.3, 8.6), and the wording of the
re-anchor without comparison (8.6).

**To `hangar-frontend`:** the remaining ten languages for every key in section 13, with every
plural category each language reports (section 13, "Plural forms"), and the `--warn` on
`--panel` contrast fix in light mode (section 12).

## Decisions on the open questions (2026-11-26)

Taken by the lead agent so that building can start; each one can be revisited.

1. **Conflict copy name:** localized per device. The merging device writes the word in its own
   UI language (`Konflikt` in German, `conflict` in English), because the name is only a label for
   people and the protocol never parses it. The ADR's English pattern is the fallback.
2. **Renewed self-signed certificate:** follows [ADR 6 "Pin rotation"]. On a pin mismatch the
   device ends the connection before it sends anything, keeps working locally and shows "Dein
   Server weist sich anders aus als sonst" (8.3). It takes a new pin from exactly two sources:
   the code or link of one of its own devices that already trusts the new key (it then takes
   only the server address and the pin and does not pair), or a confirmed comparison of the
   server number with the output of the server CLI, with the confirm button held back for 1 s.
   There is no button to accept the new key, and the server number is shown as a row of numbers. A
   server with a public certificate, for example from Let's Encrypt, needs none of this.
3. **Operator restored an older server backup:** follows [ADR 4 "Re-anchor"]. The folder stays
   paused until the person confirms on this device, after comparing the folder number with
   another device, or, without one, explicitly without comparing. Different numbers end the flow
   with "Dann setze nicht fort". The device then merges its local state with the server's state
   by the normal rules, so differing files become two versions, and the versions between the
   restored backup and what the device knew are lost from the history, which the dialog and the
   timeline say. Every affected device confirms for itself (8.6).
4. **Delete a folder on all devices:** one confirmation dialog that names the folder and says how
   long it can be restored. No second confirmation: the retention window is the safety net, and a
   second dialog teaches people to click through.
5. **Re-encrypt after removing a device:** not in version 1, no UI.
6. **Metered networks:** on a metered connection (Windows reports it) uploads and downloads of
   files above 50 MiB wait until the network is unmetered; small files keep syncing. No setting;
   this is not a tray state of its own: the status shows `tray.metered` as its muted second line
   (6.1, 6.3) with a "Sync now" action (`tray.syncNow`) that lets the waiting files go once.

> [!question] Unverified
> That Windows 10 1809 and later report a metered connection to a desktop app (assumed:
> `NetworkInformation.GetInternetConnectionProfile().GetConnectionCost()`). Check before building.
7. **Explorer integration** (navigation pane entry, context menu): after version 1, once measured.


## Changes from the first version (2026-11-26)

Reworked against the current [[0001-foundation]] (sections 3 to 6):

- **8.6, older state:** "No override" and the open box are gone. The folder now continues through
  the re-anchor of ADR 4: compare the folder number with another device and confirm, or confirm
  explicitly without comparing; different numbers end the flow; each device confirms for itself.
  The text says honestly that the local state is merged, that two versions can appear and that
  in-between versions are lost; the timeline marks the spot (9.1).
- **8.3, server identity:** the open box is gone. Two ways back from ADR 6: the code of a device
  that still connects, or comparing the server number with the server CLI, with the confirm
  button held back for 1 s.
- **Decisions 2 and 3** rewritten on the ADR rules, without the old wording.
- **9.4, "Das war ich":** hides the warning on this device only; the shared flag is gone from the
  handover.
- **7.1, conflicts:** grouped by `conflict_of`, never by name; "Diese behalten" gives the chosen
  version the original's name and place, the other stays restorable through the history;
  renaming or moving the copy ends the pairing.
- **9.1, 9.2, restore:** texts for a restore that waits for the daily budget or is refused for
  lack of space or because the version expired.
- **8.4:** headroom used up (deleting does not work either), the upload budget as a muted second
  line instead of "wird synchronisiert" (also 6.1), and quiet notice lines for retained bytes,
  another device's budget and the minimum count cap.
- **13, plural forms:** `Intl.PluralRules` with `.one`, `.other` and, where needed, `.few` and
  `.many`; every key with `{count}` or `{days}` now has both forms in German and English.
- **5, 4.3, 13.2, pairing:** the link and QR path asks only "„{device}“ möchte dazukommen." with
  "Hinzufügen" and "Ablehnen", the numbers are collapsible; only the typed path forces the
  comparison; the confirm button waits 1 s on both.
- **6.5, new:** a chosen folder that is not empty is merged after a question that shows the
  number of local files.
- Example paths use `%USERPROFILE%`.

## Changes after the overall security review (2026-11-26)

These supersede the passages they name; where an earlier section still describes a question of
the window's own, this section wins.

- **Native questions (M4, H1, H2).** Removing a device (10.2), disconnecting this device (10.2,
  the warning for the last device in the same question instead of a second one), "Dieses Gerät
  zurücksetzen" (11), taking a renewed recovery code once its group matched (10.3), continuing a
  folder with the server's older state (8.6), taking in the changes of a removed device (8.9),
  "Ja, löschen" and "Ja, hier löschen" for many deletions (8.1), turning "Beim Anmelden starten" off (11), "Jetzt
  aktualisieren" once an update was found (8.8) and confirming a removal only the server reports
  (8.8) are asked by the operating system's dialog, with what the backend knows (device, folder,
  number of files, version). The window asks nothing of its own before these where its step
  would only repeat the question: the device row menu, the reset button and the suspect step
  call the backend directly, and the re-anchor goes from "Ja, gleiche Zahlen" straight to the
  native question (the confirm screen is gone; the screen without a comparison stays, because
  it says what skipping the comparison costs). Dialogs that carry the decision itself (8.1, 8.9,
  the comparison of 8.6) stay. "Nein" in a native question is not an error: nothing changes and
  nothing is shown. Every native question starts on "Nein", so Enter or Space never confirms
  one (security review LOW 1): on Windows an own task dialog with "Nein" as its default button,
  on macOS the buttons in reverse order so "Nein" takes Return, on Linux the dialog of the
  desktop as it is.
  > [!question] Unverified
  > The macOS and Linux default button on a running system.
- **Folder names from the account and "Im Explorer öffnen" (security review MEDIUM 1).** A
  proposed place for an account folder never carries a name the Windows shell or the Finder
  reads as more than a folder: a `.{GUID}` ending loses its dot, a reserved name gets a leading
  `_`, an 8.3 short name shape loses its `~`, a bundle ending (`.app` and the like) loses its
  dot (`root_dir_name` in `src-tauri/src/commands.rs`). A folder with a `.{GUID}` name on its
  path is refused as a sync root ("Dieser Ordner gehört zum System."), also when the person picks
  it; other names they pick stay allowed. The file manager only shows: on Windows after the
  shell resolved the path to exactly the checked one, on macOS with `open -R` (the folder is
  shown selected in its parent, also for "Ordner öffnen").
- **6.5, a folder that is not empty (H1).** The window's merge dialog is gone. The shell asks
  natively with the number of files, the account folder, the place and the server the files go
  to, with "Zusammenführen" and "Anderen Ordner wählen"; the latter opens the folder picker for
  that folder. Proposed places are always new folders below `%USERPROFILE%\Hangar Drive\`,
  never an existing folder and never a folder directly in the home folder; a leading dot of a
  folder name becomes `_` (N8).
- **8.8, a removal only the server reports (H2).** The banner says "Dein Server meldet, dass
  dieses Gerät aus deinem Konto entfernt wurde. Bis du das bestätigst, synchronisiert Hangar
  Drive hier nicht." with "Bestätigen" (native question "Wurde dieses Gerät aus deinem Konto
  entfernt?", "Ja, Konto hier vergessen") and "Fehlerbericht kopieren".
- **A version too large for a folder (M3).** The banner "Ein zu großer Stand von „{folder}“"
  explains that the server's version is too large or nested too deeply and was not taken in,
  with "Frühere Versionen"; the folder row says "Angehalten: zu großer Stand auf dem Server".
- **An older account state on the server (M2)** is a quiet notice line: "Dein Server hatte einen
  älteren Stand deines Kontos. Hangar Drive hat alles neu eingelesen, es fehlt nichts."
- **Names (N9).** Bidi control characters in a file, folder or device name are shown as U+FFFD
  before the name is isolated, in the window and in the native dialogs.

## Changes after the follow-up check of the overall security review (2026-11-26)

These supersede the passages they name ([[0001-foundation]], amendment "Follow-up check of the
overall security review").

- **9.2, resetting a folder (N-1).** "Ganzen Ordner auf diesen Stand zurücksetzen" calls the
  backend directly; the window's own question is gone. The operating system asks every time,
  with the folder's name and how many files disappear on every device ("Dabei verschwinden 3
  Dateien, die es damals noch nicht gab." or "Dabei verschwindet keine Datei."), "Zurücksetzen"
  and "Abbrechen". After "Abbrechen" the window shows nothing.
- **4.4, removing old devices after a recovery (N-2).** The recovery asks natively as soon as
  at least one old device is to be removed, with their names, "Entfernen" and "Abbrechen". It
  starts by itself with all of them (4.4); after "Abbrechen" the list to choose from appears.
- **5, a new device whose name looks like one of yours.** The pairing step says "Es gibt schon
  ein Gerät, das so heißt: „{device}“. Prüfe die Zahlen besonders genau." above the numbers, and
  the native question repeats it. Renaming a device to a name that looks like another one's
  asks natively ("Trotzdem so nennen"); after "Abbrechen" the field says "Es gibt schon ein
  Gerät, das so heißt."
- **6, a folder too large for a folder (N-4).** The folder row says "Angehalten: zu groß für
  einen Ordner"; the folder goes on by itself once it is within the limits again.
- **8.8, a removal the server shows with the log (H2).** A removal this device verified in the
  device log the server sent is forgotten at once and shows the "removed" banner with the name
  of the removing device; the banner "Dein Server meldet ..." with "Bestätigen" remains only for
  a report without such a removal. It cannot be hidden.

## Usability pass (2026-11-26)

The owner's requirement for this pass: every main flow works without prior knowledge in a few
clear steps. Each flow below was played through on the mock (`pnpm dev`, `?scenario=…`) at
640 × 420 and 1280 × 800, light and dark, in German and English, with samples in Russian and
Japanese, and with the keyboard alone. "Steps" counts the screens or dialogs a person passes;
"controls" counts what the person operates on the way (a native question of the shell counts as
one; the window asks nothing before it). Section 13 lists the changed texts.

These rules hold for every flow from now on. [Design]

- **The focus never falls back to the page.** A focus keeper (`src/ui/focusKeeper.ts`) watches
  the setup page and every dialog. When the focused element is removed (a restored file, a
  resolved conflict, a removed device, a replaced setup step), the focus goes to the element now
  at the same place in a dialog (the next row), and to the step's marked control or else its
  title on the setup page. A button disabled while its action runs gets the focus back once it is
  enabled again. Only the view in front acts, never one behind a dialog.
- **The step's buttons stay in reach.** At window heights up to 520 px the action row of a setup
  step sticks to the bottom and the content scrolls behind it; the recovery code step is laid out
  so that code, keep buttons and action row fit into 640 × 420 without scrolling.
- **Menus stay inside the window.** A row menu that would leave the window is moved fully into it
  and scrolls when the window is lower than the menu (at 640 × 420 "Auf allen Geräten löschen" was
  cut off).
- **Every error says what to do now.** Every code the bridge can return (`BackendErrorCode` in
  `src/backend/errors.ts` and the result unions of `src/backend/types.ts`) has a sentence with a
  next step. New: `error.lockedFile` for `locked` (it said "busy" before); `error.unexpected` and
  `error.notReady` gained their next step, and so did `error.insecure`, `error.rename.invalid`
  and `error.rename.exists`.
- **No technical words for a pinned server.** "Zertifikat" is gone from the interface: the notice
  says the server does not prove who it is through a public authority and that the link states
  how to recognize it.

### 1. Accept an invite (new account)

| | Before | After |
| --- | --- | --- |
| Steps | 6 (welcome, connect, code, check, folder, all set) | 6 |
| Controls | 9 (start, paste, next, keep the code, "saved", type, confirm, done, open folder) | 8 (the typed group is checked as soon as it is whole) |
| Focus after a step | on the page; Tab started at the top | on the step's title, or on its marked control ("Fertig", the group field) |
| 640 × 420 | "Ich habe ihn gesichert" below the fold | code, keep buttons and action row visible together |

Changes: the group check runs as soon as four characters are typed ("Bestätigen" stays for
Enter); "Was noch auf dem Blatt steht" moved below the keep buttons, so keeping the code comes
right after it; the pinned-server notice without "Zertifikat".

### 2. Choose and add a folder

| | Before | After |
| --- | --- | --- |
| Nothing on the other devices | 2 (a dialog with one button, then the picker) | 1 (the picker opens at once) |
| A folder of the other devices | 2 (dialog, "Hierher holen") | 2, with the size of each folder |
| Bring back a deleted folder | 3 ("Zurückholen", then "Hierher holen"; no feedback, focus lost) | 1 ("Zurückholen" brings it onto this device) |

Changes: with no folder of the other devices and none deleted, "Ordner hinzufügen" opens the
picker straight away; the dialog only appears to explain a refused folder or a failure.
"Zurückholen" restores the folder and joins it at the proposed place; without a proposal it waits
in the list and `folder.deleted.back` says how to bring it here. The size next to each folder
helps to decide whether it fits.

### 3. Pair a second device

| | Before | After |
| --- | --- | --- |
| New device: steps | 5 (link and name, server question, waiting, "your devices?", folders) | 5 |
| New device: controls | 5 (paste, pair, connect, yes, done) | 5 |
| Existing device: steps | 4 (devices, offer, request, native question) | 4 |
| After "Ablehnen" or a native "No" | "Dann füge das Gerät nicht hinzu." under the offer's title | "„MacBook“ wurde nicht hinzugefügt" and what to do now |

The server question and the device check stay (N2), and so does the native question (L2).
Changes: the closing view names the device and says what to do after a mistake or numbers that
did not match; on the new device the focus moves to each new stage.

### 4. Resolve a conflict

| | Before | After |
| --- | --- | --- |
| Steps | 2 (banner "Ansehen", dialog) | 1 for all of them (banner), 2 to look at one |
| Controls per file | 1 ("Beide behalten", focused) | 1 |
| Focus after a file is done | on the page | on the next file |

### 5. Restore

| | Before | After |
| --- | --- | --- |
| One file | 3 (row menu, "Frühere Versionen", "Wiederherstellen"); focus lost while it ran | 3; the focus stays on the button |
| Whole folder | 4 (row menu, versions, reset, native question) | 4 |
| Trash, one file | 3 (row menu, "Papierkorb", "Wiederherstellen"); focus lost after | 3; the focus moves to the next file |
| "Undo a device" | 4 (banner, versions, scroll to the reset, native question) | 3 (banner, the reset is primary and focused, native question) |

### 6. Remove a device

| | Before | After |
| --- | --- | --- |
| A device not seen for long | 4 (devices, row menu, "Entfernen", native question) | 3 ("Entfernen" right at the hint) |
| Any other device | 4 | 4 |
| Focus after removing | on the page | inside the dialog, on the next control |

### 7. Recovery with the sheet

| | Before | After |
| --- | --- | --- |
| Steps | 5 (sheet, old devices, code, check, folders) | 5, or 4 when no old device is left |
| Controls | 8 (paste, type the code, next, next, keep, "saved", type, done) | 7 (the group is checked when it is typed), 6 without old devices |

Changes: "Alte Geräte entfernen" passes by itself when the account has no other device; the new
code is checked as soon as the group is typed.

Since 2026-12-15 (4.4) [Design, owner]: three screens (address and key, the new key, the folders)
and the native question. With the saved file: open it, "Dateien zurückholen", the native "yes",
"Schlüssel speichern", "Fertig", and nothing is typed.

### Checked in the shell and the engine

- **`finish_recovery_cleanup` with nothing to remove.** The window calls
  `finishRecoveryCleanup([])` on its own when `recoveryDevices` is empty. The shell asks natively
  only when the list names at least one offered device (`cleanup_after_recovery`,
  `src-tauri/src/commands.rs:1085`); with an empty list it asks nothing and the engine removes
  only the recovery devices, so the used code stops working, exactly as when every old device is
  kept. The mock behaves the same.
- **`restore_deleted_folder` and the folder list.** The engine puts the folder back into the
  account's folder list within the call, and `remoteFolders` (and with it `listAccountFolders`)
  is derived from that list (`crates/hangar-drive-sync/src/engine.rs:1119`), so the restored
  folder is proposed right away; the mock adds it to `remoteFolders` too. `folder.deleted.back`
  is only the fallback when no place can be proposed.

### Open requests to shell and engine

- **`locked` without a name.** `BackendError("locked")` names no file, so the window can only say
  "Eine Datei". The file's name (as `error.locked` has it) would let the person find it.

## Generated directories (2026-11-30)

[Design, owner 2026-11-29: exclusions hold per device] Rules and reasons in [[0001-foundation]],
amendment "generated directories excluded per device". The window only asks and lists; the
engine finds, holds and decides.

- **The question.** One calm banner per folder (`generated`, info tone, after "names" in the
  banner order, the tray stays calm): the title "{count} erzeugte Ordner in „{folder}“", one
  sentence that names up to three of them and says what stays the same ("Programme legen sie bei
  Bedarf neu an (web/node_modules, target und tools/.venv). Du kannst sie auf diesem Gerät
  ausnehmen. Auf deinen anderen Geräten und auf dem Server bleibt alles, wie es ist."), and two
  buttons: "Ausnehmen" (primary) and "Weiter synchronisieren". The answer covers exactly the
  directories the banner names; the result line says what happened ("3 Ordner sind auf diesem
  Gerät ausgenommen."). No confirmation: nothing is deleted either way, and both are undone in one
  click (the list below, or the next finding is never asked again). While the question is open a
  new directory waits and does not upload; one that synced before keeps syncing.
- **More than three.** [Design, security review M1] The banner answers only what it names in
  full. From the fourth finding on it names three ("Programme legen sie bei Bedarf neu an,
  darunter web/node_modules, target und tools/.venv. Sieh dir alle an, bevor du entscheidest.")
  and has one button, "Ansehen". The dialog (same title) lists every directory: path in bold, what
  it is and how many files it holds muted ("Node.js-Pakete · 1.351 Dateien", "mehr als 100.000
  Dateien" at the counting limit), and its own "Weiter synchronisieren" and "Ausnehmen", whose
  accessible names name the directory. "Alle ausnehmen" sits below the full list only. A polite
  line says what each answer did; the list reloads. Once everything is answered the dialog stays
  and says "Alles beantwortet." (`generated.allAnswered`) under the last answer's line, with
  "Schließen": closing by itself would take the place away under the cursor and the screen
  reader's focus.
- **A `target` synced before 0.2.2** is not asked about until its tag is written again (after
  `cargo clean`); the release notes say so.
- **Full list.** When a folder cannot exclude more (1024), the answer changes nothing and the
  line says "Hier sind schon so viele Ordner ausgenommen, dass kein weiterer dazukommen kann.
  Synchronisiere erst einen anderen wieder." (`generated.full`).
- **The list.** The row menu has "{count} ausgenommene Ordner" once a folder has exclusions. The
  dialog "Auf diesem Gerät ausgenommen" says in one sentence that the other devices and the server
  keep them as they are, and lists each directory (path in bold, what it is muted: "Node.js-Pakete",
  "Zwischenspeicher eines Programms", "Python-Umgebung") with "Wieder synchronisieren". Its
  accessible name names the directory ("Wieder synchronisieren: target"); after a click a polite
  line says "„target“ wird wieder synchronisiert." and the list reloads. An empty list says "Hier
  ist kein Ordner ausgenommen.". When entries lie there both here and on the server, the
  operating system's own question comes first ("„target“ wieder synchronisieren?" with "{count}
  Einträge liegen hier und auf dem Server. Wo sich beide unterscheiden, bleiben beide Fassungen
  erhalten, deine als Konfliktkopie.", "Wieder synchronisieren" or "Abbrechen"); "Abbrechen"
  changes nothing and says nothing. Without such entries it asks nothing.
- **Texts** (`src/i18n.ts`, 12 languages, plural forms per language): `generated.title`,
  `generated.body`, `generated.exclude`, `generated.keep`, `generated.excluded`, `generated.kept`,
  `generated.kind.*`, `generated.bodyMany`, `generated.view`, `generated.dialogBody`,
  `generated.files`, `generated.filesMore`, `generated.excludeAll`, `generated.full`,
  `folder.menu.excluded`, `excluded.title`, `excluded.body`, `excluded.include`,
  `excluded.included`, `excluded.empty`, `excluded.includeAsk`, `excluded.includeCopies`. One verb
  per language for "exclude" in the button, the sentences and the list title (de "ausnehmen", en
  "exclude"); Brazilian Portuguese says "deixar de fora", since "excluir" means "delete" there.

| Key | Deutsch | English |
| --- | --- | --- |
| `generated.title` | {count} erzeugte Ordner in „{folder}“ | {count} generated folders in "{folder}" |
| `generated.exclude` | Ausnehmen | Exclude |
| `generated.keep` | Weiter synchronisieren | Keep syncing |
| `folder.menu.excluded` | {count} ausgenommene Ordner | {count} excluded folders |
| `excluded.title` | Auf diesem Gerät ausgenommen | Excluded on this device |
| `excluded.include` | Wieder synchronisieren | Sync again |

- **Mock scenarios:** "Generated directories found" (`generated`), "Many generated directories
  found" (`generatedMany`) and "Directories excluded on this device" (`excluded`).

## Ignore list and quiet exclusions (2026-12-04)

[Design, owner 2026-12-04] Rules and reasons in [[0001-foundation]], amendment "ignore file per
folder". The person never meets a pattern unless they open the list; the defaults cover the
build output that used to bring two questions.

- **The ignore list.** Every folder has `.hangarignore` at its root, made with the defaults when
  the folder is added (and once for folders from before). The row menu has "Ignorier-Liste
  bearbeiten" (before "Auf diesem Gerät nicht mehr synchronisieren"): it opens the file in the
  system's text editor and shows a calm hint below the list for 15 seconds ("Die Ignorier-Liste
  ist in deinem Texteditor offen. Was zu einer Zeile passt, synchronisiert keines deiner Geräte;
  was schon auf dem Server liegt, bleibt dort. Sobald du speicherst, gilt sie."). No editor
  inside the app, no confirmation: a rule deletes nothing, and the file is synced like any
  other, so "Frühere Versionen" brings an old version back. The name "Ignorier-Liste" (en
  "ignore list") is used everywhere; the file name appears only in the file and the release
  notes.
- **Quiet exclusions.** With the setting on (default), a generated directory found on this device
  that never synced is excluded without the question of 2026-11-30 (one that already syncs
  stays a question, security review M2), and one calm banner per folder says so
  (`generatedExcluded`, info tone, quiet in the tray): the title "{count} erzeugte Ordner in
  „{folder}“ ausgenommen" (plural forms per language), one sentence that names up to three
  ("Auf diesem Gerät nicht synchronisiert:
  {names}. Programme legen sie bei Bedarf neu an. Auf deinen anderen Geräten und auf dem Server
  bleibt alles, wie es ist."; from the fourth on "…, darunter {names}. …"), "Verstanden", and "Wieder
  synchronisieren" for one directory or "Ansehen" (the list "Auf diesem Gerät ausgenommen") for
  several. "Verstanden" only closes the banner; the exclusions stay in the list. Every
  acknowledgement of the ignore list uses the same word (12 languages, `generatedExcluded.ok`
  equals `ignoreChanged.ok`).
- **The setting.** "Erzeugte Ordner automatisch ausnehmen" with the help line "Etwa node_modules
  oder Python-Umgebungen, nur auf diesem Gerät. Aus: Du wirst jedes Mal gefragt." Off brings the
  question back; on answers the open questions at once.
- **Texts** (`src/i18n.ts`, 12 languages): `folder.menu.ignoreFile`, `ignoreFile.hint`,
  `generatedExcluded.title`, `generatedExcluded.body`, `generatedExcluded.bodyMany`,
  `generatedExcluded.ok`, `settings.autoExcludeGenerated`, `settings.autoExcludeGeneratedHelp`;
  the buttons reuse `excluded.include` and `generated.view`.

| Key | Deutsch | English |
| --- | --- | --- |
| `folder.menu.ignoreFile` | Ignorier-Liste bearbeiten | Edit ignore list |
| `generatedExcluded.title` | {count} erzeugte Ordner in „{folder}“ ausgenommen | {count} generated folders in “{folder}” excluded |
| `generatedExcluded.ok` | Verstanden | Got it |
| `settings.autoExcludeGenerated` | Erzeugte Ordner automatisch ausnehmen | Exclude generated folders automatically |

- **A changed list is named** (security review M1). When the rules in effect take synced files
  off the sync or bring ignored ones back, a calm banner says so (`ignoreChanged`, info tone):
  "Ignorier-Liste von „{folder}“ geändert", then "{count} Dateien werden ab jetzt nicht mehr
  synchronisiert; was auf dem Server liegt, bleibt dort.", "{count} Dateien werden wieder
  synchronisiert. Wo sich zwei Fassungen unterscheiden, bleiben beide erhalten." and
  "Geändert auf „{device}“." where one device is known. A change of another device that takes
  no file now says "Für Dateien, die es schon gibt, ändert sich nichts. Neue Dateien, die zur
  Liste passen, werden nicht synchronisiert." (`ignoreChanged.rules`, review R1). Buttons "Verstanden" (primary,
  acknowledges) and "Ignorier-Liste öffnen". The folder row shows no count of ignored entries:
  it would have to count again on every snapshot, and the banner already names the numbers.
- **A large change from another device waits** (`ignoreHeld`, attention tone, before the
  removed-heads banner in priority): "Neue Ignorier-Liste für „{folder}“ wartet", "Damit würden
  {count} Dateien auf diesem Gerät nicht mehr synchronisiert. Bis du entscheidest, gilt die
  bisherige Liste." (or "praktisch nichts in diesem Ordner mehr" for a pattern for everything), and the
  device with the date it joined. Buttons "Bisherige behalten" (primary, loses nothing: the old
  list goes back into the file for every device), "Übernehmen" (asks natively first:
  "Neue Ignorier-Liste für „{folder}“ übernehmen?" with the number and "Was auf dem Server
  liegt, bleibt dort.") and "Ignorier-Liste öffnen". A result line follows each answer.
- **Texts of the change** (12 languages, plural forms where a count is named):
  `ignoreChanged.title`, `.ignored`, `.freed`, `.device`, `.rules`, `.open`, `.ok`; `ignoreHeld.title`,
  `.body`, `.everything`, `.keep`, `.accept`, `.kept`, `.accepted`, and for the native question
  `.ask`, `.askBody`, `.askEverything`, `.confirm`.
- **Mock scenarios:** "Generated directories excluded without a question" (`generatedExcluded`),
  "Another device changed the ignore list" (`ignoreChanged`), "Another device changed the
  ignore list for new files" (`ignoreChangedRules`), "A new ignore list waits for a decision"
  (`ignoreHeld`).

## Ignore list for all folders (2026-12-05)

[Design, owner 2026-12-05] Rules and reasons in [[0001-foundation]], amendment "global ignore
file". The person never has to write a pattern: the app makes one list for the whole device at
its first start, with the common names, and a hit is handled quietly.

- **Settings, General:** one row "Ignorier-Liste für alle Ordner" with a help line and the button
  "Bearbeiten". It opens the list in the system's text editor and shows a calm line below
  ("Die Ignorier-Liste für alle Ordner ist in deinem Texteditor offen. Sobald du speicherst, gilt
  sie in jedem Ordner auf diesem Gerät; was schon auf dem Server liegt, bleibt dort."). No
  editor inside the app, no reset button (the file's header says how to get the defaults back).
- **The folder menu** keeps "Ignorier-Liste bearbeiten" for rules that hold on all devices; the
  folder's file is made only then.
- **Fewer questions:** nothing a list covers asks or is named; "Wieder synchronisieren" of an
  excluded directory asks nothing any more (both versions stay), and its calm line afterwards
  names how many entries both sides hold there (`excluded.includedCopies`), the most conflict
  copies that can come of it.
- **First take:** when the list first takes files that synced before off a folder's sync, the
  folder's calm notice `ignoreChanged` names the number once, with no question. Its title is
  "Ignorier-Liste für alle Ordner gilt jetzt in „{folder}“" (`ignoreChanged.globalTitle`), and
  "Ignorier-Liste öffnen" opens the global list with the settings row's hint, not the folder's
  own file.
- **The file's comments** are in the device's language (`globalIgnore.file.*`), including the
  hint not to link the file into a synced folder (`globalIgnore.file.noLink`); the patterns are
  the same in every language.
- **Texts** (12 languages): `settings.ignoreList`, `settings.ignoreListHelp`,
  `settings.ignoreListOpen`, `settings.ignoreListHint`, `globalIgnore.file.*`,
  `excluded.includedCopies`, `ignoreChanged.globalTitle`; the help of "Erzeugte Ordner
  automatisch ausnehmen" names build folders such as `target`, which only the markers find.

## Preparation progress and the folder status icon (2026-11-30)

[Design, owner 2026-11-30] Rules and reasons in [[0001-foundation]], amendment "preparation
progress and folder status icon". Changes 6.3 (the folder rows and cards, the header) and 12 (no
color alone).

- **Preparing a folder.** While the engine reads and hashes a large folder before it uploads, the
  row and the card say "Wird vorbereitet · 38 %" instead of "Lädt hoch · 441.168", with a thin bar
  at their foot (no overlay; the row stays usable). The first walk of a new folder, whose size is
  not known yet, says "Wird vorbereitet …" without a bar. The row's sentence (name and tooltip) is
  "Ordner wird vorbereitet, 38 % erledigt" with the time left after it; the bar is a progress bar
  of its own ("Vorbereitung von {name}", value text "38 %, noch etwa 20 Min.").
- **Time left.** "noch etwa 20 Min.", "noch etwa 3 Std.", "gleich fertig"; in the first minute and
  without a steady rate "Restzeit wird geschätzt …". At most every 30 seconds a new value, never a
  countdown in seconds.
- **Header.** While every folder with work only prepares: "3 Ordner werden vorbereitet · noch etwa
  25 Min." as its tooltip and accessible name, and the short "Wird vorbereitet · noch etwa 25 Min."
  ("Wird vorbereitet …" without an estimate) as its visible words, which fit a narrow window; as
  soon as a transfer runs, the file count as before ("456.846 Dateien werden synchronisiert").
- **Waiting.** A folder whose only work is large files held for a metered network or the energy
  saver says "Wartet", with the reason as its sentence (the tray's waiting line).
- **The folder icon.** The icon carries the state; the separate mark before the words is gone.
  Green with a check: up to date. Blue with an arrow: uploading, downloading or preparing. Gray
  with two bars: paused or waiting; gray without a sign: offline or files held back. Yellow with
  an exclamation mark: a question waits on a running folder (deletes, generated directories,
  changes of a removed device, files held back for looking encrypted). Red with an exclamation
  mark: an error or a stop, whatever its reason (missing, older state on the server, too large,
  unreadable or unknown state, changes of a removed device, too many files that look encrypted),
  and suspected ransomware. The words
  of the row always say the same: a running folder with a banner says "Braucht dich" (sentence
  "Braucht deine Hilfe, sieh dir den Hinweis oben an"), a stopped one keeps its reason. The icon
  has no accessible name of its own.

| Key | Deutsch | English |
| --- | --- | --- |
| `folder.short.preparing` | Wird vorbereitet · {percent} | Preparing · {percent} |
| `folder.short.scanning` | Wird vorbereitet … | Preparing … |
| `folder.status.preparing` | Ordner wird vorbereitet, {percent} erledigt | Preparing folder, {percent} done |
| `folder.status.scanning` | Ordner wird vorbereitet | Preparing folder |
| `folder.short.waiting` | Wartet | Waiting |
| `folder.short.needsYou` | Braucht dich | Needs you |
| `folder.status.needsYou` | Braucht deine Hilfe, sieh dir den Hinweis oben an | Needs your help, see the notice above |
| `folder.prepareLabel` | Vorbereitung von {name} | Preparing {name} |
| `prep.left` | noch etwa {time} | about {time} left |
| `prep.almostDone` | gleich fertig | almost done |
| `prep.estimating` | Restzeit wird geschätzt … | Estimating time left … |
| `main.status.preparing` | {count} Ordner wird vorbereitet / werden vorbereitet | Preparing {count} folder / folders |
| `main.status.preparingShort` | Wird vorbereitet · {time} | Preparing · {time} |
| `main.status.preparingShort.estimating` | Wird vorbereitet … | Preparing … |

- **Mock scenarios:** "Large folders being prepared (38 %)" (`preparing`, moves on every second
  with animation) and "One folder per icon state" (`folderStates`).
