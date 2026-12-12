# Nexora architecture

Nexora uses the RouterView application, binary and image names. Start with
[operations](operations.md) for deployment and recovery, the
[workspace UI](workspace-frontend.md) for canvas and editing behavior, and
[WebSocket v2](websocket-v2-protocol.md) for live data.

## Ownership

| Resource | Persistent owner | Runtime and UI owner |
| --- | --- | --- |
| Identity and access | Admin, session and pairing records, deployment OIDC policy | Axum enforces roles, origin and CSRF. The auth store owns the browser session. |
| Service | Deployment defaults and service overrides | Service config, host probes and global settings at `/settings` |
| Workspace | Metadata, membership, network assets, ports, links and layout | Workspace registry, member page and workspace-scoped topology store |
| Managed device | Stable router identity, connection, encrypted secret and configuration revision | One coordinated polling worker per device, device registry and device settings |
| Traffic and terminals | Router-scoped samples, interfaces, gaps, rollups and overrides | Device route and per-device dashboard state |

Workspace membership organizes data. Authorization uses the installation's
admin and viewer roles. A live managed device belongs to one workspace and has
one managed asset. A workspace can also contain unmonitored assets. Selecting
an asset does not open a monitoring stream. Moving a device preserves its ID,
credential and history. Deleting a device retires its identity and retains
history through the retention window. Deleting an occupied workspace fails.

## Entering the application

1. The router initializes identity. A new installation requires administrator
   setup. A login with a valid deep link resumes that destination. The default
   destination is `/workspaces`, even with zero or one device.
2. The workspace directory opens a chosen workspace at its topology. Use the
   Devices tab to add a device to that workspace or open a member. The global
   device directory provides direct access to devices across workspaces.
3. A device URL under `/managed-devices/:deviceId` resolves through the registry.
   Only a resolved managed ID enables the dashboard, terminals, traffic or
   settings child. The route layout handles missing, deleted, history-only and
   failed reads. A device switch navigates to the same section with a new ID.
4. `App.vue` connects the session to `/ws/v2`. A resolved device drives the
   subscription and terminal overrides. Leaving the device evicts live buffers
   and unsubscribes. Session teardown closes the socket and clears private
   state. The server continues polling managed devices independently of views.

## Writes and concurrency

Registration commits the router, connection, device-bound ciphertext,
membership and asset together. Activation follows commit. A network failure
can leave a registered device degraded. Inspect the device directory after an
uncertain result before registering again.

Device settings load the route's configuration. The handler in
`backend/src/api/managed_devices.rs` validates the request and prepares a typed
write for `backend/src/db/device_config.rs`. Keep, replace and clear are
exclusive credential operations. A changed connection requires a replacement
credential. The transaction compares the device revision. The polling
coordinator orders activation and prevents old worker results from crossing a
connection change. Display and polling interval edits preserve runtime identity.

Service, device, workspace metadata and layout revisions describe independent
resources. Never use a directory snapshot to overwrite an open editor. Handle
conflicts by reading the affected resource and obtaining a new user decision.
Subscription IDs and sequences guard live data, independently of edit revisions.

## Upgrading a development checkout

- Update client and server together, rebuild and reload open tabs. SQLite v10,
  the master key, configuration paths and `/ws/v2` are unchanged. Keep any
  existing v10 database. No reset, SQL edit or import is needed. For older
  databases follow [upgrade and migration](operations.md#upgrade-and-migration).
- Drop `onboarding_complete` from device summary readers and
  `onboarding_state` and `wizard_completed` from config readers and writes.
  The historical SQLite column is inert. A successful registration is complete.
  Existing devices marked pending can be opened directly in device settings.
- Replace bookmarks to `/wizard`, `/devices` and `/traffic`. Unmatched client URLs
  open the workspace directory. Use `/managed-devices/new` or a device URL
  ending in `/dashboard`, `/traffic`, `/terminals` or `/settings`.
- For a development rollback to the previous v10 pair, restore both builds.
  The old UI may request its wizard for a newly registered sole device.
  Follow the [rollback rules](operations.md#rollback-rules) for older schemas.

## Development

Use [just dev](../README.md#development) for the same Vite and Axum workflow
inside or outside the optional Nix shell. Production keeps the compiled Vue
assets in Caddy alongside SPA routing, local TLS issuance, response headers
and reverse proxy configuration. This lets Rust builds and tests run without
a frontend build. The deployment helper selects both images together.

Follow one user action through its route, state owner, authenticated client,
Axum handler and transaction or worker. Test the behavior at the affected
boundary. For changes to shared identity, routing or storage, cover session
replacement, device switches, permission checks and stale writes as applicable.
Run the [repository checks](../README.md#verification) for the changed surface.
Vite reports sizes per chunk. Review the loaded route and shared dependencies
when a feature changes load cost. Aggregate sizes of all lazy routes have no
fixed release threshold.

Historical [device](archive/architecture/multi-device-adr.md) and
[workspace](archive/architecture/workspace-topology-adr.md) decisions, the
[cutover matrix](archive/release-acceptance.md) and [bundle measurements](archive/frontend-bundle.md)
are retained for context. Use the current contracts above for feature work.
