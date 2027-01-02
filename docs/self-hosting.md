<!--
TBD (not confirmed from the code; resolve before the public release, then delete this comment):
- docs/dev/relay-counts.md is on its own branch; the link works once it is merged.
- Pruning inactive device rows: #490 covers access control; whether it also covers pruning is not stated.
- Moving relays: no tool moves existing pairs to another relay; the steps below (unpair, pair again) are inferred from the pairing code.
- Desktop app: there is no relay setting in the UI. BATONLY_RELAY is read from the app's environment; how to set it for a GUI launch on each OS is not documented or tested.
- The Caddy, nginx and systemd examples were written from the code, not run as shown.
- Listening on "[::]" (dual stack) has not been tested.
-->

# Self-hosting the relay

The relay is the server that Batonly devices use to reach each other. A's app and B's connector both dial out to it. It holds messages until the other device picks them up. You can run your own relay instead of the hosted one. The same `batonly-relay` binary serves both.

This guide covers what the relay sees, how to install and configure it, how to run it behind TLS, how to point the apps at it, and what the relay's licence lets you do and what needs our permission.

## What the relay does and does not see

Every message between two devices is a sealed envelope. It is encrypted end to end with keys that only the two devices hold. The relay never holds a decryption key. It reads the envelope header to route it and never decrypts the body.

The relay **cannot** see:

- task content, file names, agent names, skills, grants or usage
- blob (file) contents
- the pairing secret or the safety code
- what runs over a Mode 3 stream

The relay **does** see this metadata:

- device IDs (public keys) of sender and recipient, so it knows which devices are paired with each other
- when each device connects, from which IP address, and for how long
- the envelope header (`v`, `id`, `from`, `to`, `ts`, `ttl`, `alg`, `rkid`, `epk`, `nonce`) and the padded size
- blob sizes, the uploader and the allowed readers
- pairing tokens (values derived from the secret, not the secret)
- for each stream: the two device IDs, open and close times, and byte counts and timing in each direction

The relay can drop, delay or reorder envelopes, or refuse service. It cannot read, change or forge them. Devices notice drops and replays. The full table is in [protocol/relay.md § What the relay can and cannot see](protocol/relay.md#what-the-relay-can-and-cannot-see).

If you run a relay for other people, you hold this metadata about them. Keep it private.

## Requirements

- A Linux or macOS host. The release ships Linux x86_64, macOS (universal) and Windows x86_64 builds. This guide assumes Linux with systemd 247 or later.
- For the Linux release binary: glibc 2.34 or later. That covers Ubuntu 22.04+, Debian 12+, RHEL, Rocky and Alma 9+, and Amazon Linux 2023. On older systems, build from source.
- A DNS name for the relay. Clients sign the host name they dial, so the relay must know it (`relay_id`).
- A TLS certificate for that name, either loaded by the relay itself or by a reverse proxy in front of it.
- An accurate clock (NTP). The relay refuses a device whose clock is more than 5 minutes off.
- An SSD for the database (see [Sizing](#sizing)).
- Optional: an S3-compatible bucket (for example MinIO, Cloudflare R2 or AWS S3) for file transfers that survive a restart.

### Sizing

These are estimates from the relay's data structures, not measurements.

**Memory.** The process itself takes about 50 MiB. Each online device adds about 0.3 MiB when idle and up to about 2 MiB when busy (WebSocket and TLS buffers, one round of deliveries). Each active Mode 3 stream adds about 3 MiB. With the memory blob backend, add `blobs.memory_max_bytes`.

| Online devices | Memory |
| --- | --- |
| 100 | about 100 MiB (250 MiB if all busy) |
| 1,000 | 350 MiB to 2 GiB |
| 4,096 (the default `max_connections`) | about 1.3 GiB idle, up to about 8 GiB in theory |

**Disk.** Normal use is well under 5 MiB per device. The worst case is about 125 MiB per device: a full mailbox (`mailbox_bytes`, 100 MiB, plus SQLite overhead), 50,000 de-duplication rows, and a week of connection log at the login limit. That is about 12 GiB for 100 devices. `limits.mailbox_bytes` is the setting that caps disk use. Keep twice the database size free for SQLite's write-ahead log and for backups.

**CPU.** The relay writes to SQLite through one connection and waits for each write to reach the disk, so every push and ack costs an fsync. Throughput depends on how fast the disk syncs, which is why an SSD matters. One vCPU is enough for hundreds of devices. The peak is the burst of TLS handshakes when every device reconnects after a restart.

## Install

### From a release

Each release archive (`batonly-<version>-<platform>.tar.gz` or `.zip`) holds `batonly`, `batonly-connector`, `batonly-relay` and `BUILDINFO.txt`. Check the signature and hashes first, as [dev/releases.md § Verifying a release yourself](dev/releases.md#verifying-a-release-yourself) describes:

```sh
minisign -Vm SHA256SUMS -p minisign.pub
sha256sum -c SHA256SUMS --ignore-missing
tar -xzf batonly-<version>-linux-x86_64.tar.gz
sudo install -m 0755 batonly-relay /usr/local/bin/batonly-relay
batonly-relay --version
```

The Linux binary needs glibc 2.34 or later. On an older distribution, build from source. The built-in updater does not update `batonly-relay`; you upgrade it yourself.

### From source

You need the Rust toolchain pinned in `rust-toolchain.toml` (rustup installs it on first use) and a C compiler (SQLite and the crypto library are compiled from source).

```sh
git clone https://github.com/rehatch-ai/batonly-public.git
cd batonly-public
git checkout <release tag>
cargo build --release --locked -p batonly-relay
sudo install -m 0755 target/release/batonly-relay /usr/local/bin/batonly-relay
```

The `tls` feature is on by default. Without it (`--no-default-features`) the relay can only serve plain `ws://` on loopback behind a proxy.

### Try it out

This runs a relay on loopback with everything in memory. Nothing survives a restart.

```sh
batonly-relay serve --listen 127.0.0.1:8443 --in-memory
curl -s http://127.0.0.1:8443/health
# {"status":"ok"}
```

A client on the same machine can then use `ws://localhost:8443/v1/ws`. Use `localhost`, not `127.0.0.1`: clients sign the host name in the URL, and the default `relay_id` is `localhost`, so `ws://127.0.0.1:8443/v1/ws` fails to log in. To use the address instead, add `--relay-id 127.0.0.1`.

## Configuration

The relay reads a TOML file, then environment variables, then command-line flags. Later ones win.

```sh
batonly-relay serve --config /etc/batonly-relay/relay.toml
```

Unknown keys are errors, so a typo stops the relay from starting. The relay also checks the values at start and names the rule that failed.

### Flags and environment variables

| Flag | Environment variable | What it sets |
| --- | --- | --- |
| `--config FILE` | `BATONLY_RELAY_CONFIG` | The TOML file |
| `--listen ADDR` | `BATONLY_RELAY_LISTEN` | `listen` |
| `--db FILE` | `BATONLY_RELAY_DB` | `db` |
| `--in-memory` | | Keep the mailbox in memory (no `db`) |
| `--relay-id HOST` | `BATONLY_RELAY_ID` | `relay_id` |
| `--tls-cert FILE` | `BATONLY_RELAY_TLS_CERT` | `tls.cert` (needs the key too) |
| `--tls-key FILE` | `BATONLY_RELAY_TLS_KEY` | `tls.key` (needs the cert too) |
| `--behind-proxy` | `BATONLY_RELAY_BEHIND_PROXY` | `behind_proxy` |
| | `BATONLY_RELAY_S3_ACCESS_KEY_ID` | `blobs.s3.access_key_id` |
| | `BATONLY_RELAY_S3_SECRET_ACCESS_KEY` | `blobs.s3.secret_access_key` |
| | `BATONLY_RELAY_LOG` | Log filter (see [Logs](#logs)) |

The relay refuses to start without `db` unless you pass `--in-memory`.

### Top-level keys

| Key | Default | Meaning |
| --- | --- | --- |
| `listen` | `127.0.0.1:8443` | Address and port to listen on |
| `db` | none | SQLite file for mailboxes, allowlists, pairing tokens and the connection log. Required unless `--in-memory`. A new file is created readable by its owner only (`0600` on Unix; on Windows no mode is set and the file gets its folder's ACL); an existing file keeps its mode, see [Upgrades](#upgrades) |
| `relay_id` | `localhost` | The host name clients dial, lowercase, without the port. Must match the host in the relay URL, or every `auth` fails. The start-up check refuses `localhost` with `[tls]`, a public `listen` or `behind_proxy` |
| `behind_proxy` | `false` | Serve plain `ws://` to a TLS-terminating reverse proxy on the same host. The client IP is the last `X-Forwarded-For` entry, and the advertised stream URL is `wss://`. `listen` must be loopback, and `relay_id` must not be `localhost`. If a loopback peer sends `X-Forwarded-For` while this is off, the relay logs a warning once |
| `conn_log_days` | `7` | Days to keep the connection log (device ID, IP, times). 1 to 7 |

### `[tls]`

| Key | Meaning |
| --- | --- |
| `cert` | Certificate chain, PEM |
| `key` | Private key, PEM (PKCS#8, PKCS#1 or SEC1) |

Without `[tls]`, `listen` must be a loopback address.

### `[proxy]`

For a relay behind Cloudflare that serves TLS itself.

| Key | Default | Meaning |
| --- | --- | --- |
| `trusted` | `"none"` | `"cloudflare"`: take the client IP from `CF-Connecting-IP`, but only when the TCP peer is inside Cloudflare's published ranges |
| `ranges_file` | none | A file of CIDR ranges (one per line, `#` comments) that replaces the list built into the binary. Needs `trusted` |

You can't set both `proxy.trusted` and `behind_proxy`.

### `[blobs]`

The blob store carries files too large for an envelope. It is off by default. With it off, the relay logs a warning at start, `hello` omits the `"blobs"` feature (so apps can say so before an upload), and file transfers fail with `relay.bad_request`.

| Key | Default | Meaning |
| --- | --- | --- |
| `backend` | `"off"` | `"off"`, `"memory"` or `"s3"` |
| `db` | none | SQLite file for blob records. Required when `db` is set. Created owner-only like `db` |
| `put_url_ttl_secs` | `900` | Lifetime of an upload URL, 1 to 3600 |
| `get_url_ttl_secs` | `300` | Lifetime of a download URL, 1 to 3600 |
| `upload_grace_secs` | `960` | How long an upload may keep arriving after its URL expired, 30 to 86400 (1 to 86400 when `relay_id` is a loopback host, for local tests) |
| `max_readers` | `8` | Most readers on one blob, 1 to 64 |
| `max_total_bytes` | `10737418240` (10 GiB) | Blob bytes the whole relay may hold, counting every stored record (doomed ones included). Over it, uploads get `relay.quota_exceeded`. With the backend on it must be a finite value of at least `limits.blob_max_size`; the relay refuses to start otherwise. The default is `batonly_core::file::FRIEND_STORAGE_TOTAL_BYTES`, the Phase 3 aggregate friend-file limit |
| `public_url` | listen address on loopback | Memory backend: the `https://` base URL clients reach `/v1/blobs/` at. Required unless both `relay_id` and `listen` are loopback. **Set it behind a reverse proxy.** A loopback `public_url` is refused when `relay_id` is not loopback, since clients refuse such download URLs |
| `memory_max_bytes` | 256 MiB | Memory backend: total bytes held in memory |
| `transfer_min_rate` | 8 KiB/s | Memory backend: slowest transfer rate the relay waits for |
| `max_transfers_per_device` | `8` | Memory backend: uploads and downloads one device may have in flight, 1 to 256 |

The memory backend keeps file contents in the relay's memory and loses them on restart. The S3 backend keeps them in a bucket.

With the memory backend, keep `limits.blob_bytes` (one device's quota) at most half of the store (the smaller of `memory_max_bytes` and `max_total_bytes`). Otherwise one pair of devices can fill it for everyone, and the relay logs a warning at every start. The defaults (1 GiB per device, 256 MiB store) trigger that warning, so set both, as in the examples under [TLS](#tls).

### `[blobs.s3]`

| Key | Default | Meaning |
| --- | --- | --- |
| `endpoint` | | `https://host[:port]`, no path (`http://` only on loopback) |
| `bucket` | | Bucket name |
| `region` | `"auto"` | Region (`auto` for R2, `us-east-1` for MinIO) |
| `path_style` | `true` | Path-style URLs; `false` for virtual-hosted style |
| `access_key_id` | | Prefer the environment variable |
| `secret_access_key` | | Prefer the environment variable. Never logged |

**The bucket must have a lifecycle rule that deletes every object after `limits.blob_max_ttl` plus one day** (8 days with the defaults). It is the backstop for objects the relay could not delete. Clients download straight from the bucket with pre-signed URLs, so its endpoint must be reachable from the internet.

The relay deletes an object with a pre-signed `DELETE` that is valid for only 60 seconds, and the storage service checks that window against its own clock. Keep the relay host's clock accurate with NTP: a clock that runs more than about a minute fast or slow makes every delete fail as expired or not yet valid. Failed deletes are retried with backoff, but until one succeeds the object stays in the bucket, so the lifecycle rule above is the only thing that removes it. Do not leave out the rule.

### `[metrics]`

| Key | Default | Meaning |
| --- | --- | --- |
| `listen` | none (off) | Loopback address for `GET /metrics`, for example `127.0.0.1:9600`. Must be loopback and a different port from `listen` |

### `[stream]`

The Mode 3 stream endpoint, `/v1/stream`.

| Key | Default | Meaning |
| --- | --- | --- |
| `enabled` | `true` | Serve `/v1/stream` and advertise the `stream` feature |
| `url` | the host the client dialled | The `stream_url` advertised to clients, `wss://<host>/v1/stream`, on `relay_id`'s host or another host of the same domain. Set it if your proxy rewrites the `Host` header |

### `[browser]`

Web pages that may connect to the relay (the friend's page of a shared card), and the rules for their connections. A connection whose WebSocket upgrade carries an `Origin` header is a browser connection; the apps and the connector send none and none of this applies to them. See [relay.md § Browsers](protocol/relay.md#browsers).

| Key | Default | Meaning |
| --- | --- | --- |
| `origins` | `[]` (no page) | Exact origins whose pages may connect, written as a browser sends them: `https://host` or `https://host:port`, lowercase, no path or trailing slash (`http://` only for a loopback host). An upgrade with any other `Origin` gets HTTP 403. The hosted relay lists `https://pair.batonly.ai`; leave it empty unless you serve the friend's page yourself |
| `new_devices_per_ipv4_per_hour` | `30` | New devices per IPv4 address per hour whose first login comes from a browser; apart from `limits.new_devices_per_ip_per_hour` |
| `new_devices_per_ipv6_per_hour` | `10` | The same per IPv6 /64 |
| `ping_ms` | `30000` | How often the relay pings a logged-in browser connection, so a page stays connected without sending anything (at least 1000 and below `timeouts.idle_ms`, checked when `origins` lists a page) |
| `file_max_bytes` | `67108864` (64 MiB) | Largest file a page may upload, in bytes before it is sealed: the Phase 3 friend-file cap, any file type as opaque bytes (`batonly_core::file::FRIEND_FILE_MAX_BYTES`). The relay refuses a page's `blob.put` whose sealed size is larger (`relay.too_large`). Downloads to a page are not bounded by it. Sealed, it must fit in `limits.blob_max_size` (checked when `origins` lists a page) |
| `file_max_ttl_secs` | `604800` | Longest the relay keeps a file a page uploaded, 60 to 604800 seconds (7 days); `limits.blob_max_ttl` applies too when it is shorter |

A page uploads and downloads files with the same pre-signed URLs as the apps, so the file store must let the listed pages in, and only them:

- **Memory backend:** nothing to set. The relay answers a request from a listed page with `Access-Control-Allow-Origin` and its preflight for `GET` and `PUT`, and refuses one from any other page with HTTP 403.
- **S3 backend:** give the bucket a cross-origin (CORS) rule that allows `GET` and `PUT` from exactly the origins in `[browser] origins`, with at most the `Content-Type` header, and nothing else. Without it every page's transfer fails; with a wider one (`*`, or other origins) other pages can use their visitors' browsers to reach the bucket. For AWS S3 or R2 the rule is:

  ```json
  {
    "CORSRules": [
      {
        "AllowedOrigins": ["https://pair.example.com"],
        "AllowedMethods": ["GET", "PUT"],
        "AllowedHeaders": ["content-type"],
        "MaxAgeSeconds": 600
      }
    ]
  }
  ```

  applied with `aws s3api put-bucket-cors --bucket <bucket> --cors-configuration file://cors.json` (for R2 or another S3-compatible store, add `--endpoint-url` with its endpoint). Change it whenever `origins` changes. The page must also be allowed to connect to the bucket's host in its own `Content-Security-Policy`.

Every browser that joins is a new device, so the relay removes a browser device, with its messages and files, when no other device has had it on its allowlist for 14 days or when it has not signed in for 180 days. These two times are fixed, not settings; a device of the apps is never removed by them. It has its own rule: the relay removes a device of the apps that has not signed in for 365 days ([relay.md § Devices of the apps](protocol/relay.md#devices-of-the-apps-12-months)). See [relay.md § Browsers](protocol/relay.md#browsers).

### `[vitals]`

Opt-in beta usage vitals (`POST /v1/vitals`, G22a). **Off by default**: a relay without it answers 404 on the route. Turn it on only on the relay that collects them for the apps' "send usage vitals" switch. The body is `{event, install_id, app_version, os, ts}` as `application/json` (anything else is 415). The contract (which events, codes and shapes) is `docs/protocol/examples/vitals.vector.json`; the event must be one of a fixed list (`app_opened`, `setup_step_reached:1`..`6`, `setup_completed`, `setup_failed:<code>`, `pair_completed`, `first_task_received`, `sharing_on_day_7`, `update_installed`, `crash:<code>`), a code outside its list is counted as `other`, other fields are dropped, and a body over 1 KiB is refused. **No longer sent from this version (C60, #1461):** `setup_step_reached:1`..`6`, `setup_completed`, `setup_failed:<code>` and `pair_completed` came from the old setup and pair screens, which C44 removed; nothing in the app sends them now (the window has no caller of `vitals_note`), so in the owner's summary a count that stops at that version is not nobody setting up or sharing. The kinds stay in the list, in the relay and in the app's `vitals.rs`, so older apps are still counted. The relay never reads or stores the sender's address or headers for this route (it reads only the body and `Content-Type`) and writes no log line for a request; the answer is a bare status.

| Key | Default | Meaning |
| --- | --- | --- |
| `enabled` | `false` | Serve the route |
| `db` | the relay's `db` path plus `.vitals` | The vitals database (its own file, owner-only; in memory if the relay has no database file; not the relay's own `db`) |
| `retention_days` | `90` | Days raw rows are kept, about (1 to 90); the daily counts (no install ID) stay 730 days |
| `per_install_per_hour` | `60` | Events one install may send an hour (429 with `Retry-After`) |
| `new_installs_per_minute` | `120` | First sights of an install ID per minute: made-up IDs are drawn from this bucket, not the route's |
| `global_per_minute` | `600` | Events the whole route takes a minute |
| `max_rows` | `1000000` | Raw rows kept at once; the oldest go first; one day of `ts` may hold `max_rows / retention_days` of them |
| `body_wait_s` | `5` | Seconds a body may take to arrive (1 to 30) |

The vitals file is **not in the relay's backup** (`backup-relay.sh` copies the mailbox and blob files only): the counts are lost with the disk, and a restored relay has no old raw rows, which is the retention promise.

Something in front of the relay keeps its own records: **Cloudflare's** zone analytics and logs, and **nginx's** `access_log`, see the address. For the privacy promise, turn the proxy's access log off for `/v1/vitals` (nginx: `access_log off;` in that `location`), check what the Cloudflare zone keeps, and add a Cloudflare rate rule for the path: behind Cloudflare the relay has no per-address limit on this route, so the rule is what bounds one sender. The owner's summary (funnel by step, installs per version, crash codes; top 20 of each list) is `batonly-relay vitals --config <file>` (or `--vitals-db <file> --days 30`); there is no web page. Before it is switched on for real users, go through [Usage counts: switching the collector on and off](dev/vitals-switch-on.md). **Switching the collector off does not delete anything:** the 90-day deletion runs only while `[vitals]` is on, so delete the vitals file when you switch it off. To reset the counts: stop the relay and delete the vitals file.

### `[timeouts]`

All in milliseconds.

| Key | Default | Meaning |
| --- | --- | --- |
| `auth_ms` | `10000` | Time a client has to send `auth` |
| `header_ms` | `10000` | Time a client has to send its HTTP request headers |
| `idle_ms` | `90000` | A connection with no traffic for this long is closed |
| `sweep_ms` | `5000` | How often expired envelopes, pairing tokens and old connection logs are deleted |
| `shutdown_grace_ms` | `5000` | How long shutdown waits for connections to close |
| `blob_sweep_budget_ms` | `20000` | Longest one blob sweep runs. Must be above 0 |
| `stats_ms` | `300000` | How often the `stats` log line is written; `0` turns it off |

### `[limits]`

Clients see most of these in the relay's `hello` and adapt to them. The four marked "server only" are not sent to clients.

| Key | Default | Meaning |
| --- | --- | --- |
| `max_frame` | 393,216 bytes | Largest WebSocket frame (envelope). 16,384 to 393,216 |
| `max_ttl` | 1,209,600 s (14 days) | Longest the relay holds an envelope. 60 s to 30 days |
| `push_per_min` | 60 | Sustained pushes per device per minute |
| `push_burst` | 120 | Push burst per device |
| `push_bytes_per_hour` | 20 MiB | Envelope bytes one device may push per hour |
| `mailbox_items` | 5,000 | Items one mailbox may hold |
| `mailbox_bytes` | 100 MiB | Bytes one mailbox may hold |
| `mailbox_items_per_sender` | 1,000 | Items one sender may hold in one mailbox |
| `mailbox_bytes_per_sender` | 20 MiB | Bytes one sender may hold in one mailbox |
| `peers` | 256 | Peers on one device's allowlist |
| `pair_open_per_hour` | 10 | Pairing tokens one device may open per hour |
| `new_devices_per_ip_per_hour` | 10 | New devices per IP address (IPv6: per /64) per hour |
| `fetch_per_min` | 120 | `fetch` calls per device per minute (burst twice this) |
| `ack_per_min` | 600 | `ack` calls per device per minute (burst twice this) |
| `auth_per_hour` | 300 | Successful logins per device per hour |
| `dedup_per_sender` | 50,000 | Live de-duplication entries one sender may have. Keep it at least 2 × (`mailbox_items_per_sender` + `push_burst` + 60 × `push_per_min`), twice the most a sender holds for one recipient (9,440 with the defaults); the relay logs a warning at start when it is lower ([relay.md § Limits](protocol/relay.md#limits)) |
| `blob_max_size` | 128 MiB | Largest blob (ciphertext). At most `blob_bytes` |
| `blob_bytes` | 1 GiB | Blob bytes one device may hold |
| `blob_items` | 1,000 | Blobs one device may hold |
| `blob_max_ttl` | 604,800 s (7 days) | Longest a blob is kept. 60 s to `max_ttl` |
| `blob_ops_per_min` | 60 | Blob calls per device per minute (burst twice this) |
| `control_ops_per_min` | 60 | Allowlist, pairing-close and purge calls per device per minute (burst twice this) |
| `stream_max_open` | 8 | Stream connections one device may have open |
| `stream_opens_per_peer_per_hour` | 300 | Streams one device may open toward each peer per hour |
| `stream_bytes_per_hour` | 2 GiB | Stream bytes one device may send and receive per hour |
| `stream_pair_bytes_per_hour` | 1 GiB | Stream bytes one pair of devices may move per hour |
| `stream_rate` | 4 MiB/s | Bytes per second one stream may move |
| `stream_idle_s` | 900 | A stream with no frames for this long is closed. At most 3600 |
| `stream_rendezvous_s` | 120 | How long a stream waits for its peer. At most 3600 |
| `stream_hold_s` | 300 | How long a dropped end waits to come back. At most `stream_idle_s` |
| `stream_frame_max` | 65,600 bytes | Largest stream frame. 1,024 to 1,048,576 |
| `max_connections` | 4,096 | Server only. Open TCP connections at once |
| `max_tls_handshakes` | 256 | Server only. TLS handshakes in progress at once |
| `preauth_per_ip` | 32 | Server only. Connections one IP may hold before logging in |
| `upgrades_per_ip_per_min` | 60 | Server only. WebSocket upgrades per IP per minute (burst twice this) |

What each limit does when it is hit is in [protocol/relay.md § Limits](protocol/relay.md#limits) and [§ Streams](protocol/relay.md#streams-mode-3).

## TLS

The relay must sit behind TLS, either its own certificate or a reverse proxy. The apps refuse a plain `ws://` relay URL except to `127.0.0.1`, `::1` or `localhost`, which is for development:

- A's command line and desktop app check the URL when they create a pairing link (`--relay` or `BATONLY_RELAY`), and every app checks it when it reads one (`parse_relay_url` in `crates/batonly-core/src/pairing.rs`).
- The connector refuses a `ws://` relay URL unless it is a loopback address, whether it comes from `relay` in `connector.toml`, from `--relay`, or from the relay the paired devices use. `batonly connector doctor` shows the Relay check as FAIL. An existing setup that points the connector at `ws://` on a LAN host no longer starts. Error messages show only the scheme, host and port of the URL.
- After pairing, devices use the relay URL saved with each peer, which was checked when the link was made.

The relay enforces it too: without `[tls]` it starts only on a loopback address.

You have two choices.

### Option 1: the relay serves TLS itself

Give the relay a certificate and key and let it listen on a public address. It speaks HTTP/1.1 only.

```toml
listen = "0.0.0.0:443"
relay_id = "relay.example.com"
db = "/var/lib/batonly-relay/relay.db"

[tls]
cert = "/run/credentials/batonly-relay.service/relay.pem"
key = "/run/credentials/batonly-relay.service/relay.key"

[blobs]
backend = "memory"
db = "/var/lib/batonly-relay/blobs.db"
public_url = "https://relay.example.com"
memory_max_bytes = 1073741824   # 1 GiB; keep MemoryMax= in the unit above this

[limits]
blob_bytes = 268435456          # 256 MiB per device, at most half the store
```

**Certificate changes take effect on restart.** The relay reads the certificate once, at start; there is no hot reload, no file watcher and no reload signal (`SIGHUP` does not reload it), by decision (owner, 2026-12-01, workshop issue 493). After you renew it, restart the relay, which drops every connection (clients reconnect) and loses memory-backend files. With certbot, for example: `--deploy-hook "systemctl restart batonly-relay"`. If you use short-lived ACME certificates, option 2 avoids these restarts, since the proxy reloads certificates on its own. Port 443 needs `CAP_NET_BIND_SERVICE` (see [Running as a service](#running-as-a-service)), or use a port of 1024 or above and put it in the URL (`wss://relay.example.com:8443/v1/ws`).

### Option 2: a reverse proxy on the same host

The relay listens on loopback with plain `ws://`, and a proxy on the same host terminates TLS.

```toml
listen = "127.0.0.1:8443"
relay_id = "relay.example.com"   # not "localhost": the relay refuses that with behind_proxy
behind_proxy = true
db = "/var/lib/batonly-relay/relay.db"

[blobs]
backend = "memory"
db = "/var/lib/batonly-relay/blobs.db"
public_url = "https://relay.example.com"   # required with the memory backend; see below
memory_max_bytes = 1073741824

[limits]
blob_bytes = 268435456
```

**Set `behind_proxy = true`.** Without it, the relay still starts (and logs a warning once when a loopback peer sends `X-Forwarded-For`), but:

- every client looks like `127.0.0.1`, in the per-IP limits and in the connection log
- all clients share the 32 connections allowed before login (`preauth_per_ip`), and the relay closes extra connections outright, which clients see as proxy errors (502)
- the relay advertises the Mode 3 stream URL as `ws://…/v1/stream`, which clients refuse, so Mode 3 never connects

**Set `relay_id` and `blobs.public_url`.** The relay refuses to start with `behind_proxy` and `relay_id = "localhost"` (every login would fail), with a memory backend and no `public_url`, or with a loopback `public_url` while `relay_id` is not loopback (clients would refuse the download URLs) (workshop issue 492).

`behind_proxy` trusts `X-Forwarded-For`, so the relay requires a loopback `listen`. A proxy on another machine is not supported this way.

The proxy must:

- pass WebSocket upgrades on `/v1/ws` and `/v1/stream`, keeping the `Sec-WebSocket-Protocol` header (`batonly.relay.v1`); without it the relay answers 400
- pass the original `Host` header, or set `[stream] url`
- append the client address to `X-Forwarded-For`, as a bare IP address: the relay reads only the last entry, and answers 400 to an upgrade whose last entry is anything else (`unknown`, `address:port`)
- pass `/health` and, with the memory blob backend, `/v1/blobs/`
- allow request bodies up to `limits.blob_max_size` (memory backend), and not buffer them
- keep idle WebSockets open well past 90 s (streams can sit quiet up to `stream_idle_s`)

With the memory blob backend, also set `public_url = "https://relay.example.com"` under `[blobs]`.

Caddy does all of this by default:

```caddyfile
relay.example.com {
	reverse_proxy 127.0.0.1:8443
}
```

`caddy reload` closes live WebSockets. Clients reconnect, but if you reload often, set `stream_close_delay` in the `reverse_proxy` block to keep them open across a reload.

nginx needs it spelled out:

```nginx
map $http_upgrade $connection_upgrade {
    default upgrade;
    ''      close;
}

server {
    listen 443 ssl;
    server_name relay.example.com;
    ssl_certificate     /etc/ssl/relay.example.com/fullchain.pem;
    ssl_certificate_key /etc/ssl/relay.example.com/privkey.pem;

    # At least limits.blob_max_size, for memory-backend uploads.
    client_max_body_size 130m;

    location / {
        proxy_pass http://127.0.0.1:8443;
        proxy_http_version 1.1;
        proxy_set_header Host $http_host;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
        proxy_buffering off;
        proxy_request_buffering off;
    }
}
```

Keep `client_max_body_size` at least `limits.blob_max_size` whenever you change that limit.

Don't put a CDN in front of nginx with `behind_proxy = true`. The relay takes the **last** `X-Forwarded-For` entry, which would then be the CDN's edge server, so every client would share a handful of addresses. For Cloudflare, use the setup below instead.

### Behind Cloudflare

If Cloudflare proxies the name, let the relay serve TLS itself (option 1, for example with a Cloudflare Origin certificate) and set `[proxy] trusted = "cloudflare"`. The relay then takes the client IP from `CF-Connecting-IP`, but only from Cloudflare's own addresses. Firewall the port so only Cloudflare's ranges can reach it. Cloudflare refuses request bodies over 100 MB, so set `limits.blob_max_size` below that.

## Running as a service

Run the relay as its own unprivileged user, with a data directory only that user can read. This systemd unit fits option 2 (reverse proxy).

```ini
# /etc/systemd/system/batonly-relay.service
[Unit]
Description=Batonly relay
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=batonly-relay
Group=batonly-relay
ExecStart=/usr/local/bin/batonly-relay serve --config /etc/batonly-relay/relay.toml
Environment=BATONLY_RELAY_LOG=warn,batonly_relay=info
Restart=on-failure
RestartSec=5s
# The relay closes live connections with 1012 and waits up to 5 s.
TimeoutStopSec=20s
LimitNOFILE=65536

# Data: /var/lib/batonly-relay, owned by the service user, mode 0700.
StateDirectory=batonly-relay
StateDirectoryMode=0700
UMask=0077

CapabilityBoundingSet=
AmbientCapabilities=
NoNewPrivileges=yes
ProtectSystem=strict
ReadWritePaths=/var/lib/batonly-relay
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectKernelLogs=yes
ProtectControlGroups=yes
ProtectClock=yes
ProtectHostname=yes
ProtectProc=invisible
ProcSubset=pid
RemoveIPC=yes
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX

# Cap memory (see Sizing): connection buffers plus, with the memory blob
# backend, memory_max_bytes (1 GiB in the examples above).
MemoryMax=3G
TasksMax=1024
RestrictNamespaces=yes
RestrictRealtime=yes
RestrictSUIDSGID=yes
LockPersonality=yes
MemoryDenyWriteExecute=yes
SystemCallArchitectures=native
SystemCallFilter=@system-service
SystemCallFilter=~@privileged @resources
SystemCallErrorNumber=EPERM

[Install]
WantedBy=multi-user.target
```

Set it up:

```sh
sudo useradd --system --user-group --no-create-home --shell /usr/sbin/nologin batonly-relay
sudo install -d -m 0755 /etc/batonly-relay
sudo install -m 0644 relay.toml /etc/batonly-relay/relay.toml
sudo systemctl daemon-reload
sudo systemctl enable --now batonly-relay
curl -s http://127.0.0.1:8443/health
```

For option 1 (the relay serves TLS on port 443), change the unit:

- Allow the low port: `CapabilityBoundingSet=CAP_NET_BIND_SERVICE` and `AmbientCapabilities=CAP_NET_BIND_SERVICE`.
- Keep the certificate and key in a root-only directory (`sudo install -d -m 0700 -o root -g root /etc/batonly-relay/tls`, key mode 0600), and hand them to the service with `LoadCredential=relay.pem:/etc/batonly-relay/tls/relay.pem` and `LoadCredential=relay.key:/etc/batonly-relay/tls/relay.key`. The service then reads them under `/run/credentials/batonly-relay.service/`, as in the TOML above. `LoadCredential=` needs systemd 247 or later. systemd copies the files only when the service starts, which is one more reason a renewed certificate needs a restart.

Always set `MemoryMax=`. Connection buffers alone can reach gigabytes near `max_connections` (see [Sizing](#sizing)). With the memory blob backend, size it at `blobs.memory_max_bytes` plus that.

Keep S3 credentials out of `relay.toml`. Put them in an environment file readable only by root and add `EnvironmentFile=/etc/batonly-relay/s3.env` to the unit.

## Pointing the apps at your relay

Each device uses one relay. The relay URL is `wss://<your host>[:port]/v1/ws`.

**The pairing link carries the relay.** The device that creates a link puts its relay's URL in it. The device that uses the link connects to that relay. After pairing, both devices keep using it. So only the device that creates the first link needs to be told about your relay.

- **Command line:** `batonly pair show --relay wss://relay.example.com/v1/ws`, or set `BATONLY_RELAY` in the environment.
- **Desktop app:** there is no relay setting in the app. It reads `BATONLY_RELAY` from its environment when it starts. Without it, a first pair uses the hosted relay.
- **Joining:** `batonly pair join <link>` and the desktop app's Pair dialog use the relay named in the link. The desktop app shows that relay's host before you press Pair, and warns when it isn't the usual one.
- **Connector (B's side):** by default it uses the relay its paired peers use. To override it, set `relay = "wss://relay.example.com/v1/ws"` in `connector.toml`, or pass `--relay` to `batonly connector run`. The connector warns when its relay differs from the one the devices paired on: if it is wrong, the peers' messages never arrive. Leave it unset unless you have a reason.

A device that is already paired on one relay refuses a link that names another. To move a device to your relay, unpair its peers and pair again with a link from your relay. Pairs don't move between relays.

## Upgrades

Releases bundle the relay with the apps, at the same version.

**Compatibility.** Any version 1 app works with any version 1 relay. Newer features need a newer relay: an older relay doesn't advertise them, and answers requests it doesn't know with `relay.bad_request`. The apps update themselves, but the relay doesn't, so run a relay at least as new as the apps that use it.

**Protocol versions.** The wire protocol is version 1, and the relay's WebSocket subprotocol is `batonly.relay.v1`. Within version 1, changes are additive only: new optional fields and features, which older peers ignore. A breaking change would be version 2. The relay lists the versions it speaks in `hello`, and devices list theirs in `auth`. If they share none, the relay closes with 4002. Optional features, such as Mode 3 streams, are advertised in `hello`. A client uses a feature only if the relay advertises it, so an older relay just means fewer features. See [protocol/README.md § Versioning policy](protocol/README.md#versioning-policy).

**Database schema.** Each SQLite file carries a schema version, and the relay opens only a file whose version matches its own exactly. Within a version a release may add a column that has a default, at the first start (Phase 2D added the kind of each pairing token this way); a relay from before it still opens the file and ignores the column, so going back stays possible. There are no other migrations. So a release that changes the schema version needs a migrate step, or every device has to pair again. Read the release notes before you upgrade.

The error for a mismatched file says "start from a new file". **Don't, unless you accept that every device pairs again:** a new file has no allowlists (see [Backups](#backups)).

**File modes.** A relay creates a new database file (`db`, the blob store's `db`, and their `-wal` and `-shm` files) readable by its owner only (`0600` on Unix). Files made by an older relay keep their mode. When you upgrade from a version that did not do this, make them owner-only once, with the relay stopped: `sudo sh -c 'chmod 600 /var/lib/batonly-relay/*.db*'` (use your `db` paths; the glob covers the `-wal` and `-shm` files). On Windows the relay sets no mode: the files get their folder's ACL, so keep the folder readable by the service account only.

**Rollback.** To go back to an older relay, put back the older binary. If the schema changed between the two versions, also restore the database backup you took before the upgrade; the older relay can't open the newer file.

**Steps:**

1. Back up the databases (see below).
2. Replace the binary.
3. `sudo systemctl restart batonly-relay`
4. Check `/health` and the log.

On stop, the relay stops accepting connections, so new ones are refused (behind a proxy, clients get the proxy's 502). A WebSocket upgrade that arrives on a connection already open gets HTTP 503. Live WebSockets are closed with close code 1012 ("relay restarting"), and the relay waits up to `timeouts.shutdown_grace_ms` for them. Clients reconnect with backoff. Envelopes in the SQLite mailbox survive the restart. Rate-limit counters reset. Memory-backend file contents are lost; their records are marked gone at start, and those files answer `relay.not_found`.

## Backups

**Back up `db` and `blobs.db` to keep waiting messages and files across a rebuild.** The relay keeps each device's allowlist (which devices may send to it), but the devices keep their pairs themselves: on each connection the connector and the apps put back every verified paired device the relay's allowlist lacks, and the friend's page allows the owner's computer again after every sign-in (workshop issue 489). So a lost database costs no pairing: each device is registered again with its own key when it connects, and puts its verified paired devices back on its allowlist. What a lost database does lose is what waited in it: messages not yet fetched, `expired` notices, de-duplication entries, open pairing and invite links, and the records of files (their objects stay in the bucket until its lifecycle rule removes them).

What the relay stores, and for how long:

| Data | Where | Kept |
| --- | --- | --- |
| Devices (public key, counters, last sign-in) | `db` | Until the device purges itself (on uninstall), or the relay removes it: a device of the apps 365 days after its last sign-in, a browser device after 14 days on no allowlist or 180 days without a sign-in ([relay.md § Devices of the apps](protocol/relay.md#devices-of-the-apps-12-months)). A device that signs in again is registered again with the same key |
| Peer allowlists | `db` | Until a device removes a peer, or the device or the peer is purged or removed |
| Mailbox items (sealed envelopes) | `db` | Until acknowledged, or until they expire (at most `max_ttl`, 14 days) |
| `expired` notices (envelope ID, recipient, expiry time) | `db`, in the sender's mailbox | When an envelope expires unacknowledged, a notice is kept for another `max_ttl`, or until the sender acknowledges it: up to about 28 days after the push |
| De-duplication entries (sender, envelope ID) | `db` | While the envelope waits, then at most one more hour after it is acknowledged, purged or expires on the relay. The row is deleted by the next sweep (every `sweep_ms`, 5 s by default), so at most `max_ttl` plus an hour plus one sweep interval after the push. When the envelope was acknowledged or purged before its relay expiry, the entry's stored end time shows when that happened (it is that time plus an hour, unless the stated lifetime ends sooner). At every start the relay also shortens entries an older relay left longer: to at most an hour from then for an acknowledged or purged envelope whose relay expiry is still ahead, and to at most an hour after the relay expiry otherwise. That pass is skipped, with a warning, when the clock is behind the newest device registration or connection start on record; such entries then end with the envelope's stated lifetime (at most 30 days) |
| Pairing tokens | `db` | At most 15 minutes, or until used up or closed |
| Connection log (device ID, IP, times) | `db` | `conn_log_days`, at most 7 days. `device.purge` (a user's "Erase my relay data", `batonly relay erase`, which purges each relay the user's pairs use) does not remove these rows: they age out within that time |
| Blob records (uploader, readers, size, expiry) | `blobs.db` | Until the blob expires (at most `blob_max_ttl`, 7 days) and the sweeper has deleted the object |
| Blob contents (ciphertext) | memory or the S3 bucket | At most `blob_max_ttl`, 7 days. After `device.purge` the sweeper deletes them once the upload grace has passed (about half an hour at defaults) |
| Rate-limit counters | memory | Lost on restart |

The databases use SQLite's WAL mode. To back them up while the relay runs, use SQLite's online backup:

```sh
sqlite3 /var/lib/batonly-relay/relay.db ".backup '/backup/relay.db'"
sqlite3 /var/lib/batonly-relay/blobs.db ".backup '/backup/blobs.db'"
```

Or stop the relay and copy each file together with its `-wal` and `-shm` files. Store backups as carefully as the live data: they hold the connection log and the pairing graph.

Safe to lose: rate-limit counters, metrics and memory-backend blobs (senders upload again). Losing queued envelopes loses messages that were waiting; senders get no notice for them.

## Monitoring

### Health

`GET /health` on the public listener answers `200 {"status":"ok"}` while the last mailbox sweep worked, and `503 {"status":"unavailable"}` otherwise. It is `Cache-Control: no-store`. Use it for uptime checks.

To check the WebSocket endpoint, look for `101 Switching Protocols` and a `hello` frame:

```sh
curl -sS -i -N --http1.1 --max-time 5 \
  -H 'Connection: Upgrade' -H 'Upgrade: websocket' -H 'Sec-WebSocket-Version: 13' \
  -H "Sec-WebSocket-Key: $(openssl rand -base64 16)" \
  -H 'Sec-WebSocket-Protocol: batonly.relay.v1' \
  https://relay.example.com/v1/ws
```

### Metrics

With `[metrics] listen` set, the relay serves Prometheus text at `GET /metrics` on that loopback address only. The labels are `version`, `state` and `bucket`; there are no device IDs or IP addresses. Useful series:

- `batonly_relay_healthy`: 1 while healthy
- `batonly_relay_connections{state}`: open connections
- `batonly_relay_auths_total`, `batonly_relay_auth_failures_total`
- `batonly_relay_envelopes_pushed_total`, `batonly_relay_items_delivered_total`, `batonly_relay_envelopes_expired_total`
- `batonly_relay_rate_limited_total{bucket}`: refusals per limit
- `batonly_relay_internal_errors_total`: storage errors
- `batonly_relay_mailbox_max_items`, `_max_bytes`, against `_items_limit` and `_bytes_limit`: the fullest mailbox
- `batonly_relay_blob_bytes` against `batonly_relay_blob_limit_bytes`
- `batonly_relay_streams{state}`, `batonly_relay_stream_bytes_total`

Each scrape reads totals from SQLite, so scrape at most about once a minute. Counters reset on restart. Also watch the free space on the data directory's disk.

### Logs

The relay logs to stderr (journald under systemd). `BATONLY_RELAY_LOG` takes a `tracing` filter; the default is `warn,batonly_relay=info`. The relay's own log lines never carry device IDs, IP addresses or frame contents. Every `timeouts.stats_ms` (5 minutes) it logs one `stats` line of counters (target `batonly_relay::stats`).

**Don't turn on `debug` or `trace` for hyper, tungstenite or rustls on a live relay.** Their output can include connection details the relay keeps out of its log.

The connection log (device ID, IP, times) is in the database, not the process log. It is deleted after `conn_log_days`.

### Aggregate counts (planned)

A feature that counts relay-wide totals (pairing funnel, active pairs) and writes them, with small numbers suppressed, to a file in the data directory is decided but not built. When it ships, it will be off by default (`[counts] enabled = false`): a self-hosted relay then keeps no counters and writes no file. Even when it's on, a self-hosted relay never sends the counts anywhere.

## Limits and abuse controls

There are no accounts. Any device that can reach your relay can log in with a new key, which creates a mailbox. A device can only send to devices that put it on their allowlist (or that opened a pairing token for it). The relay has no setting to accept only known devices; that is tracked in workshop issue 490.

The controls the relay has, all under `[limits]` unless noted:

- **Per IP address** (IPv6 per /64): new devices per hour (browsers counted apart, under `[browser]`), connections before login, WebSocket upgrades per minute. A failed login costs an extra upgrade token. Over the limit, an upgrade gets HTTP 429.
- **Whole relay:** `max_connections`, `max_tls_handshakes`, and `blobs.max_total_bytes`.
- **Per device:** push rate and bytes, `fetch` and `ack` rates, logins per hour, allowlist size, pairing tokens per hour, blob calls, blob quota, and control calls.
- **Mailboxes:** a total quota per device and a smaller share per sender, so one peer can't fill a device's mailbox.
- **Envelope size:** `max_frame`. **Blob size:** `blob_max_size`.
- **Streams:** open streams per device, opens per peer per hour, bytes per device and per pair per hour, a rate per stream, and idle, rendezvous and hold timers. Over a byte limit the relay slows the sender down rather than closing.

To tune a limit, set it under `[limits]` in `relay.toml` and restart. The relay checks the new values at start. Clients read the advertised limits from `hello` on their next connection.

Clients behind one address (an office or carrier NAT) share the per-IP limits. If they hit them, `batonly_relay_rate_limited_total{bucket="new_devices_per_ip"}`, `"browser_new_devices_per_ip"`, `"preauth_per_ip"` or `"upgrades_per_ip"` rises. Raise those keys (`[browser]` for browsers).

### A private relay

Anyone who can reach your relay can register their own keys and use it between their own devices: as a Mode 3 tunnel at up to 4 MiB/s per stream, or as up to 1 GiB of file storage per device. If the relay is only for you and people you know:

- Limit who can reach it at the network level: a firewall that allows only known addresses, or a VPN.
- Set `[stream] enabled = false` if nobody needs Mode 3.
- Set `blobs.max_total_bytes` to cap file storage for the whole relay.
- Lower `limits.blob_bytes`, `limits.blob_items` and the `stream_*` byte limits to what your users need.
- Lower `limits.new_devices_per_ip_per_hour` if new devices rarely join.

## The relay's license and what you may do

This is a plain-language summary, not legal advice. The full terms are in [crates/batonly-relay/LICENSE](../crates/batonly-relay/LICENSE), and [LICENSING.md](LICENSING.md) says which part of the repository is under which licence.

The relay server (`crates/batonly-relay`) is under the Business Source License 1.1. The Additional Use Grant in the licence is our permission for the uses listed below; any other production use needs our written permission.

**You may do these without asking us.** You may read the relay's code, change it, and run a relay in production:

- for your own devices;
- for people you know personally, as long as you do not charge them;
- if you are an organisation, for your own employees and contractors.

**These need our permission.** Running a relay that members of the public, your customers or the members of a community may use needs our written permission, whether or not you charge for it. To ask, write to hello@batonly.ai. There is no standard form for the answer yet.

**When a version opens up.** Four years after we first publish a version of the relay, that version becomes available under AGPL-3.0-only. From then on anyone may host it, as long as they publish their changes under that licence: if you run a modified relay that other people's devices connect to, offer those users your modified source (AGPL-3.0 section 13), for example with a link to a public repository at the version you run. Each version has its own date. Running a modified relay only for yourself has no obligation to publish.

The apps don't contain relay server code, so the relay's licence does not change the apps' licence. They talk to a relay through `batonly-relay-client`, which is Apache-2.0.

## Troubleshooting

| Symptom | Likely cause |
| --- | --- |
| `set --db (or db in the config file), or pass --in-memory` | No database configured |
| `TLS is required except on loopback` | A public `listen` without `[tls]`. Add a certificate, or listen on loopback behind a proxy |
| `set relay_id to the public host name clients dial` | `relay_id` is still `localhost` (with `[tls]` or a public `listen`) |
| `behind_proxy needs relay_id set to the public host name` | Set `relay_id` to the host clients dial; otherwise every login would fail (close 4001) |
| `blobs.public_url is required for the memory backend` | Set `public_url`, or a loopback `public_url` that matches a loopback `relay_id` for local tests |
| `timeouts.blob_sweep_budget_ms must be positive` | Set it above 0 (default 20000) |
| File transfers say blobs are not enabled | `blobs.backend` is `off`: the relay logged a warning at start and `hello` has no `"blobs"` feature |
| `relay_id must be the host name clients dial, in lowercase` | Use lowercase, no scheme, no port |
| `unknown key ...` or `invalid config file` | A typo in `relay.toml` |
| `database schema version N is not M` | A relay version with a different schema. Put back the matching binary, or follow the release notes' migrate step. Starting from a new file wipes every allowlist, so every device pairs again |
| `Address already in use` | Another program holds `listen` or `metrics.listen` |
| Every device fails to log in (close 4001) | `relay_id` doesn't match the host in the URL clients dial, or a device clock is more than 5 minutes off |
| HTTP 400 "subprotocol batonly.relay.v1 required" | The proxy drops `Sec-WebSocket-Protocol`, or a client isn't a Batonly client |
| HTTP 400 "the last X-Forwarded-For entry is not an IP address" | With `behind_proxy = true`, the proxy appends something other than the bare client address (`unknown`, `address:port`). Make it append the address alone |
| Behind a proxy, many clients fail to connect at once (proxy 502s or HTTP 429) | `behind_proxy = true` is missing, so all clients share one IP and its 32 pre-login connections; extra connections are closed outright. Or a real shared NAT; raise the per-IP limits |
| HTTP 503, or a proxy 502, on connect | The relay is shutting down or not running |
| `/health` answers 503 | The mailbox sweep failed. Check the log for `sweep failed` and the disk |
| File transfers fail with `relay.bad_request` | The blob store is off (`[blobs] backend`). The relay logs a warning about this at start, and `hello` has no `"blobs"` feature |
| Memory-backend uploads fail with 413 | The proxy's body size limit is below `blob_max_size` |
| Behind a proxy, file transfers fail on the client | `blobs.public_url` is wrong. The relay refuses to start with the memory backend and no `public_url` (unless both `relay_id` and `listen` are loopback), or with a loopback `public_url` and a public `relay_id` (workshop issue 492) |
| Downloads refused by the client | `blobs.public_url` is wrong, or the S3 endpoint isn't public `https://` |
| Mode 3 streams never connect | Behind a proxy without `behind_proxy = true` (the relay then advertises a `ws://` stream URL, which clients refuse), `/v1/stream` isn't proxied, the proxy rewrites `Host` without `[stream] url`, or `[stream] enabled = false` |
| Every client reconnects after a certificate renewal | Expected: the relay reads its certificate only at start, so it was restarted (workshop issue 493) |
| Clients reconnect every few minutes | The proxy closes idle WebSockets. Raise its read timeout |
| `relay.mailbox_full` for senders | The recipient has been offline long enough to fill its mailbox, or one sender filled its share |

For the protocol behind these errors and close codes, see [protocol/relay.md](protocol/relay.md).
