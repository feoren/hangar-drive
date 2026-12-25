<p align="center">
  <img src="src-tauri/icons/128x128@2x.png" alt="Hangar Drive logo" width="96" height="96">
</p>

<h1 align="center">Hangar Drive</h1>

<p align="center"><strong>Your files on all your computers, on your own server. Only your devices can read them.</strong></p>

<p align="center">
  <a href="https://github.com/feoren/hangar-drive/releases/latest">Download</a> ·
  <a href="#run-your-own-server">Run your own server</a> ·
  <a href="docs/self-hosting.md">Self-hosting guide</a> ·
  <a href="#security-and-privacy">Security</a> ·
  <a href="#faq">FAQ</a> ·
  <a href="https://hangar.feoren.com">Website</a>
</p>

<p align="center">
  <a href="https://github.com/feoren/hangar-drive/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/feoren/hangar-drive/actions/workflows/ci.yml/badge.svg"></a>
  <a href="https://github.com/feoren/hangar-drive/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/feoren/hangar-drive"></a>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue"></a>
  <img alt="Platform: Windows 10 and 11" src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078D4">
  <img alt="Built with Tauri 2" src="https://img.shields.io/badge/built%20with-Tauri%202-24C8DB?logo=tauri&logoColor=white">
  <a href="https://buymeacoffee.com/feoren"><img alt="Buy me a coffee" src="https://img.shields.io/badge/buy%20me%20a%20coffee-support-ffdd00?logo=buymeacoffee&logoColor=black"></a>
</p>

Hangar Drive keeps your folders the same on all your computers, through a server you run
yourself. Every file is encrypted on your device before it leaves, so the server stores your data
but cannot read it.

It is made for people who want the convenience of a cloud drive without handing their files to a
company, and for the person who runs the server for a family or a small office. The app, the
server and the protocol are open source under the MIT license.

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/images/hangar-drive-light.png">
  <img alt="The Hangar Drive window with four synced folders: Documents with 1,234 files and 2.4 GB, up to date; Photos with 18,406 files, uploading 117; Projects with 5,912 files, downloading 3; and Music with 4,870 files, up to date. Each folder is one line with its path, its files and size and its status. Above the list sit the total of 4 folders and 128 GB, the search, Add folder and filters by state with their counts. The header shows the version 0.4.0 with a beta badge, the upload at 4.1 MB/s and the download at 1.5 MB/s as small graphs of the last minute, and the status Syncing 120 files" src="docs/images/hangar-drive-dark.png">
</picture>

**Status: beta.** The app ships for Windows 10 and 11 (x64); macOS and Linux are planned. The
cryptography has been reviewed internally but **not externally** yet. Keep another copy of files
you cannot afford to lose.

## Get started

Hangar Drive has two parts: the **app** on each of your computers, and a **server** that one
person runs for everyone who uses it.

- **Someone gave you an invite link?** You only need the app: [Install the app](#install-the-app).
- **You want to run the server** for yourself, your family or your team:
  [Run your own server](#run-your-own-server), then install the app.

## Install the app

1. Download `Hangar.Drive_<version>_x64-setup.exe` from the
   [latest release](https://github.com/feoren/hangar-drive/releases/latest). It runs on Windows 10
   version 1809 or later and Windows 11 (x64), and installs for your user only.
2. Optional: compare the file with `SHA256SUMS.txt` from the same release. In PowerShell:
   `Get-FileHash .\Hangar.Drive_<version>_x64-setup.exe`.
3. Run the installer. It is not code-signed yet, so Windows SmartScreen warns that it does not
   know the app. Choose _More info_, then _Run anyway_.

The app checks for updates by itself and installs one only after you agree and only if its
signature is valid. Version 0.3.2 and older cannot install newer versions themselves, because the
key that signs updates changed with 0.3.3: download the latest version once and install it over the
old one. Your folders and settings stay.

### Connect to your server

1. **Get an invite link** from the person who runs the server. It creates exactly one account.
2. **Set up your first computer.** Open the link, or start Hangar Drive, choose _Start with an
   invite link_ and paste it. Save your key somewhere safe and pick the folder to sync.
3. **Add your other computers.** On the first one, open _File > Devices_ and choose _Add device_. On the new one,
   choose _I already use Hangar Drive on another device_ and paste the pairing link or scan the
   QR code.

Lost every device? On a new computer, choose _I only have my key left_, enter your server's address
and your key, or open the file you saved.

## Run your own server

The server is one Docker image, `ghcr.io/feoren/hangar-drive-server`, for amd64 and arm64. You
need a domain name that points to it, and one of these:

- a Linux host with Docker: [Docker Compose](#quick-start-with-docker-compose) (2.24 or newer) or
  [docker run](#or-with-docker-run);
- Unraid: a ready [template](#on-unraid) for _Docker › Add Container_;
- Synology, QNAP or another NAS: its [container app](#on-a-nas).

### Quick start with Docker Compose

```sh
mkdir hangar-drive && cd hangar-drive
curl -fsSLO https://raw.githubusercontent.com/feoren/hangar-drive/main/docker-compose.yml
echo "HANGAR_DRIVE_PUBLIC_URL=https://drive.example.org/" > .env
docker compose up -d
curl http://localhost:8080/api/v1/health
```

1. **Set your address.** Replace `https://drive.example.org/` with the address your devices will
   use. It is required, and every sign-in is bound to it. For a first test on this machine
   alone, `http://localhost:8080/` works.
2. **Check that it runs.** The health check answers with the server's version and protocol
   version. Compose opens the port on `127.0.0.1:8080` only, so nothing outside this machine
   reaches it directly. If that port is taken, set `HANGAR_DRIVE_HOST_PORT` in `.env` and use
   that port instead.
3. **Add HTTPS.** Devices reach the server only through HTTPS. Put a reverse proxy in front of
   it: [Caddy](docs/self-hosting.md#caddy) (already prepared in `docker-compose.yml`),
   [nginx](docs/self-hosting.md#nginx) or
   [Nginx Proxy Manager](docs/self-hosting.md#nginx-proxy-manager).
4. **Open the invite link** on your computer ([Connect to your server](#connect-to-your-server)).
   The server prints it in its log:

   ```sh
   docker compose logs server | grep invite
   ```

   For every further person, a fresh link is always in the file `invite-link.txt` in the server's
   data folder.

Settings go into `.env` next to `docker-compose.yml`. The defaults work: old versions stay 30
days, and each account may store 100 GiB of current files, where even the smallest one counts as at
least 4 KiB.

### Or with docker run

The same server without Compose, with the safety settings of `docker-compose.yml`:

```sh
docker run -d --name hangar-drive --restart unless-stopped \
  -p 127.0.0.1:8080:8080 \
  -v hangar-drive-data:/data \
  -e HANGAR_DRIVE_PUBLIC_URL=https://drive.example.org/ \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --memory 1g --pids-limit 256 --stop-timeout 20 \
  --log-driver json-file --log-opt max-size=10m --log-opt max-file=5 \
  ghcr.io/feoren/hangar-drive-server:latest

docker logs hangar-drive 2>&1 | grep invite
```

Each release is also tagged with its version, for example `:0.4.0`. Use that tag to stay on one
release until you choose to update.

### On Unraid

You need a reverse proxy for HTTPS, such as Nginx Proxy Manager or SWAG from the _Apps_ tab.

1. Open the Unraid terminal and paste these lines. They create the data folder and fetch the
   template:

   ```sh
   mkdir -p /mnt/user/appdata/hangar-drive-server
   chown 99:100 /mnt/user/appdata/hangar-drive-server
   wget -nv -O /boot/config/plugins/dockerMan/templates-user/my-hangar-drive-server.xml \
     https://raw.githubusercontent.com/feoren/hangar-drive/main/unraid/hangar-drive-server.xml
   ```

2. Go to _Docker › Add Container_, choose **hangar-drive-server** under _Template_, enter your
   **Public address** (for example `https://drive.example.org/`) and click _Apply_.
3. In your reverse proxy, forward the domain to `http://<your Unraid IP>:8080` with a
   certificate (use your own port if you changed it). Large uploads need the settings under
   [Reverse proxy](docs/self-hosting.md#reverse-proxy). Never open port 8080 on your router: it is
   plain HTTP.
4. Click the container's icon, choose _Logs_ and open the invite link it shows on your computer
   ([Connect to your server](#connect-to-your-server)).

The data folder holds all synced files with their versions. If they do not fit on the drive of
`appdata`, use a folder on another share in step 1 and under **Data**. The template is not listed
in Community Applications yet.

### On a NAS

Synology, QNAP and other NAS systems run the server from their container app. Paste
`docker-compose.yml` into it, which keeps its safety settings, or add a container from the image
`ghcr.io/feoren/hangar-drive-server` with port `8080` and the data folder at `/data`. Either way,
set the variable `HANGAR_DRIVE_PUBLIC_URL`. No terminal needed: the container's log in the NAS app shows the invite link, and with the data
folder on a share it is always in the file `invite-link.txt` there. A data folder from the NAS's file manager
needs the right user; [On a NAS](docs/self-hosting.md#on-a-nas-bind-mount-and-your-own-user)
explains this in three points.

### Next steps

The [self-hosting guide](docs/self-hosting.md) covers everything else:

- [Reverse proxy](docs/self-hosting.md#reverse-proxy) or
  [TLS in the server](docs/self-hosting.md#tls-in-the-server-instead-of-a-proxy)
- [Configuration](docs/self-hosting.md#configuration): every setting, quota and limit
- [Backups](docs/self-hosting.md#backups-3-2-1) and [disk sizing](docs/self-hosting.md#disk-sizing)
- [Updates](docs/self-hosting.md#updates): download the Compose file again, since it names the
  new release's image (if you changed the file, raise the version in its `image:` line
  instead), then run `docker compose pull` and `docker compose up -d`. Back up first: version 0.4.0
  changes the database, and the only
  [way back to an older server](docs/self-hosting.md#going-back-to-an-older-version) is that backup
- [Admin commands](docs/self-hosting.md#admin-commands) and the
  [minimum app version](docs/self-hosting.md#minimum-app-version)

## Features

### Sync that stays out of your way

- **Plain folders.** Your files stay ordinary files that every program can open, even offline.
  The app lives in the tray and shows only when it needs you.
- **Only changes travel.** Files move as encrypted chunks; what the server already has is not
  sent again. Interrupted uploads resume, even for very large files over slow connections.
- **Many small files go up fast.** With app and server from version 0.4.0, they upload up to three
  times as fast as before, above all to a server with a slow disk.
- **You see the progress.** A large first sync shows _Preparing_ with a percentage, and the
  header shows the time left and the transfer rates.
- **Skip what you do not need.** An ignore list in the style of `.gitignore` leaves out
  `node_modules`, `__pycache__` and the like; build folders such as `target` are recognized
  automatically. A `.hangarignore` file holds rules for all your devices.
- **Built into Windows.** Explorer's context menu offers _Show in Hangar Drive_ and _Earlier
  versions_ for your synced files. On metered networks, large files wait.

### Nothing is lost silently

- **Earlier versions and trash.** Every replaced or deleted file stays restorable for 30 days by
  default. Pick a point in time, see what differs and restore single files or a whole folder.
- **Conflicts keep both versions.** One answer settles them all: _Keep the newest_ or
  _Keep both_. _Compare_ shows texts and images side by side, so you decide
  which one stays.
- **Mass deletions ask first.** When many files disappear at once, the deletions wait until you
  say yes.
- **A link does not delete the original.** If you replace a synced file or folder with a link, the
  last synced version stays on the server and on your other devices. The app lists the link as not
  synced; to delete the original everywhere, remove the link.
- **Ransomware protection.** Files that suddenly look encrypted are held back, and the server
  keeps the last good state for up to 90 days.
- **See your storage.** _View > Storage_ shows your files, earlier versions, trash and the largest
  folders on the server.

### Your devices, your keys

- **One link to start.** No password and no account at a company: an invite from your own server
  is enough.
- **Pair new devices** with a link or a QR code from one you already use.
- **Remove a lost device.** Its keys are rotated, so it cannot read what changes afterwards.
- **One key to keep.** With your server's address and the key you saved at setup, you get your files
  back even if every device is gone.

Twelve languages, full keyboard and screen reader support, light and dark themes, and signed
updates with one click.

## Screenshots

<table>
  <tr>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: light)" srcset="docs/images/hangar-drive-invite-light.png">
        <img alt="Step 1 of 3 of the setup, Connect to your server: the invite link https://drive.example.org/join#k7Qm2xR9 pasted into the Invite link field next to a Paste button, the line Connected to drive.example.org with a check mark below it, and the buttons Back and Continue" src="docs/images/hangar-drive-invite-dark.png">
      </picture>
      <br><sub>The whole setup starts with one invite link from the server's operator.</sub>
    </td>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: light)" srcset="docs/images/hangar-drive-add-device-light.png">
        <img alt="The dialog Add a new device with three numbered steps: install Hangar Drive on the new device, choose I already use Hangar Drive on another device there, and scan this code or paste the link there; below them a QR code, the button Copy link, the note Valid until 02:40 PM, for one device only, the server drive.example.org with the account number, the link Cannot copy? Show a code to type, and Cancel" src="docs/images/hangar-drive-add-device-dark.png">
      </picture>
      <br><sub>A new device joins with a pairing link or QR code from one you already use.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: light)" srcset="docs/images/hangar-drive-devices-light.png">
        <img alt="The dialog Your devices with the button Add device: Work laptop marked as This device, Office PC last seen within the past hour, and Old laptop last seen 3 mo. ago with the note Not seen for a long time. Remove it if you no longer have it, and a Remove button; below them the row Your key, created on Oct 28, with the button Create new" src="docs/images/hangar-drive-devices-dark.png">
      </picture>
      <br><sub>Your devices at a glance; one that has been gone for months is offered for removal.</sub>
    </td>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: light)" srcset="docs/images/hangar-drive-versions-light.png">
        <img alt="The dialog Earlier versions of Documents with the tabs Changes, Versions and Trash: on the left a timeline with four versions from today and yesterday, each with its time, its device and what changed, such as 02:05 PM Work laptop, 3 files changed; on the right the chosen state compared to now, Report.docx different and Notes.txt missing now, each with a Restore button, and the button Reset the whole folder to this state" src="docs/images/hangar-drive-versions-dark.png">
      </picture>
      <br><sub>Pick a point in time, see what differs from now and restore single files or everything.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: light)" srcset="docs/images/hangar-drive-conflicts-light.png">
        <img alt="Above the folders, the banner 1 file exists in two versions asks what should stay, with Keep the newest, Keep both and View. In front of it, the dialog Files in two versions for Report.docx in the folder Projects: the version from Office PC, 40 min. ago, 48.2 kB, and the version named Report (conflict Work laptop 2026-11-27).docx from Work laptop, 35 min. ago, 51.9 kB, each with Keep this one, and the buttons Open both and Keep both" src="docs/images/hangar-drive-conflicts-dark.png">
      </picture>
      <br><sub>When two devices change the same file, both versions stay until you choose.</sub>
    </td>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: light)" srcset="docs/images/hangar-drive-mass-delete-light.png">
        <img alt="The question 342 files deleted over the main window: 342 files were deleted in Photos, should they disappear from your other devices too, with the first names Holiday 001.jpg to Holiday 003.jpg and 339 more, the link Show list, the note They stay in the trash for 30 days, and the buttons Yes, delete and Restore; the header says Needs your help" src="docs/images/hangar-drive-mass-delete-dark.png">
      </picture>
      <br><sub>Many files gone at once? The deletions wait until you say yes.</sub>
    </td>
  </tr>
</table>

## Security and privacy

Your files leave your computer only encrypted. The server stores and forwards them, but it cannot
read them.

```text
  Laptop                         Your server                      Desktop
  +-----------------+           +------------------+           +-----------------+
  | folder (plain)  |  encrypt  | encrypted chunks |  decrypt  | folder (plain)  |
  | Hangar Drive    |---------->| signed history   |---------->| Hangar Drive    |
  | device key      |   HTTPS   | versions, trash  |   HTTPS   | device key      |
  +-----------------+           +------------------+           +-----------------+
```

- **Every device has its own key pair**, created on the device and kept in the operating system's
  credential store. The server never sees a private key.
- **Every change is signed** by the device that made it. The server cannot forge or reorder
  changes, and a device notices when the server shows it an older state.
- **A compromised device cannot erase history.** No client call deletes old versions, and quotas
  and daily budgets keep it from filling the server's disk.
- **Building blocks:** Ed25519, HPKE with X25519, XChaCha20-Poly1305, HKDF-SHA256 and
  HMAC-SHA-256. The threat model and the reason for every choice are in
  [ADR 0001](docs/wiki/pages/decisions/0001-foundation.md).

### What the server sees

| The server sees                                                             | The server never sees                  |
| --------------------------------------------------------------------------- | -------------------------------------- |
| How many objects an account stores, and their sizes rounded up by padding   | File contents                          |
| When objects are uploaded, replaced and fetched                             | File and folder names, paths           |
| Which device made a change, and how many devices and folders an account has | Folder structure                       |
| The IP addresses devices connect from                                       | Your key, all other keys, device names |
| The hour each device was last seen                                          |                                        |

### What it does not protect

- **Files on your computers.** Synced files lie unencrypted on your own disks. Turn on drive
  encryption (BitLocker, FileVault, LUKS) to protect them there.
- **Your user account.** Anyone who can run programs as your user can use the app's device keys.
  [SECURITY.md](SECURITY.md#installation-per-user) explains what the installation keeps where.
- **Availability.** The operator can delete data on their own server. Keep
  [backups](docs/self-hosting.md#backups-3-2-1) of the server.

Please report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## FAQ

**How is this different from OneDrive, Google Drive or Dropbox?**
The server is yours, and it cannot read your files. You never need an account at a company.

**Can the person who runs the server read my files?**
No. Contents, names and paths are encrypted on your device with keys the server never has. The
operator sees the metadata in [What the server sees](#what-the-server-sees) and can delete data
on their own server.

**What happens if I lose all my devices?**
On a new computer, enter your server's address and the key you saved at setup. Your old devices are
removed and you get a new key. Without the key and without any device left, nobody can decrypt
your files, not even the server's operator.

**What if my server breaks?**
Your devices still hold all current files. [Back up](docs/self-hosting.md#backups-3-2-1) the
server's data folder to keep earlier versions as well.

**Can I share a folder with other people?**
Not yet. Version 1 syncs one person's devices, and each device keeps whole files on its disk.

**When do macOS and Linux come?**
They are planned for macOS 13 or later and Linux x64. CI already builds and tests the code on
Linux with every change and on macOS once a week. A code-signed Windows installer and an
external review of the cryptography are planned as well.

**What does Hangar Drive not sync?**
The `.git` folder of a Git repository (the files of the repository are synced; use a Git remote
for its history), symbolic links, junctions, network drives as sync folders, alternate data
streams, ACLs and Windows attributes such as hidden or read-only. The full list is in
[ADR 0001](docs/wiki/pages/decisions/0001-foundation.md). Run
`git config --global safe.bareRepository explicit` on every device, since a synced folder can
still hold a bare repository under another name. If version 0.1.0 uploaded `.git` folders, the
folder menu offers _Remove old Git data from the server_.

## Build from source

You need [Git](https://git-scm.com), [Rust](https://rustup.rs) (the toolchain pinned in
`rust-toolchain.toml` installs itself), [Node.js](https://nodejs.org) 24, [pnpm](https://pnpm.io)
and the [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/) for your platform.
Python 3.14 runs the crypto test vectors, and Docker builds the server image.

```sh
git clone https://github.com/feoren/hangar-drive.git
cd hangar-drive
pnpm install

# Run the app in development mode with hot reload
pnpm tauri dev

# Build a Windows installer (lands in target/release/bundle/nsis/)
pnpm tauri build --bundles nsis

# Run the server without Docker (listens on 127.0.0.1:8080, data in ./data)
HANGAR_DRIVE_PUBLIC_URL=http://localhost:8080/ cargo run -p hangar-drive-server
```

To build the server image yourself, follow the comment at the `image:` line of
`docker-compose.yml`. [CONTRIBUTING.md](CONTRIBUTING.md) lists the full check suite; CI runs it on
Windows and Linux with every change and on macOS once a week. `pnpm readme:shots` renders the
screenshots in `docs/images/` from the real interface with made-up example data.

## Architecture

```text
Desktop app
|  src/                   React 19 UI: renders state, calls approved backend commands only
|  src-tauri/             Tauri 2 shell: window, tray, OS credential store, settings
|  hangar-drive-sync      sync engine: scan, plan, upload, download, conflicts, recovery
|  hangar-drive-crypto    device keys, account log, encrypted objects, signed commits
|  hangar-drive-protocol  wire types and protocol version
|
|  HTTPS through your reverse proxy
v
Sync server (Docker image)
   server/                axum HTTP API and event stream, SQLite metadata, encrypted
                          objects on disk; shares the protocol and crypto crates
```

All Rust packages form one Cargo workspace at the repository root. Design notes and every
decision with its reasons are in [`docs/wiki`](docs/wiki/index.md).

## The Hangar family

Hangar Drive is part of the [Hangar](https://github.com/feoren/hangar) family. Hangar, Hangar Note,
Hangar Drive and Hangar Backup are open source (MIT); Hangar Server is source-available (Elastic
License 2.0). Hangar Backup is at an early stage of development without a release yet; the others
are in beta.

| Product                                                                      | What it does                                                                                                                                                                                                                                                                                                                                                     | Platforms                                      |
| ---------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------- |
| **[Hangar](https://github.com/feoren/hangar)**                               | Run AI coding agents in parallel and as a team, all in one window.                                                                                                                                                                                                                                                                                               | Windows, Linux                                 |
| **[Hangar Note](https://github.com/feoren/hangar-note)**                     | Your Hangar notes in an app of their own and as sticky notes on the desktop, with encrypted project notes for you alone or your whole team.                                                                                                                                                                                                                      | Windows 10 and 11                              |
| **[Hangar Drive](https://github.com/feoren/hangar-drive)** (this repository) | Keeps your folders the same on all your computers, end-to-end encrypted, through a server you run yourself, which also keeps earlier versions as a backup.                                                                                                                                                                                                       | Windows 10 and 11                              |
| **[Hangar Backup](https://github.com/feoren/hangar-backup)**                 | Backups of Windows, Linux and macOS computers to your own server in Docker. Full, incremental and differential backups with AES-encrypted storage and deduplication, restore of whole folders or single files from the web interface. A small agent on each computer is added in one step from the browser, keeps its own schedule and resumes interrupted runs. | Windows, Linux, macOS (agent); Docker (server) |
| **[Hangar Server](https://github.com/feoren/hangar-server)**                 | Your team's own server, end-to-end encrypted and installed with one command. Free for one person, teams need a license.                                                                                                                                                                                                                                          | Linux (Docker or native)                       |

## Contributing

Bug reports, ideas and pull requests are welcome. For larger changes, please open an issue first.
[CONTRIBUTING.md](CONTRIBUTING.md) explains the setup and the guidelines, and everyone taking part
follows the [Code of Conduct](CODE_OF_CONDUCT.md). Report security issues privately as described
in [SECURITY.md](SECURITY.md), never in a public issue.

Hangar Drive is made in spare time, without investors, ads or tracking. If it saves you time, you
can [buy me a coffee](https://buymeacoffee.com/feoren).

## License

Hangar Drive is licensed under the [MIT License](LICENSE). Third-party components and their
licenses are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). The app shows them under
Settings, Updates, Licenses; the server image carries them in `/licenses/`.
