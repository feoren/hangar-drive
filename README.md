<p align="center">
  <a href="https://www.hangarverse.com/products/drive"><img src="logo.png" alt="Hangar Drive logo" width="96" height="96"></a>
</p>

<h1 align="center">Hangar Drive</h1>

<p align="center"><strong>Your files on all your computers, on your own server.</strong></p>

<p align="center">
  <a href="https://www.hangarverse.com/products/drive"><strong>Website</strong></a> ·
  <a href="https://www.hangarverse.com/download">Download</a> ·
  <a href="https://www.hangarverse.com/docs/drive">Documentation</a> ·
  <a href="https://www.hangarverse.com/changelog">Changelog</a> ·
  <a href="https://www.hangarverse.com/help">Help</a>
</p>

Hangar Drive keeps your folders the same on all your computers, through a server you run yourself. Files are encrypted on your device before they leave. The app runs on Windows and is in beta.

Everything about Hangar Drive is on **[www.hangarverse.com](https://www.hangarverse.com/products/drive)**: what it does, the download, the documentation and what is new.

## Run your own server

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
   it: Caddy (already prepared in `docker-compose.yml`), nginx or Nginx Proxy Manager.
4. **Open the invite link** on your computer.
   The server prints it in its log:

   ```sh
   docker compose logs server | grep invite
   ```

   For every further person, a fresh link is always in the file `invite-link.txt` in the server's
   data folder.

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
   certificate (use your own port if you changed it). Allow large uploads there. Never open port 8080 on your router: it is
   plain HTTP.
4. Click the container's icon, choose _Logs_ and open the invite link it shows on your computer.

The data folder holds all synced files with their versions. If they do not fit on the drive of
`appdata`, use a folder on another share in step 1 and under **Data**. The template is not listed
in Community Applications yet.
