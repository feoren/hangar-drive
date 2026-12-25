# Self-hosting the Hangar Drive server

The Hangar Drive server keeps your devices in sync and keeps every version for a retention
window that you, the operator, choose. Everything it stores is end-to-end encrypted: it sees
object sizes (padded), counts and times, but no file names, paths or contents.

This guide covers installation, the first invite, a reverse proxy with TLS, configuration,
backups, updates and the server key number.

## Requirements

- A Linux host (x86-64 or ARM64) with Docker and Docker Compose 2.24 or newer, or a NAS with a
  container app ([On Unraid](#on-unraid), [On a NAS](#on-a-nas-bind-mount-and-your-own-user)).
- A domain name pointing to the host, for TLS with a public certificate (recommended), or a
  self-signed certificate that devices pin when they pair.
- Disk space: see [Disk sizing](#disk-sizing). Retention keeps old versions, so plan for more
  than the size of your files.

## Install in five steps

1. Get the Compose file, set the address devices will reach your server under, and start the
   server. Compose pulls the image of the release, `ghcr.io/feoren/hangar-drive-server`, for
   amd64 and arm64:

   ```sh
   git clone https://github.com/feoren/hangar-drive.git
   cd hangar-drive
   echo "HANGAR_DRIVE_PUBLIC_URL=https://drive.example.org/" > .env
   docker compose up -d
   ```

   To build the image from the source instead, follow the comment at the `image:` line of
   `docker-compose.yml` and start with `docker compose up -d --build`.

   `HANGAR_DRIVE_PUBLIC_URL` is required: without it Compose refuses to start the service
   and the server itself does not start either, with a message that says how to set it.
   Every sign-in is bound to this address ([Invite links](#invite-links)). For a first test on
   this machine alone, `http://localhost:8080/` works.

2. Check that it runs:

   ```sh
   curl http://localhost:8080/api/v1/health
   # {"version":"0.4.0","protocol_version":1,"recovery_find":true}
   ```

   The port is bound to `127.0.0.1` only. Devices never talk to it directly.

3. Put a reverse proxy with TLS in front of it ([Caddy](#caddy), [nginx](#nginx) or
   [Nginx Proxy Manager](#nginx-proxy-manager)).

4. Take the invite link. The server always keeps one in the file `invite-link.txt` in its data
   folder, and while no account exists, the same link stands in its log:

   ```sh
   docker compose logs server | grep invite
   ```

   Each link creates exactly one account and works for 7 to 14 days. Within a minute after it was
   used, and before it gets too old, the file holds a new one, so it also serves every further
   person. A restart changes nothing. The file is readable for the server's user only; whoever
   can read the data folder or, before the first account, the log can create an account. The
   file's link carries no pin: with a self-signed certificate, use the command below with `--pin`.

   The command makes a link with a lifetime of your choice (with the address of step 1 in
   `HANGAR_DRIVE_PUBLIC_URL`; after changing it, restart with `docker compose up -d`):

   ```sh
   docker compose exec server hangar-drive-server invite
   # https://drive.example.org/join#<invite>.<server ID>
   ```

   The command prints the whole invite link once. It is valid for 7 days (`--days N`, up to
   90) and creates exactly one account; the database stores only the invite's hash. Everything
   after `#` is the invite: browsers and proxies never send that part to a server, so it ends
   up in no access log. Send the whole link. With a self-signed certificate, add `--pin` (see
   [Invite links](#invite-links)).

5. Open the link on the new device. The page `/join` of your server leads through two steps:
   download the app, then open the invite in it. Pasting the link into the app ("Start with an
   invite link") works as well. Further devices of the same
   account join by pairing from a device you already have; they need no invite.

### Invite links

The link has the form `<public URL>join#<invite>.<server ID>[.<pin>]`:

- `<invite>`: the single-use invite, 22 characters (base64url).
- `<server ID>`: the server's ID, 32 hex digits. The app checks it when it first connects, so
  a link cannot be redirected to another server.
- `<pin>`: only with `invite --pin`: the SHA-256 of the certificate's public key (SPKI), 43
  characters (base64url), taken from `HANGAR_DRIVE_TLS_CERT`, `--cert FILE` or `--spki HEX`.
  Use it only for a self-signed certificate. A certificate from a public authority (Let's
  Encrypt) needs no pin, and pinning one would lock devices out when a renewal brings a new
  key.

`HANGAR_DRIVE_PUBLIC_URL` must be an `https` address (`http` only for `localhost`), without a
user name, query or fragment; a path is allowed (`https://example.org/drive/` gives
`https://example.org/drive/join#...`). The server itself serves the page at `/join` (with
`/join.js` and `/join.css`); behind a path prefix, the reverse proxy maps it. The page loads no
third-party resource, runs only its own script under a strict Content Security Policy, and
builds the app link `hangar-drive://join#...` from the fragment in the browser.

The public URL also guards every sign-in: a device signs its session proof for the address it
connects to, and the server refuses a proof for any other address. A host that copies your
server's ID into a link or key file with its own address therefore cannot pass a device's
sign-in on to your server. That is why the server does not start without
`HANGAR_DRIVE_PUBLIC_URL`. Keep it the address your devices use: changing it signs every device
out until it is set back.

## Reverse proxy

The proxy must:

- allow request bodies of at least 5 MiB for file chunks; directory listings of very large
  folders and the commit of a large first upload need more, so allow **100 MiB**;
- pass the event stream (`/api/v1/account/events`, server-sent events) without buffering and
  keep it open: the server sends a keepalive every 25 seconds;
- append the client address to `X-Forwarded-For`, and nothing else;
- limit connections per client address and give up on slow request headers and bodies (the
  server limits connections per address too, but behind a proxy every connection comes from
  the proxy's address, which the server cannot limit without limiting everyone);
- send `Strict-Transport-Security`, so a browser or client that saw the server once never
  falls back to plain HTTP.

Then set `HANGAR_DRIVE_TRUSTED_PROXIES` to the proxy's exact address. The server uses
`X-Forwarded-For` for rate limits only, and only from connections that come from a trusted
proxy. The setting is empty by default: trust no more than the one address your proxy
connects from, never a whole private range, because every other container or process in that
range could then choose its own rate limit key. Leave access logs of the proxy off or without
request headers: the `Authorization` header carries session tokens.

If the proxy is missing from that list, every client behind it shares the proxy's address and
so its rate limits: one client can use them up for all. The server logs an `operator warning`
once per address when a private, loopback or link-local address sends `X-Forwarded-For`
without being listed; add that exact address if it is your proxy.

### Caddy

Caddy obtains and renews a Let's Encrypt certificate on its own. The commented `caddy` service in
`docker-compose.yml` uses this `Caddyfile` next to it:

```caddyfile
{
	servers {
		timeouts {
			# Slow request headers end the connection.
			read_header 10s
			idle 2m
		}
	}
}

{$DRIVE_DOMAIN} {
	request_body {
		max_size 100MB
	}
	reverse_proxy server:8080 {
		# Server-sent events: send every event at once.
		flush_interval -1
		stream_timeout 24h
	}
	header {
		Strict-Transport-Security "max-age=31536000"
		-Server
	}
}
```

Caddy has no built-in limit of connections per client address; the server's own limit
(`HANGAR_DRIVE_CONNECTIONS_PER_IP`) does not apply behind it, so put a firewall rule (for
example `iptables -m connlimit`) in front of port 443 if you expect abuse.

The `caddy` service in `docker-compose.yml` has the fixed address `172.30.250.10` on the
Compose network `drive`. Uncomment the line `HANGAR_DRIVE_TRUSTED_PROXIES: 172.30.250.10` of
the `server` service together with the `caddy` service, and nothing else.

### nginx

```nginx
# In the http block: one zone of connection counts per client address.
limit_conn_zone $binary_remote_addr zone=drive_conn:10m;

server {
    listen 443 ssl;
    http2 on;
    server_name drive.example.org;

    ssl_certificate     /etc/letsencrypt/live/drive.example.org/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/drive.example.org/privkey.pem;
    ssl_protocols       TLSv1.3;
    add_header Strict-Transport-Security "max-age=31536000" always;

    # 5 MiB at least for chunks; 100 MiB for large directory nodes and commits.
    client_max_body_size 100m;
    # Slow clients: headers within 10 s, no pause longer than 30 s in a body.
    client_header_timeout 10s;
    client_body_timeout 30s;
    # Connections per client address (an event stream and up to 21 requests per device).
    limit_conn drive_conn 128;
    access_log off;

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_request_buffering off;
    }

    location /api/v1/folders/ {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_request_buffering off;
        # A large commit is checked set by set before it answers, and a download of a large
        # object waits on the disk: more than nginx's default of 60 s.
        proxy_read_timeout 300s;
    }

    location /api/v1/account/events {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header Connection "";
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        # Server-sent events: no buffering, and longer than the 25 s keepalive.
        proxy_buffering off;
        proxy_cache off;
        proxy_read_timeout 1h;
    }
}
```

An nginx on the host reaches the container through Docker's port mapping, so the connection
comes from the gateway of the Compose network `drive`, `172.30.250.1`. Uncomment the line
`HANGAR_DRIVE_TRUSTED_PROXIES` of the `server` service in `docker-compose.yml` and set it to
`172.30.250.1`. Every connection to the published port on the host comes from that address,
so with this setting only the proxy may reach the published port: keep it bound to
`127.0.0.1` and do not run other services on the host that connect to it.

### Nginx Proxy Manager

Nginx Proxy Manager (NPM) runs in a container of its own. It can reach the server in two ways;
choose one and trust exactly the address the server sees for it.

**A. A shared network (recommended when you can edit NPM's compose file).** The port stays
unpublished or bound to `127.0.0.1`, and NPM talks to the server directly. Attach the NPM
container to the server's Compose network with a fixed address. The network is named after the
folder of `docker-compose.yml`, usually `hangar-drive_drive`; `docker network ls` shows it. In
NPM's own compose file:

```yaml
services:
  npm:
    # ... your existing NPM service ...
    networks:
      default:
      drive:
        # One fixed address on the server's network: the only one the server trusts.
        ipv4_address: 172.30.250.20

networks:
  drive:
    external: true
    name: hangar-drive_drive
```

Then set `HANGAR_DRIVE_TRUSTED_PROXIES: 172.30.250.20` in the `server` service and run
`docker compose up -d` there. Forward host in NPM: `server`, port `8080`.

**B. The published port (a NAS whose container app cannot change NPM's network).** Publish the
port on the host (`ports: ["8095:8095"]` with `HANGAR_DRIVE_PORT: "8095"`) and let NPM forward to
the host's LAN address on that port. Docker passes such a connection from NPM's network into the
server's network and rewrites its source to the gateway of the server's network, so the server
sees every request from NPM (and from any other container or process on the host) as coming from
that gateway, while devices in the LAN that open the port directly keep their own addresses.
Give the server's network a fixed range, so its gateway stays the same when the project is
deployed again, and trust that gateway:

```yaml
services:
  server:
    environment:
      HANGAR_DRIVE_TRUSTED_PROXIES: 172.22.0.1
networks:
  default:
    ipam:
      config:
        - subnet: 172.22.0.0/16
          gateway: 172.22.0.1
```

The same holds when NPM runs with host networking. Be clear about what this trusts: **every
process of the host and every container on it** arrives from that gateway and may then set
`X-Forwarded-For`, that is, choose its own rate limit key; a trusted address also gets a
connection limit of its own, half of the server's 4096 slots, instead of the per client limit.
Run nothing on the host you would not trust with that.

Bind the published port to one IPv4 address instead of every interface, for example
`"0.0.0.0:8095:8095"` rather than `"8095:8095"`. The short form also listens on IPv6 (`[::]`),
and depending on Docker's configuration such connections pass through `docker-proxy` and may
reach the server from the gateway address as well, trusted like NPM. Stricter still is
`"172.22.0.1:8095:8095"`, the gateway itself, with `172.22.0.1` as NPM's forward host: the
port is then no longer open in the LAN at all.

Check it once from another machine in the LAN, over IPv4 and over IPv6 if the host has an IPv6
address:

```sh
curl -4 -H 'X-Forwarded-For: 203.0.113.9' http://<host LAN address>:8095/api/v1/health
curl -6 -H 'X-Forwarded-For: 203.0.113.9' 'http://[<host IPv6 address>]:8095/api/v1/health'
```

Each answered request from a device of the LAN must leave an `operator warning: a local address
sends X-Forwarded-For` in the server's log (once per address); if it does not, that connection
arrived as the gateway and can forge its client address, so bind the port more narrowly. A
refused connection is fine.

The port is reachable as plain HTTP wherever it is bound. Never use it from a device: only the
sign-in proof is signed and bound to the public URL; every call after it carries a bearer token,
which plain HTTP would expose to anyone on the way. The app therefore allows `http` only for
`localhost`.

Not sure which address NPM arrives from? Leave the setting empty, make one request through NPM
and look for the `operator warning` in the server's log: it names the local address that sent
`X-Forwarded-For` without being trusted. Trust that exact address, never a range.

The proxy host in NPM:

- **Details:** domain `drive.example.org`, scheme `http`, forward host as above (`server`, or
  the host's LAN address for B), port `8080` (or the published port). Turn on *Websockets
  Support*; leave *Cache Assets* off.
- **SSL:** a Let's Encrypt certificate, *Force SSL*, *HTTP/2 Support* and *HSTS Enabled*;
  leave *HSTS Subdomains* off unless every host under your domain is served over HTTPS, since
  it binds all of them. Behind a proxy the server sends no HSTS of its own (only when it
  terminates TLS itself), so NPM's setting is the one that counts.
- **Advanced:** the following custom configuration. NPM puts it into the proxy host's `server`
  block next to its own `location /`, which inherits every line, so it needs no `location` and
  no forward address of its own.

```nginx
# The largest request is a commit of 80 MiB (objects are at most about 34 MiB): above the
# server's limits, so the server and not the proxy refuses and names the reason.
client_max_body_size 100m;
# Slow clients: headers within 10 s, no pause longer than 30 s in a body.
client_header_timeout 10s;
client_body_timeout 30s;
# Uploads go to the server as they arrive. With buffering, NPM first writes every upload to
# its own disk and only then sends it on: twice the disk writes and a stalled sync.
proxy_request_buffering off;
# Replies stay buffered in memory but are never spooled to a temporary file on the proxy's
# disk (every 4 MiB chunk would be). Buffering in memory keeps downloads fast; the event
# stream is never buffered, since the server sends `X-Accel-Buffering: no` with it.
proxy_max_temp_file_size 0;
# NPM's default timeouts are 90 s; a large commit is checked before it answers, a download
# waits on the disk, and the event stream sends a keepalive every 25 s.
proxy_read_timeout 300s;
proxy_send_timeout 300s;
proxy_connect_timeout 10s;
# Encrypted objects do not compress, and the server compresses nothing either.
gzip off;
# No access log: it would keep every client address with the request paths.
access_log off;
```

Do not add `proxy_http_version` here: it is NPM's default already, and with *Websockets
Support* NPM sets it in the same `server` block, so nginx would refuse the duplicate and NPM
would take the host offline. NPM's generated `location /` sets `Host` and appends the client
address to `X-Forwarded-For` itself; the generated files in `/data/nginx/proxy_host/` inside the
NPM container show what your version does. NPM has no setting for connections per client
address; as with Caddy, put a firewall rule in front of port 443 if you expect abuse.

**Slow uploads?** Every request leaves one log line with the route and the time the server
spent on it in milliseconds, for example
`docker compose logs server | grep 'PUT' | grep 'objects/{id}'`. If these `ms` values stay
small while a device uploads slowly, the time goes elsewhere: request buffering in the proxy,
the network, or the device. If they are large, the server waits on its disk: every stored object
is safe on the disk before it is confirmed. Objects up to 256 KiB, so all small files, go through
a log first (`intake/` in the data folder): uploads that arrive together share one flush of the
log and one of the database, so an upload waits for about two flushes, a few more when the disk
is busy. The server flushes the files themselves later in the background. Larger objects are
flushed one by one (the file, its directory, the database). An SSD flushes in well under a few
milliseconds; a spinning disk needs about 10 to 20 ms, a RAID of them 40 ms and more. On such a
disk uploads in parallel help most, because they share the flushes. The app sends up to 16 small
objects at once for that reason. Both came with version 0.4.0, so update the server and the apps
for the full speed. `ms` includes the time the content takes to arrive, so a device on
a slow line shows up there too.

If a first sync of many small files stops at a steady 25 files a second, that is not the disk but
the upload limit: see `HANGAR_DRIVE_UPLOADS_PER_MINUTE` under [Configuration](#configuration).

### On Unraid

The template `unraid/hangar-drive-server.xml` fills in _Docker › Add Container_; the steps are in
the [README](../README.md#on-unraid). It runs the image as `99:100` (Unraid's `nobody:users`) with
the safety settings of `docker-compose.yml`. The data folder must belong to `99:100` before the
first start.

One difference: the port is open in your network as plain HTTP, so your reverse proxy can reach it.
Never forward it on your router; devices use only the public address.

- **More settings:** add a variable from [Configuration](#configuration) with _Add another Path,
  Port, Variable, Label or Device_. Leave `HANGAR_DRIVE_PORT` and `HANGAR_DRIVE_DATA_DIR` out: the
  template relies on their defaults.
- **Trusted proxy:** leave it empty for the first request through your proxy, then enter the exact
  address the `operator warning` in the log names ([Nginx Proxy Manager](#nginx-proxy-manager),
  variant B, says what that trusts).
- **Admin commands:** in the Unraid terminal, for example
  `docker exec hangar-drive-server hangar-drive-server status`. The image has no shell, so
  _Console_ in the container's menu does not work. For `gc` and the purges, stop the container first and
  run them in a one-off container:

  ```sh
  docker run --rm -it --user 99:100 -v /mnt/user/appdata/hangar-drive-server:/data \
    ghcr.io/feoren/hangar-drive-server:latest gc
  ```

- **Updates:** the template follows the tag `latest`, so Unraid offers a new release under
  _Check for Updates_. Back up first ([Updates](#updates)).

### On a NAS (bind mount and your own user)

NAS container apps (UGOS, DSM, QNAP and others) usually take a Compose file pasted into the web
interface and keep the data in a shared folder, not in a Docker volume. Three things differ from
the default `docker-compose.yml`:

- **Data folder:** mount the folder instead of the volume, for example
  `- /volume1/drive:/data`. Create the folder in the NAS's file manager first.
- **User:** the image runs as user `65532` by default. A folder made in the file manager belongs
  to a NAS user instead, so run the container as that user with `user: "<uid>:<gid>"` (for
  example `user: "1000:100"`), or give the folder to `65532`. If the two do not match, the server
  stops at once and its log says whose the folder is and which user it runs as. Do not combine
  `user:` with a named volume: Docker gives a new volume to the image's user, and the server
  could not write to it.
- **No terminal:** open `invite-link.txt` in the data folder with the NAS's file manager and copy
  the link ([Install](#install-in-five-steps), step 4). The first link also stands in the
  container log, and so does what the server runs with: right after
  `server ready` (public URL, trusted proxies, limits) a line `data` with the number of accounts
  and the free disk space.

Everything else stays as in `docker-compose.yml`: `read_only: true`, `cap_drop: [ALL]`,
`no-new-privileges`, the memory and process limits, the log rotation and
`stop_grace_period`. For a reverse proxy on the same NAS see
[Nginx Proxy Manager](#nginx-proxy-manager), variant B.

### TLS in the server instead of a proxy

The server can terminate TLS 1.3 itself. Mount the certificate chain and key (PEM) into the
container and set `HANGAR_DRIVE_TLS_CERT` and `HANGAR_DRIVE_TLS_KEY`. Then bind the port to the
network instead of `127.0.0.1`. A reverse proxy remains the recommended setup: it renews
certificates on its own. A server that terminates TLS itself sends
`Strict-Transport-Security: max-age=31536000` on every reply (without `includeSubDomains`,
which would bind other hosts of the domain); behind a proxy it sends none, so set it in the
proxy as shown above.

- **No trusted proxies:** with TLS in the server, `HANGAR_DRIVE_TRUSTED_PROXIES` must be empty,
  and the server refuses to start otherwise. Nothing sits in front of it then, so a client
  that can reach the port directly could send its own `X-Forwarded-For` from an address that
  was once your proxy's and choose its rate limit key. Remove the line when you move from a
  proxy to this setup.
- **Certificate renewal:** the server reads the certificate and key at start only. After
  replacing the files, restart it (`docker compose restart server`).
- **Connections:** without a proxy the server's own limits apply to every client: at most
  `HANGAR_DRIVE_CONNECTIONS_PER_IP` connections per address (IPv6: per /64), and while fewer
  than half of the server's 4096 connection slots are free, four times as many per network
  (IPv4 /24, IPv6 /48, at most 1024); a TLS handshake must finish within 5 seconds.

### Forward proxies on the devices

The app uses the forward proxy of the device's environment (`HTTPS_PROXY`, `ALL_PROXY`) for
`https` server addresses. Such a proxy only tunnels the TLS connection: it learns the server's
host name, but the app checks the certificate, or the pinned key of a self-signed server, end
to end with the server, so the proxy can neither read nor change a request. Networks that allow
`https` only through a proxy therefore keep working. Plain `http`, which the app allows only for
`localhost`, `127.0.0.1` and `::1`, never goes through a proxy: the session token would travel
through it in the clear.

## Configuration

Every setting is an environment variable. Sizes take bytes or a binary suffix (`512MiB`,
`50GiB`, `1TiB`). The server refuses to start on an invalid value and names the variable.

| Variable | Default | Meaning |
| --- | --- | --- |
| `HANGAR_DRIVE_PORT` | `8080` | Port to listen on |
| `HANGAR_DRIVE_BIND` | `0.0.0.0` in the image, `127.0.0.1` otherwise | Address to listen on (IPv4 or IPv6, for example `::`); in the image the port mapping decides who reaches it |
| `HANGAR_DRIVE_PUBLIC_URL` | none, required | The address devices reach the server under, for the links `invite` prints and the sign-in check ([Invite links](#invite-links)); the server does not start without it |
| `HANGAR_DRIVE_DATA_DIR` | `/data` in the image | Database and objects |
| `HANGAR_DRIVE_RETENTION_DAYS` | `30` | How long a version stays restorable after it was replaced (W) |
| `HANGAR_DRIVE_RETENTION_MIN_COMMITS` | `10` | Newest versions per folder kept regardless of age, within the minimum count cap |
| `HANGAR_DRIVE_QUOTA` | `100GiB` | Live bytes per account (Q); old versions do not count. A stored object counts at least 4 KiB, since it takes a block on the disk however small it is; objects uploaded before version 0.4.0 keep counting their size |
| `HANGAR_DRIVE_HEADROOM` | 1% of Q, at least 64 MiB | Extra room for directory listings, so deleting works at a full quota (H). Deleting a file uploads one new listing for each folder level above it, and each counts at least 4 KiB; with a small quota and very many folders, set this higher |
| `HANGAR_DRIVE_MIN_COUNT_CAP` | Q | Bytes that only the minimum count keeps, per account (C) |
| `HANGAR_DRIVE_ACCOUNT_BUDGET` | Q | Bytes an account may make live per 24 hours (B) |
| `HANGAR_DRIVE_DEVICE_BUDGET` | half the account budget | Bytes one device may make live per 24 hours; at most the account budget |
| `HANGAR_DRIVE_DISK_RESERVE` | `1GiB` | Below this much free disk space, uploads are refused, and also below 1% of the file system's inodes (at most 10,000), where it has a fixed number of them (ext4 does, btrfs does not); `0` switches both off |
| `HANGAR_DRIVE_PENDING_UPLOAD_DAYS` | `7` | Uploads not yet part of a version stay while their device keeps uploading, up to this many days after each upload, from `1` to `365` (M); a device that uploads nothing for 25 hours (the device budget's day plus an hour, so a device the budget holds back keeps them) loses them. The largest single file a device can upload is about `min(Q, M × device budget)`; the server warns at start when that is below the quota. Uploads that were cancelled or left behind take the device's share of the quota until the folder is in sync again; then the app has them removed (app and server from 0.4.0). With an older app, or while the folder is paused or cannot get in sync, they stay for up to M days. Raise it if single files take longer than this to upload; `1` keeps every such upload a day at most |
| `HANGAR_DRIVE_TRUSTED_PROXIES` | empty | Comma-separated addresses of reverse proxies (CIDR ranges are accepted; prefer the exact address); must be empty with TLS in the server |
| `HANGAR_DRIVE_RECORD_CAP` | `64MiB` | Bytes of encrypted account records (folder keys, folder list, device names) per account (R) |
| `HANGAR_DRIVE_HEAVY_REQUESTS` | `4` | Commits and record writes worked on at once, from `1` to `4`; their bodies are held in memory, and a waiting commit holds one of the server's 8 database connections, so at most half of them go to commits |
| `HANGAR_DRIVE_UPLOADS_PER_ACCOUNT` | `32` | Uploads one account may have in flight at once, over all its devices. A device sends at most 16, of them at most 4 larger than 256 KiB; if the server refuses one because all are taken, it goes on with 4 and tries more again later. Each takes up to 0.8 MiB of memory while it arrives, so an account up to about 26 MiB: with the memory limit of `docker-compose.yml` and more than about four accounts that upload large files at the same time, lower it (`8` was the default up to 0.3.4) or raise the memory limit |
| `HANGAR_DRIVE_UPLOADS_PER_MINUTE` | `3000` | Uploads one account may start per minute, over all its devices, from `60` to `12000`. Every file is at least two uploads, so the default allows about 25 small files a second; raise it if a first sync of many small files is too slow and the disk keeps up. A device's limit for all its calls grows with it. High values only make sense with few accounts you trust: every upload goes through the one database write path, so one account at a high rate can slow the uploads of all others. If you host accounts of people you do not know, consider a lower value: every object takes an inode, which the quota does not count |
| `HANGAR_DRIVE_CONNECTIONS_PER_IP` | `128` | Open connections per client address (a device needs up to 22 under full load); while the server's connection slots run short, a client network (IPv4 /24, IPv6 /48) gets four times as many, at most 1024; a trusted proxy may hold 2048 (half of the server's 4096 slots) and has no network cap |
| `HANGAR_DRIVE_TLS_CERT`, `HANGAR_DRIVE_TLS_KEY` | empty | PEM files for TLS in the server |
| `HANGAR_DRIVE_MIN_CLIENT_VERSION` | empty (off) | The oldest app version the server serves, as `X.Y.Z` (for example `0.2.0`). An older app gets the error `client_outdated` on every call but the health check and stops syncing; from 0.3.0 on it asks the person to update ([Minimum app version](#minimum-app-version)) |
| `HANGAR_DRIVE_GC_INTERVAL_MINUTES` | `60` | Minutes between two garbage collection steps |
| `HANGAR_DRIVE_SHUTDOWN_GRACE_SECS` | `10` | How long a shutdown waits for open requests |
| `HANGAR_DRIVE_ANOMALY_MIN_OBJECTS` | `500` | Replaced or dropped file objects within an hour that always count as a burst; a smaller folder needs `HANGAR_DRIVE_ANOMALY_PERCENT` of its file objects, at least 20 |
| `HANGAR_DRIVE_ANOMALY_PERCENT` | `30` | Share of a folder's data (and of its file objects) a burst must replace or drop; retiring a folder counts as dropping all of it |
| `TOKIO_WORKER_THREADS` | one per CPU the container may use | Threads that serve requests; the default follows a CPU limit (`cpus:` in Compose). File work runs on at most 64 further threads, well within the process limit of `docker-compose.yml` |
| `RUST_LOG` | `info` | Log level |
| `SQLITE_TMPDIR` | `/data/tmp` in the image | Where SQLite writes large temporary tables and sorts; the image's root file system is read-only, so it points into the data volume. The server creates `tmp` in the data folder and empties it at every start |

At every start the server makes its data folder and the `tmp` folder in it private to its own
user (mode `0700`). Outside the image this keeps the database and `server.secret` unreadable
for other users of the host whatever the umask was.

### What the limits protect against

A device that is compromised (for example by ransomware) can rewrite or delete your files. It
cannot delete old versions: no client call deletes anything, and old versions stay for the
retention window. A burst of replaced or dropped files pins the last version before it for 90
days, and every device shows a warning. The quota, the headroom and the budgets keep such a
device from filling your disk with garbage. When an account exceeds a limit, the server logs an
"operator warning" and every device of the account shows a notice.

Such a device also cannot lock the other devices of the account out. Uploads that no commit
has named yet count against the quota only for the device that sent them, and removing a device
deletes them at once and gives back the budget they used. The device budget defaults to half the
account budget, so one device never uses up the budget of the others. One device then uploads at
most half a quota per day; if a first upload of a full quota from a single device should fit in
one day, raise `HANGAR_DRIVE_ACCOUNT_BUDGET` (which raises the disk bound below) or set
`HANGAR_DRIVE_DEVICE_BUDGET` to the account budget (which gives up this protection).

Such a device can also not fill the device log, the list of the account's devices, until it can
no longer be removed: adding devices is limited to 30 per hour and account, and removing a
device is never limited. Calls with a valid session count per device, never against the
limits of its address, so a device in the same household (same public address) cannot lock the
others out, also not with made-up session tokens, and cannot keep them from removing it.
Commits are limited to 30 per minute and device and 120 per account; a device whose commits are
refused 20 times within 10 minutes (other than because another device committed first) waits
for the rest of those 10 minutes, and so does the whole account after 60, so no device can keep
the database busy for the others with commits that never pass. While another commit or record
write waits for one of the `HANGAR_DRIVE_HEAVY_REQUESTS` slots, a large body that arrives slower
than 64 KiB/s on average is cut off and its device tries again; without such a wait a slow
connection only has to finish within two minutes. The storage overview of the app reads the
account's storage report at most once a minute; the server answers it 12 times per minute and
account, since each report reads every retained object of the account. An account gets one
report at a time and the whole server makes two at once: a second report of the same account
is refused at once, and a report that finds the server's two in use waits up to 10 seconds
before it is refused.

A refused call answers `429` with `Retry-After` set to the seconds until the limit that refused
it has room again, so devices wait as long as needed; an upload is told at least 3 s, because
1 s means that every upload slot of the account is taken.

## Disk sizing

With quota Q, headroom H, account budget B per day, retention W days, the days M an upload not
yet part of a version is kept at most, minimum count cap C and record cap R, one account can
keep at most

```
3 × (Q + H) + B × (W + M) + C + R
```

bytes stored, counting each object as at least 4 KiB, plus a few hundred bytes per version for
the version history. With the defaults
(B = Q, W = 30, M = 7, C = Q, R = 64 MiB) that is about `41 × Q`; each day of M adds one
account budget, so `HANGAR_DRIVE_PENDING_UPLOAD_DAYS=1` brings it back to about `35 × Q` at the
price that a single file must finish its upload within a day. Every byte a device makes
reachable again, also through a side commit of a merge, counts against the budget B, so no
device can keep old data stored beyond this bound by declaring it again before the window
ends. This is a worst case for an attacker on a
compromised device; ordinary use stays far below it, since old versions share most of their
data with the current one. On a disk that several accounts share, lower
`HANGAR_DRIVE_ACCOUNT_BUDGET` first.

The log of small uploads (`intake/`) takes up to about 270 MiB more, once for the whole server,
also while a failing disk keeps it from emptying. Otherwise it empties itself a few minutes after
the last upload. Damaged parts kept after a disk error (`.damaged`, see [Logs](#logs)) come on top.

## Admin commands

The commands run in the server container:

```sh
docker compose exec server hangar-drive-server <command>
```

| Command | What it does |
| --- | --- |
| `invite [--days N] [--pin [--cert FILE \| --spki SHA256-HEX]]` | Creates a single-use invite and prints its link ([Invite links](#invite-links)) |
| `status` | Accounts, devices, folders, live and stored bytes, pins, warnings, free disk space |
| `server-key-number [--cert FILE \| --spki SHA256-HEX]` | Prints the server key number (below) |
| `pin list` | Lists anomaly pins |
| `pin lift ACCOUNT COMMIT` | Lifts a pin, for example one set off by a garbage burst |
| `purge retained ACCOUNT [--yes]` | Deletes every version of an account that is not current, at once |
| `purge folder ACCOUNT FOLDER [--yes]` | Deletes one folder with all its versions |
| `purge account ACCOUNT [--yes]` | Deletes an account and everything it holds |
| `gc` | Runs one garbage collection step now |
| `healthcheck` | Used by the image's health check |

`gc` and the purges delete data and refuse to run while the server runs on the same data
folder (the server holds the lock file `server.lock` in it). Stop the server first and run
them in a one-off container:

```sh
docker compose stop server
docker compose run --rm server purge folder ACCOUNT FOLDER
docker compose start server
```

Purges cannot be undone. Without `--yes` they ask you to type the ID of what goes, the folder
ID for `purge folder` and the account ID otherwise, which needs a terminal (`docker compose
run` has one). After a purge, devices that were offline for longer than the retention window
ask their user to confirm the current state.

## Server key number

When devices pin a self-signed certificate, a new key on the server makes them stop syncing and
show "the server identifies itself differently than usual". They never accept a new key on
their own. To confirm the new key, compare the number the device shows with the one the server
prints:

```sh
docker compose exec server hangar-drive-server server-key-number --cert /path/in/container/cert.pem
# or with the SHA-256 of the certificate's public key:
openssl x509 -in cert.pem -pubkey -noout | openssl pkey -pubin -outform DER | openssl dgst -sha256
docker compose exec server hangar-drive-server server-key-number --spki <hex>
```

Both show six groups of five digits. Confirm on the device only if all of them match. When you
renew a self-signed certificate, keep its key, so devices need nothing. With a certificate from
a public authority (Let's Encrypt), devices use the system's trust store and renewals change
nothing.

## Backups (3-2-1)

The server is the backup of your devices against mistakes and compromised clients, but not
against a lost disk or a lost server. Keep three copies of the data on two different media,
one of them off site, for example the live volume, a nightly copy on another disk and a weekly
copy at another place. The data is encrypted, so the copies need no extra encryption to stay
confidential, but keep them away from the people who should not delete them.

A copy holds the whole data folder, not only the objects:

- `drive.sqlite3` (with `drive.sqlite3-wal` and `drive.sqlite3-shm` while the server runs): the
  metadata, that is accounts, device logs, commits, reference lists, pins, sealed records, the
  change feed and the hour each device was last seen (for the device list in the app, rounded
  to the hour, without addresses, deleted when the device is removed). Without it the objects
  cannot be told apart or restored. It holds no file content and no names in the clear, but it
  does show which device wrote what and when, so treat it like the objects. Deleted rows are
  overwritten in the file (`secure_delete`), so an old copy holds only what was in the database
  when it was taken.
- `server.secret`: the 32 byte key of the sign-in challenges and of the tags on session
  tokens. Without it the server makes a new one. That invalidates challenges in flight and
  signs out every device; each one signs in again on its next request without any action by
  its user. It is still a secret: whoever holds it can forge challenges and token tags of this
  server (not proofs or sessions, which need a device's key), so keep the copies as protected
  as the volume and never in a public place.
- `objects/`: the encrypted objects.
- `intake/`: the log of the small objects stored last. After a power failure the server writes
  their files again from it, so it belongs to every copy, above all to a snapshot of the volume
  taken while the server runs. After a normal stop the files in `objects/` are complete without
  it.

Leave `invite-link.txt` out, as the command below does: whoever reads it can create an account on
your server, and the server makes a new one by itself.

A consistent copy needs the database and the objects from the same moment. The simplest way is
a short stop:

```sh
docker compose stop server
docker run --rm --entrypoint sh \
  -v hangar-drive_drive-data:/data:ro -v "$PWD":/backup \
  caddy:2.10.2-alpine@sha256:4c6e91c6ed0e2fa03efd5b44747b625fec79bc9cd06ac5235a779726618e530d \
  -c "umask 077 && tar czf /backup/drive-$(date +%F).tar.gz \
      --exclude ./invite-link.txt -C /data . \
      && chown $(id -u):$(id -g) /backup/drive-$(date +%F).tar.gz"
docker compose start server
```

(The volume name is `<project folder>_drive-data`; `docker volume ls` shows it.) Devices that
are offline for those seconds catch up afterwards.

The archive holds `server.secret`, so it is a secret itself: the command writes it with mode
`0600` (`umask 077`) and gives it to your user. Store and move it only where the volume itself
may go. The command runs `tar` from the Caddy image that `docker-compose.yml` already pins by
digest; any image with a shell and `tar` works, ideally pinned by digest the same way.

To restore, stop the server, replace the volume's contents with the copy and start it again.
Devices then see an older state than they knew. They do not take it silently: each one pauses
the affected folders and asks its user to confirm, ideally after comparing the folder safety
number with another device, and then publishes its local changes on top of the restored state.
Changes made after the backup survive on the devices that had them.

A restored copy also holds the device list as it was then. A device removed after the backup
is listed again and can sign in, so open the device list on one of your devices right after the
restore and remove every device that you removed since the copy was taken.

## Updates

**Back up before every update** ([Backups](#backups-3-2-1)). An update may change
the database, and an older server does not start with a changed one: the only way back is the
backup from before the update.

```sh
git pull                 # the Compose file names the new release's image
docker compose pull
docker compose up -d
```

Built from the source instead: `git pull` and `docker compose up -d --build`. To build the image for another machine, for example an ARM64 NAS, from an x86-64 one (both
platforms are cross-compiled, nothing runs under emulation):

```sh
docker buildx build -f server/Dockerfile --platform linux/amd64,linux/arm64 \
  --build-arg VERSION=<version> --build-arg REVISION=$(git rev-parse HEAD) \
  --build-arg SOURCE_DATE_EPOCH=$(git log -1 --format=%ct) \
  -t <registry>/hangar-drive-server:<version> --push .
```

`VERSION` and `REVISION` go into the image's labels; `SOURCE_DATE_EPOCH` makes BuildKit date
the image by the last commit instead of the build time, so the same commit gives the same image
metadata.

Database migrations run at the start. If the server did not stop normally, or shortly after uploads,
it first writes the last small uploads again from `intake/` and answers only then. On a slow disk
this can take minutes; the log says when it begins and ends, and the container shows `starting`
meanwhile, for up to five minutes. App and server are released together; the health
endpoint reports the protocol version.

### Going back to an older version

Version 0.4.0 changes the database: 0.3.4 and older do not start with it any more. To go back,
stop the server, restore the backup from before the update ([Backups](#backups-3-2-1)), set the
`image` line in `docker-compose.yml` back to the old version and only then start it with
`docker compose up -d`; the new version would change the restored database again at once. If you
build from the source, check out the old version's tag instead and add `--build`. Each device
then asks its user to confirm the older state; changes made since the backup survive on the devices
that had them.

### Minimum app version

`HANGAR_DRIVE_MIN_CLIENT_VERSION` keeps apps older than a version away from your server. Every
app names its version with each call (`User-Agent: hangar-drive/X.Y.Z`, since 0.1.0); one below
the minimum is refused before anything else of the call, and its files stay as they are on its
disk. The setting is off by default, because a server update must not cut off devices that have
not been updated yet.

Set it to `0.2.0` once every device of every account runs 0.2.0 or newer. Apps of version 0.1.0
still sync `.git` folders and apply the `.git` another device uploads, which lets a compromised
device of the account run code on them through Git's configuration and hooks; newer apps never
touch `.git`. Apps before 0.3.0 show no message about the refusal: they take it for a server
that does not answer, keep trying, show the server as not responding after two minutes and stop
syncing. So update such a device by hand before you set the minimum. From 0.3.0 on, the app
shows that it needs an update and asks the server again only once an hour, at once when it
starts again (after its update, for example), and at once when the person chooses "Try now" on
that message. If you lower the minimum again, such an app goes on syncing within the hour, at
once after "Try now" or after a restart. Apps up to 0.3.2 cannot install 0.3.3 or newer from
within the app, because the key that signs updates changed: before you set the minimum to 0.3.3 or
higher, install the new version on those devices by hand.

The version is no access control: any program can name any version. It only keeps honest old
apps away. The log shows a line `operator warning: refused an app below
HANGAR_DRIVE_MIN_CLIENT_VERSION` at most once a minute while such an app tries.

## Logs

`docker compose logs server` shows one line per request with the route pattern, the status and
the time in milliseconds (`ms`), never a path with IDs, a token or any content. Lines with
`operator warning` need your attention: a quota, a budget, a pin, the disk reserve, an
untrusted proxy or a damaged log of small uploads. The last one means that the disk lost data it
had confirmed: check the disk and its cables, and compare with a backup. The server goes on and
keeps the damaged part as `intake/<number>.log.damaged`; delete that file once you are done.
It can hold encrypted content of objects deleted since, so the server deletes it by itself 30
days after it was set aside, unless it may still hold the only copy of an object; then the log says so every day.

Another `operator warning` says that the disk failed to store files of confirmed uploads. Check the
disk, then restart the server: it keeps that part of `intake/` until the restart and writes the
files again from it. If the failure hit a directory, the log names it once, and the server does not
rely on it until the restart. Small uploads go on through `intake/`. Uploads that are written
directly into such a directory are refused: large ones, and all once `intake/` is full.

The logging settings in `docker-compose.yml` keep at most five log files of
10 MB each.

An hour after every start, and then once a day, the server removes object files that no
database entry names (left by a crash between storing a file and recording it).
