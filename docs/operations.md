# RouterView Operations Guide

This guide describes the supported single-site deployment: one Caddy edge
container, one internal backend container, SQLite storage, and a local network
administrator. RouterView is a management interface and must not be exposed to
the public Internet.

## Command status

The container starts the service by invoking `routerview-backend` without a
subcommand. The following maintenance commands are implemented:

- `routerview-backend admin setup-token`
- `routerview-backend admin setup [USERNAME]`
- `routerview-backend admin reset-password [USERNAME]`
- `routerview-backend db check`
- `routerview-backend db migrate`
- `routerview-backend db backup FILE`
- `routerview-backend db restore FILE`
- `routerview-backend db export-legacy FILE [--router DEVICE_ID]`
- `routerview-backend keys verify`
- `routerview-backend keys rotate --new-key-file PATH`

`admin setup-token` is an online control command: it asks the running daemon's
loopback-only listener to issue a token and does not open SQLite directly.
Among `admin` commands, it is the only one that may be run with
`docker compose exec` against a running daemon. `db check` and `db backup` are
also read-only, online-safe operations. The daemon holds an exclusive lifetime
lock for all writers. Run `admin setup`, `admin reset-password`, `db migrate`,
`db restore`, `db export-legacy`, and `keys` commands only after stopping the
backend. Never use `docker compose exec` for those offline commands.

`db export-legacy` projects a database onto the single-device legacy schema.
`--router DEVICE_ID` selects exactly one router identity and is required when
the source database contains more than one; the identity must be 1 to 64 bytes
and may be given only once, and only to this command.

`USERNAME` is optional and defaults to `admin`, but the examples below pass it
explicitly. `admin setup` creates the initial username. `admin reset-password`
also sets the username to the supplied value, so pass the current username
unless intentionally renaming the administrator.

## Host preparation

1. Install Docker Engine and Compose v2.40 or newer. Allocate free disk space of
   at least 2.2 times the current SQLite database size before an upgrade.
2. Give the host a stable LAN address. Create a DNS A/AAAA record, such as
   `routerview.local`, that resolves to that address from administrator devices.
3. Restrict inbound TCP 80/443 to the management LAN in the host firewall.
   RouterView does not require any other inbound port.
4. Extract the release in a persistent directory. The POSIX shell helper uses
   standard Unix utilities and `/dev/urandom`. Run it as the deployment owner.
   For a custom bind address or DNS configuration, copy `.env.compose.example`
   to `.env` before first install and edit the desired values. For a custom
   `ROUTERVIEW_MASTER_KEY_SOURCE`, provision that file yourself.

Docker Compose implements a local file-backed secret as a bind mount and may
ignore the requested container UID/GID/mode. The key is therefore read-only but
world-readable while its parent directory is mode 0700. The private directory
prevents other host users from traversing to the file, while UID 10001 in the
container can read the mounted file. Do not place the key in a shared directory.

Keep an offline backup of this key. Losing it makes encrypted RouterOS
credentials unrecoverable. Never commit `.env`, `secrets/`, database files, or
backup files.

## Install and first setup

Use `compose.yaml` from the same Git release as the images. Mixing a newer
Compose model with older containers is unsupported.

### Published GHCR images

Run `sh deploy.sh install routerview.local` with your DNS name. It creates a
minimal `.env` if absent, generates `secrets/routerview_master_key` once,
pulls the public amd64/arm64 images, starts both services with `--no-build`
and `--wait`, and exports `routerview-local-ca.crt`. Repeat with the same
name to resume a failed install. It never issues or rotates the setup token.
A missing key with existing project volumes requires recovery from backup.
Keep the Compose project name (default `routerview`) and volume names stable.

`ROUTERVIEW_VERSION` selects the backend and Caddy image tags together. Use
the exact value from the target release's `.env.compose.example`, without `v`.
The Caddy image includes the matching frontend. No login is required. Use
`docker compose config --images` to record the pair. Never use moving tags.

For an existing deployment, retain `.env`, all secrets, bind addresses, OIDC
files and volumes. Replace `ROUTERVIEW_BACKEND_IMAGE` and
`ROUTERVIEW_CADDY_IMAGE` with `ROUTERVIEW_VERSION=0.2.1` for that release or
the equivalent exact target version. Clear any old shell overrides too.
Use the [upgrade procedure](#upgrade-and-migration) for version changes.

### Local source build

Use `sh deploy.sh source routerview.local` in a full checkout. The helper
creates `.env` with `ROUTERVIEW_VERSION=` or expects the value to be empty
in an existing file. `docker compose build` builds both local images with
Docker's toolchains. The resulting `routerview-backend:local` and
`routerview-caddy:local` tags are separate from published images. Use this
path for the workspace UI before its first release.

The backend is attached to an internal application network and an outbound
router-access network, but it has no published port. Only Caddy publishes
80/443. Both containers run as UID/GID 10001 with read-only root filesystems,
`no-new-privileges`, and all capabilities dropped. The backend receives only
`NET_RAW` for ICMP probes.

The application network uses `172.31.254.0/29`; Caddy is pinned to
`172.31.254.2`, and `TRUSTED_PROXY_CIDRS` trusts only that address. This lets the
backend apply login and WebSocket source limits to the actual client while
ignoring forged forwarding headers on direct connections. If that subnet
conflicts with the host network, change the application subnet, both static
container addresses, and `TRUSTED_PROXY_CIDRS` together. For a different proxy,
use only its directly connected source network and configure it to overwrite
`X-Real-IP` with exactly one IP address. Do not trust an entire LAN or a
generic private-address range.

### First administrator

The published 0.2.1 pair predates online token issuance and the workspace UI.
Use `sh deploy.sh admin` once in an interactive terminal. It stops both
services, prompts twice for the `admin` password in a one-shot backend, and
starts the stack on success. If interrupted, retry the command. Sign in after
trusting the CA. This older release also reports `poller_degraded` from
`/api/ready` until it can poll a router. The readiness and token contracts
below describe this checkout.

For this checkout, check health and request a token from a private terminal.
`sh deploy.sh up` reuses the prepared images after `sh deploy.sh stop`. Use
`sh deploy.sh logs` to follow both services.

```bash
sh deploy.sh status
sh deploy.sh token
```

The last command prints a cryptographically random, 15-minute one-time token to
standard output. It is available only while no administrator exists. Each new
issuance invalidates the previous token; successful administrator creation also
consumes it. The daemon stores only the token hash in SQLite and publishes the
token to its mode-0600 file on the private tmpfs for compatibility. Do not put
the token in command arguments, environment variables, URLs, logs, tickets, or
chat. Enter it only in the HTTPS setup form.

Caddy forwards the public setup form submission to the main API, but the token
issuance endpoint remains bound to backend loopback and is not exposed through
Caddy or the main application router.

Trust Caddy's local CA as described below, then open
`https://<ROUTERVIEW_DOMAIN>/setup-required`. Enter the token, choose the local
administrator username and password, and submit the form. RouterView creates a
normal administrator session and opens the workspace directory. Choose a
workspace, open its Devices tab, and add a device. Enter the RouterOS
connection, credentials, TLS policy and polling interval. Test the connection
and register the device. Every additional device follows the same flow.
An empty installation can be used to organize workspaces before registration.

If no browser is available, retain the offline `admin setup` fallback. Stop the
daemon first so the one-shot container can acquire the writer lock:

```bash
docker compose stop caddy backend
docker compose run --rm --no-deps backend admin setup admin
docker compose up -d --no-build --wait --wait-timeout 180
```

Do not use `docker compose exec` for this fallback. The same offline-writer rule
applies to password recovery. A forgotten administrator password is reset with
the following one-shot command, which revokes all existing sessions and unused
pairing codes:

```bash
docker compose stop caddy backend
docker compose run --rm --no-deps backend admin reset-password admin
docker compose up -d --no-build --wait --wait-timeout 180
```

Use the WebUI to set the RouterOS password. Do not add `ROUTER_PASSWORD` to
`.env`; the backend must encrypt it with the mounted master key before storing
it.

### Configuration ownership and compatibility

Keep deployment and trust-boundary settings outside the WebUI: domain and host
port bindings, `PUBLIC_ORIGIN`, exact proxy and management CIDRs, the global
plain-HTTP policy, master-key/database/backup paths, service ports, logging,
image versions, Compose networks, and container hardening. Changing these
settings requires normal deployment review and, where applicable, container
recreation.

Service settings at `/settings` control probe targets and intervals, latency
thresholds, retention and theme. Each device's Settings page controls its
connection, credential, display name and poll interval. Registration does not
change service preferences.

The one-time legacy import reads the legacy RouterOS, polling, probe and
retention environment variables and SQLite overrides to build the initial
managed device. After the import completes, device connection fields,
`accept_invalid_certs`, and the device poll interval belong
exclusively to managed-device rows; they are never merged from the environment
again and `GET/PUT /api/config` rejects them. Service settings keep the
precedence SQLite override, then environment default, then built-in default.
An upgrade does not copy environment fallbacks into SQLite automatically.
An administrator must save a change to create an override.
The deployment-owned plain-HTTP policy, `server_port` and the master key are
never writable through the API.

OIDC configuration is intentionally not migrated to the WebUI. Its issuer,
client identifier, secret and CA files, scopes, and group mapping are evaluated
as deployment-time security policy and continue to use the Compose overlays and
environment settings documented below.

## OpenID Connect operations

OpenID Connect is optional and supplements the local administrator account. It
does not replace local setup, password recovery, or fixed-device pairing. Keep
the local administrator credential available offline before enabling SSO; it is
the recovery path when the identity provider or its network path is unavailable.

### Provider registration and role mapping

Create one confidential OpenID Connect web client that supports Authorization
Code Flow and PKCE S256. Pure OAuth 2.0 providers and provider-specific OAuth
adapters are not supported. Register exactly this callback, substituting the
configured `ROUTERVIEW_DOMAIN`:

```text
https://routerview.local/api/auth/oidc/callback
```

The backend derives this URI from `PUBLIC_ORIGIN`; it never derives it from the
request `Host` or forwarding headers. Do not register wildcard callbacks or a
second callback that uses plain HTTP.

Use the provider's exact issuer URL. It must be an absolute HTTPS URL without
userinfo, a query, or a fragment. Plain HTTP is accepted only for loopback
development. The issuer returned by Discovery must exactly match the configured
value, and the discovered authorization, token, UserInfo, and JWKS endpoints
must also use HTTPS outside loopback development.

RouterView always requests `openid profile email`. Put any provider-specific
scope required to release group membership in `OIDC_ADDITIONAL_SCOPES`; values
may be separated by commas or ASCII whitespace and are deduplicated. Configure
`OIDC_GROUPS_CLAIM` for a top-level claim whose value is an array of strings.
Set distinct `OIDC_VIEWER_GROUP` and `OIDC_ADMIN_GROUP` values:

- a member of the admin group receives the `admin` role;
- otherwise, a member of the viewer group receives the `viewer` role;
- a subject in neither group is denied; and
- a subject in both groups receives the `admin` role.

Authorization is tied to the exact provider issuer and `sub`. Display name,
preferred username, and email are presentation fields only and are never used
as authorization identities.

### Secret files and Compose activation

The client secret must be UTF-8, no larger than 4096 bytes, and non-empty after
trailing CR/LF removal. It is not accepted through an environment variable.
Create the file without putting the secret in argv, `.env`, or shell history:

```bash
install -m 0600 /dev/null secrets/routerview_oidc_client_secret
${EDITOR:-vi} secrets/routerview_oidc_client_secret
chmod 0444 secrets/routerview_oidc_client_secret
```

As with the master key, Compose implements the secret with a read-only bind
mount. Keep `secrets/` mode 0700; mode 0444 on the file lets UID 10001 read it
inside the container without making the parent directory traversable to other
host users. Store backup copies in a secret manager, not with database backups.

Copy the OIDC block from `.env.compose.example` into `.env`, then set:

```dotenv
COMPOSE_FILE=compose.yaml:compose.oidc.yaml
OIDC_ISSUER_URL=https://idp.example.com/application/o/routerview
OIDC_CLIENT_ID=routerview
OIDC_CLIENT_SECRET_SOURCE=./secrets/routerview_oidc_client_secret
OIDC_PROVIDER_NAME=Company SSO
OIDC_GROUPS_CLAIM=groups
OIDC_VIEWER_GROUP=routerview-viewers
OIDC_ADMIN_GROUP=routerview-admins
OIDC_ADDITIONAL_SCOPES=
```

`COMPOSE_FILE` makes ordinary `docker compose` commands use the same base and
OIDC overlay. Keep the exact same overlay combination for configuration checks,
pulls, one-shot maintenance, startup, inspection, backup, and shutdown. Validate
the effective model before recreating the backend:

```bash
docker compose config --quiet
docker compose config --images
docker compose up -d --no-build --wait --wait-timeout 180
```

For a provider whose certificate chains only to a private CA, place the CA
certificate and any intermediates in a PEM bundle. Do not put a client private
key or leaf-server private key in this file. Set the file mode to 0444 inside
the private `secrets/` directory so UID 10001 can read the bind mount. Add the
CA-only overlay and source:

```dotenv
COMPOSE_FILE=compose.yaml:compose.oidc.yaml:compose.oidc-ca.yaml
OIDC_CA_SOURCE=./secrets/routerview_oidc_ca.pem
```

The third overlay mounts the PEM bundle read-only and sets the in-container
`OIDC_CA_FILE`. There is no insecure TLS option. Keep using only the first two
files when the issuer chains to a public root; the CA file is then neither
required nor mounted.

### Network, time, and outage behavior

The backend uses the existing outbound `router_access` network for Discovery,
JWKS, token, and optional UserInfo requests. If the host or container network
has an egress policy, allow DNS plus HTTPS to every hostname advertised by the
provider. Do not add a backend host port, host networking, a broad proxy trust
range, or extra Linux capabilities. The OIDC client does not follow HTTP
redirects or inherit proxy environment variables.

Keep the Docker host clock synchronized with a reliable NTP source. Large clock
skew causes valid provider tokens to fail issuer-time checks. After startup,
verify the public status without exposing configuration details:

```bash
curl --fail --cacert routerview-local-ca.crt \
  "https://${ROUTERVIEW_DOMAIN}/api/auth/status"
```

Discovery runs in the background with bounded retry backoff. If the provider,
DNS, or outbound route fails, the login page marks SSO unavailable while local
password login and existing RouterView sessions continue working. `/api/health`
and `/api/ready` retain their existing process/router semantics and do not fail
only because the identity provider is down. Do not redirect either health check
to the provider.

The backend exchanges the authorization code and stores no provider token in
the browser. After login, authorization uses RouterView's local session cookie;
an IdP outage therefore does not invalidate an established session. RouterView
logout revokes only that local session and does not invoke provider logout.

### Rotation, disabling, and emergency revocation

Prefer a provider that permits two active client secrets during rotation. Add
the replacement at the provider, write it to a new private host file, point
`OIDC_CLIENT_SECRET_SOURCE` at that file, and recreate only the backend:

```bash
docker compose up -d --no-deps --no-build --force-recreate \
  --wait --wait-timeout 180 backend
```

Verify a new OIDC login before revoking and deleting the old secret. If the
provider cannot overlap secrets, schedule a maintenance window; local login and
existing sessions remain available during the cutover. A client-secret change
does not itself revoke existing RouterView sessions because provider tokens are
not used after login.

For a private-CA rotation, first build a PEM bundle containing every trust
anchor needed during the overlap. Point `OIDC_CA_SOURCE` at the staged bundle,
recreate the backend, and verify Discovery and a fresh login before rotating the
provider certificate. Remove the old anchor in a second backend recreation only
after the provider serves the new chain. Never work around a failed rotation by
disabling TLS verification.

Changing the issuer, client ID, group-claim name, or viewer/admin group mapping
changes the OIDC authorization-policy fingerprint and invalidates existing OIDC
sessions. A temporary provider outage does not. To disable SSO, set
`COMPOSE_FILE=compose.yaml`, validate the base model, and recreate the backend;
local password and pairing sessions remain available while OIDC sessions become
invalid:

```bash
docker compose config --quiet
docker compose up -d --no-deps --no-build --force-recreate \
  --wait --wait-timeout 180 backend
```

Disabling a subject or removing a group at the provider prevents authorization
at the next OIDC login, but it does not push revocation into an already-issued
RouterView session. For immediate individual revocation, change the provider
membership and revoke every matching session in RouterView's session page. For
an incident affecting all SSO users, disable OIDC as above. Resetting the local
administrator password remains the broad recovery action: it revokes all
RouterView sessions and all unused pairing codes.

An OIDC administrator may create a viewer fixed-device pairing. Creating an
administrator pairing still requires the local administrator password; never
enter an IdP password into that prompt.

## Trust the local CA

Caddy persists its CA under the `caddy_data` volume. The install and source
commands export the public root certificate. To export it again, run

```bash
docker compose cp \
  caddy:/data/caddy/pki/authorities/local/root.crt \
  ./routerview-local-ca.crt
```

Verify its SHA-256 fingerprint out of band before installing it. Import it only
into administrator devices that should trust this RouterView deployment:

- macOS: Keychain Access, System keychain, import the certificate, then set SSL
  trust to Always Trust.
- Windows: import into Local Computer > Trusted Root Certification Authorities.
- Debian/Ubuntu: place it under `/usr/local/share/ca-certificates/` with a
  `.crt` suffix and run `sudo update-ca-certificates`.
- Firefox with an independent trust store: import it under Authorities and
  enable website identification trust.

Remove the old root from client trust stores after a Caddy data-volume loss or
intentional CA rotation. Do not bypass certificate errors: doing so removes the
protection for administrator credentials and session cookies.

## Health and logs

`/api/health` is the process liveness endpoint used by Compose. `/api/ready` is
service readiness: it returns 200 when the database is reachable and the
coordinator supervisors are healthy, regardless of how many managed devices
exist or whether any of them can reach its router. It returns 503 only for:

- `database_unavailable`: the database liveness probe fails.
- `supervisor_failed`: the device coordinator task exited or panicked.
- `shutting_down`: the process is draining.
- `maintenance_degraded`: the rollup/retention service recorded a failure.

The response body is only `status`, `reason` and `version`. It never contains
device IDs, router hosts, inventory counts, connection errors or credentials.
A disconnected WebSocket and an offline or unconfigured router do not make the
service not-ready. Per-device health is an authenticated managed-device field
(`readiness` in `GET /api/managed-devices`), not a service readiness input.

```bash
docker compose ps
docker compose logs --since=15m backend
docker compose logs --since=15m caddy
curl --fail --cacert routerview-local-ca.crt \
  "https://${ROUTERVIEW_DOMAIN}/api/health"
curl --fail --cacert routerview-local-ca.crt \
  "https://${ROUTERVIEW_DOMAIN}/api/ready"
```

Use the authenticated settings UI, the managed-device API and backend logs to
diagnose an offline device; do not point the Compose health check at
`/api/ready`.

Separate three failure classes before acting:

- Authentication and session errors (401, 403, expired or missing CSRF token)
  are client and account problems. They do not indicate router or service
  failure; re-authenticate or re-issue the CSRF token.
- Router connection failures appear as managed-device readiness and worker log
  lines for one device. The service stays ready and other devices keep
  polling.
- Service failures are the `/api/ready` reasons above. Restarting the backend
  is appropriate only for `supervisor_failed`; `database_unavailable` and
  `maintenance_degraded` need the database and log investigation first.

At startup the coordinator acquires one runtime generation per managed device
inside the registry transaction, then starts one worker per configuration row.
A stale generation is refused by the device fence, so a worker that loses its
row cannot write for a deleted or reassigned device. A worker that exits or
panics marks the supervisor failed and makes `/api/ready` return 503 until the
process restarts. Devices with history but no configuration row, `history_only`
sources and deleted tombstones never get a worker and never become active from
environment connection values. On shutdown the process stops reporting ready,
drains device workers and the singleton service tasks before exiting, and keeps
readiness at `shutting_down` while it drains.

The database file and its directory are mode 0600 and owned by UID/GID
`10001:10001`; backups inherit the same mode. The master key file is
read-only to that user and never world-readable. A permission mismatch shows up
as `database_unavailable` or a key-loading failure rather than as a device
problem.

Logs must never contain RouterOS passwords, session tokens, CSRF tokens, setup
tokens, encryption keys, OIDC authorization codes, state, nonce, PKCE verifiers,
provider tokens, sensitive claims, or upstream response bodies. Export logs
before restarting when investigating a crash loop.

### Managed device API

All routes below require an authenticated session. Mutations require the exact
`Origin`, the `X-CSRF-Token` header and its matching cookie, and an admin role;
viewer sessions may only read. Device IDs are server-generated UUID v4 values.

| Method | Route |
| --- | --- |
| GET | `/api/managed-devices` |
| POST | `/api/managed-devices` |
| POST | `/api/managed-devices/test-connection` |
| GET, DELETE | `/api/managed-devices/{device_id}` |
| GET, PUT | `/api/managed-devices/{device_id}/config` |
| POST | `/api/managed-devices/{device_id}/test-connection` |

`PUT /api/managed-devices/{device_id}/config` requires `expected_revision`; a
stale value returns 409 and the caller must re-read the device configuration.
Device revisions are independent of the service revision. Registration commits
the device, its configuration and its scoped credential in one transaction, then
activates only that device's worker: an unreachable router still returns 201
with a device whose `readiness.state` becomes `degraded`, and a later
reconciliation failure is reported as 500 without rolling back the committed
row.

`DELETE` commits the tombstone first and drains the runtime before returning 204.
A drain failure returns 503 with code `device_drain_failed`; the tombstone
stands, and repeating the same `DELETE` retries the drain and returns 204 when it
completes. A repeated delete of a retired device is also 204. `GET` on a retired
device returns its lifecycle detail without configuration or credentials, and
its configuration endpoint returns 410 `gone`. History remains readable by the
retired identity for the retention window.

`GET` and `PUT /api/config` are service-only. They expose probe interval,
retention, latency thresholds, theme and the deployment HTTP policy; device
connection fields, device poll interval, `accept_invalid_certs` and obsolete wizard
fields are rejected with 422. `server_port` and `allow_insecure_router_http` are
deployment-owned and never accepted from the API.

### Scoped traffic and terminal API

Traffic history and MAC overrides are device-scoped. Both require an explicit
identity parameter; no route below falls back to a current, first or legacy
device.

| Method | Route | Scope parameter |
| --- | --- | --- |
| GET | `/api/traffic` | `router_id` (required) |
| GET | `/api/traffic/routers` | none |
| GET | `/api/devices` | `device_id` (required) |
| PUT | `/api/devices/{mac}` | `device_id` (required) |

`GET /api/traffic?start=<unix_ms>&end=<unix_ms>&router_id=<id>` returns 400
`invalid_query` when `router_id` is missing, empty or longer than 64 bytes, 404
`traffic_history_not_found` when the identity has no traffic history, and 409
`traffic_interface_ambiguous` when `wan_name` matches more than one interface of
that device; use `interface_id` to disambiguate a duplicated display name. An
omitted interface selector returns only that device's typed aggregate interface,
never a named WAN. Retained tombstoned devices and `history_only` sources stay
read-only queryable by their ID for the retention window. Schema version, byte
precision, coverage and downsampling are unchanged.

`GET /api/traffic/routers` lists every device that owns at least one interface,
newest first, including deleted tombstones. Each entry carries `lifecycle`
(`managed`, `deleted`, `history_only`) and `deleted_at_ms`; `current_router_id`
is always `null` and is retained only for response compatibility.

`GET /api/devices?device_id=<id>` and
`PUT /api/devices/{mac}?device_id=<id>` return 400 `invalid_query` for a missing,
empty or oversized `device_id`, 404 for an unknown identity, 410 `gone` for a
deleted device and 409 `not_managed` for a `history_only` or otherwise
non-managed source. The same MAC is independent per device; names and types never
leak across devices. A deletion that commits while an override write is queued
for the device apply gate makes that write return 410 instead of applying to a
retired device.

Every eligible managed device has its own independent worker, and no device is
privileged as a singleton publisher. `history_only` sources, deleted tombstones
and devices without a configuration row never get a worker, are never activated
by environment connection values, and only ever serve read-only history. `/ws/v2`
is the only realtime stream: it provides explicit device-scoped subscriptions,
generation/sequence recovery, and a separate host-level probe stream, documented
in `docs/websocket-v2-protocol.md`. The unscoped `/ws` stream was removed by
RV-014, and an upgrade attempt against it returns 404.

A terminal override write publishes a snapshot only to that device's own v2
subscription; `/api/devices` itself is explicitly scoped like the traffic API.

The bundled frontend is device-scoped. Dashboard, traffic history, terminals and
connection settings live under `/managed-devices/{deviceId}/...`, and the route
shell resolves that explicit identity; no view substitutes a current, first or
legacy device. An unknown address renders an explicit unavailable state, a
deleted device keeps its history notice but loses realtime data and connection
settings, and a `history_only` source shows the same read-only notice. The
root and unmatched UI paths open `/workspaces`. See the [client upgrade
notes](architecture.md#upgrading-a-development-checkout) for retired routes
and device fields.

## Database backup and restore

`routerview_data` holds the live SQLite database. `routerview_backups` is a
separate volume mounted at `/var/backups/routerview`. Never copy only the main
database file while the service is running because committed rows may still be
in the WAL.

### Backup artifact contract

One restore point is the whole set below. A database file without its manifest,
or a manifest without its database, is not a restore point.

| Artifact | Location | Required with |
| --- | --- | --- |
| `routerview-YYYYMMDDTHHMMSS.db` | `routerview_backups`, then offline storage | its `.sha256` |
| `routerview-YYYYMMDDTHHMMSS.db.sha256` | same directory | the database file |
| Master key file | separate private directory, outside the backup volume | every encrypted row |
| `.env` | secret storage | no plaintext credentials |
| Exact `COMPOSE_FILE` overlays | release record | reproducing the same stack |
| OIDC client secret and private CA files | their own secret storage | OIDC deployments |
| `docker compose config --images` output | release record | matched backend and Caddy images |
| `db check` output | release record | `user_version`, integrity, table counts |

Store the key separately from the database. A database backup without its
matching key cannot be restored into a working instance, and a key without the
database proves nothing.

### SQLite consistency

`db backup` uses SQLite's online backup API, so it is safe while the backend is
running. The snapshot includes committed WAL state even when those frames have
not been checkpointed, is normalized to `journal_mode=DELETE` so no sidecar is
needed, then integrity- and foreign-key-checked and compared against the source
schema version and row counts. It is written through a temporary file, fsynced,
atomically renamed, given mode 0600, and accompanied by a SHA-256 manifest. A
failure deletes the temporary file and leaves no partial backup.

Create and verify an online backup:

```bash
docker compose exec backend routerview-backend db check
docker compose exec backend routerview-backend db backup \
  /var/backups/routerview/routerview-$(date +%Y%m%dT%H%M%S).db
```

Copy both files off the host, then copy the master key to a different private
location. Verify the copies, not the originals.

### Verifying a backup

```bash
sha256sum -c routerview-YYYYMMDDTHHMMSS.db.sha256
docker compose run --rm --no-deps backend db check \
  --path /var/backups/routerview/routerview-YYYYMMDDTHHMMSS.db
```

`db check` opens the file read-only, never mutates or creates the backup, and
reports `user_version`, integrity, foreign-key violations and table counts. It
may run from a one-off container or with `docker compose exec`, and the manifest
check may run on the host. Do not restore a backup whose checksum or `db check`
output does not match the recorded one.

### Pre-upgrade backup procedure

1. Record `docker compose config --images` and the current `db check` output
   (`user_version` and migration state).
2. Create the online backup as above while the current backend is still
   running.
3. Copy the database and its manifest to the host, and copy the master key to a
   separate private location.
4. Verify the copies with `sha256sum -c` and `db check --path`.
5. Leave the stack running for `sh deploy.sh upgrade`. It takes another online
   backup before stopping both services for offline migration. For manual
   upgrades, stop both services yourself before running `db migrate`.

### Restore procedure

Restore is an offline maintenance operation. Stop both long-running containers
and run a one-off backend container against the same volumes:

```bash
docker compose stop caddy backend
docker compose run --rm --no-deps backend db restore \
  /var/backups/routerview/routerview-YYYYMMDDTHHMMSS.db \
  --backup-dir /var/backups/routerview
docker compose run --rm --no-deps backend db migrate \
  --backup-dir /var/backups/routerview
docker compose run --rm --no-deps backend db check
docker compose run --rm --no-deps backend keys verify
docker compose up -d --no-build --wait --wait-timeout 180
```

The explicit backup directory keeps the pre-restore recovery backup in
`routerview_backups` rather than under the live data volume. Restore verifies
the manifest, quarantines a corrupt target instead of silently overwriting it,
and refuses a source whose `user_version` is newer than the running binary. It
does not migrate an older schema or verify encrypted credentials, so the three
offline post-restore commands are all required. Retain the recovery backup until
the restored instance passes readiness, authentication and one sampled traffic
interval.

### Restore rehearsal

Rehearse on a disposable target before a production upgrade or rollback. Use a
temporary directory mounted into one-off containers, or a disposable Compose
project with its own project name, ports, networks and volumes; never rehearse
against an existing deployment.

```bash
rehearsal="$(mktemp -d)"
docker compose run --rm --no-deps --volume "${rehearsal}:/rehearsal" \
  backend db restore /var/backups/routerview/routerview-YYYYMMDDTHHMMSS.db \
  --path /rehearsal/routerview.db --backup-dir /rehearsal
docker compose run --rm --no-deps --volume "${rehearsal}:/rehearsal" \
  backend db migrate --path /rehearsal/routerview.db --backup-dir /rehearsal
docker compose run --rm --no-deps --volume "${rehearsal}:/rehearsal" \
  backend db check --path /rehearsal/routerview.db
docker compose run --rm --no-deps --volume "${rehearsal}:/rehearsal" \
  --env DB_PATH=/rehearsal/routerview.db backend keys verify
```

`keys verify` reads `DB_PATH` and `ROUTERVIEW_MASTER_KEY_FILE` from the
environment, so override `DB_PATH` for the rehearsed file. Then start the
rehearsed copy in a disposable project, log in, confirm the device directory and
one device's scoped history, and only afterwards touch the production stack. The
automated equivalent of this rehearsal, including a failed upgrade under the
wrong key, is
`db::legacy_import_tests::rv013_legacy_upgrade_backup_restore_and_failed_upgrade_rehearsal`.

### Rollback rules

- **R0, before the new release wrote anything (failed migration or
  pre-cutover).** Restore the pre-upgrade database together with its matching
  key and start the previous, matched backend and Caddy images. Never let an
  older binary open the newer schema: `db check` and `keys verify` on the old
  release only ever see the restored older file.
- **R1, after the new release wrote new-schema data.** Back up the new database
  and key first, then accept an explicit loss of post-upgrade changes. Use
  `db export-legacy FILE --router DEVICE_ID` while the new binary is still
  available, and note that it is a single-device, lossy projection: it excludes
  credentials, administrators, sessions, pairing codes and unattributable
  legacy rows, and it requires the device identity when the database holds more
  than one. Recreate credentials and authentication on the old release. Retain
  the full new-schema backup and its key; the export is not a backup.
- **R2, image and application rollback.** Roll back the backend and the bundled
  frontend/Caddy image together, as the same recorded version or digests. Never
  pair an old frontend with an arbitrary new backend, and never point an older
  binary directly at a newer database. `git revert` is not a database rollback.

### Stop and rollback triggers

Treat any of these as a reason to stop and roll back rather than continue:

- `db migrate` exits nonzero, or `user_version` is not the expected target.
- `keys verify` fails, or a device credential cannot be decrypted.
- `/api/ready` returns 503 with a reason the logs do not explain.
- The imported device identity is missing or does not match the expected
  router.
- Historical totals, coverage or the retention window changed during the
  upgrade.
- A device worker crashes repeatedly, or the same device never leaves
  `degraded` while its router is reachable.
- The database reports a schema version newer than the binary supports.

## Upgrade and migration

Schema v10 is the current version. The v8 importer still runs in one transaction:
it binds the one effective legacy connection to a single matching or newly
created identity, imports that connection and revision into
`managed_device_config`, decrypts and re-encrypts the legacy password into the
canonical device-scoped slot, assigns all legacy MAC overrides only to that
owner, removes the singleton device keys, and writes the durable completion
record. A failure at any step rolls back the whole transaction. Production
bootstrap and `db migrate` validate completion and decrypt every scoped
credential before activation.

RV-017 adds the Workspace persistence layer after the v8 importer in the same
migration transaction:

- `workspaces` stores the stable `workspace_id` UUID, trimmed 1-64 code-point
  name (unique case-insensitively), optional description, metadata revision and
  timestamps.
- `workspace_defaults` is the single-row designated-default marker. Only the v9
  migration writes it; no row-order or "first workspace" fallback exists.
- `workspace_devices` stores exactly one owning workspace per managed router,
  keyed by the existing integer `routers.id`. It never changes
  `routers.internal_uuid`, traffic ownership, credentials or runtime
  generations.
- Database triggers reject membership for `history_only` or deleted routers,
  reject changing a membership's router identity, and reject deleting a live
  managed device's membership. The tombstone updates `management_state` to
  `deleted` first, then removes membership, configuration, the scoped secret,
  overrides and checkpoints in the same transaction. Samples, rollups, gaps and
  interfaces remain.
- The v8-to-v9 backfill creates one workspace named `Default`, records it as the
  designated default, and gives every active managed router exactly one
  membership, including routers whose configuration is still in pending
  onboarding. History-only and tombstoned router identities receive none. It
  performs no network access, discovery or polling and does not rewrite router
  IDs, traffic rows, configuration revisions or encrypted credentials.
- A fresh v9 database has the same `Default` workspace and marker.
  Re-running `db migrate` against v9 is a no-op. A failed v9 migration rolls back
  its schema, backfill, default marker and `user_version` together.

RV-020 adds the v10 NetworkAsset and topology persistence layer in the same
migration transaction:

- `network_assets` stores one asset per managed router (`router_id` unique,
  `kind='router'`, stored `workspace_id` NULL) and unmanaged assets
  (`router_id` NULL, stored `workspace_id`). A managed asset's effective
  workspace is always derived from `workspace_devices`; a CHECK requires
  exactly one of the two ownership columns, and triggers reject asset
  ownership changes and direct deletion of a managed asset.
- `asset_ports` stores observed ports (`interface_id` unique, referencing the
  asset's router interface) and manual ports (`interface_id` NULL). Observed
  labels are trimmed and capped at 128 code points. Ports cascade with their
  asset; deleting an observed interface cascades its port.
- `topology_links` stores workspace-scoped links with both endpoint assets and
  optional endpoint ports. Triggers reject self-links, cross-workspace
  endpoints, ports owned by a different endpoint asset, and a membership move
  while the device asset has links.
- `topology_layouts` and `topology_layout_nodes` store one `default` layout per
  workspace and one position per asset per layout. Node scope triggers reject a
  position for an asset outside the layout workspace; layouts cascade with the
  workspace and positions cascade with their asset.
- `router_interfaces` gains nullable `retired_at_ms`. Interface upserts clear
  it, and a best-effort poll transaction retires interfaces absent from that
  poll without deleting their rows or traffic history.
- The v10 backfill creates exactly one `router` asset for every active managed
  router and one observed port per non-aggregate interface, using deterministic
  name normalization (trimmed display name, then fallback target, then
  `device-<device_id>`), and creates the `default` layout for every workspace.
  History-only and tombstoned routers receive no asset. Managed routers,
  memberships, interfaces, traffic rows, credentials and revisions are not
  rewritten.
- A fresh v10 database has the `Default` workspace, its default layout marker
  and no assets. Re-running `db migrate` against v10 is a no-op. A failed v10
  migration rolls back its schema, backfill, layout rows and `user_version`
  together.

Managed-device registration is atomic: workspace resolution, the router row,
`managed_device_config`, the device-scoped encrypted secret, exactly one
`workspace_devices` row and exactly one managed `network_assets` row share one
`Immediate` transaction, and the transaction verifies the
exactly-one-membership and exactly-one-router-asset post-conditions before
commit. The asset name comes from the deterministic normalization above, and a
failure anywhere in the transaction leaves no router, config, secret,
membership or asset row. RV-018 exposes
the optional `workspace_id` request field; it is resolved inside that same
transaction before any write, so an invalid id commits nothing. An explicit
workspace ID must exist; it never falls back to the default or to another
workspace, and registration never creates a workspace implicitly. Omitted and
explicitly null `workspace_id` both take the implicit path: the designated
default first, then a sole workspace, and otherwise fail closed with 409
`workspace_required` (no workspaces) or 422 `invalid_data` (several workspaces
without a default).

### Workspace HTTP API

RV-018 adds the v9 Workspace routes. They mount on the existing protected router
([router.rs](../../backend/src/router.rs) `create_router`): reads need any live
session, and every mutation needs the admin session plus the existing Origin and
CSRF checks. A workspace is an organizational management boundary, not a
security tenant. There is no per-workspace role, ACL or session scope, and this
milestone adds no frontend workspace route, navigation or typed API client; the
frontend Workspace client is RV-019's deliverable. Every `workspace_id` path
segment must be a bounded UUID: a malformed or oversized one is 400
`invalid_path` before any database work, while a syntactically valid but unknown
UUID is 404 `not_found`. Device ids keep their opaque legacy form and are never
UUID-validated.

| Method | Path | Success |
| --- | --- | --- |
| GET | `/api/workspaces` | 200 array of summaries ordered by name, case-insensitively, at most `MAX_WORKSPACES` (64) |
| POST | `/api/workspaces` | 201 workspace detail |
| GET | `/api/workspaces/{workspace_id}` | 200 detail |
| PUT | `/api/workspaces/{workspace_id}` | 200 detail |
| DELETE | `/api/workspaces/{workspace_id}?expected_revision=N` | 204 |
| GET | `/api/workspaces/{workspace_id}/devices?limit&cursor` | 200 device page |
| PUT | `/api/workspaces/{workspace_id}/devices/{device_id}` | 200 `{workspace_id,device_id}` |

Workspace summary and detail payload:

```json
{"workspace_id":"...","name":"Default","description":null,"revision":0,
 "device_count":2,"asset_count":0,"created_at_ms":0,"updated_at_ms":0}
```

`device_count` counts member managed devices. `asset_count` counts the
workspace's effective assets: managed assets through their membership plus
unmanaged assets stored on the workspace row.
`POST` accepts `{name, description?}` and derives `workspace_id`
server-side; a client-supplied id is rejected by `deny_unknown_fields`. `PUT`
accepts `{name?, description?, expected_revision}`: an omitted field keeps the
stored value, an explicit null `description` clears it, and an explicit null
`name` is 422 `invalid_data`. `expected_revision` is required and never
nullable; a stale value is 409 `revision_conflict` and is never retried inside
the request. Names are trimmed to 1-64 Unicode code points, unique
case-insensitively, and descriptions stay within 500 code points.

The designated default is deliberately not a payload field: the approved
summary/detail payload has no default marker, and the marker only affects
unscoped registration. Deleting the designated default removes the marker and
creates no new default, so unscoped registration afterwards follows the
sole-workspace rule or fails closed until a reassignment endpoint exists.

Member-device pages follow the ADR envelope:

```json
{"devices":["...managed-device detail plus workspace_id, asset_id, added_at_ms..."],
 "total":3,"page":{"limit":200,"cursor":null,"next_cursor":"wm1:ZGV2aWNlL0I","has_more":false}}
```

`limit` defaults to 200 and must be between 1 and 500 (`MAX_DEVICES_PAGE`); an
out-of-range value is 422 `invalid_data` and an unparseable value is 400
`invalid_query`. `cursor` is an opaque, versioned server value that encodes the
last returned public device id, the same key the page is ordered by. A
malformed, oversized or foreign-scheme cursor (including the pre-release
`wd1:` router-id form) is 422 `invalid_data`; it is rejected, never
reinterpreted. Legacy device ids that are not UUIDs (for example
`legacy:device/001`) page normally because the cursor carries the id bytes
verbatim.

Pagination is keyset-based and stable for an unchanged dataset. It is **not** a
snapshot across separate requests: concurrent membership insertion, deletion or
movement can cause an entry to be skipped or repeated during a multi-page
traversal. Clients must therefore treat a traversal as a best-effort walk and
must not claim graph completeness from it. `has_more` is true exactly when
`next_cursor` is present, `total` reports the true membership count at request
time, and a page never claims to be complete. A cursor is not bound to a
workspace; reusing one across workspaces continues at that key inside the
requested workspace and never returns another workspace's entries. Deleted and
history-only identities never appear as members: membership exists only for
managed routers, the tombstone removes it, and the detail read is filtered to
live managed rows.

The page query reads only the requested workspace's membership index, probes
`routers` by primary key, and orders the resulting row set (bounded by that
workspace's member count) by the public id; the response is always `LIMIT`
bounded and no page scans the global device table. The bounded device detail is
loaded with one statement for the page and one batched secret-existence
statement, so credential presence never costs a query per device.

Movement (`PUT .../devices/{device_id}`) takes an empty `{}` body, is idempotent
for the same target, and reuses the RV-017 transaction. It preserves the device
id, configuration, encrypted credential, runtime generation, worker readiness and
traffic history; it never restarts a worker and never recreates the identity.
The same transaction rejects a device whose asset has any topology link with
409 `device_has_links`, and removes that asset's positions from the source
workspace's layouts before changing membership. Manual assets in the source
workspace keep their positions, and repeating the same move deletes nothing.

| Status | Codes | Cause |
| --- | --- | --- |
| 400 | `invalid_query`, `invalid_path`, `invalid_json` | unparseable query value, malformed or oversized `workspace_id` path segment, undecodable path, malformed body |
| 403 | `forbidden` | viewer mutation, missing CSRF token, foreign Origin |
| 404 | `not_found` | unknown workspace or unknown device |
| 409 | `workspace_name_conflict`, `workspace_not_empty`, `workspace_limit_reached`, `revision_conflict`, `workspace_required`, `not_managed`, `device_has_links` | lifecycle, admission and CAS conflicts (`workspace_not_empty` includes the member-device and unmanaged-asset counts) |
| 410 | `gone` | tombstoned device on the membership route |
| 422 | `invalid_data`, `invalid_json` | validation, unknown request fields, unknown `workspace_id` at registration, out-of-range limit, malformed cursor, explicit null on a required field |

`WorkspaceError::Verification` (a managed router without exactly one membership)
and every other internal failure map to a sanitized 500 `internal_error`; SQL,
credential and verification details never reach the client.

The global device directory is an unpaged array. Workspace member lists are
paginated. Live managed devices report their persisted workspace and asset
IDs. Registration accepts an optional `workspace_id`. Device summaries and
configuration no longer carry wizard progress.

RV-021 adds the Workspace graph API and typed frontend client over the v10
persistence layer. Every read below returns either a bounded page or aggregate
counts; every mutation is admin-only and uses the existing Origin, CSRF, error
envelope and CAS rules. No existing route changed.

| Method | Path | Success |
| --- | --- | --- |
| GET | `/api/workspaces/{workspace_id}/topology?limit&cursor&link_limit` | 200 paged graph snapshot |
| GET | `/api/workspaces/{workspace_id}/assets?limit&cursor` | 200 asset page |
| POST | `/api/workspaces/{workspace_id}/assets` | 201 unmanaged asset |
| GET | `/api/workspaces/{workspace_id}/assets/{asset_id}` | 200 asset |
| PUT | `/api/workspaces/{workspace_id}/assets/{asset_id}` | 200 asset; CAS |
| DELETE | `/api/workspaces/{workspace_id}/assets/{asset_id}?expected_revision=N` | 204; managed asset is 409 |
| GET | `/api/workspaces/{workspace_id}/assets/{asset_id}/ports?limit&cursor` | 200 port page |
| POST | `/api/workspaces/{workspace_id}/assets/{asset_id}/ports` | 201 manual port |
| PUT | `/api/workspaces/{workspace_id}/assets/{asset_id}/ports/{port_id}` | 200 port; CAS; observed port is 409 |
| DELETE | `/api/workspaces/{workspace_id}/assets/{asset_id}/ports/{port_id}?expected_revision=N` | 204; observed port is 409 |
| POST | `/api/workspaces/{workspace_id}/links` | 201 manual link |
| PUT | `/api/workspaces/{workspace_id}/links/{link_id}` | 200 link; CAS |
| DELETE | `/api/workspaces/{workspace_id}/links/{link_id}?expected_revision=N` | 204 |
| GET | `/api/workspaces/{workspace_id}/layout` | 200 layout |
| PUT | `/api/workspaces/{workspace_id}/layout` | 200 layout; full replacement with CAS |
| GET | `/api/workspaces/{workspace_id}/overview` | 200 inventory and readiness counts |

There is deliberately no asset-association endpoint, no write path for
`observed` or `inferred` links, and no per-Workspace authorization.

Snapshot consistency: the snapshot, asset page, port page, layout read, overview
and the existing member-device page each run inside one SQLite deferred read
transaction. In WAL mode that transaction is pinned to the state at its first
read, so workspace scope, asset totals, the page itself, incident links,
off-page `asset_refs`, layout positions and completeness flags always describe
one database state even when another connection commits between stages.
Overview inventory counts and the managed-device membership set come from that
one transaction. Device readiness is live runtime state sampled in bounded
keyset batches while the overview reads that snapshot; it is not a readiness
snapshot, and a worker may transition during aggregation. Admission,
cancellation and the query deadline stop the aggregation without returning
partial counts.

Pagination and completeness: `limit` defaults to 500 and may not exceed 500 for
assets and the snapshot's asset page, defaults to 200 and may not exceed 500 for
ports, and `link_limit` defaults to and may not exceed 2000. Cursors are opaque,
versioned values (`wa1:` for the asset ordering, `wp1:` for ports) and carry the
last returned public id; another endpoint's cursor scheme is rejected, never
reinterpreted. `has_more` is true exactly when `next_cursor` is present. The
snapshot's `links` are the incident links of the returned assets, ordered by
`link_id`; `links_complete` is false when that page's incident links exceed
`link_limit`. `graph_complete` is true only when `has_more` is false,
`links_complete` is true, the returned asset count and the number of distinct
returned asset identities both equal `totals.asset_count`, the number of
distinct returned links equals `totals.link_count`, and `asset_refs` is empty;
a complete graph has no off-page endpoints. An individual page of a larger
workspace can therefore never claim the whole graph.
`asset_refs` carries only `asset_id`, `name`, `kind` and `managed` for link
endpoints outside the page. Layout positions in a snapshot are limited to the
assets in that page; `stored_count`, `asset_count` and `complete` still describe
the whole Workspace layout.

Layout writes are a full replacement with `expected_revision` inside one
`Immediate` transaction: compare the revision, reject a repeated `asset_id` or
an unknown asset, delete the stored set, insert the submitted set and bump the
revision once. A stale revision is 409 `revision_conflict`; a workspace above
`MAX_LAYOUT_ASSETS` (500) is refused with 409 `layout_capacity_exceeded` and its
stored positions are left untouched. Layout writes never touch assets, ports or
links. A layout node whose asset no longer resolves to the layout's Workspace is
ignored by reads and removed by the next admitted write.

Topology errors:

| Status | Codes | Cause |
| --- | --- | --- |
| 400 | `invalid_query`, `invalid_path`, `invalid_json` | unparseable query value, non-UUID asset/port/link/Workspace path segment, malformed body |
| 403 | `forbidden` | viewer mutation, missing CSRF token, foreign Origin |
| 404 | `not_found` | unknown Workspace, asset, port or link, including an object addressed under another Workspace |
| 409 | `revision_conflict`, `asset_limit_reached`, `port_limit_reached`, `link_limit_reached`, `layout_capacity_exceeded`, `managed_asset_immutable`, `observed_port_immutable` | CAS, manual admission, layout capacity and immutable managed or observed rows |
| 422 | `invalid_data`, `invalid_json` | enum, length and coordinate validation, unknown fields, repeated layout `asset_id`, non-manual link fields, out-of-range limit or undecodable cursor |
| 503 | `topology_query_cancelled` | process shutdown during a bounded read |
| 504 | `topology_query_timeout` | a bounded read exceeded its 10 second deadline |

Observed and inferred links are reserved for discovery ingestion and are not
editable through the API; a direct-write row that is addressed by `PUT` is
rejected as 409 `conflict`. Manual link requests accept no `provenance`,
`confidence`, `evidence` or seen timestamps at all.

Bounded reads reuse the traffic-query resource pattern with a dedicated
`topology_query_limit` semaphore, a 10 second deadline, cooperative cancellation
and SQL `LIMIT`. Snapshot, asset, port, layout and overview reads and the
member-device page acquire a permit; a request that cannot acquire one is 429
`rate_limited`. Totals are aggregate queries. Asset pages drive candidate ids
through the membership and stored-workspace indexes, and incident links drive
endpoint-index lookups, so an empty or small Workspace never walks unrelated
global inventory.

The typed frontend client for these routes ships with this milestone in
`frontend/src/api/index.ts`.

RV-022 adds the Workspace-scoped topology canvas at
`/workspaces/{workspace_id}/topology`, which is now the default Workspace
destination. It is frontend-only: no route, schema, persistence or protocol
contract changed. The canvas renders one bounded RV-021 page, reports
`graph_complete`, `links_complete` and `N of M` totals explicitly, labels
off-page `asset_refs` without treating them as inventory, and replaces rather
than accumulates pages. It consumes the existing device identity and layout
revision; it does not add a second device registry or a WebSocket subscription.

Layout editing is administrator-only, limited to the first page and to
Workspaces with at most 500 assets, and is a debounced full replacement with
`expected_revision`. A 409 `revision_conflict` is never overwritten
automatically: the canvas keeps the optimistic positions, stops writing, and
offers an explicit snapshot reload. A 404/410 disables further writes. Failed
saves leave the displayed graph intact. Workspace switching, route changes,
logout and unmount release the captured workspace record and drop late
responses. Above 500 assets the canvas is read-only with a visible notice.

For the current resource model and live stream lifecycle see
[architecture](architecture.md) and [WebSocket v2](websocket-v2-protocol.md).
Keep the rollback rules above when crossing a schema boundary.

Do not manually advance `user_version`, edit the completion record, insert
device config rows, or insert or delete `workspace_devices` rows outside the
supported registration, move and tombstone paths. A fresh installation records
an empty import result; devices are then created through the authenticated
managed-device API and receive a workspace membership in that same transaction.
Use the backup, restore rehearsal and rollback procedures in this guide.

### Applying an upgrade

Read the release notes and complete the [pre-upgrade backup](#pre-upgrade-backup-procedure).
With the current stack running, replace the release files in place. Preserve
`.env` and `secrets/`. Set `ROUTERVIEW_VERSION` in `.env` to the exact new
version from `.env.compose.example` or leave it empty for a source build.
Run `sh deploy.sh upgrade`. It performs the steps below and stops on failure.
If an offline step fails, leave the services stopped while investigating.
Follow the [rollback rules](#rollback-rules) before restarting. After success,
verify login, live traffic and retained history as in the manual procedure.

For manual operation, use the same configuration and perform these steps.

1. Record `docker compose config --images` for the target.
2. Pull both images with `docker compose pull`.
   For a source deployment, build the checked-out release instead:

   ```bash
   docker compose build
   ```

   Never upgrade only one image or use `latest` for a production upgrade.
3. While the current backend is still running, create an online backup:

   ```bash
   docker compose exec backend routerview-backend db backup \
     /var/backups/routerview/pre-migration.db
   ```

4. Stop Caddy and the backend, then verify the active key and run the offline
   preflight and migration commands:

   ```bash
   docker compose stop caddy backend
   docker compose run --rm --no-deps backend keys verify
   docker compose run --rm --no-deps backend db check
   docker compose run --rm --no-deps backend db migrate \
     --backup-dir /var/backups/routerview
   docker compose run --rm --no-deps backend db check
   docker compose run --rm --no-deps backend keys verify
   ```

5. Start the stack and verify HTTPS login, WebSocket updates, RouterOS
   connectivity, the first exact traffic sample, and retained historical data:

   ```bash
   docker compose up -d --no-build --wait --wait-timeout 180
   docker compose ps
   ```

Migration refuses to proceed when integrity checks fail, available space is
below 2.2 times the database footprint, the active master key cannot decrypt
every existing encrypted row, legacy configuration aliases conflict, MAC
overrides collide after normalization, or a temporary migration table is
inconsistent. The separate `keys verify` steps make decryption a required
operational precondition and postcondition.

A legacy plaintext router password is never copied into a backup file. Before
the import transaction, the pre-migration backup is built from an in-memory
snapshot whose plaintext aliases are replaced by an encrypted row; the source
database is not changed until the import commits. Restoring over a database that
still contains a plaintext password therefore requires
`ROUTERVIEW_MASTER_KEY_FILE` to encrypt that recovery backup. If the key is
missing or wrong, restore aborts before replacing the target.

Connection environment variables participate only in this one-time import using
the existing DB override > environment > built-in precedence. The Compose file
sets built-in connection defaults for every deployment; those default values
alone do not create a device, so a fresh installation records an empty import
and starts with no managed device. A real configured password or a non-default
connection value does create the one imported device. After completion, every
managed device reads its configuration and password only from its own registry
row and scoped encrypted slot. The service never falls back to environment
connection values, so restarting with different connection values neither edits
nor creates a device and never reactivates a `history_only` source. The imported
device keeps the legacy `config_revision` as its initial device revision, and
only that device receives legacy defaults and MAC overrides.

For a GHCR rollback, restore the previous release's Compose files and matching
`.env` and run `docker compose pull` before restoring and starting the
stack. Never mix backend and Caddy versions. Before any new-schema write,
restore the pre-migration backup and start the previous images (rule R0 in
[Rollback rules](#rollback-rules)). After new-schema writes, first export a
compatibility database while the new binary is still available, and note that
it is single-device and lossy (rule R1):

```bash
docker compose stop caddy backend
docker compose run --rm --no-deps backend db export-legacy \
  /var/backups/routerview/routerview-legacy-export.db --router DEVICE_ID
```

The export contains legacy traffic, non-secret configuration, device overrides,
probe targets, quality metadata, a `source_router_id` for the selected device,
and a checksum manifest. It intentionally excludes administrators, sessions,
pairing codes and encrypted credentials; recreate those on the older release.
A database with more than one router identity requires `--router DEVICE_ID` and
then exports only that device's samples, minute rollups, quality rows and MAC
overrides; unattributable unscoped legacy rows and the overrides of other
devices are omitted instead of merged. Retain the full new-schema backup and its
key, since the export is not a backup. Never point an older binary directly at a
newer database, and never rely on `git revert` as a database rollback.

## Master-key verification and rotation

Key maintenance is an offline operation. The backend holds an exclusive
database lock for its full lifetime, so do not use `docker compose exec` for
these commands. Stop the service and run a one-shot container instead:

```bash
docker compose stop caddy backend
docker compose run --rm --no-deps backend keys verify
```

`keys verify` reads the database from `DB_PATH` and the active key only from
the file named by `ROUTERVIEW_MASTER_KEY_FILE`. It decrypts every encrypted
field, including each `device/<base64url(DeviceId)>/router_password` slot, and
exits nonzero if the database is locked, the key is wrong, a scoped row lacks a
managed owner, or any encrypted row is corrupt. It refuses to create a database
when `DB_PATH` does not exist. Verification of an older pre-security database
without an `encrypted_secrets` table is read-only and reports zero secrets.

Rotate only during a maintenance window after taking a verified database
backup. Create a staged key without putting its bytes in argv or an environment
variable:

```bash
openssl rand -out secrets/routerview_master_key.next 32
chmod 0444 secrets/routerview_master_key.next

docker compose stop caddy backend
docker compose run --rm --no-deps \
  --volume "${PWD}/secrets/routerview_master_key.next:/run/secrets/routerview_master_key.next:ro" \
  backend keys rotate --new-key-file /run/secrets/routerview_master_key.next
```

The command first verifies every row with the active key, reencrypts all rows
in one immediate transaction, and decrypts and compares every written row
before commit. Any error rolls back the complete rotation. The new key's bytes
are accepted only through `--new-key-file`; there is no argv or environment
option for key material.

After a successful rotation, change `ROUTERVIEW_MASTER_KEY_SOURCE` in `.env` to
`./secrets/routerview_master_key.next`, verify with the newly mounted key, and
then restart the stack:

```bash
docker compose run --rm --no-deps backend keys verify
docker compose up -d --no-build --wait --wait-timeout 180
docker compose ps
```

Retain the old key and the pre-rotation database backup offline until the new
deployment and a new backup have both passed verification. Rolling back after
a committed rotation requires restoring that database backup together with the
old key; changing only the key file leaves the database undecryptable.

## ICMP and container security

The backend's `NET_RAW` capability is required only for ICMP latency probes. It
does not require `NET_ADMIN`, privileged mode, host networking, access to the
Docker socket, or a writable root filesystem. If a rootless runtime cannot grant
`NET_RAW`, disable ICMP probes or use supported unprivileged ping settings; do
not run the whole container as root.

The `router_access` bridge permits outbound access because RouterOS and probe
targets are outside Docker. Backend target validation remains mandatory:
resolved addresses must not be unspecified, loopback, multicast, link-local,
broadcast, or IPv4-mapped IPv6. Redirects and proxy environment variables must
not change that validation, and insecure HTTP is allowed only when explicitly
enabled.

The Caddy-only `edge` bridge is intentionally not marked `internal`; Docker
Desktop does not reliably publish host ports for a container attached only to
internal networks. This also gives Caddy a general outbound route. On hardened
Linux hosts, use the `DOCKER-USER` chain to reject new outbound connections
sourced from the `routerview_edge` subnet while allowing `ESTABLISHED,RELATED`
traffic so published client connections can return normally. Apply an
equivalent container-egress policy on Docker Desktop or other runtimes. Caddy
reaches the backend over the separate internal `app` network.

## Disaster recovery checklist

Keep these items outside the Docker host:

- a recent verified SQLite backup and its SHA-256 checksum;
- the matching master key, stored separately from the database;
- `.env` without plaintext credentials;
- the OIDC issuer, client ID, callback, scopes, and role-group mapping;
- the OIDC client secret in a secret manager, separate from database backups;
- any private OIDC CA bundle and its verified fingerprint;
- the deployed image digests and release checksums;
- the Caddy root certificate fingerprint;
- a record of local DNS and firewall configuration.

Recovery is complete only after `keys verify`, `db check`, authenticated login,
WebSocket delivery, RouterOS polling, and a new traffic sample all pass. For an
OIDC-enabled recovery, also verify Discovery, one viewer login, one administrator
login, role enforcement, and the exact callback before revoking old credentials.
