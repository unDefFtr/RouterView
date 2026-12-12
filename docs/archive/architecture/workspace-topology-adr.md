# RV-016: Workspace, Network Asset, and Topology Architecture

- Status: Accepted; contracts only. No schema, endpoint, route or UI in this
  change.
- Date: 2026-10-22.
- Source baseline: `e8ba1a7` (branch `feat/rv-014r-bundle-optimization`).
- Supersedes nothing; extends RV-002. RV-002's identity, tombstone, worker,
  credential, WebSocket and frontend-partition decisions remain in force.

## Executive summary

The multi-device programme is implemented: one worker per managed device,
device-scoped configuration and credentials, device-owned traffic history,
`/ws/v2` subscriptions and canonical device routes. What does not exist is an
organizational or inventory layer above those devices: there is no workspace, no
asset inventory independent of the RouterOS adapter, and no topology contract.
This ADR specifies that layer as decisions, schema, API, routing and a
dependency-ordered sequence, and implements none of it.

- A workspace is an organizational scope for organization, topology and layout.
  It is not a security tenant and introduces no authorization boundary.
- `DeviceId` - the existing `routers.internal_uuid` - remains the one monitoring
  identity for configuration, credentials, polling, history and WebSocket data.
- `NetworkAsset` is a separate inventory identity. A managed device has exactly
  one asset linked by `router_id`; an unmanaged asset has no device at all.
- A topology node is not a stored row. It is an asset with its ports and layout
  position, materialized by the snapshot endpoint from asset, link and layout
  rows.
- Two additive schema migrations (v9, v10) and milestones RV-017 through RV-027
  carry the work. Nothing in this ADR is implemented in this change.
- Topology capacity is admission and presentation only: migration and polling
  never reject or truncate inventory, manual writes are admission-controlled,
  and graph reads are paged with explicit completeness.

## Existing system analysis

All facts in this section were inspected at `e8ba1a7`. Paths are relative to the
repository root; every claim names the file and symbol that establishes it.

| Source anchor | Observed behavior | Consequence for RV-016 |
| --- | --- | --- |
| [db/types.rs](../../backend/src/db/types.rs), `CURRENT_SCHEMA_VERSION` (line 4) | `CURRENT_SCHEMA_VERSION = 8`. | The next migrations in this contract are v9 (RV-017) and v10 (RV-020). No renumbering is required at this baseline. |
| [db/mod.rs](../../backend/src/db/mod.rs), `TrafficDb::open_for_bootstrap` (line 234), `TrafficDb::finish_migrations` (line 245); `TrafficDb` holds `_lock: Option<maintenance::DatabaseLock>` (line 189) | Production boot opens the database, then runs migrations through a process-wide flock lock; `TrafficDb` owns a `Mutex<Connection>`. | New migrations use the same path and transaction discipline. Workspace code adds no new connection, lock, or migration entry point. |
| [db/schema.rs](../../backend/src/db/schema.rs), `apply_migrations_with_import` (line 60) | One `Immediate` transaction runs every `if original_version < N` block plus the import callback, compares legacy counts before/after, checks `pragma_foreign_key_check`, then sets `PRAGMA user_version`; a newer-than-supported version is rejected at line 66. | v9 and v10 are ordinary version-gated blocks in the same transaction. A failure rolls back schema, version and backfill together. No down-migration is added. |
| [db/schema.rs](../../backend/src/db/schema.rs), `migrate_v8_managed_registry` (line 405) | v8 adds `routers.management_state` (`history_only|managed|deleted`), `deleted_at_ms`, monotonic `runtime_generation`, `display_name`, a partial unique index on managed `hardware_identity`, lifecycle/tombstone/generation triggers, `managed_device_config` keyed by `router_id`, and `managed_import_completion`. | Workspace membership and assets key on the existing integer `routers.id` and require `management_state = 'managed'`. The DDL below follows this migration's trigger style. |
| [db/schema.rs](../../backend/src/db/schema.rs), `migrate_v4_exact_traffic` (line 464) | Defines `routers`, `router_interfaces` (unique by `(router_id, interface_key)`), `traffic_samples`, `traffic_rollups`, `counter_checkpoints` and `traffic_gaps`; child tables cascade on `router_id`. | Topology attaches to `router_interfaces` and never changes traffic identity, uniqueness or ownership. Assets cascade from assets, not from routers. |
| [db/traffic_v4.rs](../../backend/src/db/traffic_v4.rs), `tombstone_managed_device` (line 357), `cleanup_tombstoned_device` (line 2064) | Deletion fences the row with `management_state='deleted'`, `deleted_at_ms`, `runtime_generation + 1`, then removes `managed_device_config`, the device-scoped secret slot, `device_overrides` and `counter_checkpoints`; samples, rollups, gaps and interfaces stay. Repeating deletion on a tombstone re-runs cleanup and returns `AlreadyDeleted`. | D6 extends this exact function with asset, membership, link and layout cleanup and a post-condition. History stays queryable by `DeviceId`. |
| [poller/worker.rs](../../backend/src/poller/worker.rs), `persist_exact_traffic` (line 872), `upsert_router_interface` call (line 881), `durable_interface_key` (line 1024), `AGGREGATE_INTERFACE_KEY` (line 30); [db/traffic_v4.rs](../../backend/src/db/traffic_v4.rs), `upsert_router_interface` (line 485), `commit_sample_and_checkpoint` (line 532) | Each poll upserts the aggregate interface `__aggregate__` and one row per WAN interface. There is **no poll-wide transaction**: `upsert_router_interface` opens and commits its own fenced `Immediate` transaction per interface, and `commit_sample_and_checkpoint` commits samples and counter checkpoints in a separate fenced transaction. `router_interfaces.name` has no length or trim CHECK ([db/schema.rs](../../backend/src/db/schema.rs) line 485). The durable key is `routeros:<adapter id>` when the adapter reports an id, else `name:<name>`. Interface display names are attributes, not identity; rows are never deleted. | Observed asset ports project these rows and follow renames, but projection is a separate best-effort transaction after the interface upsert commits. Port projection must never fail the interface upsert, sample persistence or readiness. Observed labels are trimmed and length-bounded. The aggregate is never a port. Traffic keys and uniqueness are untouched. |
| [api/managed_devices.rs](../../backend/src/api/managed_devices.rs), `detail_body` (line 275), `config_view` (line 305), `list_devices` (line 368), `register_device` (line 383), `delete_device` (line 758) | Device payload keys are `device_id`, `display_name`, `lifecycle`, `hardware_identity`, `configured`, `onboarding_complete`, `config_revision`, `poll_interval_secs`, `deleted_at_ms`, `readiness`. Registration allocates a UUIDv4 device id before connecting and serializes commands per device. | Workspace device listings reuse these fields verbatim and add only `workspace_id`, `asset_id` and `added_at_ms`. Registration gains workspace resolution in the same transaction. |
| [db/device_config.rs](../../backend/src/db/device_config.rs), `register_managed_device` (line 273) | One `Immediate` transaction inserts the managed `routers` row (with optional `display_name`), the `managed_device_config` row and the device-scoped `encrypted_secrets` slot, then commits. No workspace table or membership exists at v8. | RV-017 extends this exact transaction with workspace resolution, the membership insert and a post-condition; the invariant cannot be added later in RV-018. |
| [api/traffic.rs](../../backend/src/api/traffic.rs), `TRAFFIC_QUERY_DEADLINE` (line 21), `MAX_POINTS` (line 19); [state.rs](../../backend/src/state.rs), `traffic_query_limit` (line 51); [main.rs](../../backend/src/main.rs) line 156 | History reads acquire a two-permit semaphore, run under a 10-second deadline with cooperative cancellation, bound `max_points` to 5,000, and map too-large/timeout/cancelled to explicit 422/504/503 errors. | Topology and layout reads reuse this pattern: a dedicated semaphore, deadline, cancellation and explicit page bounds; no unbounded list query is added. |
| [router.rs](../../backend/src/router.rs), `create_router` (line 30) | Protected routes are `/api/config`, `/api/managed-devices`, `/api/managed-devices/test-connection`, `/api/managed-devices/{id}`, `/api/managed-devices/{id}/config`, `/api/managed-devices/{id}/test-connection`, `/api/probes`, `/api/probes/reset`, `/api/traffic`, `/api/traffic/routers`, `/api/oui/lookup`, `/api/devices`, `/api/devices/{mac}`, `/api/auth/me`, `/api/auth/logout`, `/api/auth/sessions`, `/api/auth/sessions/{id}`, `/api/auth/pairings`, and `/ws/v2`, all behind `auth::require_auth`. `/ws` is not registered. | New workspace routes mount on the same protected router and inherit origin, CSRF and admin-gate behavior. No existing route is moved or removed. |
| [auth.rs](../../backend/src/auth.rs), `require_auth` (line 404), admin rule (line 422) | Any live session may issue `GET`, `HEAD` or `OPTIONS`; any other method additionally validates CSRF and requires `is_admin()` unless the path is `/api/auth/logout`. | Every workspace/asset/link/layout mutation is admin-only with no new authorization mechanism. |
| [error.rs](../../backend/src/error.rs), `AppError::into_response` (line 223) | Envelope is `{"error":{"code","message","fields","request_id"}}`; `Conflict` is 409 `conflict`, `Gone` 410 `gone`, `NotFound` 404 `not_found`, `InvalidData` 422 `invalid_data`, `Forbidden` 403 `forbidden`, and `InvalidRequest{status,code,message}` carries specific codes. | New 409 codes use `InvalidRequest` with a specific `code`. No envelope change. |
| [ws/protocol_v2.rs](../../backend/src/ws/protocol_v2.rs), `V2ClientMessage` (line 36), `V2ServerMessage` (line 196) | Clients send `subscribe{device_id, subscription_id}`, `unsubscribe`, `subscribe_service{subscription_id}`, `unsubscribe_service`. Server device frames carry `device_id`, `subscription_id`, `runtime_generation`, `sequence`; service frames carry `service`. | Topology and inspector state ride the existing device subscription. No new WS message type, scope or protocol version is added. |
| [stores/deviceRegistry.ts](../../frontend/src/stores/deviceRegistry.ts), `useDeviceRegistryStore` (line 46), `resolveDeviceRoute` (line 191) | The registry is the only device-scope authority; it never writes a route, and the single-managed-device bootstrap is the only implicit selection. Authority flows route -> registry -> dashboard/WS. Deleted or reloaded-away ids produce terminal route states. | The workspace registry mirrors this shape and direction. Opening an inspector must not call `selectDevice`. |
| [stores/dashboard.ts](../../frontend/src/stores/dashboard.ts), `useDashboardStore` (line 87), `deviceState` (line 350) | Device-keyed `byDevice` records plus global `latencyProbes`, `stability`, `wsConnected`, `trafficTimeRange`; `activeDeviceId` derives from the registry selection. | The inspector reads `deviceState(deviceId)` read-only. No second copy of device data is created. |
| [stores/websocket.ts](../../frontend/src/stores/websocket.ts), `setSelectedDevice` (line 254) | One device subscription at a time, moved with a fresh token; `disconnect` clears `desiredDeviceId`. | Inspector open/close moves and restores this single subscription; it does not add a second stream. |
| [router/index.ts](../../frontend/src/router/index.ts), routes (lines 10-120), `deviceNavigationGuard` (line 220), `LegacyDeviceTarget` (line 16) | Canonical device pages live under `/managed-devices/:deviceId` with children `dashboard|traffic|terminals|settings`; legacy paths redirect only when exactly one managed device exists, otherwise to `/managed-devices`. | Workspace routes are added beside the device namespace; device pages remain canonical and unchanged. |
| [scripts/check-bundle-budget.mjs](../../frontend/scripts/check-bundle-budget.mjs), `maxTotalBytes` (line 15), `maxTotalGzipBytes` (line 16) | JS budget 900,000 bytes total / 310,000 gzip; CSS 375,000 / 160,000. The RV-014 record measured 899.84 kB JS, leaving roughly 0.16 kB of headroom. | The topology canvas must be built with existing dependencies. A graph or canvas library cannot fit without an explicit, measured budget increase. |
| [package.json](../../frontend/package.json), `dependencies` | Runtime dependencies are `@fontsource/jetbrains-mono`, `echarts`, `feather-icons`, `misans`, `pinia`, `vue`, `vue-router`; no graph or canvas library. | SVG plus Vue is the rendering contract for the MVP topology canvas. |
| [operations.md](../../operations.md), `Upgrade and migration` | States schema v8, the transactional importer, multi-device operation, `/ws/v2` as the only realtime stream, and points at this ADR for workspace/topology contracts while calling them unimplemented. | The pointer is the only operations change RV-016 makes; the features stay unimplemented until the milestones below. |

### Documentation drift and roadmap state

Documentation drift is recorded rather than silently reconciled. The RV-002
evidence table still describes the schema as v7; that line documents RV-002's own
source baseline (`c6a5563`), not the current tree. RV-007, RV-010, RV-012 and
RV-013 each state that their own change required no schema change; those claims
are scoped to those issues and remain true, but none of them means the tree is
still at v7. Observed code wins over older prose: this ADR treats
`CURRENT_SCHEMA_VERSION = 8` and `migrate_v8_managed_registry` as the
implemented baseline, and every proposed contract below starts after it.

Roadmap state at this baseline:

- RV-003 through RV-014 are implemented in this tree: v8 registry, per-device
  workers and scoped credentials, device-scoped REST and `/ws/v2`, canonical
  device routes, and rollback/export documentation. `/ws` is unregistered
  ([router.rs](../../backend/src/router.rs), `create_router`).
- Branch `feat/rv-014r-bundle-optimization` is unmerged; its commits are the
  baseline, not a pending change to absorb.
- No Workspace, network asset or topology code exists anywhere: a
  case-insensitive search for `workspace`, `topology` and `network_asset`
  across `backend/src` and `frontend/src` returns no files. RV-016 therefore has
  no leftover multi-device integration work and no concurrent design to
  reconcile.

## Goals and non-goals

Goals:

- One organizational scope - the workspace - that users can rely on for
  grouping, navigation and layout, with a single owning workspace per managed
  device.
- An inventory identity, `NetworkAsset`, that is independent of monitoring
  adapters, so switches, access points, servers and hosts can be described
  without pretending to be polled routers.
- A topology graph that keeps network facts (assets, ports, links) separate
  from presentation state (layout positions, viewport), so rendering can never
  fabricate connectivity.
- Additive contracts that preserve every v8 identity, revision, secret,
  tombstone and traffic history row.
- The minimum API and information architecture needed by the next milestones,
  with explicit, documented extension points instead of speculative
  generalization.
- Fail-closed behavior for unknown or ambiguous identity: no implicit workspace,
  no implicit asset, no cross-workspace reads.
- A capacity policy that never breaks monitoring: no hard caps on managed
  devices or observed inventory, admission limited to manual writes, and
  bounded reads whose completeness is explicit.

Non-goals:

- Multi-tenant RBAC, per-workspace permissions or per-workspace sessions. The
  admin/viewer model stays global.
- Hard caps, truncation or migration rejection for existing managed devices,
  interfaces or observed ports.
- A guarantee that every workspace graph fits in one response or one canvas
  page.
- Implementing persistence, endpoints or UI in RV-016.
- Discovery (LLDP, ARP, SNMP), additional monitoring adapters, VLAN, routing or
  tunnel entities, desired-versus-observed state, path analysis, or controlled
  configuration operations.
- Redesigning the current UI; the transitional device selector, sidebar and
  Settings layout remain until RV-027.
- Changing polling, credentials, traffic identity, `/ws/v2` or any existing
  route.
- Adding runtime dependencies to the backend or frontend.

## Domain definitions and identity model

### D1. Three distinct identities, no merging

| Concept | Identity | Owner of |
| --- | --- | --- |
| Workspace | `workspaces.workspace_id` TEXT UUIDv4, stable, never reused | organization, topology scope, layout |
| Managed Device | `routers.internal_uuid` (existing `DeviceId`, history `router_id`) | connection config, credential, polling, traffic history, terminals, readiness |
| Network Asset | `network_assets.asset_id` TEXT UUIDv4, stable, never reused | inventory metadata, ports, topology links, layout position |
| Topology Node | not stored; `{asset + ports + position}` produced by the snapshot endpoint | nothing |

Rules:

- A managed device has exactly one asset row. `network_assets.router_id` is
  nullable but `UNIQUE`, so the database admits at most one asset per device;
  registration (from RV-020) and the v10 backfill must each create exactly one,
  and tests assert the equality of the two counts. That asset is always
  `kind='router'`.
- An unmanaged asset has `router_id IS NULL` and a stored `workspace_id`.
- `asset_id` never replaces `DeviceId`; traffic, history, config and WS
  identities are untouched. `DeviceId` is the conceptual name used by this ADR
  for the existing `routers.internal_uuid` string
  ([db/types.rs](../../backend/src/db/types.rs) and
  [db/schema.rs](../../backend/src/db/schema.rs), `migrate_v4_exact_traffic`).
  There is no Rust newtype and this ADR does not introduce one.
- Terminal/client devices (MAC observations in `device_overrides` and live
  snapshots) are **not** assets in the MVP. They remain per-device observations.
  Promotion is a future explicit action; until then they must not be created as
  assets because the same MAC can appear behind several routers and has no
  stable installation identity.
- Workspaces are organizational, not authorization boundaries. Authorization is
  unchanged: any authenticated session may read, and
  [auth.rs](../../backend/src/auth.rs) `require_auth` requires the admin role for
  every non-GET request (line 422, `/api/auth/logout` excepted). The frontend
  capability names (`read`, `configure`, `manage_devices`, `manage_sessions`,
  [auth.rs](../../backend/src/auth.rs) line 1295) remain UI affordances
  advertised by `/api/auth/me`; they do not create per-workspace permissions.
  This is an explicit non-goal of the MVP.

```mermaid
flowchart LR
  W[Workspace] -->|owns membership| MD[Managed Device<br/>DeviceId = routers.internal_uuid]
  W -->|owns via membership| NA[Network Asset<br/>asset_id]
  MD -->|1:1 router_id| NA
  NA --> P[Asset Port]
  P -->|observed port| RI[router_interfaces<br/>interface_key]
  NA --> L[Topology Link]
  W --> LY[Topology Layout]
  LY --> POS[Layout Node Position]
  POS --> NA
  T[Terminal observations<br/>MAC overrides] -.not an asset.-> NA
```

### D2. Workspace membership is a separate table; asset scope for managed assets is derived

`workspace_devices(router_id PRIMARY KEY, workspace_id, added_at_ms)` is the
single owning-workspace authority for managed devices (one workspace per device
in the MVP). `network_assets.workspace_id` is set only for unmanaged assets, so
a managed asset's effective workspace is always the membership row:

```sql
COALESCE(network_assets.workspace_id, workspace_devices.workspace_id)
```

Rationale: no duplicated truth, moving a device is one row update, and asset
rows can never contradict membership. Consequence: managed asset names are not
unique per workspace (no indexable effective-scope column); the API does not
promise asset-name uniqueness. API responses always expose the **effective**
workspace as `workspace_id`; the internal NULL on a managed asset row is never
returned.

Rejected alternatives: storing `workspace_id` on every asset (drift risk, two
writes per move), and adding `routers.workspace_id` (merges history identity
with organizational scope, and deletion/membership cleanup would live in the
tombstone row update).

### Terminology rule

Workspace, Managed Device, Network Asset and Topology Node are four terms with
four distinct referents and are never used as synonyms, in API names, in UI copy
or in this documentation. A node is never stored, never has an id of its own,
and never carries state beyond its asset and position.

## Entity relationships and schema concepts

### D3. Workspace naming, capacity, and admission policy

Naming:

- `name` trimmed, 1..64 Unicode code points (SQLite `length()` semantics),
  unique case-insensitively (DB index). Rust validation counts `chars()`, not
  bytes, so a multibyte name is not rejected for a byte-length reason.
- `description` optional, <= 500 code points.
- `revision` on the workspace row is for metadata CAS only.

Capacity is split into three classes. Storage is never bounded by topology
admission; the other classes are admission and presentation concerns and never
justify deleting, hiding without indication, or truncating persistent
inventory.

1. **Hard storage limits: none.** Managed devices, their assets, observed
   ports, links and layout rows are not capped by the schema or by topology
   admission. A v8 database may already hold more managed devices than any
   visualization budget, and one device may accumulate more interface
   identities than any per-asset page size. Migration and polling must accept
   all of them.
2. **Write-admission limits (manual mutations only).** Each check runs inside
   the same `Immediate` transaction as its insert, so concurrent writers cannot
   exceed it:
   - `MAX_WORKSPACES=64` - workspace creation.
   - `MAX_MANUAL_ASSETS_PER_WORKSPACE=500` - counts `network_assets` with
     `router_id IS NULL` (unmanaged assets) in the effective workspace.
   - `MAX_MANUAL_PORTS_PER_ASSET=256` - counts `asset_ports` with
     `interface_id IS NULL` (manual ports).
   - `MAX_MANUAL_LINKS_PER_WORKSPACE=2000` - counts `topology_links` with
     `provenance='manual'`.
   - `MAX_LAYOUT_ASSETS=500` - a layout write is admitted only when the
     workspace's total asset count is at most this value.
3. **Presentation read budgets (paging only).** Pages are bounded; stored rows
   are not deleted and counts are reported explicitly:
   - `MAX_SNAPSHOT_ASSETS_PAGE=500` - snapshot/asset page size, default 500.
   - `MAX_SNAPSHOT_LINKS_PAGE=2000` - incident links per snapshot page,
     default 2000.
   - `MAX_PORTS_PAGE=500` - port page size, default 200.
   - `MAX_DEVICES_PAGE=500` - member-device page size, default 200.

Rules:

- **Grandfathering.** The v9 and v10 backfills never apply an admission limit.
  A workspace with more than 500 assets or a device with more than 256
  observed ports is valid, is reported with its true totals, and remains
  readable page by page. No migration aborts, truncates or skips a row because
  a budget is exceeded.
- **Monitoring priority.** Registration, device membership, interface
  observation, traffic sample/checkpoint persistence and worker readiness are
  never refused because of a topology capacity. Managed assets and observed
  ports do not count toward any admission limit.
- **Observation growth.** Background polling may keep adding observed ports for
  as long as adapters report interface identities. That growth is never
  refused, deleted or capped; reads page and report totals. A port that
  disappears is retired, never removed.
- **Manual admission only.** Exceeding an admission limit is a 409 on the
  manual create that would exceed it (`workspace_limit_reached`,
  `asset_limit_reached`, `port_limit_reached`, `link_limit_reached`,
  `layout_capacity_exceeded`). Registering a device and moving a device between
  workspaces are not capacity-refused; the only move refusal is
  `device_has_links`.
- **Bounded reads.** No topology endpoint materializes an unbounded asset,
  link, port, workspace-device or layout set. Pages use keyed ordering plus
  `LIMIT`; each page reads only the rows needed for its own scope, and workspace
  member pages additionally resolve their public-id order inside that
  workspace's membership set rather than scanning the global device table. Asset
  pages resolve candidate ids through the membership index for managed assets
  and the stored-workspace index for unmanaged assets before ordering and
  pagination, so an empty or small workspace never walks unrelated global
  inventory. Every page reports whether it is complete (see the API section). A
  workspace whose totals exceed one page is never represented as a complete
  graph.
- **No silent layout loss.** Layout is presentation state. When the workspace
  exceeds `MAX_LAYOUT_ASSETS`, the layout write is refused with
  `layout_capacity_exceeded` instead of accepting a partial replacement that
  would delete positions. Reads report the stored position count and whether
  every asset has a position.

The v9 migration creates exactly one workspace named `Default` and records it
as the designated default in `workspace_defaults` (id 1). That marker exists
for unscoped registration compatibility (D5), not for UI selection: the
frontend never selects or enters a Workspace by cardinality, and every
Workspace route requires an explicit user action or URL identity. It replaces
the earlier "no default marker" idea because unscoped registration needs a
deterministic, durable default that is not derived from row order; the marker
has no effect on routing or on authorization.

### D7. Assets

Asset fields: `kind` in `router|switch|access_point|server|host|unknown`,
`name` 1..128 Unicode code points, optional `description` (<=500),
`vendor`/`model`/`serial` (<=128), `management_address` (<=253, informational
only; never used for polling, never validated as a network target, never
contacted), `revision` (metadata CAS), timestamps.

- Managed assets come into existence only through registration or the v10
  backfill; they are deleted only by the tombstone. Direct `DELETE` of a
  managed asset is 409 `managed_asset_immutable`; a DB trigger blocks it while
  the router is `managed`.
- The `router_id` link and the unmanaged `workspace_id` are creation-time
  properties and are immutable afterwards. There is no detach, re-associate,
  swap or merge operation in the MVP, and no asset ever changes its owning
  workspace.
- Monitoring capability is derived, never stored: an asset is `managed` exactly
  when `router_id` is set and that router is in `management_state='managed'`.
  There is no per-asset adapter, polling flag, credential slot or capability
  table; an unmanaged asset has no worker by construction.
- Workspace-level settings in the MVP are workspace metadata only (name,
  description). Polling interval, credentials, probes, retention, theme,
  `server_port` and deployment security policy remain global
  (`GET/PUT /api/config`) or device-scoped
  (`/api/managed-devices/{id}/config`). No workspace endpoint may accept a
  connection, credential or polling field.
- Unmanaged assets are created, updated and deleted by admin sessions in one
  workspace. Deleting an unmanaged asset cascades its ports, links and layout
  positions.
- Managed asset metadata (name/vendor/model/serial/description) is editable with
  CAS; it is not auto-synced from `display_name`.

Deferred, not an MVP endpoint: associating an existing manual asset with a
managed device has no reachable lifecycle state. Registration and the v10
backfill always create the device's asset, direct deletion of a managed asset is
forbidden, tombstoning makes the device ineligible, and workspace moves preserve
the association. No workflow in the current plan requires reconciliation;
adding one later would require a concrete precondition and an explicit identity
rule, and RV-016 adds neither it nor swap, merge or delete-and-reassociate
semantics.

### D8. Ports and interfaces

`asset_ports(port_id UUID, asset_id FK cascade, interface_id UNIQUE NULL FK
cascade, label 1..128, medium in copper|fiber|wireless|virtual|unknown, notes,
revision, timestamps)`.

- Observed port: `interface_id` points at a `router_interfaces` row of the
  asset's router. The existing interface upsert
  (`TrafficDb::upsert_router_interface`,
  [db/traffic_v4.rs](../../backend/src/db/traffic_v4.rs) line 485) is its own
  fenced `Immediate` transaction and commits before projection; samples and
  counter checkpoints commit separately
  (`commit_sample_and_checkpoint`, line 532). There is no poll-wide transaction
  and this ADR does not add one.
- Port projection runs **after** the interface upsert commits, in its own
  fenced transaction, using the same `ManagedRouterBinding`:
  `INSERT ... ON CONFLICT(interface_id) DO UPDATE SET label=?, updated_at_ms=?`
  with a UUIDv4 generated once at insert. It is best-effort: a missing asset
  row, an unusable label or any SQL error skips projection for that interface
  on that poll and is logged, but never fails the interface upsert, sample
  persistence, counter checkpoints, readiness or the poll itself. The next poll
  retries naturally. Observed ports are read-only through the API (409
  `observed_port_immutable`); renames are followed automatically.
- Observed label normalization is deterministic: remove NUL code points, trim
  Unicode whitespace, keep at most 128 Unicode code points (the
  `asset_ports.label` CHECK uses SQLite `length()`), trim any whitespace
  exposed at the truncation boundary, and use the trimmed `interface_key` when
  the trimmed name is empty. NUL removal is required because SQLite `length()`
  stops at the first NUL, so `"\0ether1"` would otherwise fail the label
  CHECK. `router_interfaces.name` itself is unchanged and remains unbounded
  ([db/schema.rs](../../backend/src/db/schema.rs) line 485), so projection must
  never assume the name already satisfies the port CHECK.
- Manual port: `interface_id IS NULL`, operator label/medium/notes, full CRUD,
  allowed on managed and unmanaged assets, and subject to the manual-port
  admission limit.
- The aggregate interface (`__aggregate__`) is never a port.
- Observed ports never count toward `MAX_MANUAL_PORTS_PER_ASSET` and are never
  refused because a budget is exhausted; a retired observed port remains an
  observed port (retirement clears `active`, not identity) and is still exempt.
  Port listing is paged (D3), because a single adapter can report more
  interfaces than any page size.
- The "every managed device has exactly one asset" invariant is covered by
  registration tests and the v10 backfill test, not by breaking sampling.
- `router_interfaces` gains `retired_at_ms`. After a poll in which every expected
  WAN interface was upserted successfully (no interface-resolution error), the
  worker marks the router's interfaces that are not in that poll's active set as
  retired in one best-effort fenced transaction (never deletes rows), clears
  retirement when the same `interface_key` reappears, and never creates or
  retires the aggregate interface. If any interface upsert failed, retirement is
  skipped for that poll to avoid flapping. That transaction may fail and be
  retried next poll; it never fails the poll. Retirement is the only definition
  of "removed"; API ports expose `active = retired_at_ms IS NULL`.
- Traffic identity is untouched: `interface_key` stays `routeros:<adapter id>`
  or `name:<name>` ([poller/worker.rs](../../backend/src/poller/worker.rs),
  `durable_interface_key`), uniqueness stays `(router_id, interface_key)`, and
  no new traffic FK or identity is added. Existing limitation to document:
  RouterOS internal ids can be reassigned after reboot, so an observed port may
  alias a different physical port over time; an observed port is therefore not
  proof of physical continuity.
- Links may omit ports on either side (unknown port), which is the supported
  representation for unmanaged switches, patch panels and wireless links.

### D9. Topology link entity

Fields and constraints (`topology_links`):

- `link_id` UUIDv4 public id; integer `id` internal.
- `workspace_id NOT NULL` (graph scope), `source_asset_id`, `target_asset_id`
  (both `ON DELETE CASCADE`); `source_port_id`, `target_port_id` nullable
  (`ON DELETE SET NULL` so deleting a port degrades the link to "unknown port"
  instead of deleting declared connectivity).
- `relation` in `physical|wireless|lag|vlan_trunk|tunnel|logical|unknown`.
- `layer` in `physical|logical`, default `physical`. It exists now because the
  product explicitly requires future physical and logical views; it is not a
  health or verification field.
- `provenance` in `manual|observed|inferred`, default `manual`; `confidence`
  REAL 0..1 NULL; `evidence` TEXT <=256; `first_seen_at_ms`/`last_seen_at_ms`
  for non-manual provenance.
- `label`, `notes`, `revision` CAS, timestamps.
- Constraints: `source_asset_id <> target_asset_id`; manual links must have
  `confidence IS NULL AND evidence IS NULL` and NULL seen timestamps; non-manual
  links must have both seen timestamps.
- Multiple links between the same asset pair, cycles, disconnected assets and
  missing ports are all legal; no unique index beyond `link_id`.
- Cross-workspace links are impossible: a trigger verifies both endpoints
  resolve to `NEW.workspace_id` (via the D2 COALESCE expression), in addition to
  the backend check.

Behavioral rules for links are in section 7.

### D10. Layout entities

- `topology_layouts(layout_id UUID, workspace_id FK cascade, view_key,
  revision, viewport_x, viewport_y, viewport_zoom, updated_at_ms)` with
  `UNIQUE(workspace_id, view_key)`. The MVP creates and accepts exactly
  `view_key='default'`; the unique key already permits extra views without a
  migration. `workspace_id` is immutable after creation.
- `topology_layout_nodes(layout_id FK cascade, asset_id FK cascade, x, y,
  PRIMARY KEY(layout_id, asset_id))` - one position per asset per layout.
  Storing positions as rows (not a JSON document) gives FK cascade on asset
  deletion, keeps validation typed, and lets `PUT` replace the set atomically.
- Layout is presentation state, not inventory. A position may be absent
  (unplaced); a stored position never owns, hides or redefines an asset.
- A layout write is admitted only while the workspace's total asset count is at
  most `MAX_LAYOUT_ASSETS` (D3). The payload is a full replacement and is
  rejected with 422 `invalid_data` if it repeats an `asset_id`; there is no
  last-wins behavior. Assets omitted from an admitted replacement become
  unplaced. An oversized workspace is refused with
  `layout_capacity_exceeded`, never partially applied.
- DB triggers validate the layout workspace on node INSERT and on UPDATE of
  `layout_id` or `asset_id`; moving a layout to another workspace is forbidden.

Layout behavior is in section 7.

### Proposed schema: migration v9

Proposed (not implemented). `migrate_v9_workspaces` sets
`CURRENT_SCHEMA_VERSION = 9` and records the name `workspaces_and_membership`.
The DDL is:

```sql
CREATE TABLE workspaces (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    workspace_id  TEXT NOT NULL UNIQUE,
    name          TEXT NOT NULL CHECK (length(trim(name)) BETWEEN 1 AND 64 AND name = trim(name)),
    description   TEXT CHECK (description IS NULL OR length(description) <= 500),
    revision      INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE UNIQUE INDEX idx_workspaces_name_nocase ON workspaces(name COLLATE NOCASE);

CREATE TABLE workspace_defaults (
    id                INTEGER PRIMARY KEY CHECK (id = 1),
    workspace_id      INTEGER NOT NULL UNIQUE,
    designated_at_ms  INTEGER NOT NULL,
    FOREIGN KEY(workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
);

CREATE TABLE workspace_devices (
    router_id    INTEGER PRIMARY KEY,
    workspace_id INTEGER NOT NULL,
    added_at_ms  INTEGER NOT NULL,
    FOREIGN KEY(router_id) REFERENCES routers(id) ON DELETE RESTRICT,
    FOREIGN KEY(workspace_id) REFERENCES workspaces(id) ON DELETE RESTRICT
);
CREATE INDEX idx_workspace_devices_workspace ON workspace_devices(workspace_id, router_id);

CREATE TRIGGER workspace_devices_managed_only_insert
BEFORE INSERT ON workspace_devices
WHEN NOT EXISTS (SELECT 1 FROM routers WHERE id = NEW.router_id AND management_state = 'managed')
BEGIN SELECT RAISE(ABORT, 'workspace membership requires a managed router'); END;

CREATE TRIGGER workspace_devices_managed_only_update
BEFORE UPDATE OF router_id, workspace_id ON workspace_devices
WHEN NOT EXISTS (SELECT 1 FROM routers WHERE id = NEW.router_id AND management_state = 'managed')
BEGIN SELECT RAISE(ABORT, 'workspace membership requires a managed router'); END;

CREATE TRIGGER workspace_devices_router_immutable_update
BEFORE UPDATE OF router_id ON workspace_devices
WHEN NEW.router_id <> OLD.router_id
BEGIN SELECT RAISE(ABORT, 'workspace membership router is immutable'); END;

CREATE TRIGGER workspace_devices_managed_delete
BEFORE DELETE ON workspace_devices
WHEN EXISTS (SELECT 1 FROM routers WHERE id = OLD.router_id AND management_state = 'managed')
BEGIN SELECT RAISE(ABORT, 'delete the managed device before its workspace membership'); END;
```

Backfill, inside the same migration transaction, with now-ms generated in Rust:

1. Insert one workspace with a generated UUIDv4 and `name='Default'`.
2. Insert `workspace_defaults(id=1, workspace_id, designated_at_ms)` pointing at
   that workspace. This is the only automatic default; no "first row" rule
   exists anywhere.
3. Insert membership for every `routers.management_state='managed'` row.

Do not touch `history_only` or `deleted` rows, traffic, credentials, interfaces
or `config`. Verify: every managed router has exactly one membership, every
membership points at a managed router, the default points at an existing
workspace, `pragma_foreign_key_check` = 0.

Registration in RV-017 extends the existing
[db/device_config.rs](../../backend/src/db/device_config.rs)
`register_managed_device` transaction with this resolution and the membership
insert; the membership table is populated by that transaction, by this backfill
and by nothing else. The database enforces the direction "membership requires a
managed router" and forbids deleting a live device's membership, but SQLite
cannot express "every managed router has a membership" as a foreign key; the
single registration helper, the backfill, and their post-conditions are the
enforcement (D5).

### Proposed schema: migration v10

Proposed (not implemented). `migrate_v10_network_topology` sets
`CURRENT_SCHEMA_VERSION = 10` and records the name
`network_assets_and_topology`. The DDL is:

```sql
ALTER TABLE router_interfaces ADD COLUMN retired_at_ms INTEGER;

CREATE TABLE network_assets (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    asset_id           TEXT NOT NULL UNIQUE,
    router_id          INTEGER UNIQUE,
    workspace_id       INTEGER,
    kind               TEXT NOT NULL CHECK (kind IN ('router','switch','access_point','server','host','unknown')),
    name               TEXT NOT NULL CHECK (length(trim(name)) BETWEEN 1 AND 128 AND name = trim(name)),
    description        TEXT CHECK (description IS NULL OR length(description) <= 500),
    vendor             TEXT CHECK (vendor IS NULL OR length(vendor) <= 128),
    model              TEXT CHECK (model IS NULL OR length(model) <= 128),
    serial             TEXT CHECK (serial IS NULL OR length(serial) <= 128),
    management_address TEXT CHECK (management_address IS NULL OR length(management_address) <= 253),
    revision           INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    created_at_ms      INTEGER NOT NULL,
    updated_at_ms      INTEGER NOT NULL,
    CHECK ((router_id IS NULL) <> (workspace_id IS NULL)),
    CHECK (router_id IS NULL OR kind = 'router'),
    FOREIGN KEY(router_id) REFERENCES routers(id) ON DELETE RESTRICT,
    FOREIGN KEY(workspace_id) REFERENCES workspaces(id) ON DELETE RESTRICT
);
CREATE INDEX idx_network_assets_workspace ON network_assets(workspace_id);

CREATE TRIGGER network_assets_managed_membership_insert
BEFORE INSERT ON network_assets
WHEN NEW.router_id IS NOT NULL
 AND NOT EXISTS (SELECT 1 FROM workspace_devices wd WHERE wd.router_id = NEW.router_id)
BEGIN SELECT RAISE(ABORT, 'managed asset requires workspace membership'); END;

CREATE TRIGGER network_assets_router_immutable_update
BEFORE UPDATE OF router_id ON network_assets
WHEN NEW.router_id IS NOT OLD.router_id
BEGIN SELECT RAISE(ABORT, 'asset device link is immutable'); END;

CREATE TRIGGER network_assets_workspace_immutable_update
BEFORE UPDATE OF workspace_id ON network_assets
WHEN NEW.workspace_id IS NOT OLD.workspace_id
BEGIN SELECT RAISE(ABORT, 'asset workspace is immutable'); END;

CREATE TRIGGER network_assets_managed_delete
BEFORE DELETE ON network_assets
WHEN OLD.router_id IS NOT NULL
 AND EXISTS (SELECT 1 FROM routers WHERE id = OLD.router_id AND management_state = 'managed')
BEGIN SELECT RAISE(ABORT, 'managed asset is removed with its device'); END;

CREATE TRIGGER workspace_devices_keep_assets
BEFORE DELETE ON workspace_devices
WHEN EXISTS (SELECT 1 FROM network_assets WHERE router_id = OLD.router_id)
BEGIN SELECT RAISE(ABORT, 'delete the managed asset before its workspace membership'); END;

CREATE TABLE asset_ports (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    port_id       TEXT NOT NULL UNIQUE,
    asset_id      INTEGER NOT NULL,
    interface_id  INTEGER UNIQUE,
    label         TEXT NOT NULL CHECK (length(label) BETWEEN 1 AND 128 AND label = trim(label)),
    medium        TEXT NOT NULL DEFAULT 'unknown' CHECK (medium IN ('copper','fiber','wireless','virtual','unknown')),
    notes         TEXT CHECK (notes IS NULL OR length(notes) <= 500),
    revision      INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    FOREIGN KEY(asset_id) REFERENCES network_assets(id) ON DELETE CASCADE,
    FOREIGN KEY(interface_id) REFERENCES router_interfaces(id) ON DELETE CASCADE
);
CREATE INDEX idx_asset_ports_asset ON asset_ports(asset_id, id);

CREATE TRIGGER asset_ports_interface_owner_insert
BEFORE INSERT ON asset_ports
WHEN NEW.interface_id IS NOT NULL
 AND NOT EXISTS (
   SELECT 1 FROM network_assets a
   JOIN router_interfaces i ON i.router_id = a.router_id
   WHERE a.id = NEW.asset_id AND i.id = NEW.interface_id)
BEGIN SELECT RAISE(ABORT, 'port interface belongs to another asset'); END;

CREATE TRIGGER asset_ports_interface_owner_update
BEFORE UPDATE OF asset_id, interface_id ON asset_ports
WHEN NEW.interface_id IS NOT NULL
 AND NOT EXISTS (
   SELECT 1 FROM network_assets a
   JOIN router_interfaces i ON i.router_id = a.router_id
   WHERE a.id = NEW.asset_id AND i.id = NEW.interface_id)
BEGIN SELECT RAISE(ABORT, 'port interface belongs to another asset'); END;

CREATE TRIGGER asset_ports_asset_immutable_update
BEFORE UPDATE OF asset_id ON asset_ports
WHEN NEW.asset_id <> OLD.asset_id
BEGIN SELECT RAISE(ABORT, 'port asset is immutable'); END;

CREATE TABLE topology_links (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    link_id          TEXT NOT NULL UNIQUE,
    workspace_id     INTEGER NOT NULL,
    source_asset_id  INTEGER NOT NULL,
    target_asset_id  INTEGER NOT NULL,
    source_port_id   INTEGER,
    target_port_id   INTEGER,
    relation         TEXT NOT NULL CHECK (relation IN ('physical','wireless','lag','vlan_trunk','tunnel','logical','unknown')),
    layer            TEXT NOT NULL DEFAULT 'physical' CHECK (layer IN ('physical','logical')),
    provenance       TEXT NOT NULL DEFAULT 'manual' CHECK (provenance IN ('manual','observed','inferred')),
    confidence       REAL CHECK (confidence IS NULL OR (confidence >= 0.0 AND confidence <= 1.0)),
    evidence         TEXT CHECK (evidence IS NULL OR length(evidence) <= 256),
    label            TEXT CHECK (label IS NULL OR length(label) <= 128),
    notes            TEXT CHECK (notes IS NULL OR length(notes) <= 500),
    first_seen_at_ms INTEGER,
    last_seen_at_ms  INTEGER,
    revision         INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    created_at_ms    INTEGER NOT NULL,
    updated_at_ms    INTEGER NOT NULL,
    CHECK (source_asset_id <> target_asset_id),
    CHECK (provenance <> 'manual' OR (confidence IS NULL AND evidence IS NULL AND first_seen_at_ms IS NULL AND last_seen_at_ms IS NULL)),
    CHECK (provenance = 'manual' OR (first_seen_at_ms IS NOT NULL AND last_seen_at_ms IS NOT NULL)),
    FOREIGN KEY(workspace_id) REFERENCES workspaces(id) ON DELETE RESTRICT,
    FOREIGN KEY(source_asset_id) REFERENCES network_assets(id) ON DELETE CASCADE,
    FOREIGN KEY(target_asset_id) REFERENCES network_assets(id) ON DELETE CASCADE,
    FOREIGN KEY(source_port_id) REFERENCES asset_ports(id) ON DELETE SET NULL,
    FOREIGN KEY(target_port_id) REFERENCES asset_ports(id) ON DELETE SET NULL
);
CREATE INDEX idx_topology_links_workspace ON topology_links(workspace_id, id);

CREATE TRIGGER topology_links_endpoints_scope_insert
BEFORE INSERT ON topology_links
WHEN NOT EXISTS (
   SELECT 1 FROM network_assets a
   LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
   WHERE a.id = NEW.source_asset_id AND COALESCE(a.workspace_id, wd.workspace_id) = NEW.workspace_id)
 OR NOT EXISTS (
   SELECT 1 FROM network_assets a
   LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
   WHERE a.id = NEW.target_asset_id AND COALESCE(a.workspace_id, wd.workspace_id) = NEW.workspace_id)
BEGIN SELECT RAISE(ABORT, 'topology link endpoints must belong to the link workspace'); END;

CREATE TRIGGER topology_links_endpoints_scope_update
BEFORE UPDATE OF workspace_id, source_asset_id, target_asset_id ON topology_links
WHEN NOT EXISTS (
   SELECT 1 FROM network_assets a
   LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
   WHERE a.id = NEW.source_asset_id AND COALESCE(a.workspace_id, wd.workspace_id) = NEW.workspace_id)
 OR NOT EXISTS (
   SELECT 1 FROM network_assets a
   LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
   WHERE a.id = NEW.target_asset_id AND COALESCE(a.workspace_id, wd.workspace_id) = NEW.workspace_id)
BEGIN SELECT RAISE(ABORT, 'topology link endpoints must belong to the link workspace'); END;

CREATE TRIGGER topology_links_port_owner_insert
BEFORE INSERT ON topology_links
WHEN (NEW.source_port_id IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM asset_ports WHERE id = NEW.source_port_id AND asset_id = NEW.source_asset_id))
  OR (NEW.target_port_id IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM asset_ports WHERE id = NEW.target_port_id AND asset_id = NEW.target_asset_id))
BEGIN SELECT RAISE(ABORT, 'link port does not belong to its endpoint asset'); END;

CREATE TRIGGER topology_links_port_owner_update
BEFORE UPDATE OF workspace_id, source_asset_id, target_asset_id, source_port_id, target_port_id ON topology_links
WHEN (NEW.source_port_id IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM asset_ports WHERE id = NEW.source_port_id AND asset_id = NEW.source_asset_id))
  OR (NEW.target_port_id IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM asset_ports WHERE id = NEW.target_port_id AND asset_id = NEW.target_asset_id))
BEGIN SELECT RAISE(ABORT, 'link port does not belong to its endpoint asset'); END;

CREATE TRIGGER workspace_devices_links_block_move
BEFORE UPDATE OF workspace_id ON workspace_devices
 WHEN NEW.workspace_id <> OLD.workspace_id
 AND EXISTS (
   SELECT 1 FROM network_assets a
   WHERE a.router_id = OLD.router_id
     AND (EXISTS (SELECT 1 FROM topology_links l
                  WHERE l.source_asset_id = a.id)
          OR EXISTS (SELECT 1 FROM topology_links l
                     WHERE l.target_asset_id = a.id)))
BEGIN SELECT RAISE(ABORT, 'device asset has topology links'); END;

CREATE TABLE topology_layouts (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    layout_id     TEXT NOT NULL UNIQUE,
    workspace_id  INTEGER NOT NULL,
    view_key      TEXT NOT NULL DEFAULT 'default',
    revision      INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    viewport_x    REAL NOT NULL DEFAULT 0 CHECK (viewport_x BETWEEN -10000000 AND 10000000),
    viewport_y    REAL NOT NULL DEFAULT 0 CHECK (viewport_y BETWEEN -10000000 AND 10000000),
    viewport_zoom REAL NOT NULL DEFAULT 1 CHECK (viewport_zoom >= 0.1 AND viewport_zoom <= 8.0),
    updated_at_ms INTEGER NOT NULL,
    UNIQUE(workspace_id, view_key),
    FOREIGN KEY(workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
);

CREATE TABLE topology_layout_nodes (
    layout_id INTEGER NOT NULL,
    asset_id  INTEGER NOT NULL,
    x         REAL NOT NULL CHECK (x BETWEEN -10000000 AND 10000000),
    y         REAL NOT NULL CHECK (y BETWEEN -10000000 AND 10000000),
    PRIMARY KEY(layout_id, asset_id),
    FOREIGN KEY(layout_id) REFERENCES topology_layouts(id) ON DELETE CASCADE,
    FOREIGN KEY(asset_id) REFERENCES network_assets(id) ON DELETE CASCADE
) WITHOUT ROWID;

CREATE TRIGGER topology_layout_nodes_scope_insert
BEFORE INSERT ON topology_layout_nodes
WHEN NOT EXISTS (
   SELECT 1 FROM topology_layouts l
   JOIN network_assets a ON a.id = NEW.asset_id
   LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
   WHERE l.id = NEW.layout_id
     AND COALESCE(a.workspace_id, wd.workspace_id) = l.workspace_id)
BEGIN SELECT RAISE(ABORT, 'layout node asset is not in the layout workspace'); END;

CREATE TRIGGER topology_layout_nodes_scope_update
BEFORE UPDATE OF layout_id, asset_id ON topology_layout_nodes
WHEN NOT EXISTS (
   SELECT 1 FROM topology_layouts l
   JOIN network_assets a ON a.id = NEW.asset_id
   LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
   WHERE l.id = NEW.layout_id
     AND COALESCE(a.workspace_id, wd.workspace_id) = l.workspace_id)
BEGIN SELECT RAISE(ABORT, 'layout node asset is not in the layout workspace'); END;

CREATE TRIGGER topology_layouts_workspace_immutable_update
BEFORE UPDATE OF workspace_id ON topology_layouts
WHEN NEW.workspace_id <> OLD.workspace_id
BEGIN SELECT RAISE(ABORT, 'topology layout workspace is immutable'); END;
```

v10 backfill, in the same transaction. It applies no admission limit: every
managed router and every non-aggregate interface is written regardless of counts
(D3). For every managed router create one asset (`kind='router'`, `router_id`
set, `workspace_id NULL`) and ports for its non-aggregate interfaces, using the
D8 observed-label normalization (trim, at most 128 code points, interface-key
fallback); for every workspace create its `default` layout row; for every
managed router verify exactly one asset and one membership. `history_only` and
`deleted` routers get no asset.

Asset name normalization is deterministic and runs before the CHECK is
evaluated. The same helper is used by registration for a new managed asset:

1. Candidate list, in order: `display_name` when non-NULL, `fallback_target`,
   and finally `device-<internal_uuid>` when the id is non-empty. Select the
   first candidate whose value is non-empty after NUL removal and Unicode
   trimming. Registration uses the same list with the connection host in place
   of `fallback_target`.
2. Remove embedded NUL code points, then trim Unicode whitespace from the
   selected candidate. NUL removal is mandatory because SQLite `length()`
   stops at the first NUL: `"\0Edge"` has text length 0 for the CHECK even
   though it is non-empty in Rust, so the v10 constraint would reject an
   otherwise eligible legacy row. It applies only to derived asset names and
   port labels; `routers.internal_uuid`, `display_name`, `fallback_target`,
   `router_interfaces.name` and `router_interfaces.interface_key` stay
   byte-for-byte unchanged. Legacy values may be padded or empty;
   `fallback_target` is stored by insertion paths that do not trim
   ([db/managed_registry.rs](../../backend/src/db/managed_registry.rs),
   `create_router`), so trimming is mandatory. Normalization runs in Rust
   because SQLite `trim()` strips only spaces, while legacy values may contain
   tabs or newlines; the result is still validated by the SQLite CHECK. A
   whitespace-only or NUL-only `display_name` therefore falls through to a
   usable fallback instead of producing an empty asset name.
3. If no candidate yields a non-empty trimmed value, use `device`. This
   fallback is deterministic and needs no network or filesystem access.
4. Truncate to 128 Unicode code points with `chars().take(128)`, never by byte
   slicing, so a multibyte candidate cannot produce invalid UTF-8 and the
   SQLite `length()` CHECK cannot fail. Then trim trailing whitespace exposed at
   the truncation boundary so the persisted name still satisfies
   `name = trim(name)`.
5. Never modify `routers.internal_uuid`, `display_name`, `fallback_target` or
   any other router field; only the new asset's `name` is normalized.

Consequence: a legacy row with `display_name IS NULL` and a padded or overlong
`fallback_target` cannot abort v10, and an unusable empty candidate still
produces a valid name. Fixtures cover padded, empty, whitespace-only, multibyte
and overlong values (see the migration section).

Migration ordering note: v10's asset backfill requires v9 membership, and v10's
`asset_ports` rows require the asset. Both are single-transaction migrations, so
intermediate states are never observable.

## Ownership and lifecycle decisions

### D4. Workspace lifecycle

- Create: any admin session (the existing non-GET admin gate); creates the
  workspace row and (from v10) its `default` layout row in one transaction.
  Creation never designates a new default: only the v9 migration writes
  `workspace_defaults`, and reassigning it is future work (D5, open questions).
- Rename/describe: `PUT` with `expected_revision`; a stale revision is 409.
- Delete: requires `expected_revision`; allowed only when the workspace has no
  member devices and no unmanaged assets. No soft delete or archive in the MVP:
  a workspace owns no history, so a hard delete destroys nothing but layout. FK
  `RESTRICT` on `workspace_devices.workspace_id` and
  `network_assets.workspace_id` makes the database reject a non-empty delete
  even if the backend check is bypassed; `topology_layouts` and
  `workspace_defaults` cascade from the workspace. Deleting the designated
  default therefore removes the marker and leaves no automatic default;
  unscoped registration then fails closed (D5) until an explicit workspace is
  supplied or a future reassignment endpoint exists.
- Empty workspace: valid state (zero assets, zero devices). Overview shows
  zeroes, topology shows an empty state, delete is allowed.
- Deferred alternative recorded: archival (`archived_at_ms`) would require a
  schema change and read-path filtering; it is not in the MVP because deleting
  an empty workspace loses only layout.

### D5. Device membership lifecycle

**Registration is atomic, and RV-017 owns the invariant.** The existing
`TrafficDb::register_managed_device` transaction
([db/device_config.rs](../../backend/src/db/device_config.rs) line 273) already
commits the managed router row, the optional display name, the
`managed_device_config` row and the scoped `encrypted_secrets` slot together.
RV-017 extends that same `Immediate` transaction with:

1. Workspace resolution (below), inside the transaction so a concurrent delete
   cannot leave a dangling membership.
2. One `workspace_devices` insert for the new router.
3. A post-condition before commit: the router is `managed` and exactly one
   membership row exists for it; any failure raises `DatabaseError::Verification`
   and rolls the registration back.

`POST /api/managed-devices` gains an optional `workspace_id`. RV-017 implements
the helper, resolution and membership write; RV-018 only exposes the request
field and its validation on top of the already-correct invariant. There is no
deployment window in which a new managed device lacks membership.

Resolution order, evaluated only when `workspace_id` is absent:

1. The designated default (`workspace_defaults.id = 1`), when it points at an
   existing workspace.
2. Otherwise, the sole workspace, when exactly one exists. This is
   unambiguous; it is never "the first row".
3. Otherwise fail closed. Zero workspaces returns 409 `workspace_required`;
   more than one workspace without a default returns 422 `invalid_data`
   ("workspace_id is required when no default workspace applies").

With several workspaces and a valid designated default, unscoped registration
binds to that default deterministically. The default is not a UI selection and
unscoped registration resolution is a backend compatibility rule only. The
frontend never auto-selects or auto-enters a Workspace, including when exactly
one exists.

An explicit `workspace_id` must name an existing workspace (422 `invalid_data`
for an unknown id). No count-based or row-order selection exists, and no
workspace is created implicitly during registration.

Pending onboarding does not change this: the membership row is created at
registration regardless of `onboarding_state='pending'`, and later configuration
or wizard completion updates only the config row. The v8 importer binds its
managed router before the v9 block runs in the same migration transaction, so
the v9 backfill gives the imported device exactly one membership. The v10
backfill then gives it exactly one asset. From RV-020, registration inserts the
managed asset **after** the membership row in the same transaction (the asset
insert trigger requires membership) and extends the post-condition to exactly
one asset.

Verification (RV-017 and RV-020): registration with zero, one, multiple and
default-marker workspaces; explicit id; pending onboarding; importer binding;
tombstone; replay; and concurrent registration all leave exactly one membership
for every managed router. A direct raw `INSERT` that marks a router managed
without membership is outside the supported surface; the registration
transaction, the backfill and the post-conditions are the enforcement, not a
foreign key.

- Move: `PUT /api/workspaces/{target}/devices/{device_id}` is idempotent for the
  same target, requires an admin session (like every mutation), and is rejected
  with 409 `device_has_links` when the device's asset has any topology link (a
  link is workspace-owned, and silently deleting operator-declared connectivity
  is worse than refusing the move). A move is never refused for capacity:
  managed assets do not count toward manual admission. The move transaction:
  update `workspace_devices.workspace_id`, delete that asset's
  `topology_layout_nodes` rows from the source workspace's layouts, commit. A
  layout position is presentation state and may be lost; topology facts may not.
- There is no membership DELETE endpoint: a managed device always belongs to
  exactly one workspace. Removing membership happens only through device
  deletion, and the schema rejects deleting a live device's membership.
- Configuration, credential, onboarding and readiness updates never write
  membership; the only membership mutations are registration, the explicit move
  and the tombstone.
- Moving a device does not touch its worker, credentials, history or readiness.
- History-only and deleted routers can never acquire membership (DB trigger), so
  they stay outside every workspace and outside topology.

### D6. Device deletion (tombstone) extends to workspace state

RV-002/RV-006 semantics stay (permanent tombstone, fenced, history preserved).
`tombstone_managed_device` is extended for v10 with this **exact transaction
order**; the DB triggers below depend on it:

1. Compute the router id and assert `managed`.
2. `UPDATE routers SET management_state='deleted', deleted_at_ms=?,
   runtime_generation=runtime_generation+1` (the existing fence).
3. `DELETE FROM network_assets WHERE router_id=?` - cascades `topology_links`
   (both endpoint FKs), `topology_layout_nodes` (asset FK) and `asset_ports`
   (asset FK). The `ON DELETE SET NULL` rule on a link's port columns is a
   defensive rule only: the port-owner trigger makes a link reference a port of
   a different asset impossible, so deleting this asset's ports cannot leave a
   live link pointing at them.
4. `DELETE FROM workspace_devices WHERE router_id=?`.
5. Existing cleanup: `managed_device_config`, the scoped `encrypted_secrets`
   slot, `device_overrides`, `counter_checkpoints`.
6. Post-condition inside the transaction; raise `DatabaseError::Verification`
   (which rolls back) if any of these remains for the router: membership row,
   asset row, link endpoint, layout node.

The state update in step 2 is still the fence for observations. Steps 3-5 remove
only live scope; samples, rollups, gaps and interfaces stay. Consequence:
operator-declared links and the node's layout position are deleted with the
device; device history stays queryable by `DeviceId`. The v9 membership delete
guard and the v10 asset delete guard both consult `routers.management_state`;
because step 2 runs first, steps 3-4 are allowed, while a direct delete against
a still-managed device is rejected. RV-017 ships the same order without step 3
(no asset exists yet); it must not delete membership before the state update.

Repeated deletion for a tombstone stays idempotent (`AlreadyDeleted`, see
[db/traffic_v4.rs](../../backend/src/db/traffic_v4.rs)
`tombstone_managed_device`) and must re-run steps 3-4 defensively before
returning success.

### Lifecycle matrix

| Operation | Enforced by | Result |
| --- | --- | --- |
| Create workspace | backend limits + DB unique name | 201; default layout created (v10+) |
| Rename/describe | CAS `revision` | 200 or 409 `revision_conflict` |
| Delete workspace | backend `workspace_not_empty` + FK RESTRICT | 204; layout cascades |
| Register device | RV-017 one transaction: router+config+secret+membership + post-condition (+asset from RV-020); resolution fail-closed | 201; device in exactly one workspace |
| Register device with zero workspaces / ambiguous scope | backend resolution, no row-order fallback | 409 `workspace_required` or 422 `invalid_data`; nothing committed |
| Move device | admin gate; trigger blocks linked assets; layout rows of source workspace removed; capacity never blocks | 200 or 409 `device_has_links` |
| Tombstone device | D6 order + post-condition | 204; no workspace/asset/link/layout rows; history intact |
| Create/update/delete unmanaged asset | CAS `revision`; manual admission count in the same transaction; cascades | 201/200/204 or 409 `asset_limit_reached` |
| Layout write | CAS layout `revision`; full replacement; asset count <= `MAX_LAYOUT_ASSETS` | 200, 409 `revision_conflict`/`layout_capacity_exceeded`, or 422 duplicate asset |
| Interface discovered/renamed | interface upsert commits first; best-effort fenced port projection after it; label normalized | port label follows name; `interface_key` unchanged; traffic unaffected |
| Interface removed / rediscovered | worker sets/clears `retired_at_ms` in a separate best-effort poll transaction | port `active=false/true`; links kept; traffic unaffected |
| Observed port growth past any budget | observed ports exempt from admission; reads paged | inventory preserved; page reports totals and completeness |
| Port deleted | manual delete: FK `SET NULL` on link endpoints; asset delete: links cascade | link survives with unknown port, or disappears with its asset |
| Asset deleted | cascade links/layout/ports | node and incident links disappear |
| Concurrent link edits | CAS `revision` per link | one 200, one 409 |
| Concurrent layout edits | CAS layout `revision` | one 200, one 409 `revision_conflict` |
| Workspace switch during requests | frontend workspace + generation capture, abort controllers | late responses discarded |
| Device deleted during inspector open | WS `device_deleted`; topology refresh | inspector closes; node removed at next snapshot |

### Enforcement split

Database:

- single-owner membership, managed-only membership, membership delete guard,
  membership router immutability, managed-asset requirement and deletion guard,
  asset device-link and workspace immutability, port/interface ownership and
  port asset immutability, link endpoint workspace and port ownership,
  self-link, cross-workspace move block, layout node scope on INSERT and UPDATE,
  layout workspace immutability, FK cascades, name uniqueness, numeric and
  length bounds.

Backend:

- admin gate on mutations, existence and lifecycle mapping to 404/409/410/422,
  registration workspace resolution and the membership post-condition, CAS
  revision comparisons, manual admission limits (counted inside the insert
  transaction), page limits and completeness flags, provenance immutability,
  atomic multi-statement transactions, tombstone post-condition, and no target
  validation on `management_address`.

Frontend:

- route/store authority direction, aborting and discarding stale responses,
  never writing network facts from layout actions, explicit partial-graph
  rendering, no implicit workspace or device selection, subscription restore.

## Topology graph and layout contracts

### Link behavior

Manual connectivity is **declared**, not verified. No column encodes link
health, up/down state or capacity, and the API must never derive link status from
router reachability, interface traffic or worker readiness.

Provenance semantics:

- `manual` - operator-declared. Confidence, evidence and seen timestamps are
  forbidden by the CHECK constraint and by the API.
- `observed` / `inferred` - reserved for future discovery ingestion. They
  require both seen timestamps and may carry confidence and a single evidence
  string.
- Provenance is immutable through the API: link request bodies accept no
  `provenance` field at all - omitting it means `manual` - and a request that
  carries one, including `provenance:'manual'`, is 422 `invalid_data`. `PUT`
  therefore cannot change it. Discovery will write `observed` rows through
  internal DB helpers, not the public endpoint.

Endpoint and cascade behavior:

- Both endpoints must resolve to the link's workspace; the DB trigger and the
  backend check enforce it, so a cross-workspace link cannot be created even by
  a direct write.
- Deleting an asset cascades its incident links and its layout nodes; deleting a
  port sets the referencing link endpoint to NULL, degrading the link to
  "unknown port" rather than deleting declared connectivity.
- A membership move is refused while the device's asset has any link
  (`device_has_links`), because links are workspace-owned facts. The move
  transaction removes only layout positions from the source workspace.

### Layout behavior

- Bounds: `x,y` finite and within +/-10,000,000; `viewport_zoom` in `0.1..=8.0`;
  the backend rejects NaN, Infinity and unknown asset ids (422). The payload is
  rejected with 422 `invalid_data` if it repeats an `asset_id`; there is no
  last-wins merge.
- `PUT` is a full replacement with `expected_revision`: in one transaction,
  compare the layout revision, delete all nodes of that layout, insert the
  submitted set, update viewport, `revision=revision+1`, `updated_at_ms`.
  Clients submit the complete desired set; an asset omitted from the request is
  treated as unplaced. A stale revision is 409 `revision_conflict`.
- Admission: a layout write is admitted only when the workspace's total asset
  count is at most `MAX_LAYOUT_ASSETS` (D3). An oversized workspace gets 409
  `layout_capacity_exceeded` with the counts and no partial apply, so a paged
  client can never delete positions it did not see. Layout is presentation
  state; refusing the write is explicit and loses nothing that was stored.
- Reads filter defensively: a layout node whose asset no longer resolves to the
  layout's workspace (for example after a membership move) is ignored by the
  snapshot and layout responses and dropped on the next `PUT`. The move
  transaction also deletes those rows, so the filter is a backstop, not the
  primary rule. Database triggers enforce the same scope on node INSERT and on
  UPDATE of `layout_id` or `asset_id`, and forbid moving a layout to another
  workspace.
- `GET /layout` returns at most `MAX_LAYOUT_ASSETS` positions plus
  `stored_count`, `asset_count` and `complete`; `complete` is true only when
  every asset has a stored position and the stored count fits the read bound
  (an overflow is reachable only through unsupported direct writes). The
  snapshot returns positions only for the assets in the current page.
- Initial placement is client-side: the snapshot returns `position: null` for
  assets without a row; the canvas assigns a deterministic initial position
  (sorted by `asset_id`, grid) and persists on the next save. The backend never
  invents coordinates.
- Changing a layout never writes assets, ports or links. Layout revision is
  independent of asset, link and workspace revisions.
- A workspace switch must not leak positions: the frontend keys layout state by
  `workspace_id` and discards responses whose captured workspace or revision no
  longer match. A canvas must show an explicit notice when layout persistence is
  unavailable because the workspace exceeds `MAX_LAYOUT_ASSETS`.

### Workspace overview (D11, contract only)

`GET /api/workspaces/{workspace_id}/overview` returns counts only:

```json
{"workspace_id":"...","asset_counts":{"router":1,"switch":2,"access_point":0,"server":1,"host":0,"unknown":0},
 "managed_device_counts":{"ready":1,"degraded":1,"starting":0,"stopped":0},
 "unmonitored_asset_count":3,
 "link_counts":{"manual":4,"observed":0,"inferred":0}}
```

`unmonitored_asset_count` is the count of assets with `router_id IS NULL`.
Inventory counts and the managed-device membership set come from one read
transaction. Device readiness is live runtime state sampled in bounded keyset
batches while that snapshot is read, so a worker may transition during
aggregation. Counts are inventory and readiness facts, not a network health
verdict; the adapter must not label a workspace "healthy" from one device's
poll.

## API contracts

Implemented for the v9 Workspace surface (RV-017 persistence, RV-018 HTTP API):
the first seven rows below, the optional `workspace_id` on
`POST /api/managed-devices`, and the additive `workspace_id`/`asset_id` device
fields. The asset, port, link, layout and overview rows are mounted by RV-021 on
the v10 persistence layer. The typed frontend clients ship with their owning
milestones (RV-019 for the Workspace surface, RV-021 for the graph routes).
All routes are authenticated and mount on the existing protected router
([router.rs](../../backend/src/router.rs), `create_router`). Reads require any
live session; every mutation (`POST`, `PUT`, `DELETE`) requires the admin role
through the existing `auth::require_auth` rule ([auth.rs](../../backend/src/auth.rs)
line 422). The frontend may hide a control without the matching capability
(`configure`, `manage_devices`), but the backend's authorization decision stays
role-based and global. Origin/CSRF rules and the error envelope are unchanged.
No existing route, field or protocol is removed.

| Method | Path | Success |
| --- | --- | --- |
| GET | `/api/workspaces` | 200 array of summaries (at most `MAX_WORKSPACES`) |
| POST | `/api/workspaces` | 201 workspace detail |
| GET | `/api/workspaces/{workspace_id}` | 200 detail |
| PUT | `/api/workspaces/{workspace_id}` | 200; body `{name?,description?,expected_revision}` |
| DELETE | `/api/workspaces/{workspace_id}?expected_revision=N` | 204; 409 `workspace_not_empty` |
| GET | `/api/workspaces/{workspace_id}/devices?limit&cursor` | 200 page (managed-device detail fields + `asset_id`, `added_at_ms`) |
| PUT | `/api/workspaces/{workspace_id}/devices/{device_id}` | 200 `{workspace_id,device_id}`; idempotent |
| GET | `/api/workspaces/{workspace_id}/assets?limit&cursor` | 200 asset page |
| POST | `/api/workspaces/{workspace_id}/assets` | 201 (unmanaged only) |
| GET | `/api/workspaces/{workspace_id}/assets/{asset_id}` | 200 |
| PUT | `/api/workspaces/{workspace_id}/assets/{asset_id}` | 200; CAS |
| DELETE | `/api/workspaces/{workspace_id}/assets/{asset_id}?expected_revision=N` | 204; 409 for managed |
| GET | `/api/workspaces/{workspace_id}/assets/{asset_id}/ports?limit&cursor` | 200 port page |
| POST | `/api/workspaces/{workspace_id}/assets/{asset_id}/ports` | 201 manual port |
| PUT | `/api/workspaces/{workspace_id}/assets/{asset_id}/ports/{port_id}` | 200; CAS; observed port is 409 |
| DELETE | `/api/workspaces/{workspace_id}/assets/{asset_id}/ports/{port_id}?expected_revision=N` | 204; observed port is 409 |
| GET | `/api/workspaces/{workspace_id}/topology?limit&cursor&link_limit` | 200 paged snapshot (assets, incident links, asset refs, layout) |
| POST | `/api/workspaces/{workspace_id}/links` | 201 manual link |
| PUT | `/api/workspaces/{workspace_id}/links/{link_id}` | 200; CAS |
| DELETE | `/api/workspaces/{workspace_id}/links/{link_id}?expected_revision=N` | 204 |
| GET | `/api/workspaces/{workspace_id}/layout` | 200 `{layout_id,revision,viewport,positions,stored_count,asset_count,complete}` |
| PUT | `/api/workspaces/{workspace_id}/layout` | 200; full replace with `expected_revision`; admitted only when asset count <= `MAX_LAYOUT_ASSETS` |
| GET | `/api/workspaces/{workspace_id}/overview` | 200 counts (D11) |

There is no asset-association route (`/assets/{asset_id}/device`); D7 explains
why its precondition is unreachable. `limit` and `cursor` are optional on every
paged read; `limit` defaults to the route's table size and may not exceed it,
and `cursor` is an opaque server value. `link_limit` applies only to the
snapshot, defaults to `MAX_SNAPSHOT_LINKS_PAGE` and may not exceed it. Pages are
keyset-paginated: ordered by the public id (`asset_id`, `port_id`, `link_id`,
`device_id`), with a cursor that encodes the last returned key of that same
ordering, so a key that sorts after the cursor is never duplicated or skipped.

Pagination is consistent for an unchanged dataset, not a snapshot across
separate requests. Concurrent insertion, deletion or ownership movement can
cause entries to be skipped or repeated during a multi-page traversal, and no
endpoint claims otherwise. Avoiding that would require a snapshot token, which
this contract does not define. A cursor is not bound to the workspace, asset or
port it was created under; reusing it elsewhere only continues at that key
inside the requested scope, and malformed or foreign-scheme cursors are
rejected rather than reinterpreted. A malformed parameter is 400
`invalid_query`; an out-of-range limit or invalid cursor is 422 `invalid_data`.
A workspace, asset, port or link path id that is not syntactically valid for
its documented identifier form is 400 `invalid_path`; a syntactically valid but
unknown id is 404 `not_found`. Device ids keep their opaque legacy form and are
never UUID-validated.

Payloads (exact keys):

```json
// workspace summary/detail
{"workspace_id":"...","name":"Default","description":null,"revision":0,
 "device_count":2,"asset_count":5,"created_at_ms":0,"updated_at_ms":0}

// asset
{"asset_id":"...","workspace_id":"...","kind":"switch","name":"Core Switch",
 "description":null,"vendor":"Ubiquiti","model":"USW-24","serial":null,
 "management_address":"192.0.2.10","managed":false,"device_id":null,
 "revision":0,"created_at_ms":0,"updated_at_ms":0}

// port
{"port_id":"...","asset_id":"...","label":"ether1","medium":"unknown",
 "observed":true,"active":true,"interface_key":"routeros:*1",
 "notes":null,"revision":0}

// link
{"link_id":"...","workspace_id":"...",
 "source":{"asset_id":"...","port_id":null},
 "target":{"asset_id":"...","port_id":"..."},
 "relation":"physical","layer":"physical","provenance":"manual",
 "confidence":null,"evidence":null,"label":null,"notes":null,
 "first_seen_at_ms":null,"last_seen_at_ms":null,"revision":0}

// page envelope used by devices/assets/ports
{"devices":["...managed-device detail..."],"total":12430,
 "page":{"limit":200,"cursor":null,"next_cursor":"...","has_more":true}}
{"assets":["...asset..."],"total":12430,
 "page":{"limit":200,"cursor":null,"next_cursor":"...","has_more":true}}
{"ports":["...port..."],"total":410,
 "page":{"limit":200,"cursor":null,"next_cursor":"...","has_more":true}}

// paged topology snapshot (ports are fetched per asset by the inspector)
{"workspace_id":"...",
 "page":{"limit":500,"cursor":null,"next_cursor":"...","has_more":true},
 "totals":{"asset_count":12430,"link_count":980},
 "graph_complete":false,
 "assets":["...asset..."],
 "links":["...link..."],
 "asset_refs":[{"asset_id":"...","name":"Core switch","kind":"switch","managed":false}],
 "links_complete":true,
 "layout":{"layout_id":"...","revision":3,
           "viewport":{"x":0,"y":0,"zoom":1},
           "positions":[{"asset_id":"...","x":10,"y":20}],
           "stored_count":500,"asset_count":12430,"complete":false}}
```

`graph_complete` describes that response, not the workspace. It is true only
when the response contains every asset and every incident link of the
workspace: `has_more=false`, `links_complete=true`, the returned asset count and
the number of distinct returned asset identities both equal
`totals.asset_count`, the number of distinct returned links equals
`totals.link_count`, and `asset_refs` is empty. A multi-page workspace can
therefore never report `graph_complete=true` for an individual page; the client
must not claim completeness from one page. `has_more` is true exactly when
`next_cursor` is present; `links_complete` is false when the page's incident
links exceed `MAX_SNAPSHOT_LINKS_PAGE`. A client must not render such a page as
the complete network. `asset_refs` carries only enough identity for an off-page
link endpoint (`asset_id`, `name`, `kind`, `managed`); it is not an asset payload
and its fields must not be used for inventory decisions.

Request bodies (exact keys; every mutation body is `deny_unknown_fields`):

```json
// POST /api/workspaces
{"name":"Branch office","description":null}
// PUT /api/workspaces/{id}
{"name":"Branch office","description":null,"expected_revision":0}
// POST /api/workspaces/{id}/assets (unmanaged only)
{"kind":"switch","name":"Core switch","description":null,"vendor":null,
 "model":null,"serial":null,"management_address":null}
// PUT /api/workspaces/{id}/assets/{asset_id}
{"name":"Core switch","description":null,"vendor":"Ubiquiti","model":"USW-24",
 "serial":null,"management_address":"192.0.2.10","expected_revision":0}
// POST /api/workspaces/{id}/assets/{asset_id}/ports
{"label":"Port 1","medium":"copper","notes":null}
// PUT /api/workspaces/{id}/assets/{asset_id}/ports/{port_id}
{"label":"Port 1","medium":"copper","notes":null,"expected_revision":0}
// POST /api/workspaces/{id}/links (manual only; provenance is not accepted)
{"source":{"asset_id":"...","port_id":null},
 "target":{"asset_id":"...","port_id":"..."},
 "relation":"physical","layer":"physical","label":null,"notes":null}
// PUT /api/workspaces/{id}/links/{link_id}
{"source":{"asset_id":"...","port_id":null},
 "target":{"asset_id":"...","port_id":"..."},
 "relation":"physical","layer":"physical","label":null,"notes":null,
 "expected_revision":0}
// PUT /api/workspaces/{id}/layout
{"expected_revision":3,"viewport":{"x":0,"y":0,"zoom":1},
 "positions":[{"asset_id":"...","x":10,"y":20}]}
// PUT /api/workspaces/{id}/devices/{device_id}
{}
```

Omitted versus explicit `null`: on `PUT`, an omitted field leaves the stored
value unchanged. An explicit `null` clears a nullable field: workspace
`description`; asset `description`, `vendor`, `model`, `serial` and
`management_address`; link `label` and `notes`; port `notes`. Fields that are
required at creation (`name`, `kind`, port `label`, relation and link endpoint
objects) must be present and non-null on `POST`; on `PUT` they may be omitted to
keep the stored value, but an explicit `null` is 422 `invalid_data`. Port
`medium` is optional and defaults to `unknown` on `POST`, and may be omitted on
`PUT` (unchanged); an explicit `null` is invalid. Layout `viewport` and
`positions` are always required and non-null. On `POST`, omitted nullable fields
are stored as NULL and omitted optional enum/default fields use their documented
default. `expected_revision` is required on every CAS mutation and is never
nullable. Server-generated ids (`workspace_id`, `asset_id`, `port_id`,
`link_id`, `layout_id`) are rejected in request bodies by
`deny_unknown_fields`.

`PUT` asset bodies accept an optional `kind` that may change only for unmanaged
assets (a managed asset is always `router`; a changed kind is 422).
`POST`/`PUT` link bodies carry no `provenance`, `confidence`, `evidence` or seen
timestamps; those are 422 `invalid_data` if present, because a manual link is
declared, not observed. `PUT` layout replaces the whole position set (D10) and
requires unique `asset_id` values.

Readiness for member devices reuses `detail_body` fields verbatim
([api/managed_devices.rs](../../backend/src/api/managed_devices.rs) line 275); no
second readiness format is introduced. `GET /api/managed-devices/{device_id}`
gains additive `workspace_id` and `asset_id` (null before v10), and
`POST /api/managed-devices` accepts the optional `workspace_id` from D5. No
existing field is renamed or removed.

Error semantics:

- 400 `invalid_query` / `invalid_path` from the extractors (malformed or
  oversized path ids, malformed query values) and from the workspace identifier
  gate (a `workspace_id` that is not a bounded UUID), `invalid_json` for a
  malformed body. Device ids are never UUID-validated.
- 403 `forbidden` when a viewer session attempts any mutation (the admin gate).
- 404 `not_found` for an unknown workspace, asset, port or link, **and** for an
  asset, port or link addressed under a workspace it does not belong to (no
  cross-workspace disclosure).
- 409 with specific codes: `workspace_name_conflict`, `workspace_not_empty`,
  `workspace_required`, `workspace_limit_reached`, `asset_limit_reached`,
  `port_limit_reached`, `link_limit_reached`, `layout_capacity_exceeded`,
  `revision_conflict`, `managed_asset_immutable`, `observed_port_immutable`,
  `device_has_links`.
- 410 `gone` for a deleted device on membership routes.
- 422 `invalid_data` for validation: name and label lengths (Unicode code
  points), unknown enum values, self-link, non-manual provenance on POST,
  provenance change on PUT, repeated `asset_id` in layout positions, NaN or
  out-of-range layout values, unknown asset id in layout positions, unknown
  `workspace_id` at registration, out-of-range page limits, and
  `workspace_id` required at registration when several workspaces exist and no
  default applies.
- 503 `topology_query_cancelled` during shutdown and 504
  `topology_query_timeout` when a graph, port or device page exceeds its
  deadline, mirroring the existing traffic-query mapping.

Concurrency: workspaces, assets, ports, links and layout expose `revision`;
every CAS mutation sends `expected_revision` (PUT body, DELETE query); a stale
revision is 409 and is never auto-retried with the new revision inside the same
request. Membership moves are idempotent and do not carry a revision. Manual
admission counts are evaluated inside the same `Immediate` transaction as the
insert, so two concurrent creates cannot both pass a limit check. Registration
resolves the workspace, inserts the router/config/secret/membership and verifies
the post-condition in one transaction; a concurrent workspace delete either
happens before resolution (fail closed) or is blocked by the membership FK.
Port projection and retirement run in their own fenced transactions after
interface upserts and never participate in a transaction that writes samples.

Resource bounds: topology graph, port, asset and workspace-device reads are
paged by the D3 budgets and reuse the existing resource-control pattern: a
dedicated semaphore, per-request deadline, cooperative cancellation and SQL
`LIMIT`. Totals are computed with aggregate queries, not by materializing rows.
No topology endpoint is unbounded, and no paged response claims completeness it
did not return. Snapshot reads acquire `topology_query_limit`; a page never
exceeds the `MAX_SNAPSHOT_*`, `MAX_PORTS_PAGE` or `MAX_DEVICES_PAGE` bounds. The
pre-existing global `/api/managed-devices` list is unchanged by this contract.

## Frontend routing and state contracts

RV-019's directory, route context, member directory, typed client, and minimal
metadata controls are implemented in the current working tree; see
[Workspace frontend](../../workspace-frontend.md) for usage and compatibility.
Topology, overview, inspectors, and consolidated navigation remain proposed for
RV-022 through RV-027; the RV-021 graph HTTP API and its typed client are
implemented, while no topology view is mounted.

| Path | Name | Purpose | Milestone |
| --- | --- | --- | --- |
| `/workspaces` | `workspaces` | workspace directory, inline create form, delete-empty; always shows the directory and never redirects by cardinality, with `?directory=1` retained as a compatible alias | RV-019 |
| `/workspaces/:workspaceId` | - | `WorkspaceRouteLayout` shell (auth, resolution states) | RV-019 |
| `/workspaces/:workspaceId/devices` | `workspace-devices` | member device directory -> canonical device pages | RV-019 default |
| `/workspaces/:workspaceId/topology` | `workspace-topology` | canvas; `?asset=` opens the inspector | RV-022 (becomes default) |
| `/workspaces/:workspaceId/overview` | `workspace-overview` | counts and monitoring coverage | RV-024 |
| `/workspaces/:workspaceId/settings` | `workspace-settings` | basic metadata/CAS/delete at RV-019; consolidated settings at RV-027 | RV-019 / RV-027 |
| `/managed-devices/:deviceId/{dashboard,traffic,terminals,settings}` | unchanged | device detail pages | existing |
| `/`, `/devices`, `/traffic` | unchanged | URL compatibility redirects | existing |

State contracts:

- New `stores/workspaceRegistry.ts`, modelled on `deviceRegistry`: list,
  selection, `resolveWorkspaceRoute(workspaceId)` with terminal states
  `selected|unknown|error`, no workspace selection by directory cardinality,
  `clear`, `retain`, and no writes to the route from the store. It is the only
  workspace-scope authority.
- New `stores/topology.ts`: `byWorkspace: Record<workspaceId, {page,
  totals, graphComplete, linksComplete, loadState, error, selectedAssetId,
  selectionEpoch, saving, layoutRevision, layoutWritable}>`; actions `load`,
  `loadPage`, `selectAsset`, `createAsset`, `saveLayout`, `addLink`,
  `removeLink`. Each action captures `workspaceId` plus a generation before
  every await and applies results only if both still match, mirroring the
  RV-010/RV-011 patterns.
- Paging is bounded and explicit: `loadPage` replaces the rendered page rather
  than accumulating an unbounded client graph, so at most one page of nodes and
  incident links is held. When `graphComplete` is false the canvas shows
  "showing N of M assets" and never presents the page as the whole network.
  `asset_refs` render as off-page endpoint labels; they are not selectable
  inventory records.
- Layout capability is derived from `totals.asset_count`: when it exceeds
  `MAX_LAYOUT_ASSETS`, drag persistence is disabled with a visible notice and no
  save is attempted. Positions for assets without a stored row are assigned
  deterministically client-side and are not treated as persisted.
- Inspector switching: `selectAsset` increments `selectionEpoch`, aborts the
  previous inspector request controller and ignores any response whose captured
  asset id or epoch no longer matches. Moving the WS subscription waits until
  the new asset's device id is known; stale device frames from the previous
  subscription are rejected by the existing token/generation checks and must
  never be rendered under the new selection.
- Direction of authority stays route -> workspaceRegistry -> topology store;
  `deviceRegistry` stays the only device-scope authority. Opening an inspector
  does **not** call `selectDevice`; it calls
  `websocket.setSelectedDevice(assetDeviceId)`, and closing restores
  `registry.selectedDeviceId` (or unsubscribes when none is selected).
- No duplication of operational device state: the inspector reads
  `useDashboardStore().deviceState(deviceId)` and renders it read-only; it never
  creates a second copy, cache or store.
- One WS device subscription at a time (protocol limit,
  [ws/protocol_v2.rs](../../backend/src/ws/protocol_v2.rs) `subscribe`). The
  service stream stays subscribed. Reconnect resubscribes with a fresh token;
  stale frames are rejected by the existing token and generation checks.
- Deep links: workspace path plus `?asset=`; an unknown or deleted workspace
  renders the shell error states; closing the inspector removes the query param
  with `router.replace`. Logout clears workspace and topology state.
- Workspace switching during outstanding requests aborts controllers and
  discards late completions; a late snapshot may write only its captured
  workspace record, and only if that workspace route is still active.
- Frontend teardown: leaving `WorkspaceRouteLayout` aborts every topology,
  inspector and pagination controller it owns; logout additionally clears
  `workspaceRegistry` and the topology store and disconnects the socket.
  Closing the inspector while a load is in flight aborts that request and does
  not restore a stale selection. A response that arrives after teardown is
  dropped without writing state.
- No UI redesign in RV-016 through RV-026: the transitional device selector,
  sidebar and Settings layout remain; RV-027 owns the consolidation. The MVP
  must not introduce a second icon library, state manager, styling system or
  external font/asset request, and must preserve keyboard and focus behavior,
  labels, and the existing bundle budget discipline.

## Migration and backward compatibility

- v8 -> v9 -> v10 are additive. Every existing ID, traffic sample, rollup, gap,
  checkpoint, interface key, secret, revision, tombstone and history-only source
  is preserved. The v10 `router_interfaces.retired_at_ms` column only adds a
  nullable marker. v9 creates the Default workspace, its default marker and one
  membership per managed router; v10 creates one asset per managed router and
  one observed port per non-aggregate interface.
- Migration never applies an admission limit (D3). A database with more than 500
  managed routers, or a router with more than 256 interfaces, migrates in full;
  no row is skipped, truncated or rejected because a budget is exceeded. Only
  unusable *names* are normalized, never dropped (D7 backfill rules).
- An older binary refuses a newer `user_version` (existing check in
  `apply_migrations_with_import`,
  [db/schema.rs](../../backend/src/db/schema.rs) line 66). R0/R1/R2 remain the
  only rollback rules; no down-migration is added. See
  [operations.md](../../operations.md#database-backup-and-restore).
- `db backup`, `db restore` and `db check` need no change: backups copy the whole
  database and `db check` enumerates tables dynamically
  ([db/maintenance.rs](../../backend/src/db/maintenance.rs), `table_counts`).
  New tables appear in reported counts.
- `db export-legacy` intentionally drops workspaces, assets, ports, links,
  layouts and the default marker. It remains a single-device, lossy legacy
  projection and is not a backup.
- API compatibility: only additive fields (`workspace_id`, `asset_id`) and new
  routes. `/ws/v2`, traffic, terminals, config and auth contracts are unchanged.
- Upgrade rehearsal, v8 -> v10:
  - Fixture A: managed, history-only and tombstoned routers, traffic, a scoped
    secret, overrides, checkpoints and a pending-onboarding device. Assert one
    membership and one asset per managed router, none for history-only/deleted,
    unchanged IDs/totals/secrets and `pragma_foreign_key_check` = 0.
  - Fixture B (asset names): `display_name` NULL with `fallback_target`
    `"  core-router  "`; whitespace-only `display_name` with padded fallback;
    empty `fallback_target`; a 300-code-point ASCII value; a multibyte value
    longer than 128 code points; an overlong value whose truncation boundary
    exposes trailing whitespace; and an id whose name must fall back to
    `device-<device_id>`. Assert every asset name satisfies the CHECK
    (`trim(name) = name`, 1..128 code points), the router fields are unchanged,
    and the migration commits.
  - Fixture C (over capacity): more than 500 managed routers in the resulting
    Default workspace and one router with more than 256 interfaces. Assert all
    rows migrate, overview counts match, the first snapshot page reports
    `graph_complete=false`, and layout PUT is refused with
    `layout_capacity_exceeded` rather than truncating.
  - Repeating `db migrate` is a no-op; a failed migration (for example a
    deliberately failing post-condition) rolls back schema, version, backfill
    and default marker together.
- Rollback (see [operations.md](../../operations.md#upgrade-and-migration)):
  restore the pre-upgrade backup with its key (R0); after new writes, retain a
  new-schema backup and expect to lose workspace, asset, link and layout data in
  any legacy export (R1); never point an old binary at a v9 or v10 database
  (R2). RV-026 owns the operational documentation update.

## Concurrency and data integrity guarantees

- Every multi-row mutation uses one `Immediate` transaction, matching
  `apply_migrations_with_import` and the existing DB helpers.
- Registration: workspace resolution, router/config/secret/membership inserts
  and the exactly-one-membership post-condition share one transaction.
- Manual admission: the count and the insert share one `Immediate` transaction,
  so concurrent creates cannot both pass the same limit.
- Membership move: one UPDATE; the link-block trigger makes the 409 race-free.
- Tombstone: the D6 order plus the post-condition assertion; no observation may
  commit after the fence, because the existing `require_managed_binding` check
  rejects the old generation.
- Link create/update: endpoint workspace, endpoint existence, port ownership,
  self-link and provenance checks run inside the transaction, with triggers as a
  backstop.
- Layout PUT: compare-and-swap on `revision`, admission check and full
  replacement in one transaction, single bump.
- Port projection and retirement by the worker: separate `ON CONFLICT
  (interface_id)` best-effort transactions under the existing
  `ManagedRouterBinding` fence, so a stale generation cannot write ports and a
  projection failure cannot roll back interfaces or samples.
- Frontend: captured keys and epochs, abort controllers, no retry with a stale
  revision, no cross-workspace record writes.
- Unknown or ambiguous identity fails closed (404/409), never "first workspace"
  or "first asset".

## Alternatives considered and rejected

| Alternative | Why rejected |
| --- | --- |
| Workspace as a security tenant with per-workspace RBAC | No such authorization model exists; it would multiply session and capability surfaces for no requested requirement. Workspace stays organizational and the admin/viewer model stays global. |
| `asset_id` as the new public identity for managed devices | Would re-key traffic ownership, config, credentials, WS and history. RV-002 forbids a second identity for the same router; the asset links to `router_id` instead. |
| `routers.workspace_id` column instead of `workspace_devices` | Merges the history identity table with organizational scope and forces membership cleanup into the tombstone row update. A separate table keeps move and delete explicit and permits future membership metadata. |
| Storing `workspace_id` on every asset, including managed ones | Two sources of truth that can drift on every move. Deriving the effective scope from membership keeps one authority and makes a move a single row update. |
| A stored `topology_nodes` table | A node carries no data beyond its asset and position; it would need a second identity, node-based link FKs and synchronization with assets. Nodes are materialized by the snapshot. |
| Layout as one JSON document | No FK cascade on asset deletion, ad hoc validation and whole-document conflicts. Per-position rows give DB integrity and replace-set semantics. |
| Merge-style layout writes instead of full replacement | A merge protocol needs per-position revisions or tombstones to distinguish "not sent" from "removed", and a paged client could silently retain stale positions. Full replacement with an explicit oversized-workspace refusal keeps one CAS and no hidden state. |
| Layout in browser `localStorage` only | Not shareable across clients or browsers, not workspace-scoped, and lost on device change. The requirement is workspace-persisted layout. |
| Link health/status column derived from router connectivity | Contradicts "do not infer physical link health". It would present declared connectivity as monitored fact. |
| Per-workspace polling, credentials or adapters | Duplicates the per-device worker and credential model and creates a second monitoring runtime. |
| Promoting terminal MAC observations to assets in the MVP | The same MAC is visible behind several routers and has no installation-stable identity; it would create duplicate or ambiguous assets. |
| Cross-workspace links or multi-workspace asset membership | Makes graph scope and move semantics ambiguous. One owning workspace matches the MVP; the schema can add membership tables later. |
| Workspace soft delete or archive | Requires read-path filtering everywhere and a tombstone-style lifecycle for an entity that owns no history. Deleting an empty workspace is sufficient. |
| A third-party graph or canvas library | The JS bundle budget is 899.84 kB of 900 kB; a dependency would force a large budget increase and a second rendering and styling approach. SVG plus Vue is sufficient at the paged presentation budget. |
| Hard caps on managed devices or observed ports, enforced during migration | The schema already holds more devices and interface identities than any visualization budget; rejecting or truncating them would lose inventory and break monitoring. Capacity is therefore admission and paging, never a storage cap. |
| Resolving unscoped registration to the first workspace row | Non-deterministic under concurrent renames/deletes and silently wrong in multi-workspace installations. The designated default plus the sole-workspace rule is explicit; otherwise registration fails closed. |
| Keeping the asset association endpoint | Its precondition (managed device without an asset) is unreachable: registration and the backfill always create the asset, managed deletion is forbidden, tombstoning blocks association, and moves keep it. Supporting it would require swap/merge semantics that no workflow needs. |
| Server-assigned initial node coordinates | Mixes presentation into the API and makes positions differ between clients. Client-side deterministic placement with persisted results keeps facts and layout separate. |

## Future extensibility

| Capability | Supported by this contract | Additional work required |
| --- | --- | --- |
| LLDP / ARP / SNMP discovery | `provenance='observed'`, `evidence`, `confidence`, `first_seen_at_ms`/`last_seen_at_ms`; observed ports already reference `router_interfaces` | Observation ingestion pipeline, source-specific adapters, and conflict resolution between sources |
| Multiple observation sources with conflicting evidence | Partially: one evidence string per link | A `link_evidence` table keyed by (link, source) plus an arbitration policy (schema change) |
| Additional monitoring adapters (OpenWrt, Linux/FRR) | Asset kind, vendor and model are adapter-agnostic; device identity is not RouterOS-specific | Generalize `RouterBackend` and `router_type` beyond `'routeros'` and add per-adapter sampling; no workspace or topology schema change |
| Physical and logical topology layers | `topology_links.layer` and `topology_layouts.view_key` | API and UI selection of layer/view; layer-specific layout rows |
| VLANs | Not as entities; `relation='vlan_trunk'` only labels a link | VLAN and VLAN-membership tables plus UI (schema change) |
| Routing relationships and tunnels | `relation='tunnel'` or `'logical'` labels a link | Per-tunnel endpoints and metadata plus routing-adjacency entities (schema change) |
| Network path analysis | Supported for manual and observed graphs by traversal over links and ports | Application query and UI only; no schema change |
| Desired vs observed network state | Partially: `provenance` separates manual, observed and inferred | Intent and plan records plus a diff model (schema change) |
| Controlled infrastructure configuration operations | Not supported; `management_address` is informational and never contacted | Command, approval and audit schema plus a separate authorization design |
| Multiple topology views per workspace | `UNIQUE(workspace_id, view_key)` already permits extra views | API and UI for choosing a view; the MVP reads and writes only `default` |
| Designated default reassignment | `workspace_defaults` is a single-row marker and deleting its workspace removes it; unscoped registration then falls back to a sole workspace or fails closed | An admin endpoint and UI to designate another default; no schema change needed |
| Multi-installation or federated sites | Not supported; membership references local `routers` rows | Remote installation identity and trust model |

## Dependency-ordered implementation milestones

Each milestone below was unimplemented when this ADR was accepted; RV-017 and
RV-018 are now implemented (see [operations.md](../../operations.md)). Dependencies
are the only sequencing constraint; no milestone may ship a partial incompatible
contract.

### RV-017 - Workspace Persistence, Registration Membership, and Default

Deps: none. Deliver: v9 schema (workspaces, `workspace_defaults`,
`workspace_devices`, managed-only/immutability/delete guards), `db/workspaces.rs`
helpers (create/rename/delete/list/get, default resolution, membership
add/move, admission counts), Default-workspace + default-marker + membership
backfill, **registration integration**: `register_managed_device` resolves the
workspace, inserts exactly one membership and verifies the post-condition inside
its existing transaction, tombstone removes membership with the post-condition,
`CURRENT_SCHEMA_VERSION=9`, DB tests. Acceptance: v8->v9 fixture; exactly one
Default and one marker; registration with zero/one/multiple/default workspaces
(409 `workspace_required`, default/sole binding, 422 when ambiguous); explicit
`workspace_id`; pending onboarding keeps the membership; importer binding gets
membership; exactly one membership per managed device; direct membership delete
for a live device rejected; tombstone leaves history and no membership; empty and
non-empty delete; replay no-op; FK check zero. Risks: registration/transaction
ordering, tombstone ordering, migration runtime on a large router table.
Rollback: additive; R0/R1/R2.

### RV-018 - Workspace APIs and Scoped Access

Deps: RV-017. Deliver: `/api/workspaces` CRUD, `/devices` GET page/PUT
membership, the optional `workspace_id` request field on device registration
mapped to the RV-017 helper, additive `workspace_id`/`asset_id` on device
payloads (`asset_id` null until RV-020), capability mapping, workspace-creation
admission (asset/port/link admission stays in RV-021). The typed frontend
Workspace API client is **not** part of this milestone; RV-019 owns it.
Acceptance: statuses and codes per the API table, viewer 403, explicit and
default registration, unresolved registration 409/422, idempotent move,
history_only 409, unknown 404, name conflict 409, non-empty delete 409 with
counts, concurrent rename one 409, move leaves worker readiness and adapter
count unchanged, keyset pagination ordered by the public device id with an
opaque versioned cursor, malformed workspace ids 400 `invalid_path`. RV-018 must
not be the first place membership is created; it only exposes selection and
validation. Risks: payload additions and guard order.
Rollback: additive; R0/R1/R2.

### RV-019 - Minimal Workspace Routing and Context

Deps: RV-018. Deliver: the typed frontend Workspace API client
(`frontend/src/api/`) covering Workspace list/create/detail/update/delete,
the membership directory page and move call, the explicit `workspace_id` field
on device registration, and additive `workspace_id`/`asset_id` parsing and types
for existing managed-device responses; `workspaceRegistry` store, `/workspaces`
directory and inline create form, `WorkspaceRouteLayout`,
`/workspaces/:id/devices` member list linking to canonical device pages,
resolution states, Vitest. `:id` defaults to `devices` until RV-022 changes it
to `topology`. Acceptance: the client sends `expected_revision` on every CAS
mutation and surfaces 409 `revision_conflict`, 409 `workspace_not_empty`, 409
`workspace_name_conflict`, 403, 404 and 422 `invalid_data`/`invalid_path` from
the shared envelope; omitted vs explicit-null Workspace metadata fields are
tested; directory paging round-trips opaque `wm1:` `next_cursor` values and
surfaces malformed-cursor errors without assuming valid issued cursors expire;
registration omits `workspace_id` for implicit resolution and sends an explicit
id only from an explicit user selection; existing device-scoped API consumers
compile unchanged against the additive fields; every cardinality, including a
single Workspace, renders a selectable directory with no automatic entry,
deep link survives login and reload, unknown workspace state, no implicit
device selection, no UI redesign.
Parallel: with RV-020. Risks: route/store authority inversion. Rollback:
frontend-only; revert the commit.

Implementation note (RV-019): minimal metadata editing/deletion also ships at
`/workspaces/:workspaceId/settings`; RV-027 still owns final settings/navigation
consolidation. `/workspaces` always renders the directory. Zero Workspaces show
the create/empty state, one is listed for explicit entry, and several require
explicit selection; there is no automatic entry and `?directory=1` remains a
compatible directory URL. Empty/multiple directories and invalid explicit IDs
never select an arbitrary fallback. A pending creation or directory read is
fenced from cancelled departures and session replacement without rolling back a
committed mutation. Device URLs, data stores, configuration queues, and `/ws/v2`
are unchanged.
See [Workspace frontend](../../workspace-frontend.md) for request semantics,
asynchronous isolation, and deferred scope.

### RV-020 - Network Asset and Topology Graph Schema

Deps: RV-017, RV-018 (registration transaction). Deliver: v10 schema and
triggers (including router/workspace/port immutability and layout node UPDATE
scope), asset/port/link/layout DB modules, deterministic legacy-name
normalization helper, registration creates the device asset in the same
transaction, best-effort observed-port projection and interface retirement
(separate fenced transactions), v10 backfill, tombstone asset/link/layout
cleanup, `CURRENT_SCHEMA_VERSION=10`, tests. Acceptance: exactly one asset per
managed router and none for history_only/deleted; padded/empty/whitespace/
multibyte/overlong name fixtures produce valid names without changing router
fields; a >500-device workspace and a >256-interface device migrate in full;
observed ports are never admission-refused; a failing port projection leaves
traffic samples, checkpoints, readiness and the poll successful; retirement and
reappearance; direct UPDATE bypass attempts (asset scope/router link, port
asset, membership router, layout node scope) are rejected; link trigger
rejections; multiple links, cycles and disconnected assets allowed; cascade
behavior; managed asset delete blocked; tombstone post-condition; history
unchanged. Risks: poller projection ordering, retirement flapping, backfill
volume. Rollback: additive; R0/R1/R2.

### RV-021 - Topology Graph APIs

Deps: RV-018, RV-020. Deliver: paged snapshot with explicit completeness,
asset/port/link CRUD, layout GET/PUT with admission, overview, manual admission
limits, CAS, `topology_query_limit` semaphore/deadline/cancellation, router
tests, frontend client. There is no association endpoint. Acceptance: exact
payloads and statuses; cross-workspace 404; revision conflicts; atomic layout
replacement; duplicate `asset_id` in layout payload 422; `layout_capacity_exceeded`
for an oversized workspace; provenance rules; page limits, cursors and
`graph_complete` semantics match totals; snapshot excludes stale layout rows;
direct-write trigger tests; no association route exists. Risks: response size,
N+1 queries, cursor correctness. Rollback: additive; no schema change beyond
RV-020.

### RV-022 - Interactive Topology Canvas

Deps: RV-019, RV-021. Deliver: `/workspaces/:id/topology` (new default), SVG
canvas components, topology store, paged rendering with explicit partial-graph
state (`graph_complete`, totals, off-page refs), drag persistence with debounce
and CAS reload notice, deterministic initial placement, viewport persistence,
layout-capability notice, `?asset=` sync. No new runtime dependency.
Acceptance: a complete workspace renders and restores drag/reload; an oversized
workspace shows "N of M" and never presents the page as complete; page changes
replace rather than accumulate; layout persistence is disabled with a notice
above `MAX_LAYOUT_ASSETS`; workspace switch isolation; deleting an asset removes
its node; keyboard access; no network-fact writes from layout; bundle budget
measured and raised in the same commit with the measured delta if required.
Risks: zero gzip budget headroom (899,033 B / 310,000 B), rendering at the page
budget. Rollback:
frontend-only; revert the commit and the budget change together.

### RV-023 - Contextual Inspectors and Device Integration

Deps: RV-022. Deliver: inspector panel (asset metadata, ports, links, device
readiness read-only, link to device pages), paged port list, WS subscription on
a managed asset, selection restore on close, deep link. Acceptance: deep link
opens the inspector; closing restores the previous selection; A-to-B inspector
switching drops stale requests and frames; a late inspector response cannot
render under the new selection; no cross-device data; Escape and focus handling;
teardown during navigation or logout aborts and discards. Risks: stale frame
application and focus traps. Rollback: frontend-only.

### RV-024 - Workspace Overview and Network Health

Deps: RV-019, RV-021. Deliver: overview route and view, counts and monitoring
coverage, explicit no-inference wording. Parallel: with RV-022/RV-023.
Acceptance: counts match the database, zero state, deleted devices excluded, an
offline device does not mark links down, no workspace health claim is made from
one poll, and counts are consistent with paged totals. Risks: count drift versus
list views. Rollback: frontend-only.

### RV-025 - Live Device State Integration

Deps: RV-023, RV-024. Deliver: live badges in canvas and inspector from the
existing `/ws/v2` device stream, freshness labels, node removal on device
deletion. Acceptance: one subscription at a time, workspace switch restores,
stale data is labeled, no second store. Risks: subscription churn during rapid
selection changes. Rollback: frontend-only.

### RV-026 - Integration, Migration and Release Hardening

Deps: all prior. Deliver: full backend and frontend matrices, v8->v10
upgrade/backup/restore/rollback rehearsal, Compose smoke, operations and
release-acceptance updates (schema v10, workspace and asset backup semantics,
export drops workspace data), bundle review. Acceptance: the acceptance matrix
rows AC-1 through AC-18 remain green; documentation is consistent. Risks:
undocumented operational gap. Rollback: R0/R1/R2 with matching images.

### RV-027 - Workspace-centric UI/UX Consolidation

Deps: RV-026. Deliver: final navigation, sidebar, workspace switcher, workspace
settings, responsive pass, retirement of the transitional selector. No schema or
API change. Acceptance: desktop and mobile inspection, long labels,
empty/loading/error/deleted states, keyboard and focus, no duplicated device
state. Risks: navigation regressions during consolidation. Rollback:
frontend-only.

Parallelisation: after RV-017, RV-018 runs alone; then RV-019 and RV-020 run in
parallel; RV-021 after RV-020; RV-022 after RV-021; RV-023 after RV-022; RV-024
may start once RV-019 and RV-021 land and run beside RV-022/RV-023; RV-025 after
RV-023 and RV-024; RV-026 then RV-027 are sequential.

```mermaid
flowchart TD
  RV017[RV-017 Workspace Persistence]
  RV018[RV-018 Workspace APIs]
  RV019[RV-019 Minimal Workspace Routing]
  RV020[RV-020 Asset and Topology Schema]
  RV021[RV-021 Topology Graph APIs]
  RV022[RV-022 Topology Canvas]
  RV023[RV-023 Inspectors and Device Integration]
  RV024[RV-024 Workspace Overview]
  RV025[RV-025 Live Device State]
  RV026[RV-026 Integration and Hardening]
  RV027[RV-027 UI/UX Consolidation]
  RV017 --> RV018
  RV018 --> RV019
  RV017 --> RV020
  RV018 --> RV020
  RV018 --> RV021
  RV020 --> RV021
  RV019 --> RV022
  RV021 --> RV022
  RV022 --> RV023
  RV021 --> RV024
  RV019 --> RV024
  RV023 --> RV025
  RV024 --> RV025
  RV017 --> RV026
  RV018 --> RV026
  RV019 --> RV026
  RV020 --> RV026
  RV021 --> RV026
  RV022 --> RV026
  RV023 --> RV026
  RV024 --> RV026
  RV025 --> RV026
  RV026 --> RV027
```

## Acceptance and validation matrix

| ID | Criterion | Proven by |
| --- | --- | --- |
| AC-1 | Managed device identity and traffic ownership unchanged across v8->v10 | RV-017/RV-020 upgrade rehearsals |
| AC-2 | Workspace scope never changes device runtime, credentials or history | RV-018 move test, RV-020 schema tests |
| AC-3 | Workspace, device, asset and node are never conflated | RV-016 review checklist + RV-020 tests |
| AC-4 | DB invariants reject invalid membership/asset/link/layout rows on INSERT and supported UPDATE paths | RV-017/RV-020 trigger tests |
| AC-5 | Deletion removes workspace state and preserves history and auditability | RV-017/RV-020 tombstone tests |
| AC-6 | Layout writes cannot mutate network facts | RV-021/RV-022 tests |
| AC-7 | Cross-workspace reads/writes and ambiguous registration fail closed | RV-017/RV-018/RV-021 tests |
| AC-8 | Frontend switching cannot mix workspace or asset state | RV-019/RV-022/RV-023 Vitest + browser pass |
| AC-9 | No implicit Workspace selection or entry at any cardinality; the existing legacy single-device bootstrap remains the only implicit device selection | RV-019 guard tests |
| AC-10 | No new runtime dependency, second store, or icon/styling system | RV-022/RV-027 review + bundle check |
| AC-11 | Manual connectivity is never presented as verified physical state | RV-016 review + RV-022 UI copy |
| AC-12 | Documentation and implementation stay in sync at each milestone | RV-026 docs pass |
| AC-13 | Registration atomically persists exactly one membership (or commits nothing) | RV-017 registration matrix + post-condition test |
| AC-14 | Legacy asset names normalize deterministically; no router identity or history is altered | RV-020 name fixtures |
| AC-15 | Over-capacity inventory is preserved; polling/traffic never depend on topology capacity; layout is refused, not truncated | RV-020/RV-021/RV-026 over-capacity rehearsal |
| AC-16 | Topology graph, port and workspace-device reads are bounded and report completeness explicitly | RV-021/RV-022 paging tests + UI |
| AC-17 | Direct UPDATE/DELETE bypasses are rejected without breaking the documented tombstone order | RV-017/RV-020 negative trigger tests |
| AC-18 | The MVP exposes no unreachable asset-association surface | RV-016 review + RV-021 route inventory |

Row-level proof ownership is the "Proven by" column: each criterion is
demonstrated by the named milestone's tests or review before that milestone is
considered complete.

## Open questions and recommended decisions

None of these blocks RV-017; each has a recommendation recorded here so later
milestones do not reopen it by accident.

1. Should manual assets be movable between workspaces? Recommendation: not in
   the MVP; the schema rejects ownership changes, so delete and recreate. A move
   endpoint would need to relocate layout positions and can strand links, and
   the value is low.
2. Should terminal MACs become assets? Recommendation: not now; they are
   per-router observations and lack a stable installation identity. Revisit with
   a dedicated design when discovery lands.
3. Should workspaces ever be archived rather than deleted? Recommendation: no
   MVP column; add `archived_at_ms` only with a real use case, because an
   archived workspace must be filtered from every list and route.
4. Should observed links ever be editable? Recommendation: no; operators may
   only delete an observed link or override it with a manual link, so evidence is
   never rewritten by hand.
5. How should the designated default workspace be changed? Recommendation: a
   small admin operation after RV-018 (one row update in `workspace_defaults`),
   not in the MVP. Until it exists, deleting the default leaves unscoped
   registration to the sole-workspace rule; with several workspaces and no
   default, registration requires an explicit `workspace_id` and fails closed
   otherwise.
