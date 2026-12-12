# RouterView

RouterView is a self-hosted MikroTik RouterOS monitoring dashboard. A Rust/Axum
service polls managed RouterOS devices and stores their traffic history in
SQLite; a Vue application consumes the REST and device-scoped WebSocket APIs.

See [Nexora architecture](docs/architecture.md) for resource ownership,
client routes and the development upgrade from the first-device wizard.

## Production deployment

Use a management LAN host with Docker Engine, Compose v2.40 or newer and a
POSIX shell. Point a local DNS name at the host and restrict 80/443 to the LAN.
Caddy serves the frontend over HTTPS and proxies the API and WebSocket to a
private backend. Keep its CA volume and the database volumes across upgrades.

From an extracted release containing `deploy.sh`, `compose.yaml` and
`.env.compose.example`, run the following with your DNS name.

```sh
sh deploy.sh install routerview.local
```

This creates `.env` and a private master key if needed, pulls both public GHCR
images at the release version, waits for health and exports the public CA.
You can rerun the command without replacing the key or configuration. No
registry login, Rust, Node, just or Nix is required. For an unreleased checkout
or a local build, use `sh deploy.sh source routerview.local` in a fresh checkout.
The published 0.2.1 images predate the workspace UI in this branch.

1. Back up `secrets/routerview_master_key` separately from the database.
2. [Verify and trust the local CA](docs/operations.md#trust-the-local-ca) from
   `routerview-local-ca.crt` on each client.
3. Follow the install command's instructions in a private terminal. For the
   published 0.2.1 images, `sh deploy.sh admin` stops both services, prompts
   for the `admin` password and starts them again. Sign in at your HTTPS URL.
4. For this checkout, run `sh deploy.sh token`, open `/setup-required` on
   your HTTPS site and create the administrator. The token expires in 15
   minutes. Reissuing invalidates the previous token. Keep it out of logs,
   URLs, command arguments and chat. Add a device from a workspace's Devices tab.

Use `sh deploy.sh status`, `logs`, `backup`, `stop` or `up` for daily work.
For an upgrade, first [back up and verify the installation](docs/operations.md#pre-upgrade-backup-procedure).
Update the release files in place, set the single `ROUTERVIEW_VERSION` in
`.env` to the target version (empty for source), then run `sh deploy.sh upgrade`
with the old stack running. See [Operations](docs/operations.md#install-and-first-setup)
for old image settings, custom secrets, offline migrations and rollback.

### Optional OpenID Connect login

RouterView can use one standard OpenID Connect provider in addition to the
local administrator password. Register a confidential web client with this
exact redirect URI, replacing the hostname with `ROUTERVIEW_DOMAIN`:

```text
https://routerview.local/api/auth/oidc/callback
```

Copy the provider's client secret into a private host file without putting it
in `.env` or shell history, then make it readable by the non-root container:

```bash
install -m 0600 /dev/null secrets/routerview_oidc_client_secret
${EDITOR:-vi} secrets/routerview_oidc_client_secret
chmod 0444 secrets/routerview_oidc_client_secret
```

Copy the OIDC block from `.env.compose.example` into `.env` and uncomment it.
Set `COMPOSE_FILE=compose.yaml:compose.oidc.yaml`, the exact issuer and
client ID, a display name, and distinct viewer/admin group values. The provider
must return the configured group claim as an array of strings. RouterView
always requests `openid profile email`; optional scopes may be comma- or
space-separated in `OIDC_ADDITIONAL_SCOPES`.

For a provider signed by a private CA, also set
`COMPOSE_FILE=compose.yaml:compose.oidc.yaml:compose.oidc-ca.yaml` and point
`OIDC_CA_SOURCE` to a read-only PEM CA bundle. RouterView does not provide a
TLS-verification bypass.

Use the same overlay combination for every Compose command in that deployment:

```bash
docker compose config --quiet
docker compose up -d --no-build --wait --wait-timeout 180
```

OIDC discovery runs in the background. An unavailable identity provider
disables new SSO logins but does not make RouterView unhealthy, interrupt local
password login, or revoke existing RouterView sessions. See
[Operations](docs/operations.md#openid-connect-operations) for provider
requirements, outage handling, rotation, and emergency revocation.

## Development

Install [just](https://just.systems/), Rust 1.91.1 with rustfmt and Clippy,
Node 24.4.0 and pnpm 10.24.0 on Linux, macOS or Windows. On Windows use a
native terminal with the Rust MSVC build tools. Alternatively enter `nix develop`
on Linux or macOS for the full toolchain. The Flake tracks Node 24 and pnpm 10
so patch versions can differ. All environments use the same commands.

```sh
just dev
```

Open `http://localhost:5173`. On first run, use `just token` in a second
terminal and enter the result at `/setup-required`. Ctrl+C stops both servers.
Vite uses a fixed port to match `PUBLIC_ORIGIN` and proxies `/api` and `/ws/v2`
to the backend on 3001. The backend binds all interfaces, so firewall that
port. Token issuance uses only the loopback listener on 3002.

| Command | Action |
| --- | --- |
| `just` | List the tasks |
| `just backend` / `just frontend` | Run either server alone |
| `just deps` | Prepare the frozen pnpm install, also automatic for frontend tasks |
| `just check` / `just test` | Check formatting, lint and types / run Rust and Vue tests |
| `just build` | Produce `target/release/routerview-backend` and `frontend/dist` |
| `just reset` | After confirmation, archive the offline default database under `secrets/reset-<timestamp>` and keep its key |

The backend creates `secrets/routerview-dev.db` on first start and reuses
`secrets/routerview-dev-master-key`. The launcher creates a missing 32-byte
key only for a new database. Restore a missing key for existing data. To keep
using an older `traffic.db`, set `DB_PATH` to its absolute path before launch.
An explicit `ROUTERVIEW_MASTER_KEY_FILE` must point to the matching existing
file. Reset refuses a `DB_PATH` override. `SERVER_PORT` and `SETUP_PORT` can be
set in the shell. Use the same environment for separate terminals. Keep
production `.env` files in a separate checkout.

The optional standalone Flake builds are `nix build .#routerview-backend`,
`nix build .#routerview-frontend` and `nix build .#routerview-caddy`.
`nix run .#backend` requires an explicit `ROUTERVIEW_MASTER_KEY_FILE`,
`DB_PATH` and matching `PUBLIC_ORIGIN` for the intended environment.
`ROUTERVIEW_DOMAIN=127.0.0.1 nix run .#caddy` proxies to `127.0.0.1:3001`.

## Verification

The frontend build includes type checking. Run `pnpm --dir frontend typecheck`
when only static checks are needed.

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-targets --all-features --locked
pnpm --dir frontend install --frozen-lockfile
pnpm --dir frontend test --run
pnpm --dir frontend build
pnpm --dir frontend run licenses:test && pnpm --dir frontend run licenses:bundle
docker compose --env-file .env.compose.example config --quiet
```

Release builds are produced from the root `Dockerfile`; tracked frontend
archives are not used. Tagged releases publish amd64/arm64 backend and Caddy
images, a standalone Linux amd64 backend archive, a frontend archive, checksums,
artifact-specific SPDX SBOMs, a generated dependency inventory, and the
corresponding third-party license and notice texts. Container images expose the
texts below `/usr/share/licenses/routerview/third-party/`.

## License

RouterView is licensed under the [MIT License](LICENSE).
