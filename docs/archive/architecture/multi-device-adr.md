# RV-002: Managed-device identity, runtime isolation, and client contracts

- Status: Accepted; RV-003 through RV-014 implemented. RV-013 operational
  rehearsal complete; RV-014 integrated cutover complete.
- Date: 2026-10-18.
- Input: [RV-001](../multi-device-architecture.md).
- Source baseline: `c6a5563`. Inspected checkout `c9a6690` adds RV-001 only;
  `backend/` and `frontend/` have no differences from the baseline.
- Deliverable: architecture decisions and the dependency-ordered issues below.
  This ADR changes no production code, schema, endpoint, or deployed behavior.

## Context and evidence

RouterView currently manages one connection, not a collection of managed routers.
The existing term `devices` means discovered terminal devices and MAC overrides.
Historical router sources already form a separate, persistent identity domain.

| Current source anchor | Observed behavior relevant to this ADR |
| --- | --- |
| [db/schema.rs](../../backend/src/db/schema.rs), `migrate_v4_exact_traffic`; [db/types.rs](../../backend/src/db/types.rs), `CURRENT_SCHEMA_VERSION` | Current schema is v7. `routers.internal_uuid` is unique; hardware identity is unique when non-null. Interfaces are unique by `(router_id, interface_key)`. Router/interface history FKs use `ON DELETE CASCADE`. |
| [db/traffic_v4.rs](../../backend/src/db/traffic_v4.rs), `resolve_router`, `adopt_legacy_history`, `current_router_for_target_on_connection` | Resolution uses hardware/address, can promote fallback identities, and invokes legacy-history adoption. Omitted history router ID can select the current target or latest historical source. |
| [config_store.rs](../../backend/src/config_store.rs), `ConfigStore::load`, `MergedConfig`; [db/mod.rs](../../backend/src/db/mod.rs), `save_config_transaction` | One effective connection, global revision, and `router_password` slot. DB overrides precede environment fallback and built-in defaults. Config/password persistence and revision comparison share a transaction. |
| [secrets.rs](../../backend/src/secrets.rs), `SecretCipher`; [db/key_management.rs](../../backend/src/db/key_management.rs) | Encryption binds instance, field, and key ID. Verification/rotation enumerate encrypted secret rows; rotation verifies and rewrites atomically. |
| [main.rs](../../backend/src/main.rs), `main`; [state.rs](../../backend/src/state.rs), `AppState`; [poller/engine.rs](../../backend/src/poller/engine.rs), `PollEngine` | One worker owns Adapter, reconnect state, counter baselines, readiness, snapshots and live buffers. Its loop also schedules host ICMP and whole-DB maintenance. Config changes are noticed by later ticks, not an immediate cancel/join boundary. |
| [backends/mod.rs](../../backend/src/backends/mod.rs), `RouterBackend`, `RouterConnectionConfig` | Adapter already encapsulates one connection through `connect`, `fetch_all(&self)` and static `test_connection`. |
| [router.rs](../../backend/src/router.rs), `create_router`; [api/system.rs](../../backend/src/api/system.rs); [api/devices.rs](../../backend/src/api/devices.rs); [api/traffic.rs](../../backend/src/api/traffic.rs) | Global config and MAC override APIs, optional history router selector, singleton readiness. Protected routes share authentication/origin/CSRF/capability enforcement. |
| [ws/protocol.rs](../../backend/src/ws/protocol.rs), `ServerMessage`; [ws/session.rs](../../backend/src/ws/session.rs), `run_session` | Unversioned snapshot/update/status messages have no device ID. Initial and lag-recovery snapshots come from one cache. Client application messages are not currently a subscription protocol. |
| [stores/dashboard.ts](../../frontend/src/stores/dashboard.ts); [stores/websocket.ts](../../frontend/src/stores/websocket.ts); [App.vue](../../frontend/src/App.vue) | One dashboard domain; all WS messages write there. Login connects `/ws` and loads global overrides. Existing socket-generation checks protect transport replacement, not device switching. |
| [api/index.ts](../../frontend/src/api/index.ts); [useDeviceOverrides.ts](../../frontend/src/composables/useDeviceOverrides.ts) | Config revision/queue/epoch and override reconciliation state are module singletons. Override Map is an acknowledgement bridge, not an authoritative cache. |
| [TrafficChart.vue](../../frontend/src/components/dashboard/TrafficChart.vue); [TrafficView.vue](../../frontend/src/views/TrafficView.vue) | Dashboard backfill omits router ID; its history key omits device identity. TrafficView has explicit router/interface selectors and abort/generation handling, but initially chooses current/first history source and shares WAN selection. |

### Invariants and scope

1. `DeviceId` is exactly the existing `routers.internal_uuid` public value,
   also used as history `router_id`. Integer `routers.id` stays private.
   New IDs are server-generated UUID v4; existing opaque legacy IDs remain valid.
2. Preserve existing integer router/interface identities, interface keys, traffic
   ownership, counter reset/reboot handling, sample/checkpoint atomicity,
   exact/estimated bytes, rollups, gaps, precision strings and coverage semantics.
   A device registry is not a new traffic identity system.
3. Preserve `RouterBackend` and `RouterOsClient`. Device context comes from the
   owning worker, not another Adapter trait or a device parameter on `fetch_all`.
4. Authentication, authorization, master key, `instance_id`, DB, query limits,
   theme, OUI cache, origin/proxy policy, service ICMP and shutdown remain global.
5. No Workspace, Topology, tenant hierarchy, per-router ICMP egress mechanism,
   new state manager, or query-cache dependency is introduced.
6. Contract changes below are a planned coordinated backend/frontend release,
   not permission to deploy partial incompatible changes. No singleton fallback
   is permitted in the completed multi-device contract.

### Shared rollback rules

These rules are referenced by each decision; none implies an SQL down-migration.
[Operations](../../operations.md#upgrade-and-migration) remains the operational
source of truth and must be updated by the implementation issues.

- **R0 - failed migration or pre-cutover rollback:** a failed migration rolls back
  its whole transaction. Keep a verified pre-upgrade SQLite backup and matching
  master key. Stop writers and restore that backup before starting the previous
  matching backend/Caddy images. Never let an older binary open a newer schema.
- **R1 - rollback after new writes:** retain a verified new-schema backup and its
  key first. Restoring the pre-upgrade pair discards post-upgrade changes; obtain
  explicit operator acceptance of that loss. `db export-legacy FILE --router
  DEVICE_ID` salvages exactly one explicitly selected device. It requires
  `--router` whenever the database holds more than one router identity,
  projects only that device's exact samples, minute rollups, quality rows and
  MAC overrides, and omits unscoped legacy rows and every other device's
  overrides instead of merging them; schema versions below 4 reject `--router`,
  and versions below 8 cannot attribute their single global override table, so
  multi-router exports from them omit overrides. Export excludes credentials and
  authentication; recreate them on the old release. Exact-history fidelity is
  not guaranteed by a legacy projection. Retain the full new-schema backup for
  recovery.
- **R2 - application rollback:** rollback backend and its bundled frontend/Caddy
  together. Reverting a UI commit or a worker implementation is safe on the new
  schema only to a build that understands these same scoped contracts. Do not
  restore singleton writers or old WS consumers against multi-device state.
- Follow existing online SQLite backup/WAL consistency, checksum manifests,
  integrity/FK checks, atomic restore, writer lock and offline `db migrate`,
  `db restore`, `keys verify`, `keys rotate` rules. Rotation rollback restores
  both the pre-rotation DB and its old key, not merely the key file.

## A. Persistence and identity decisions

### A1. Extend the historical router identity; import the singleton once

**Decision.** Add a forward schema migration after v7 (v8 if still next), using
`schema::apply_migrations` and `database_migrations`. Keep all traffic tables and
existing IDs; add lifecycle metadata to `routers`:

- `management_state`: `history_only`, `managed`, or `deleted`, with consistent
  nullable `deleted_at_ms`. Existing rows initially become `history_only`.
  Only `managed` rows are eligible for worker/config/subscription admission.
- A durable, monotonic `runtime_generation` used by B2; process startup obtains
  a new generation before starting a worker. It is not the config revision.
- Minimal display metadata, plus a separate `managed_device_config` row keyed by
  integer `router_id`, with validated connection fields, polling interval,
  onboarding state and independent `revision`. Deployment security policy is
  not copied into this table. Active but unconfigured devices have no Adapter.
- A durable singleton-import completion record containing the bound router ID
  or an explicit no-device result. Completion cannot be inferred from row count
  or host, and deleting the imported device must not repeat the import.

During the offline upgrade, evaluate the original singleton using the existing
DB override > env fallback > built-in precedence. Bind its connection once to an
unambiguous existing source: known hardware identity if actually available, else
an unambiguous normalized target match. Do not perform network discovery during
migration. Never use latest-history/first-row fallback. If the relationship is
unknown or ambiguous, create one new ID and leave existing histories untouched.
Mark only that bound row `managed`; do not clone configuration to every source.

Import a singleton placeholder when saved onboarding/connection intent or MAC
overrides need an owner, even if it cannot yet connect. With no such legacy
intent and no configured connection, record completion with no device; a fresh
installation starts with zero devices. Environment connection defaults are a
one-time upgrade input, not a live inheritance mechanism for new devices.
The importer must distinguish built-in defaults from explicit legacy intent.

**Alternatives and rationale.** A new managed-device UUID linked to a history
UUID creates two public identities and error-prone joins. IP/hostname/serial as
public key breaks address changes and re-add semantics. Rebuilding historical
tables risks exact counts and IDs without solving a missing identity problem.
A durable one-time import avoids both re-binding after address changes and
recreating a deleted device from old environment variables.

**Migration sequence.** Back up and verify keys using the existing maintenance
procedure. Extend schema, select/bind the singleton, import its effective config,
perform A3/A4 ownership migration, remove obsolete singleton device config keys,
and mark completion in one offline transaction. Keep service keys/revision.
Supply the effective legacy config and cipher to that migration path rather than
committing schema and importing secrets later on first poll. Compare pre/post
router/interface IDs, sample/rollup/gap ownership, totals and FK integrity before
commit; publish no workers before completion. Leave unidentified legacy history,
including `routerview-legacy-unidentified`, at its existing ID. The new managed
path never runs automatic history adoption.

**Rollback.** R0 before deployment; R1 after new writes. Do not derive an old
singleton by choosing the first row. Rollback projection must name its source.

**Acceptance tests (A1).** Upgrade fixtures containing a matched source, multiple
same-target candidates, only unidentified legacy history, an unreachable
configured singleton, overrides without a working connection, and a fresh DB.
Assert exactly one binding or recorded empty result; restart/import replay and
address edits do not change it. Existing public/integer IDs, history ownership
and totals remain identical. Migration failure at config/secret import leaves
neither partial binding nor version advancement. Only the imported device gets
legacy defaults; registering B never inherits A's credentials.

### A2. Tombstone deletion and explicit identity resolution

**Decision.** Soft-delete the router row permanently. Preserve its stable ID,
minimum historical router/interface metadata and samples/rollups/gaps through
normal global retention; do not invoke cascading router/interface deletion.
`history_only` sources and tombstones are explicitly readable by historical ID,
not manageable devices and not health/subscription candidates.

Replace hardware uniqueness with a partial unique index on non-null
`hardware_identity` for `management_state = 'managed'`. History-only and deleted
rows retain their recorded hardware metadata without reserving a live claim.
Registration always allocates a new ID; learning hardware on that row either
claims it uniquely or returns an identity conflict with another managed device.
Never silently merge registered IDs. With no hardware identity, target validation
and attribution remain bound to the explicit registered ID, not address lookup.

Refactor `resolve_router` and every hardware/target/fallback-only helper: normal
managed polling receives the pre-bound router ID and expected generation, checks
that exact row is managed, and updates only its metadata. No poll may insert a
router, promote a history-only row, revive a tombstone, or call
`adopt_legacy_history`. Hardware/address matching is limited to the one-time A1
import; remove obsolete unscoped production callers. Unknown or ambiguous
identity fails closed. A host change preserves ID; a newly observed hardware
identity can enrich an unbound row. A conflicting change from one known hardware
identity to another is degraded/identity-conflict, not silent historical mixing;
register the replacement as a new device instead.

Deletion uses B2's fence. In the deletion transaction set `deleted_at_ms`, change
state, advance generation, and remove live config, scoped credentials, MAC
overrides and mutable counter checkpoints. After draining, remove live buffers,
snapshot/diff state and device subscriptions. Returning success requires drain
and cleanup, not just a scheduled stop. Repeating deletion for that tombstone is
idempotent; it never resurrects the device. Explicit re-add of the same hardware
or address gets a fresh ID and cannot inherit the old history.

**Alternatives and rationale.** Hard delete activates existing FK cascades.
Keeping credentials on an inactive record violates deletion's secret cleanup.
Filtering only the list API, or only the hardware lookup, leaves fallback
promotion and legacy adoption capable of resurrection. Reusing the old ID for
re-add confuses an intentional lifecycle boundary with reconnect.

**Migration sequence.** Install lifecycle columns and the new uniqueness rule
before any managed registration. Replace all resolver paths before enabling
CRUD or workers. Keep explicit history lookup independent of managed lookup;
retention may roll up/prune archived history but may not ingest new observations
or remove the tombstone identity. Enable deletion only after the durable fence,
secret cleanup and subscription eviction exist together.

**Rollback.** R0/R1, not changing `deleted` back to `managed`. Keep tombstones in
all new-schema rollback builds. An older global uniqueness index cannot be
restored in place after same-hardware re-add; the old binary needs an old-schema
backup or deliberately lossy export.

**Acceptance tests (A2).** Delete A while connect, fetch, checkpoint persistence
and reconnect backoff are each paused. Verify no post-fence ingestion or cache
resurrection, all live/secret/override state removed, B unaffected, and A history
still reachable by A's ID. Re-add identical hardware/address as C: C differs
from A, has no A samples, and can claim hardware despite A's tombstone. Exercise
all resolution helpers against tombstones and history-only rows, duplicate live
hardware, target reuse and legacy adoption fixtures. Ordinary rename/address/
credential changes retain the existing ID and traffic ownership.

### A3. Device-bound encrypted credentials, with one global master key

**Decision.** Retain `encrypted_secrets` and the existing cipher/rotation model.
Give each device password a canonical slot
`device/<base64url-no-padding(UTF8(DeviceId))>/router_password`; use that exact
slot as the cipher field/context. Canonical encoding accepts opaque legacy IDs
without separator collisions. Ownership is validated against the associated
managed config row; there is no global password fallback after import.

Keep `instance_id` and the master-key file global. Reuse existing key derivation,
nonce generation and AAD, with the scoped field ensuring ciphertext copied from
A cannot authenticate as B. GET exposes only password presence. Preserve
keep/replace/clear semantics and existing complete-credential requirements when
connection fields change. Clearing required credentials fences/stops that worker
until configured. Never return or log password/ciphertext/upstream bodies.

**Alternatives and rationale.** A global `router_password` cannot isolate writes.
Copying encrypted bytes to a new name fails authenticated decryption. A new
secret store or per-device master key adds rotation/recovery complexity without
a new trust boundary. Reusing the name-keyed encrypted table also preserves
whole-database verification/rotation enumeration.

**Migration sequence.** Under the A1 import transaction, decrypt the legacy slot
with field `router_password`, reencrypt under the scoped field, verify decryption,
and atomically persist config/revision/new secret and remove the old slot and
plaintext aliases. Import an effective legacy environment password only to its
bound device using existing safety checks. Wrong key, corrupt ciphertext or
conflicting legacy aliases abort the entire migration. Config updates compare
that device's revision and commit config/secret plus any required generation
change atomically; interval/metadata-only edits do not replace the generation.
Keep `keys verify`, rotation, backup and restore covering every scoped row;
remove singleton loading/writing, not a fallback alias.

**Rollback.** R0/R1 with matching DB/key pair. Export never decrypts credentials
into legacy config. Recreate credentials on the older release; key rotation
rollback still restores both artifacts. Restoring a pre-deletion backup also
restores its secrets and must be treated as deliberate operator recovery.

**Acceptance tests (A3).** Upgrade and decrypt the bound singleton; verify no
legacy secret/plaintext remains. Swap A/B ciphertext or field context and expect
authentication failure. Concurrent A/B replacements and stale A revisions never
alter B. Clear/delete removes the slot and cannot reload environment fallback.
Verify and rotate all device slots atomically; one corrupt row causes complete
failure, with no partial rotation. Restore a backup with its matching key and
verify every credential without printing any secret material.

### A4. Scope terminal MAC overrides, not the shared OUI cache

**Decision.** Persist overrides under `(router_id, normalized_lowercase_mac)`;
the router FK refers to the same integer identity used by traffic. Normalize at
the API/storage boundary. Apply overrides only to that router's transformed
terminal list and snapshot. Cleanup on soft deletion is explicit because the
parent row remains. OUI vendor-prefix data stays global.

**Alternatives and rationale.** MAC alone is not installation-wide terminal
identity: the same MAC may be visible behind A and B. Copying all old overrides
to all sources fabricates ownership. A second terminal inventory model is not
needed for scoped names/types.

**Migration sequence.** Rebuild the small override table with the composite key,
assign every legacy override only to A1's bound singleton (create the import
placeholder if necessary), and preserve normalized values and existing timestamps.
Detect conflicting normalized duplicates rather than silently dropping a row.
Update DB helpers, API mutation and snapshot application together. Broadcast
only into that device stream; retain transaction-before-publication ordering.

**Rollback.** R0/R1. Single-device compatibility projection includes overrides
only from the explicitly selected device; it cannot flatten colliding MAC rows.

**Acceptance tests (A4).** A/B share the same mixed-case MAC but have different
names/types. Update/clear A, poll B, reconnect WS and delete A; B remains unchanged.
Upgrade legacy overrides once, detect normalization conflicts, and verify another
session's authoritative snapshot supersedes pending client acknowledgements.

## B. Polling and lifecycle decisions

### B1. One coordinator, independent workers, single service tasks

**Decision.** Decompose responsibilities without replicating `AppState`:

| Owner | State and work |
| --- | --- |
| Global `DeviceCoordinator` | Registry keyed by `DeviceId`, per-device lifecycle gates/control handles and task supervision. Reconcile durable managed configs with runtimes. No network await under the registry lock. |
| Per-device worker/runtime | One immutable connection-config version and at most one long-lived `RouterBackend`, poll timer, reconnect/backoff, counter/rate/exact baselines, previous snapshot/diff, live aggregate/interface buffers, readiness and sanitized errors. |
| Service tasks | One host ICMP scheduler with targets/results/stability, one time-based whole-DB rollup/prune scheduler, global maintenance health, and process shutdown. |
| Global `AppState` services | DB/cipher/auth/config policy, coordinator handle, service-state handles, bounded WS infrastructure, query semaphore and session accounting. No singleton device snapshot/config/poller control remains. |

Independent workers execute connect -> fetch -> transform -> persist -> publish;
A's network wait/backoff never blocks B. Reuse `persist_exact_traffic` semantics
with the worker's pre-bound integer router ID. Do not share clients, counters,
checkpoint baselines, interface-name maps or diff caches across devices.

Connection tuple changes fence/cancel/join A, then rebuild only A's Adapter.
An interval-only change updates A's timer without rebuilding its Adapter or
resetting counters. Rename/metadata changes likewise do not reconnect. A complete
draft connection test is a bounded short-lived test Adapter, never a worker
replacement or a source of credentials for another device.

Service ICMP is explicitly backend-host quality, not a selected router's egress.
Keep existing target/concurrency/time limits and non-overlapping batches; run it
even when no device is connected. Maintenance cadence becomes wall-clock service
scheduling, not every N successful polls and not multiplied by device count.
Workers reflect only their own failures; a global maintenance failure is reported
as service health rather than selecting a device to blame.

**Alternatives and rationale.** One loop that switches active identity serializes
unrelated failures. An entire PollEngine/AppState per router duplicates ICMP,
maintenance and global limits. A shared Adapter keyed by host leaks auth/cache
state and makes address changes identity changes. The existing Adapter already
fits one worker; no replacement trait is justified.

**Migration sequence.** Extract service probes/state and maintenance first;
replace singleton engine ownership with coordinator plus the imported device
worker. Demonstrate equivalent one-device traffic and readiness before enabling
multiple registry entries. Transfer every listed field to its owner; delete the
old singleton control/snapshot path once callers migrate.

**Rollback.** R2 for builds retaining scoped ownership, otherwise R0/R1. Never
restart an old singleton engine alongside managed workers on the same database.
A runtime rollback must still have exactly one service probe/maintenance owner.

**Acceptance tests (B1).** Run two controlled RouterBackend instances: stall or
fail A and observe successful B polls, exact byte deltas and independent readiness.
Change A's credentials and interval separately; count Adapter replacements and
verify B's Adapter/baselines survive. Across zero/one/many devices, observe one
probe batch schedule and one maintenance schedule; no router-connectivity
requirement for host ICMP. Existing reset/reboot/gap/checkpoint tests keep their
consumer-visible outcomes after worker extraction.

### B2. Cancellation plus durable generation fencing at side-effect boundaries

**Decision.** Cancellation is necessary but not sufficient. Each worker operation
carries `(router_id, runtime_generation)` and a cancellation signal. Every connect,
fetch and backoff is cancellation-aware; track and join nested tasks. A stale
result cannot commit observations, mutate baselines/cache/readiness or broadcast.

Serialize lifecycle commands per device through the entire commit/drain/start
operation. That command queue is separate from the short result-application gate
below: joining must not block an old worker from acquiring the gate, observing
its fence and exiting. Before starting any replacement, recheck its expected
generation and managed state. Concurrent A commands cannot start two workers;
B's command queue remains independent.

Use a per-device lifecycle gate with a fixed ordering: device gate before DB
transaction/DB mutex. Never acquire the gate while holding the DB lock, and
never hold either across network awaits. The global registry lock only obtains
handles and does not span DB/network operations or task joins.

- A worker computes outside the gate. On applying a result, acquire the gate,
  recheck current managed state/generation, and validate them again inside the
  observation transaction. Preserve atomic sample/checkpoint behavior and
  router/interface ownership validation. Fence interface upserts, gaps and
  checkpoints too, not just the sample insert.
- Keep the gate through publication admission/cache/diff/readiness update and
  bounded broadcast enqueue. Publish only a still-current generation after
  successful persistence. No socket write occurs under the gate. Queued
  broadcast envelopes are also checked against live state before delivery.
- Connection replacement/credential clearing and deletion acquire the same gate.
  Interval/metadata-only edits commit their revision and apply scheduling/metadata
  under the gate without advancing runtime generation or resetting baselines.
  For replacement/deletion, in one transaction commit
  revision/config/secret changes and a generation advance, or the tombstone and
  secret/config/override/checkpoint cleanup. **That commit is the durable
  linearization point.** Update in-memory admission state and signal cancellation
  before releasing the gate. On failure, leave the previous state authoritative.
- Release the gate before joining the old worker and its outstanding DB jobs.
  A queued `spawn_blocking` job cannot be trusted to stop when its async parent
  is aborted: it must check the durable generation in its write transaction,
  and its completion must be tracked. After drain, clear obsolete live state;
  only then start a replacement. Delete returns success only after drain.
- If drain cannot complete within the existing shutdown policy, report the
  failed operation/shutdown explicitly; retain the fence, start no replacement,
  and never report successful deletion while tasks are still live. Crash recovery
  reads the committed tombstone/config and cannot resurrect the old generation.
  A post-commit drain failure does not undo the saved revision or tombstone;
  subsequent GET must expose that committed state so clients can reconcile
  instead of blindly resending the mutation.

A write already committed before deletion may remain. No observation transaction
may commit after the tombstone commit; already committed history may still be
rolled up/pruned by service maintenance. A pre-fence network request may finish
remotely, but cannot create another reconnect attempt or publish its result.
Already transmitted WS bytes cannot be recalled; C2/D1 handle obsolete queued or
in-flight envelopes. Graceful process shutdown stops admission, fences/cancels
workers and service tasks, drains them and tracked WS sessions, then closes DB.

**Alternatives and rationale.** `AbortHandle` alone cannot undo a committed
transaction or reliably stop blocking work. A generation check before `await`
or outside a DB transaction is a check-then-write race. A process-global lock
around fetch would make B depend on A. Per-device ordering plus durable checks
provides a restart-safe boundary without a distributed job system.

**Migration sequence.** Introduce the gate/generation with the coordinator before
adding update/delete APIs. Route every device mutation and worker side effect
through it; inventory all persistence/publication paths, including override
snapshots. Add barriers around commit, apply and task drain in deterministic
tests. Enable deletion only after these tests and the crash/restart scenario pass.

**Rollback.** R2 only to another fenced runtime; R0/R1 for singleton versions.
Never reset a generation to reuse a cached result or reopen a tombstone to
recover a failed drain. Restart the compatible service to reconcile durable state.

**Acceptance tests (B2).** Deterministically order config-update/delete against
connect completion, fetch completion, DB-lock acquisition, commit and broadcast.
A pre-delete commit may remain; all post-delete observation writes and late
cache/readiness/broadcast updates fail. Race update versus delete: one serialized
outcome, never a replacement after tombstone. Force an uncancellable blocking
job, a crashed process after commit and a failed drain; no success before drain,
no stale restart, no duplicate Adapter. B continues through all A races.

## C. REST, WebSocket and compatibility decisions

### C1. Use `/api/managed-devices`; require explicit scope elsewhere

**Decision.** Keep managed routers distinct from terminal `devices`. Proposed
routes below are the completed target contract, not existing endpoints. Reuse
current authentication, capability checks, exact origin validation, CSRF on
mutations, safe target resolution and sanitized error envelope.

| Method and target | Scope and behavior |
| --- | --- |
| `GET /api/managed-devices` | Managed registry with per-device readiness/configured status; not the history directory. No implicit current device. |
| `POST /api/managed-devices` | Configure capability; allocate ID before first successful connection, validate complete registration, encrypt supplied credential. Return 201 with ID/revision. Offline/unreachable is not an identity failure. |
| `GET /api/managed-devices/{device_id}` | Managed metadata/status; known tombstone may return minimal metadata with lifecycle `deleted`, never live config/secrets. Unknown ID is 404. |
| `DELETE /api/managed-devices/{device_id}` | Configure capability; B2/A2 cleanup, 204 only after drain. Repeated tombstone deletion is 204. Unknown ID is 404. |
| `GET, PUT /api/managed-devices/{device_id}/config` | Device fields only; PUT requires device `expected_revision`, with transactional 409 on conflict. No environment/other-device fill. Includes display metadata and onboarding changes. |
| `POST /api/managed-devices/{device_id}/test-connection` | Empty object tests this device's saved connection. Non-empty body is a complete independent draft; never fills missing credential/connection fields from saved config. No config/revision/runtime mutation. |
| `POST /api/managed-devices/test-connection` | Complete standalone draft for pre-registration testing; never implicitly tests the singleton/selected device. Literal route is not an ID. |
| `GET /api/devices?device_id=...`, `PUT /api/devices/{mac}?device_id=...` | Existing terminal override namespace remains terminal-only. Explicit device scope is required and validated, with A4 storage/publication. `{mac}` is never a managed router ID. |
| `GET /api/traffic?router_id=...` | Existing historical ID, response schema v4 and selector/precision semantics retained. Router ID becomes required; aggregate needs no interface selector. Tombstones/history-only sources are allowed read-only. |
| `GET /api/traffic/routers` | Historical sources, including retained deleted sources; additive lifecycle metadata. `current_router_id` remains in the response as null, not a default selection. |
| `GET, PUT /api/config` | Service settings/revision only: probes/latency thresholds/retention and remaining existing global preferences. Reject device fields rather than routing them to an arbitrary row. Deployment security policy stays deployment-controlled. |
| `/api/probes`, `/api/probes/reset`, `/api/oui/lookup`, auth/session APIs | Remain global; preserve their current methods, policy and limits. |

Missing required scope is 400; unknown ID is 404; known deleted/history-only
config, terminal reads/writes and live admission are 410 (deleted) or 409
(history-only/not-managed). Stale config/identity conflict is 409. Device-scoped
reads that need live state never fall back to another row. History interface
selectors must belong to the supplied router; a display-name selector retains
existing ambiguity/error rules within that router. Preserve existing query
semaphore, deadlines, cancellation, time-range and result-size bounds globally.

`/api/health` remains liveness. `/api/ready` becomes service readiness: coordinator
initialized, DB/service infrastructure available, no global fatal maintenance or
shutdown state. It is 200 for a ready service with zero devices or offline
routers. Per-device readiness retains `starting/ready/degraded/stopped`,
`router_connected`, last successful poll, failures and sanitized errors, with
freshness evaluated per device using its poll interval. Deleted/history-only
rows are outside this set. Do not expose a public credential/host inventory via
the unauthenticated readiness response or label a fleet healthy from one poll.

**Alternatives and rationale.** `/api/devices/{id}` collides semantically and
structurally with MAC overrides. A mutable server-side selected router couples
tabs/users and makes writes unsafe. Keeping optional traffic scope or global
connection writes allows silent cross-device access. Separate service/device
revisions avoid unrelated probe edits conflicting with device credentials.

**Migration sequence and compatibility.** This is a deliberate breaking API
cutover with a documented release boundary, not a silent promise of old-client
compatibility. Add explicit APIs, migrate all bundled consumers, remove
`/api/config/test-connection` and singleton connection fields, then require
scope on terminal/history routes together with the new frontend. Do not retain
redirects/aliases that guess a device, even if only one is registered. External
clients must add the explicit scope or migrate to managed-device config first.
Keep history ID values, schema v4 payload and counter meaning stable; required
scope is a selection-contract change, not a re-keying of traffic. Update health
consumers/operations for the readiness semantic change before deployment.

**Rollback.** R2 for coordinated compatible builds; R0/R1 for the old public
contract. Do not deploy an old frontend alone: missing-scope failures are safer
than redirecting its writes. Rehearse selective legacy export before cutover.

**Acceptance tests (C1).** Route managed CRUD and mixed-case MACs without collision.
Exercise every route with missing/unknown/deleted/history-only IDs, viewer role,
missing CSRF, foreign Origin and unsafe network target. Confirm two-device reads,
writes, tests and 409 revisions never use fallback. History totals/precision/
coverage and same-interface-key ownership remain unchanged. Empty draft tests
only the named device; incomplete drafts fail without borrowing a password.
Readiness covers zero devices, A offline/B ready, stale A, deletion and global
service failure; liveness remains independent of router reachability.

### C2. Versioned, explicit WS subscription with scoped recovery

**Decision.** Use `/ws/v2` for the new protocol; do not reinterpret `/ws` frames
in place. One connection has at most one active device subscription and one
service probe stream. The device stream starts only after
`subscribe {device_id, subscription_id}`; `subscription_id` is a fresh opaque
client token per selection, echoed on every device response. `unsubscribe`
clears it. Reject invalid/unknown/not-managed IDs explicitly, not by subscribing
to the first router. A valid subscribe replaces the prior subscription and
returns a full snapshot, or a starting/no-snapshot status if not yet collected.

Every device `snapshot`, `update`, `connection_status`, `device_deleted` and
scoped error envelope carries `device_id` and `subscription_id`; state messages
also carry `runtime_generation` and monotonically increasing per-generation
`sequence`. Within a subscription, accept a new generation only with its
snapshot/reset status; never apply its delta to the previous snapshot. Send
service probe/stability snapshots/updates separately with explicit service scope,
not a fake device ID or copies embedded in every dashboard. Keep device payload
traffic/interface identity available for the client keys in D1.

Snapshot capture and broadcast cursor must establish an ordered baseline:
subscribe to the device stream, capture its snapshot/cursor consistently, then
send only later deltas from that generation. Do not replay an older queued delta
after a newer snapshot. On lag, take a full snapshot of that subscription's
specific device; if its generation changed or device was deleted, reset/evict
instead. Never use a process-global last snapshot. Fence queued outgoing frames
at delivery; after deletion, send `device_deleted` for the old token and remove
that subscription. An already in-flight frame is ignored by client token/order
checks, and the deletion event clears state before any resubscription.

Preserve global/session/source connection caps, auth revalidation, Origin checks,
frame/message size limits, send deadlines, ping/pong, tracked shutdown and bounded
broadcast buffers. Subscription replacement is bounded; no wildcard or arbitrary
many-device fan-out and no unbounded client-message queue. Reconnect resubscribes
explicitly and receives a fresh snapshot; WS transport connection is not device
readiness. Service stream recovery uses its own scoped snapshot/cursor.

**Alternatives and rationale.** Adding `device_id` to legacy frames is insufficient
when old clients ignore it and apply every frame. One socket per device multiplies
session limits and lifecycle complexity. Unbounded subscription sets are not
needed for a selected-device dashboard. Generation/sequence/token serve distinct
purposes: runtime replacement, delta ordering, and A -> B -> A selection races.

**Migration sequence and compatibility.** Implement `/ws/v2` and migrate bundled
frontend consumers on the task branch before enabling multi-device operation.
The release removes `/ws`; no unscoped compatibility stream or default-device
shim ships. An old tab fails/reloads rather than seeing combined data. Backend
and frontend roll out together; document the protocol break and cache/reload
behavior. Do not expose both old and new singleton writers during rollout.

**Rollback.** R2 or R0/R1; close upgraded sessions during coordinated rollback
and require fresh authentication/subscription. Never translate multi-device
frames into untagged `/ws` messages for an arbitrary router.

**Acceptance tests (C2).** Subscribe A then B then A with delayed A frames from the
first token; none can overwrite the new subscription. Race initial snapshot,
delta enqueue, lag recovery, generation replacement and deletion. Recovery is
only for the subscribed ID; deleted/unknown IDs produce no live snapshot. Revoke
auth, exceed existing connection/frame bounds and stall sends; limits and drain
still work. With no device selected, service probes may update but no device is
implicitly subscribed. Test protocol mismatch/reload during paired deployment.

## D. Frontend state and concurrency decisions

### D1. Partition Pinia state and all historical/live merge keys

**Decision.** Keep Pinia. Use one registry/selection store and device-keyed state
in the dashboard domain, not dynamically registered stores per device and not a
single mutable dashboard reset on switch. Device actions require explicit IDs;
computed active-view selectors are read-only conveniences, never write targets.

| State/cache | Required key or owner |
| --- | --- |
| Snapshot, connection/readiness/freshness, terminal lists | `[device_id, resource]` |
| Interface metadata, live WAN buffers and selected WAN | `[device_id, interface_key]`; selection stores canonical key, not display name |
| History response/in-flight controller/error/loaded key | `[device_id, selector, start_ms, end_ms, max_points]` |
| Terminal selection, override acknowledgement and reconciliation version | `[device_id, lowercase_mac]`, with reconciliation epoch per device |
| Config revision/queue/epoch and draft/test state | `[device_id]` |
| Auth/session, theme/localStorage, OUI, WS transport and service probes | Global, outside device dashboard records |

History selector is tagged `['aggregate']` or `['interface', interface_key]`.
Resolve a WAN name only within the target device; never conflate an aggregate
marker with an interface name. Preserve stable history metadata `router.id` and
`interface.id` (the device's interface key) rather than inventing global interface
IDs. Dashboard `TrafficChart` and `TrafficView`, including CSV export, both use
explicit router ID. Request and `loadedHistoryKey` include the complete key,
including actual time bounds and point budget, not only a range label or name.

Merge API and WS points only after matching device identity and selector/domain;
then preserve existing timestamp ordering and live-point precedence. Never
reuse A's backfill for B even when names/interface keys/timestamps coincide.
No selected ID yields selection/empty state, not first-source data. History-only
and deleted sources have an explicit read-only history view separate from active
selection; visiting it cannot start a worker/subscription.

Switching devices aborts old view requests and increments a view epoch. Capture
`device_id`, epoch, selector and request key before every await; only a matching
completion may change the current view, its loading/error state or navigation.
If background caching is retained, a valid late response can update only its
captured device record. It cannot create an evicted/deleted/logged-out record.
WS dispatch checks ID, current subscription token, generation and sequence;
updates never resolve their target from the current dropdown value.

Scope the existing override acknowledgement bridge, rather than converting it
to a stale authoritative Map. An authoritative A terminal snapshot reconciles
only A; B's snapshot must not clear A's pending acknowledgement. On deletion,
evict live record, controllers, pending overrides and subscription; if selected,
clear selection and leave the live view without choosing B. Logout/session
expiry clears all device records, drafts, queues and transport state. Abort view
requests on switch; evict no-longer-used live buffers on unsubscribe, keeping
per-device UI preferences only for known non-deleted IDs, so state is bounded by
the known registry rather than all IDs ever visited.

**Alternatives and rationale.** Resetting one singleton dashboard still races
with late HTTP/WS callbacks. A store factory per device complicates disposal and
shares module-level state unless every helper also changes. A keyed Pinia domain
matches existing patterns and permits explicit, auditable action targets.
No query library is necessary to implement these keys.

**Migration sequence.** Add scoped types/store actions and service-state store;
then migrate WS dispatch, history components, terminal composables and all
consuming views/layout. Add explicit URL device context such as
`/managed-devices/:deviceId/...`; keep existing terminal UI terminology distinct.
Replace global wizard/config guard with service authentication plus selected
device onboarding checks. App startup loads the registry, not global overrides
for an implicit router. Remove singleton fields/actions after all consumers move.

**Rollback.** R2. Clear client device caches and reconnect after a paired rollback;
never hydrate a singleton UI from whichever device record was most recent.
No credentials or sensitive drafts are persisted in browser storage.

**Acceptance tests (D1).** A/B share MAC, `ether1`, interface key and timestamps;
assert different rates, backfill, overrides and selections. Exercise A -> B and
A -> B -> A with HTTP success/error/finally callbacks and WS frames resolved in
reverse order. Verify only matching keys/tokens affect the view. Delete selected
A, logout during load, reconnect, recover lag, visit unknown/deleted/history-only
URLs and use back/forward: no default-device selection or live resurrection.
Inspect desktop/mobile running UI with long labels, offline/loading/empty/error
states and historical read-only mode; preserve accessible controls/focus.

### D2. Per-device config queues and revisions; immutable mutation targets

**Decision.** Replace API module singleton `latestConfigRevision`,
`configMutationQueue`, `configMutationEpoch` with device-keyed entries. Service
config has a separate revision/queue. Each queued mutation captures its device
ID, patch and epoch when enqueued; it never reads the selected device later.
Serialize writes within A; A and B proceed independently. Capture request epochs
for config reads too: an old GET must not lower a revision after a newer PUT.

Keep backend optimistic concurrency authoritative. A worker-config update uses
that device's `expected_revision`. On 409, advance only its mutation epoch,
reject unsent work captured under the old epoch, and refetch that device without
implicitly replaying a password change. Epoch checks must run again after any
await inside a queued operation, including revision fetch, before sending it.
A same-epoch read may advance, never regress, the known revision; responses from
an obsolete epoch/session cannot modify it at all.

On a view switch, invalidate unsent form mutations and draft/test completions
for the old editing context; abort its requests where possible. Already-sent
writes may still commit only to their captured A target, never to B. Report the
outcome against A, do not show success/change fields on B. Deletion or logout
invalidates queued work and cannot recreate an entry in a late catch/finally.
Server mutation success means config is committed and the obsolete worker is
drained/replaced or stopped under B2, not that the router has passed a poll.
Readiness/connection success is displayed separately.

Complete draft tests remain self-contained; never combine A's draft host with
B's saved username/password or current revision. Abort alone is not a rollback
of a sent mutation; refetch captured A state when its outcome is uncertain.

**Alternatives and rationale.** A global queue blocks B behind A and reuses the
wrong revision. Removing serialization yields avoidable stale writes; silently
retrying 409 replays user intent against unknown state. Dropdown-derived targets
at send/response time make fast switching unsafe even with an AbortController.

**Migration sequence.** Add ID-required API functions and the keyed queue owner;
migrate Settings/Wizard, navigation guards, connection tests and override callers.
Preserve current keep/replace/clear UI semantics. Remove module singleton helpers
and test reset state; do not keep an unscoped overload. Wire session/device/view
invalidation into the same lifecycle as D1.

**Rollback.** R2 with client state reset. Do not replay pending mutations across
protocol/schema rollback; reload and obtain a new scoped revision before editing.

**Acceptance tests (D2).** Block A's queue and complete B's write independently;
conflict A while its second patch awaits revision fetch and assert no stale send.
Resolve an old GET after a newer PUT, and resolve a 409 refetch after deletion or
logout: revision never regresses and evicted state stays absent. Switch devices
before dispatch, during send and before completion; only captured A can be
written, with no B form/error/success contamination. Interleave global probe
settings with device credential edits and verify independent revisions. Incomplete
draft tests never borrow fields; aborting a request does not claim server undo.

## Dependency-ordered implementation issue list

All issues below are **future work**, not completion claims. Dependencies refer
to these issue identifiers; this is a topological order, not a requirement to
serialize independent branches. Assemble and test the cutover on a task branch;
do not deploy intermediate schemas/writers/contracts separately. Each issue
includes the acceptance scenarios referenced above and its R0/R1/R2 limits.

| Issue | Depends on | Deliverable and completion gate |
| --- | --- | --- |
| **RV-003 - Preserve identity and migrate managed registry** | RV-002 | A1/A2 schema, lifecycle/active hardware uniqueness, explicit bound resolver, durable singleton import and generation storage. Remove automatic managed-path legacy adoption; preserve every existing traffic identity. A1/A2 migration and identity fixtures pass. |
| **RV-004 - Migrate encrypted credentials and MAC ownership** | RV-003 | A3/A4 device config/revision/secret transaction, scoped cipher fields, override composite key, complete import integrated into offline migration, key verification/rotation/restore coverage. No plaintext/global password fallback remains. |
| **RV-005 - Extract independent workers and service tasks** | RV-003, RV-004 | B1 coordinator/runtime ownership, unchanged RouterBackend and exact counter behavior; one host-probe scheduler and one timed maintenance task. One-device parity and two-device failure-isolation smoke pass. |
| **RV-006 - Fence configuration, deletion and shutdown** | RV-005 | B2 per-device gate and durable generation at every side-effect boundary; cancellation/drain including blocking jobs, tombstone transaction, crash reconciliation. Barrier-based races and no-post-delete-write smoke pass before exposing CRUD. |
| **RV-007 - Add managed-device and service configuration APIs** | RV-004, RV-006 | C1 registry CRUD, scoped config/test/draft endpoints, global config split and service/device readiness. Preserve auth/origin/CSRF/network policy, password semantics and scoped 409 behavior. |
| **RV-008 - Require scoped history and terminal operations** | RV-006, RV-007 | C1 traffic scope/archived directory and explicit MAC scope; all helper ownership checks and per-device publication. A/B same-key isolation, history precision/coverage and bounds remain correct. |
| **RV-009 - Add scoped WS v2 and recovery** | RV-006, RV-007, RV-008 | C2 subscription/token/generation/sequence protocol, service stream, lag/reset/deletion behavior and global limits. Initial/lag/deletion race and auth/drain scenarios pass. |
| **RV-010 - Partition Pinia and historical/live state** | RV-007, RV-008, RV-009 | D1 keyed dashboard/registry/service state and scoped API/WS dispatch, full history/export keys, acknowledgement bridge, cancellation and eviction. Deferred-response/token tests prove isolation. |
| **RV-011 - Isolate config queues and editing contexts** | RV-007, RV-010 | D2 revision/queue/epoch per device plus independent global settings; migrate settings/wizard/tests and all mutations. 409/read-regression/fast-switch/logout races pass. |
| **RV-012 - Complete selected-device navigation and surfaces** | RV-010, RV-011 | Explicit URL context, selector/empty/archive views, scoped onboarding, dashboard/terminals/settings/history/layout callers. Desktop/mobile runtime proof includes identical and long labels, failure/loading/deletion and back/forward. No Workspace/Topology work. |
| **RV-013 - Rehearse rollback and update operations** | RV-004, RV-008 | Extend compatibility export to require an explicit router when projection could be ambiguous; document its lossy scope, override filtering and credential recreation. Full new-schema backup remains canonical. Rehearse R0/R1 and key rotation/restore with offline commands and matched images; update operations for import/env and readiness/API/WS changes. |
| **RV-014 - Perform integrated cutover and remove singleton paths** | RV-012, RV-013 | All A1-D2 scenarios pass end-to-end; update external-client/release migration notes, remove old `/ws`, singleton config test/fields, implicit history scope and obsolete frontend/backend helpers. Run relevant complete backend/frontend matrices once integrated, exercise real two-device poll/API/WS/UI plus deletion/restart and rollback deployment. Preserve global security/resource invariants; publish no release with old singleton writers or partial compatibility. |

## RV-003 implementation status

This section records the RV-003 branch state and is superseded by the RV-004
section below. The registry foundation implements A1/A2 schema v8, not the
coordinated cutover.
Production daemon bootstrap and `db migrate` are deliberately gated on RV-004;
even an existing v8 database cannot activate the singleton runtime in this build.
No managed CRUD, deletion endpoint, new worker or multi-device runtime is enabled.

`schema::apply_migrations_with_import` provides one transaction for schema,
binding, effective config, ownership import, completion and version advancement.
`managed_registry::import_once` accepts already-resolved legacy input: RV-004 must
derive DB override > explicit environment > built-in precedence, distinguish
explicit intent from defaults, and migrate credentials/MAC overrides through its
transaction callback. It must not call the schema-only fixture path and import
ownership in a later transaction. The completion record is independent of
address, row count and device lifecycle.

| A1/A2 acceptance | RV-003 coverage | Remaining integration gate |
| --- | --- | --- |
| Matched hardware/normalized target; ambiguous hardware/target; unidentified history | Registry import fixtures bind exactly one historical row or create a fresh UUID; unidentified sources are not adopted | RV-004 supplies authoritative effective legacy input without network discovery |
| Empty install; saved intent or MAC-only placeholder; unreachable configured target | Durable no-device result or one pending config owner; import uses no network | RV-004 actual environment/DB precedence, encrypted credentials and MAC ownership |
| Replay, address changes, deletion then replay | Durable original binding or no-device result; no callback replay; resolver preserves explicit public/integer identity | RV-004 restart through complete offline importer |
| Public/integer IDs, exact samples, rollups, gaps, checkpoints and FK integrity | v7 upgrade fixture compares historical identifiers, ownership and values; existing precision/rollup/retention tests remain | Integrated backup/restore rehearsal remains RV-013 |
| Import failure and migration rollback | Failing ownership callback and migration-record fixtures roll back binding/config/completion/schema/version | RV-004 wrong-key/corrupt-secret/MAC collision failures |
| History-only/tombstone admission, duplicate live hardware, target reuse and hardware replacement | Explicit ID/generation resolver rejects archived/stale/unknown/conflicting rows; re-add allocates a new ID; archived history remains explicitly readable | RV-006 delete/fence/drain orchestration and live cleanup |
| Startup generations | Durable managed-only increment and overflow rejection | RV-005 worker allocation; RV-006 generation checks at every side-effect boundary |
| Delete during connect/fetch/checkpoint/backoff; no post-fence writes/cache resurrection; B unaffected | RV-006 owns the internal tombstones, fence and drain boundaries and covers the races with deterministic barrier/job-hook tests; no public delete route is exposed | RV-007/RV-008 expose `DELETE /api/managed-devices/{device_id}`; RV-009 owns device-scoped subscription eviction |
| B never inherits A credentials/defaults | Registration foundation does not copy another row's config/history | RV-004 scoped credentials; RV-007 registration integration |

The old polling identity resolver and automatic legacy-history adoption are
removed. Polling requires a pre-bound integer ID and generation. Transitional
omitted history selection reads only the durable singleton binding, never a
target or newest/first history source; RV-008 will require explicit public IDs.
Historical lookup by public ID remains independent of managed admission.

RV-003 verification used the pinned Rust 1.91.1 environment: format check,
all-target/all-feature locked backend tests (243 passed), warning-denying Clippy
and a locked backend build. An isolated production-binary smoke exercised both
offline migration and daemon bootstrap against schema versions 0, 7 and 8:
all six attempts refused activation with the RV-004 prerequisite and preserved
schema, configuration, public/integer identities and `user_version`.
No live RouterOS, multi-device worker, frontend or container scenario was run.

## RV-004 implementation status

RV-004 completes the A3/A4 persistence cutover and removes the RV-003 activation
gate. The production migration path supplies the effective environment and
cipher to `schema::apply_migrations_with_import`; its callback runs
`legacy_import::import_once` inside the same immediate transaction as schema
creation, binding, config/revision import, scoped credential re-encryption, MAC
ownership migration, singleton-key removal and completion. The import decrypts
and verifies every existing encrypted row before mutation, rejects conflicting
aliases and normalized MAC collisions, and never copies one device's config,
credential or overrides to historical identities. A wrong key, corrupt row,
late trigger failure or invalid input rolls back schema, version, configuration,
credentials, overrides and the backup-independent source state together.

Successful completion is durable and replayed without rebinding. The
single-device runtime admits only the durable imported owner (or one explicitly
created device after an empty import), acquires a startup generation, refuses
multiple managed devices, and loads the password only from the canonical scoped
slot. Connection environment values are import-only inputs. `keys verify` and
rotation enumerate and validate every scoped row atomically; plaintext legacy
backups are encrypted in memory before the import commits, and restoring over a
still-plaintext source requires the matching key to encrypt the recovery
backup.

This remains a single-device compatibility cutover. Multi-device workers,
managed-device CRUD/deletion, scoped WS/history APIs, frontend selection, and
Workspace/Topology are not enabled. RV-005 onward still own worker extraction,
fencing, CRUD, scoped clients and operational rollback rehearsal.

| A3/A4 acceptance | RV-004 coverage |
| --- | --- |
| Decrypt legacy singleton and re-encrypt under the public device identity; remove legacy/plaintext slots | Atomic import test verifies canonical slot, plaintext alias removal and no global password |
| Ciphertext swap, wrong field context, wrong/corrupt key | Scoped credential and key management tests require authenticated decryption failure and whole-rotation rollback |
| Stale A revision/concurrent A/B replacement, interval-only generation | Scoped transaction tests prove CAS isolation, no service/secret/generation bleed and generation retention |
| Clear/delete removes the slot; no environment reload | Clear then restart test verifies empty credential and degraded readiness |
| Verify and rotate all scoped rows; restore matching key | Two-device verify/rotation and backup/restore fixtures cover every credential |
| Overrides scoped by `(router_id, normalized_mac)`; A/B same MAC | Composite CRUD/application regression requires lowercase storage, independent names/types, clear/delete isolation and deleted-owner rejection |
| Legacy overrides imported once; collisions fail | Import tests assign all overrides only to the bound owner and roll back on normalization collision |
| Failure leaves prior schema/data unchanged; replay idempotent | Whole-database snapshot comparison covers key, alias, revision, collision, late-commit and wrong-key failures |
| Existing router/interface IDs, traffic totals, rollups, gaps and checkpoints | Integrated v7 fixture compares every traffic row before/after and verifies another history-only identity is untouched |

## RV-005 implementation status

RV-005 extracts B1 ownership. `poller::coordinator::DeviceCoordinator` owns the
runtime registry and lifecycle control. `poller::worker::DeviceWorker` owns one
immutable connection version, at most one `RouterBackend`, reconnect/backoff,
poll timer, dashboard and durable counter baselines, snapshot/diff state, live
traffic buffers and readiness. Workers execute connect -> fetch -> transform ->
persist -> publish independently; no registry, DB or config lock spans a network
await.

`poller::services::ProbeService` is the single host-level ICMP scheduler with
targets/results/stability shared through a read-only handle. It runs with zero,
one or many devices and never probes a router's egress.
`poller::services::MaintenanceService` is the single wall-clock rollup/prune
owner (180 seconds) and reports failure as service health, not as a device
failure. Workers no longer schedule probes, maintenance or per-poll counters.

`DeviceRuntimeSpec` carries the public device ID, pre-bound integer identity,
durable `runtime_generation`, connection tuple and poll interval. The
coordinator holds only a per-device lifecycle gate for those commands and does
not acquire it across DB or network work. As delivered, RV-005 enqueued an
in-place Adapter replacement for connection or generation changes; RV-006
removed that command, so a replaced connection now drains the runtime and starts
a new worker (see the RV-006 section). RV-005 rejected an in-memory command whose
durable generation was older than the installed runtime; that was command
ordering, not the full RV-006 fence. `CoordinatorControl` exposes idempotent
`upsert_device`, aggregate readiness, process shutdown and unexpected-exit
reporting.

This remains a single-device activation. Bootstrap admits only the durable
singleton owner; there is no managed-device CRUD, deletion endpoint, scoped WS
subscription, scoped history selection or frontend selection. `update_config`
reconciles that one worker after the committed config/revision/secret
transaction. Per-device snapshot diff caches and buffers are isolated. At RV-005
acceptance the legacy global snapshot cache and unscoped broadcast were the only
publication surface; RV-006 replaced that cache with per-device entries and left
the unscoped broadcast until RV-009.

| B1 acceptance | RV-005 coverage | Remaining gate |
| --- | --- | --- |
| One-device behavior equivalent to the previous runtime | Coordinator fixture polls one fake Adapter through the real transform/persist/publication path; exact totals grow without gaps and readiness is `ready`; all existing counter/reset/reboot/gap/checkpoint tests remain | Live RouterOS parity remains deployment verification |
| A stalled connect or fetch does not block B | Separate tests stall A's connector and A's `fetch_all`; B reaches ready and persists samples | No router-level fault injection was run |
| A/B independent counter baselines and readiness | Two-device test observes separate exact aggregates, then fails A and requires B to keep polling ready; baselines are worker-local | Crash/restart isolation remains RV-006 |
| Editing A's connection does not replace B's Adapter | Connection edit test counts Adapter constructions and confirms B's instance and polling are unchanged, while A records no gap | Durable generation fencing and deletion races remain RV-006 |
| Interval-only A update keeps Adapter and counters | Interval edit test observes no new connection construction and zero new gaps | Timer update during an in-flight fetch is applied at the next lifecycle boundary |
| Zero/one/many devices share one probe and one maintenance schedule | Loop over 0/1/2 devices asserts one service instance of each type, probe cycles without any connected router and maintenance cycles | Probe scheduling uses a test runner; real ICMP is unchanged |
| Existing backend tests and strict Clippy | `cargo fmt --all --check`, all-target/all-feature locked tests (265 passed), warning-denying Clippy and a locked check pass under Rust 1.91.1 | Full frontend, container and live deployment matrices were not run |

RV-005 verification used the pinned Nix development shell (`rustc` 1.91.1):
`cargo fmt --all --check`, `cargo check --workspace --all-targets
--all-features --locked`, `cargo test --workspace --all-targets --all-features
--locked` (265 passed) and `cargo clippy --workspace --all-targets
--all-features --locked -- -D warnings`. No live RouterOS, browser, container or
multi-installation deployment was exercised.

## RV-006 implementation status

RV-006 makes the managed-device lifecycle boundary durable and race-safe without
adding a schema migration, a public route or frontend work.

**Durable fence.** `resolve_router`, `upsert_router_interface`,
`initialize_checkpoint_if_absent`, `commit_sample_and_checkpoint` and
`commit_gap_and_checkpoint` take a `ManagedRouterBinding` and validate
`(router_id, runtime_generation)` against a live managed row inside their own
Immediate transaction. A stale, demoted or tombstoned binding fails closed with
`DatabaseError::FenceRejected`, and no row is written.
`TrafficDb::managed_binding_is_current` exposes the same predicate for the
publication recheck. `counter_checkpoint` and history reads stay unfenced so
retention and archived queries keep working.

**Tombstone.** `TrafficDb::tombstone_managed_device` retires one row and removes
`managed_device_config`, the scoped `encrypted_secrets` slot,
`device_overrides` and `counter_checkpoints` in one transaction. Samples,
rollups, gaps, interfaces and the tombstone row stay readable by the old
identity. The outcome distinguishes `Tombstoned`, `AlreadyDeleted`, `NotManaged`
and `NotFound`; `i64::MAX` fails before any update or cleanup.
`save_managed_device_config` rejects the same overflow before writing
configuration, credential or revision rows. v8 triggers remain the permanent
tombstone and monotonic-generation enforcement.

**Apply gate and drain.** `poller::lifecycle::DeviceLifecycle` holds the short
result-application/publication gate; `BlockingJobTracker` counts in-flight
blocking observation jobs. A worker acquires the gate before enqueueing a
`spawn_blocking` observation job, releases it while the job runs, and reacquires
it to recheck `managed_binding_is_current` before applying traffic history,
overrides, the cache entry, diffs, broadcasts and readiness. Reader-socket
writes and network awaits never happen under the gate. `RuntimeEntry::drain`
stops the worker, joins it, and waits for every tracked blocking job under a
single `CoordinatorOptions::drain_timeout` deadline.

**Commands.** `CoordinatorControl` serializes per-device lifecycle commands
through a command queue and exposes `begin_device_command`, `lock_device_apply`
and `delete_device`. `reconcile` requires the installed spec's durable binding to
be current before starting, replacing or updating a runtime, never constructs an
Adapter while shutting down, and turns a drain failure into a stopped readiness
value without starting a replacement. `delete_device` commits the tombstone, then
signals stop, drains, and only then clears the device's cache entry, removes its
readiness and drops the slot; a drain failure keeps the slot so a repeated
deletion retries.

**Cache.** `poller::snapshot_cache::SnapshotCache` keeps one entry per device and
replaces only that device's entry for a newer generation. `read()` returns the
highest-sequence publication so the legacy single WebSocket stream keeps its most
recent dashboard. Deletion clears only its own device.

### Behavior changes against RV-005

- A connection or generation change drains and restarts the worker instead of
  replacing the Adapter in place. In-process counter baselines do not survive the
  restart, so the reconnect window is recorded as a `poller_discontinuity` gap
  instead of claimed as exact traffic. Durable checkpoints, exact history and B's
  runtime are unaffected.
- An interval-only change keeps the same worker and still requires the durable
  binding to be current.
- `update_config` holds the device command queue and apply gate for its commit
  and cache publication. A committed configuration whose reconciliation fails is
  reported as an internal error and is not rolled back, so the next read shows
  the committed revision.

### Not enabled

`CoordinatorControl::delete_device` remains internal: there is no
`DELETE /api/managed-devices/{device_id}` route and no managed CRUD UI. The
singleton runtime still admits only the import owner, so a re-registered device
with the same hardware can be stored but is not activated until multi-device
activation. Device-scoped WebSocket subscriptions and queued-envelope filtering
remain RV-009.

| RV-006 acceptance | Coverage |
| --- | --- |
| Every observation write is fenced by the durable generation | Database tests advance the generation and tombstone the row, then require `FenceRejected` and unchanged row counts from all five writers; ownership checks stay independent |
| Tombstone cleans live state and keeps history | One transaction removes config, scoped secret, two MAC overrides and checkpoints while samples, rollups, gaps and interfaces stay readable; repeat is `AlreadyDeleted`, `history_only` is `NotManaged`, overflow fails closed, and re-registration allocates a new empty identity |
| Delete during connect | Gated connect test deletes while the connector is parked, then asserts no live Adapter, no samples for the tombstoned identity and an advanced generation |
| Delete during fetch | Gated fetch test asserts the resolved fetch writes no observation, no cache entry and no readiness |
| Delete before the sample transaction | `before_sample_write` hook parks the blocking job; tombstoning then release yields `FenceRejected`, no new sample, no cache, readiness or broadcast change |
| Delete during the sample commit | `before_sample_commit` hook proves the tombstone waits on the database mutex, the in-flight sample may remain, and no later observation commits |
| Delete before publication | `before_publish` hook proves the worker exits fenced with no cache entry, no readiness and no dashboard broadcast, and that a later `delete_device` reports `AlreadyDeleted` |
| Undrainable job | A permanently blocked job produces `DrainFailed` with a committed tombstone, stopped readiness and a retained slot; releasing the job and repeating the deletion succeeds |
| Crash after tombstone | A tombstoned singleton yields no runtime binding, a stale-spec `upsert_device` fails before any Adapter construction, and a coordinator with no specs starts no worker |
| Update/delete interleaving | Holding the command queue delays deletion deterministically; a later `upsert_device` of the deleted spec fails with the generation error and constructs nothing |
| A unaffected by B's deletion and vice versa | Deleting A while B keeps polling leaves B ready with exact samples and no gaps, and keeps A's tombstone generation |
| Adapter uniqueness | A blocked replacement connect observes zero live Adapters before the new one is created, and the connector asserts it never coexists with a drained instance |
| Interval-only update | Existing test keeps the Adapter, connect count and zero gaps, and adds an unchanged durable generation plus a rejected stale-generation write |

RV-006 verification used the pinned Nix toolchain (`rustc`/`clippy`/`rustfmt`
1.91.1): `cargo fmt --all --check`, `cargo clippy --workspace --all-targets
--all-features --locked -- -D warnings`, `cargo test --workspace --all-targets
--all-features --locked` (285 passed) and `cargo build --workspace --all-targets
--all-features --locked`. No live RouterOS, container, frontend or
multi-installation deployment was exercised, and the deletion route is not
reachable from HTTP yet.

## RV-007 implementation status

RV-007 exposes the managed-device registry through authenticated REST routes,
splits service configuration from device configuration, and redefines
`/api/ready` as service readiness. It adds no schema migration: the durable
legacy-publisher designation uses the existing `config` key/value table, and
`routers.display_name` already existed in v8.

**Service/device configuration split.** `config_store::MergedConfig` became
`ServiceConfig` with only `revision`, `probe_interval_secs`, `server_port`,
retentions, latency thresholds, `theme` and the deployment-owned
`allow_insecure_router_http`. `TrafficDb::save_service_config` applies an
allowlisted patch under one Immediate transaction and increments only
`config_revision`. `GET/PUT /api/config` expose and accept only those fields;
device connection fields, device poll interval, `accept_invalid_certs`,
`server_port`, `allow_insecure_router_http`, `wizard_completed` and
`onboarding_state` are rejected with 422. Legacy connection resolution for the
one-time import moved from `MergedConfig` into a private `LegacyConnection`
helper in `db/legacy_import.rs`; alias checks, limits and import behavior are
unchanged.

**Registry persistence.** `ManagedDeviceConnection`, `ManagedDeviceRow`,
`ManagedDeviceConfig`, `ManagedRuntimeDevice` and `ManagedRegistration` model
the API-facing registry. `register_managed_device` writes the router binding,
its configuration row, its scoped credential and (for the first device after an
empty import) the legacy designation in one transaction; the UUID v4 public
identity is allocated before any connection attempt and hardware identity is
never accepted from a client. `find_managed_device`/`list_managed_devices`
distinguish managed, deleted, history-only and unknown IDs without reading
ciphertext. `save_managed_device_config` is now a managed-row-only device-local
CAS: stale revisions and crossed identity pairs return `None`, `display_name`,
`poll_interval_secs` and `onboarding_state` keep the runtime generation, and
connection/credential changes advance it. `list_managed_runtime_devices` returns
one entry per configuration row with only its scoped secret decrypted, and
`health_check` backs service readiness.

**Legacy publisher.** Every managed device with a configuration row runs an
independent worker; `DeviceRuntimeSpec::from_device_config` carries
`legacy_publish`. `SnapshotCache` tags entries and exposes `read_legacy()`, and
the worker gates snapshot, update and connection-status broadcasts. The durable
publisher is the A1 import owner or the first device explicitly registered after
an empty import (`legacy_device_id`), never reassigned, never re-elected after
deletion. `/ws` and `/api/devices` read only that device. Deleting it leaves the
unscoped stream without a publisher until RV-009.

**REST contract.** Authenticated routes (viewer read-only, admin mutations with
Origin and CSRF):

| Method | Route |
| --- | --- |
| GET | `/api/managed-devices` |
| POST | `/api/managed-devices` |
| POST | `/api/managed-devices/test-connection` |
| GET, DELETE | `/api/managed-devices/{device_id}` |
| GET, PUT | `/api/managed-devices/{device_id}/config` |
| POST | `/api/managed-devices/{device_id}/test-connection` |

Registration commits then reconciles, so an unreachable router still returns
201 with `readiness.state: degraded`; an unknown ID is 404, `history_only` is 409
`not_managed`, a retired device's config is 410 `gone`, and a repeated DELETE is
204. Stale `expected_revision` is 409. A DELETE whose drain fails returns 503
`device_drain_failed` with the tombstone committed, and repeating it retries the
drain. Connection tests build strictly from the request draft or strictly from
that device's saved credential; no saved, deployment or other-device value fills
a missing field.

**Readiness.** `/api/ready` reports `ready`/`not_ready` with only `status`,
`reason` and `version`. It is 200 with zero devices and with offline devices, and
503 only for `database_unavailable`, `supervisor_failed`, `shutting_down` or
`maintenance_degraded`. Per-device readiness stays in the authenticated managed
device payload; it is never aggregated into the service endpoint.

**Frontend bridge.** `frontend/src/api` exposes service and managed-device
clients with separate revision queues; device conflicts refresh only that device.
`SettingsView` keeps service settings editable with zero devices, edits the
single device's connection, display name and poll interval, and shows an explicit
unavailable notice without selecting a target when several devices exist.
`WizardView` creates a device once (POST then `wizard_completed` PUT) or updates
the single pending device, and the router guard forces the wizard only for zero
or exactly one incomplete device, redirecting away from a completed one.

### Follow-up blockers

- RV-009: `/ws` is still one unscoped stream with no `/ws/v2` subscription
  protocol and no per-subscription eviction; it reads the designated legacy
  publisher's cache entry only.
- RV-010/RV-012: there is no device selection, navigation or per-device Pinia
  partitioning. The bundled settings page and wizard are a zero/one-device
  bridge and refuse to choose among several devices.

### RV-007 acceptance

| Scenario | Coverage |
| --- | --- |
| Registration atomically allocates identity, config and credential | `db::scoped_config_tests::registration_allocates_identity_config_and_secret_atomically` |
| Fresh registration after an empty import sets the legacy designation once | Same test; `second_registration_keeps_the_designation_and_scoped_secrets`; `legacy_designation_backfills_exactly_one_existing_device`; `imported_owner_is_the_legacy_device_without_a_config_key` |
| Device CAS rejects stale revisions and crossed A/B writes; interval/display/onboarding keep the generation | `concurrent_a_b_credentials_and_stale_revisions_cannot_cross_owners`, `interval_display_and_onboarding_keep_generation_but_clear_fences` |
| Generation overflow rolls back config, revision and credential together | `generation_overflow_rolls_back_config_revision_and_secret_together` |
| Service revision is independent and rejects device keys | `service_config_revision_is_independent_of_device_revisions`, `db::tests::config_revision_check_is_atomic`, `api::system::tests::service_config_update_advances_only_the_service_revision` |
| Runtime listing decrypts only scoped slots and skips devices without configuration | `runtime_listing_decrypts_only_scoped_slots` |
| Tombstone clears live state and the designation; repeat delete is idempotent | `tombstone_clears_the_designation_after_the_owner_is_retired`; RV-006 tombstone history test |
| Poll-learned duplicate serial leaves the scope degraded without merging or writing | `poller::coordinator::tests::hardware_identity_conflict_degrades_scope_without_merging_records` |
| Only the designated worker emits or contributes to the legacy view | `non_legacy_worker_polls_without_emitting_or_publishing_legacy`, `only_the_designated_worker_contributes_to_the_legacy_view` |
| Auth, Origin, CSRF and viewer read-only enforcement | `router::tests::managed_routes_enforce_authentication_origin_csrf_and_roles` |
| Offline registration returns 201 with degraded per-device readiness | `router::tests::offline_registration_reports_degraded_readiness_and_survives_listing` |
| Multiple devices expose no default selection | `router::tests::multiple_devices_have_no_default_selection` |
| One device revision admits exactly one concurrent update | `router::tests::concurrent_config_updates_use_one_device_revision` |
| A/B updates never cross config, secret or runtime | `router::tests::device_updates_never_cross_other_devices` |
| Connection-test draft/credential contract | `router::tests::connection_tests_require_complete_drafts_and_saved_credentials`, `api::managed_devices::tests` |
| Deletion statuses, tombstone detail and history-only guard | `router::tests::deletion_contract_is_terminal_and_idempotent` |
| Delete during a parked connect drains through the API and leaves no state | `router::tests::delete_drains_a_parked_connect_and_leaves_no_runtime_state` |
| Service config is device-free and revisions stay independent over HTTP | `router::tests::service_config_is_device_free_and_revisions_are_independent` |
| `/api/ready` ignores inventory/offline devices and fails on supervisor exit | `router::tests::service_readiness_ignores_device_inventory_and_offline_state`, `api::system::tests::service_readiness_is_independent_of_device_inventory` |
| Registration vs credential-clear ordering (RV-006 P1 regression) | `router::tests::first_device_registration_is_ordered_against_credential_clear` |
| Frontend zero/one/multiple device behavior and single creation | `SettingsView.test.ts`, `WizardView.test.ts`, `router/index.test.ts`, `api/index.test.ts` |

One plan status expectation was corrected: an unsafe test target such as
`127.0.0.1` is rejected by the shared resolver as 403 `forbidden`, not 422,
because it is the same fail-closed target validator used by polling.

RV-007 verification used Rust `1.91.1`: `cargo fmt --all --check`,
`cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`,
`cargo test --workspace --all-targets --all-features --locked` (312 passed) and
`cargo build --workspace --all-targets --all-features --locked`. The frontend
ran on the available Node `24.18.0` and pnpm `10.28.0` rather than the pinned
Node `24.4.0`/pnpm `10.24.0`; `pnpm --dir frontend typecheck`,
`pnpm --dir frontend test --run` (132 passed) and `pnpm --dir frontend build`
(including the bundle-budget check) passed. No live RouterOS device, Compose
deployment or real browser session was exercised; the HTTP contract is covered
by the in-process router tests and the UI by component tests.

## RV-008 implementation status

**Traffic history scope.** `TrafficQueryParams.router_id` is a required
`String`; a missing query parameter is rejected by the shared `ApiQuery`
extractor with 400 `invalid_query`, and `query_traffic` rejects an empty or
over-64-byte value with the same status and code. `TrafficHistoryRequest.router_id`
became `&'a str`, so the request type can no longer express "no device".
`TrafficDb::query_traffic_history_cancellable` resolves only
`router_by_internal_uuid`, which does not filter `management_state`; deleted and
`history_only` sources stay readable by explicit ID for the retention window.
The implicit lookup (`imported_router_on_connection`) was deleted, so no request
path can adopt the imported owner. `resolve_router` is untouched: its only
production caller is `poller/worker.rs`, which already passes an explicit
`ManagedRouterBinding` and a managed-generation fence. No
`current_router_for_target_on_connection` symbol exists in this tree, so there
was no second implicit selector to remove.

**Interface disambiguation.** A `wan_name` selector resolves through
`traffic_interface_by_unique_name_on_connection`, which treats a duplicated
non-aggregate display name as `TrafficHistoryLookup::AmbiguousInterface` and maps
to 409 `traffic_interface_ambiguous` with the message pointing at
`interface_id`. There is no fallback to the newest duplicate or to the aggregate.
`Aggregate` still resolves the typed aggregate interface and `InterfaceKey` keeps
its exact per-router lookup.

**History directory.** `TrafficRouterSources` no longer carries a default device
and `TrafficRouterSourcesResponse.current_router_id` is always `null`. The
directory is ordered by `last_seen_at_ms DESC, id DESC`, with no priority row, and
each entry carries `lifecycle` (from `routers.management_state`) and
`deleted_at_ms`. `RouterRecord` gained both fields, and every SELECT feeding
`map_router` selects them, so a tombstone stays listed while it still owns
interfaces.

**Terminal scope.** `GET /api/devices` and `PUT /api/devices/{mac}` require
`device_id` and validate it before any storage access: 400 `invalid_query` for
missing/empty/over-64-byte values, 404 for unknown identities, 410 `gone` for
deleted devices, 409 `not_managed` for `history_only` and other non-managed
states. Overrides are read and written through the resolved device's integer
binding, so the same MAC on two devices stays independent. The MAC path segment
is validated as 1..=64 bytes and storage keeps the single
`to_ascii_lowercase()` normalization.

**Apply gate and publication.** `update_override` validates the scope, runs the
`before_override_apply` test seam, acquires `lock_device_apply(device_id)`, and
revalidates the scope after the gate, so a deletion committed while the request
waited returns 410 instead of a database-owner-guard 500. The legacy
`ServerMessage::Snapshot` is published only when the mutated device is the
durable legacy publisher; a write on any other device updates that device's
cached snapshot without touching the unscoped stream. Storage format, the
capability model, Origin/CSRF checks and the viewer read-only rule are unchanged.

**Frontend single-device bridge.** `utils/deviceScope.ts` maps the managed-device
list to `ready`/`empty`/`multiple` with no ordering heuristic or first-device
fallback. `TrafficView` loads the directory and the scope together, selects only
the single managed device, and shows explicit notices for the zero-device,
several-device and missing-history states; the interface selector stays disabled
without a selected device. `TrafficChart` resolves the scope per backfill,
includes the device ID in the loaded-history key, and requires both the request
generation and the active device to still match before mutating visible state.
`useDeviceOverrides` captures the scope synchronously before its PUT, refuses
writes in non-ready states, and keeps the existing reconciliation-version rule;
`DeviceDetail` disables the edit control and renders the same notice.

### RV-008 acceptance

| Scenario | Coverage |
| --- | --- |
| Missing/empty/oversized `router_id` is 400 `invalid_query` | `router::tests::traffic_history_requires_and_isolates_explicit_router_scope` |
| Unknown `router_id` is 404 `traffic_history_not_found` | Same test; `db::traffic_v4::tests::explicit_history_queries_isolate_identical_interface_keys_and_names` |
| A/B isolate identical interface keys, names and timestamps | `db::traffic_v4::tests::explicit_history_queries_isolate_identical_interface_keys_and_names`; `router::tests::traffic_history_requires_and_isolates_explicit_router_scope` |
| Decimal byte precision and coverage semantics unchanged | `router::tests::traffic_history_requires_and_isolates_explicit_router_scope` (9007199254740993), `api::traffic::tests::v4_response_preserves_decimal_bytes_and_coverage_metadata`, `db::traffic_v4::tests::partial_range_is_proportioned_and_marked_estimated`, `db::traffic_v4::tests::downsampling_does_not_change_exact_totals_or_coverage` |
| Duplicated `wan_name` is 409 without fallback; aggregate and key selectors stay distinct | `db::traffic_v4::tests::ambiguous_wan_name_is_rejected_without_fallback`, `router::tests::traffic_history_requires_and_isolates_explicit_router_scope`, `db::traffic_v4::tests::traffic_interface_selection_never_conflates_wan_and_aggregate` |
| Directory exposes lifecycle, null `current_router_id` and retained tombstones | `router::tests::traffic_directory_exposes_lifecycle_and_no_default`, `db::traffic_v4::tests::polling_never_adopts_unidentified_history_and_tombstone_history_stays_readable` |
| Deleted/history-only IDs stay read-only queryable | `router::tests::traffic_directory_exposes_lifecycle_and_no_default`, `db::traffic_v4::tests::tombstone_retires_live_state_and_keeps_history_readable` |
| Cancellation, deadlines, row budget and `max_points` bounds unchanged | `db::traffic_v4::tests::cancelled_query_stops_waiting_for_the_database_lock`, `traffic_query_deadline_stops_waiting_for_the_memory_connection`, `source_row_budget_rejects_instead_of_truncating_exact_totals`, `sqlite_progress_handler_interrupts_and_is_removed_after_query`; 422 range/`max_points` cases in the HTTP test |
| Terminal routes require scope and isolate the same MAC per device | `router::tests::terminal_overrides_require_scope_and_isolate_same_mac` |
| Terminal statuses cover unknown/deleted/history-only | Same test |
| Auth, Origin, CSRF and viewer read-only enforcement | `router::tests::terminal_routes_enforce_authentication_origin_csrf_and_roles` |
| A deletion racing a queued override write is rejected after the gate | `router::tests::terminal_override_racing_deletion_is_rejected` |
| Only the legacy publisher feeds the unscoped stream | `router::tests::terminal_override_broadcasts_only_for_the_legacy_publisher` |
| Frontend uses the single managed device for history and CSV export | `TrafficView.test.ts` (single-device query, CSV `max_points: 5000`) |
| Frontend zero/several-device and missing-history states issue no request | `TrafficView.test.ts` |
| Late response for a previous device selection is discarded | `TrafficView.test.ts` |
| Override write keeps its captured device across a scope reload; non-ready states refuse writes | `useDeviceOverrides.test.ts` |
| Scope resolution maps 0/1/2+ devices without a default | `deviceScope.test.ts` |
| Traffic and override URLs carry explicit scope and lifecycle parsing is strict | `api/index.test.ts` |

RV-008 verification used Rust `1.91.1`: `cargo fmt --all --check`,
`cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`,
`cargo test --workspace --all-targets --all-features --locked` (319 passed) and
`cargo build --workspace --all-targets --all-features --locked`. The frontend ran
on the available Node `24.18.0` rather than the pinned Node `24.4.0`, with pnpm
`10.24.0` as declared by `frontend/package.json`. All four frontend checks
passed: `pnpm --dir frontend install --frozen-lockfile`,
`pnpm --dir frontend typecheck`, `pnpm --dir frontend test --run` (150 passed)
and `pnpm --dir frontend build` (including the bundle-budget check). No live
RouterOS device, Compose deployment or real browser session was exercised; the
HTTP contract is covered by the in-process router tests and the UI by component
tests.

## RV-009 implementation status

**Endpoint and transport.** `GET /ws/v2` is an additive route beside `/ws`. Both
handlers share one upgrade path in `ws/handler.rs` (`WsProtocol::Legacy` or
`WsProtocol::V2`), so the connection permit, session tracker, 4 KiB
`max_frame_size`/`max_message_size` bounds, and shutdown close behaviour are
identical. `auth::require_auth` now treats `matches!(path, "/ws" | "/ws/v2")` as a
WebSocket upgrade, giving v2 the same exact `Origin` validation and active
session check. `deploy/Caddyfile` proxies a named `@websocket path /ws /ws/v2`
matcher to the backend with the same `X-Real-IP` overwrite. `ws/transport.rs`
holds the send/close/shutdown helpers both sessions use; the legacy session keeps
its `read_legacy` + `broadcast_tx` behaviour unchanged.

**Protocol types.** `ws/protocol_v2.rs` defines `V2ClientMessage` (subscribe,
unsubscribe, subscribe_service, unsubscribe_service), `V2ServerMessage` (snapshot,
update, connection_status, device_deleted, reset, service_snapshot,
service_update, unsubscribed, error), the scope/service/reason enums, token and
device bounds, `validate_subscription_id`, and owned
`ServiceRealtimeSnapshot`. Server frames borrow from the shared
`Arc<DashboardSnapshot>` / `Arc<DashboardUpdate>` / `Arc<ServiceRealtimeSnapshot>`
through `DeviceSnapshotView`, `DeviceUpdateView`, and `ServiceSnapshotView`, so a
fan-out clones no payload. The device views deliberately omit
`latency_probes` and `stability`.

**Device realtime hub.** `SnapshotCache` is now `RwLock<CacheState>` over
`entries` plus `tombstones`. One lock covers baseline capture with receiver
registration, publication, replacement resets, and tombstone eviction. Each
`CachedDeviceSnapshot` keeps the global legacy `sequence`, the per-device
per-generation `stream_sequence`, an optional `snapshot`, the `legacy` flag, and
a bounded (64) `broadcast::Sender<Arc<DeviceEvent>>`. `subscribe`, `recover`,
`publish`, `publish_connection_status`, `begin_replacement`, `mark_deleted`, and
`update_device` implement the protocol rules; `clear_device` was removed.
`publish` forces a full snapshot when the generation advanced or no snapshot was
cached, so a client never receives an update it cannot apply. Deletion inserts a
tombstone that rejects every later publication for the identity.

**Worker and lifecycle publication.** Every worker publishes connection status and
poll results into its own device stream; the legacy `ServerMessage` broadcasts
stay gated by `spec.legacy_publish`, unchanged. One diff computed before
publication feeds both the scoped frame and the legacy update. `reconcile_locked`
calls `begin_replacement` under the apply gate after `require_current_binding`
and before stopping the old worker; `delete_device` calls `mark_deleted` with the
tombstone's `runtime_generation` inside the gate, before the stop signal. Neither
path calls `clear_device` any more, and no cache lock or apply gate is held across
a socket write or a worker join.

**Service stream.** `poller/services.rs` adds `ServiceRealtime` (one
`std::sync::Mutex` over sequence, snapshot, and a bounded broadcast sender).
`ProbeService::new` takes it and `record_probe_results` publishes outside the
probe state write lock. `CoordinatorInner` owns the single instance;
`CoordinatorControl::service_realtime()` exposes it, and no `AppState` field was
added. Service results are never injected into a device payload.

**v2 session.** `ws/session_v2.rs` parses commands sequentially in the same
`tokio::select!` shape as the legacy session (shutdown, 30-second auth tick,
client frame, active device receiver or `pending`, active service receiver or
`pending`). Admission re-resolves `find_managed_device` and
`managed_device_runtime` under `lock_device_apply`, closing the
delete-while-subscribing race, and maps unknown/deleted/not-managed to 404/410/409.
Cursor rules, lag recovery, deletion eviction, and reconnect semantics follow the
`docs/websocket-v2-protocol.md` contract. A `#[cfg(test)]`-only atomic override
shortens the revalidation interval for the revocation test; production keeps the
30-second interval.

**Compatibility.** This supersedes the RV-007 follow-up blocker that scoped
WebSocket subscriptions were still unshipped. `/ws` still exists and is still fed
only by the durable legacy publisher; v2 publications never reach
`broadcast_tx`. No wildcard subscription, multi-device fan-out, or v1/v2
translation exists. RV-010 performs the frontend migration to `/ws/v2` (see
`## RV-010 implementation status`); `/ws` removal remains RV-014.

### RV-009 acceptance

| Scenario | Coverage |
| --- | --- |
| Subscription requires an explicit `device_id` and a valid token | `router::tests::v2_subscription_rejects_missing_unknown_deleted_and_history_only`, `ws::protocol_v2::tests::subscription_id_validation_is_bounded`, `client_messages_distinguish_missing_fields` |
| A live token cannot be reused; every selection uses a fresh token | `router::tests::v2_subscribe_replace_and_reconnect_require_fresh_tokens` |
| Baseline snapshot or connection status is captured atomically with registration | `poller::snapshot_cache::tests::baseline_is_consistent_while_a_publication_is_in_flight`, `queued_delta_before_a_recovery_snapshot_does_not_regress_the_cursor`, `router::tests::v2_sends_no_device_state_before_subscription` |
| Generation replacement emits a reset for the old generation and restarts the new series | `poller::snapshot_cache::tests::generation_replacement_emits_reset_and_restarts_sequence`, `equal_generation_replacement_keeps_the_sequence_monotonic`, `stale_generation_publication_cannot_recreate_a_replaced_snapshot`, `poller::coordinator::tests::replacement_resets_only_the_replaced_devices_stream` |
| Duplicate and older sequences are dropped; updates require the current generation and an applied snapshot | `ws::session_v2::tests::duplicate_and_older_sequences_are_dropped`, `snapshot_replaces_state_and_resets_the_cursor`, `new_generation_requires_snapshot_or_reset`, `reset_requires_a_fresh_snapshot_before_updates` |
| Connection status is generation- and cursor-gated | `poller::snapshot_cache::tests::connection_status_never_changes_the_cached_snapshot`, `ws::session_v2::tests::duplicate_and_older_sequences_are_dropped`, `connection_status_without_a_snapshot_keeps_the_baseline_sequence` |
| Lag recovery reads only the subscribed device | `poller::snapshot_cache::tests::bounded_device_stream_reports_lag_and_recovers_the_current_snapshot`, `ws::session_v2::tests::device_lag_recovery_uses_the_subscribed_device_only`, `device_lag_recovery_after_replacement_emits_reset_then_snapshot`, `older_recovery_generation_is_dropped` |
| Deletion evicts only that device and leaves other devices live | `poller::snapshot_cache::tests::deletion_after_queued_updates_emits_deleted_and_blocks_late_publish`, `deleting_one_device_does_not_affect_another_subscription`, `deleted_device_subscribe_is_rejected`, `poller::coordinator::tests::deletion_evicts_only_the_deleted_devices_stream`, `router::tests::v2_deletion_evicts_the_subscription_and_preserves_b` |
| A reconnect starts a new session that must subscribe again | `router::tests::v2_subscribe_replace_and_reconnect_require_fresh_tokens` |
| The service probe stream is independent, device-free, and recovers from its own baseline | `poller::services::tests::probe_results_publish_a_service_stream_snapshot`, `service_stream_lag_recovers_from_its_own_baseline`, `service_publication_does_not_touch_device_snapshots`, `ws::session_v2::tests::service_stream_updates_without_a_device_subscription`, `service_lag_recovery_uses_the_service_baseline`, `router::tests::v2_device_and_service_streams_are_independent` |
| Admission distinguishes invalid, unknown, deleted, and non-managed identities | `router::tests::v2_subscription_rejects_missing_unknown_deleted_and_history_only` |
| Auth, exact Origin, session revocation, and shutdown close semantics are preserved | `router::tests::v2_requires_authentication_and_exact_origin`, `v2_revoked_session_closes_the_socket` (plus the unchanged legacy session tests) |
| Connection, frame, and binary-message limits are preserved | `router::tests::v2_connection_and_frame_limits_are_preserved`, `v2_oversized_and_invalid_client_messages_are_bounded`, `ws::transport::tests::text_and_binary_client_messages_are_policy_violations` |
| `/ws` stays unchanged and never receives v2 state frames | `router::tests::v2_messages_never_reach_the_legacy_broadcast`, `terminal_override_broadcasts_only_for_the_legacy_publisher`, `poller::coordinator::tests::only_the_designated_worker_contributes_to_the_legacy_view` |

RV-009 verification used Rust `1.91.1`: `cargo fmt --all --check`,
`cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`,
`cargo test --workspace --all-targets --all-features --locked` (364 passed),
`cargo build --workspace --all-targets --all-features --locked` and
`git diff --check`. Targeted suites: `ws::protocol_v2` 6 passed,
`poller::snapshot_cache` 15 passed, `ws::session_v2` 13 passed,
`poller::services` 5 passed, `poller::coordinator` 23 passed,
`router::tests::v2_` 10 passed (real in-process `/ws/v2` sockets via
`tokio-tungstenite`). No frontend file changed, so the frontend matrix was not
run. The isolated Compose deployment test could not run because no Docker engine
is available in the build environment; `docker compose --env-file
.env.compose.example config --quiet` is therefore also unrun, and the Caddy
WebSocket matcher is covered only by static review of `deploy/Caddyfile`. No live
RouterOS device was exercised; every device result in these tests is a fixture
published through the real snapshot hub.

## RV-010 implementation status

RV-010 replaces the singleton frontend dashboard with device-keyed Pinia state
and a single explicit `DeviceId | null` selection, and moves the one browser
WebSocket to `/ws/v2`. It is frontend-only: no backend, schema, REST, or protocol
change was required.

**Registry and selection.** `frontend/src/stores/deviceRegistry.ts` is the only
source of device scope. `load()` aborts a previous load, links the caller's
signal, and guards results with a monotonic generation. Only
`lifecycle === 'managed'` rows enter `devices`; deleted and history-only rows are
filtered out. A refresh that loses any previously known ID, or `removeDevice`,
sets `autoSelectSuppressed` for the rest of the selection lifetime. The sole
remaining implicit rule is the bootstrap that selects a single managed device
when nothing was removed; multiple devices never auto-select, and a sole device
that remains after a deletion is not promoted. `selectDevice` accepts only a
known managed ID, `selectDevice(null)` clears, and `clear()` aborts in-flight
work and resets every field. The former `utils/deviceScope.ts` helper and its
`resolveSingleManagedDeviceScope` call sites were deleted.

**Device-keyed dashboard state.** `frontend/src/stores/dashboard.ts` keeps
`byDevice: Record<DeviceId, DeviceDashboardState>` plus global probe, transport
and freshness state. Writes name their device explicitly: `applySnapshot`,
`applyUpdate`, `applyConnectionStatus`, `applyServiceSnapshot`,
`applyServiceUpdate`, `markDeviceReset`, `setDeviceError`, `clearDevice`,
`evictDeviceLive`, `retainDevices` and `clearAll`. Component-facing selectors
(`system`, `gateway`, `wans`, `trafficPoints`, rates, `isLive`, ...) are read-only
and derive the active record from the registry selection; without a selection
they return defaults and `isLive === false`. `trafficTimeRange` stays a global
UI preference. `evictDeviceLive` preserves only a device's `selectedWan` and
`selectedInterfaceKey`, and it is a no-op for an absent record, so it cannot
recreate a retained or deleted device. `markDeviceReset` and `setDeviceError`
also never create a record. Device snapshots and updates no longer carry
`latency_probes`/`stability`; those arrive only through `ServiceProbesPayload`.

**WebSocket v2 client.** `frontend/src/stores/websocket.ts` keeps one transport
socket and at most one device plus one service subscription. Every `subscribe`
and `subscribe_service` uses `crypto.randomUUID()` (or a counter/timestamp
fallback when unavailable); a token is never reused across a selection or a
reconnect, so A -> B -> A uses three distinct tokens. `onopen` clears all
subscription state, subscribes the service stream, and, only when a device is
desired, marks that device non-live and subscribes it with a fresh token. The
connect/backoff, offline/online, watchdog, stable-timer, `1008` session-expiry,
`1006` auth-recheck and socket-generation guards are unchanged. Dispatch
rejects malformed envelopes and any device frame whose `subscription_id` or
`device_id` does not match the active subscription; this also blocks a late
frame from a previous selection. `snapshot` is accepted for the current or a
newer generation (dropping older same-generation snapshots after one was
applied); `update` requires the same generation, an applied snapshot and
`sequence > cursor`; `connection_status` accepts a baseline when no generation is
known and otherwise requires the cursor rule and, for a newer generation, a
pending reset; `reset` raises the generation and cursor and requires a new
snapshot before updates apply. `device_deleted` and the fatal admission errors
(`device_deleted`, `unknown_device`, `not_managed`) clear only that device's
record, override acknowledgements and registry row, clear the selection when it
matched, send one `unsubscribe`, and select nothing else.
`subscription_unavailable`/`device_stream_closed` clear only the subscription and
keep the stale, non-live payload.

**History and CSV scoping.** `frontend/src/utils/trafficScope.ts` defines the
canonical selector key (`['aggregate']`, `['interface', id]`, with a
device-scoped `['wan', name]` fallback) and the full request key
(`[deviceId, selectorKey, startMs, endMs, maxPoints]`). `TrafficChart` captures
device, selector, bounds and generation before awaiting, drops success, error and
`finally` updates whose device or selector no longer match, and applies the HTTP
layer only when `historyDeviceId`/`historyScopeKey` equal the current
device/selector; live points always come from the active record. A WAN name is
resolved to a canonical interface key only when that device has exactly one
interface with that name; duplicates stay on the WAN fallback. `TrafficView`
issues its history and CSV request for the registry selection only, rejects a
late success/error/download after a selection change, and derives its notices
from `selectionState`.

**Override acknowledgement bridge.** `frontend/src/composables/useDeviceOverrides.ts`
keys entries by `${deviceId}\u0000${mac}` and keeps a per-device reconciliation
version plus a module session epoch. `reconcileDeviceOverrides(deviceId)` and
`clearDeviceOverrides` touch one device; `retainDeviceOverrides` bounds the map by
the managed registry; `resetDeviceOverrides` bumps the epoch and aborts every
controller. `loadOverrides(deviceId)` aborts loads for other devices and clears
only that device's pending entries on success. `saveOverride` captures the epoch
and version before the await, swallows abort errors, rethrows real failures for
`DeviceDetail`, and never recreates an entry after a reconciliation, eviction or
logout. Display helpers take `(deviceId, device)` and fall back to the
server-provided values with a null ID; they never write.

**App lifecycle.** `frontend/src/App.vue` connects `/ws/v2`, marks the
application started, then awaits `registry.load()`. Watchers move the live
subscription and override load on selection change, evict the previous device's
live buffers, and retain dashboard records and overrides by the managed ID list.
A route change while started re-loads the registry so a wizard-created sole
device enters through the same watcher. `stopApplication` clears dashboard,
override and registry state and disconnects; the session-expiry and redirect
behavior is unchanged.

**Unchanged boundaries.** Per-device config queues, revisions and drafts remain
RV-011; browser URL/history device context and any device selector or navigation
surface remain RV-012. `DashboardView`, `DevicesView` and `TrafficView` show
explicit `暂无受管设备` / `检测到多台受管设备...` / `受管设备列表加载失败` states
without adding a selector. `SettingsView` keeps its single-device config form and
now words its multi-device notice as a remaining RV-012 navigation limitation.

RV-012 update: `SettingsView` now takes `auto|device|global` scope, lives at
`/managed-devices/:deviceId/settings` for device configuration, and keeps
`/settings` for service settings only; the multi-device notice points at the
selector and directory. See `## RV-012 implementation status`.

### RV-010 acceptance

| Scenario | Coverage |
| --- | --- |
| Registry reports empty, sole-device, and selection-required states; only managed rows enter | `stores/deviceRegistry.test.ts`: `reports an explicit empty state with no devices`, `bootstraps the sole managed device and never another one`, `requires an explicit selection when several devices are managed`, `keeps only managed devices and rejects unknown selections` |
| A deletion or a refresh that removes an ID clears selection and never promotes another device | `stores/deviceRegistry.test.ts`: `clears the selection on deletion and never promotes a remaining device`, `suppresses the sole-device bootstrap after a refresh removes an ID` |
| Load failures keep prior state; stale/aborted loads cannot overwrite a newer one; `clear()` resets | `stores/deviceRegistry.test.ts`: `keeps the previous list and selection when a load fails`, `ignores a stale or aborted load result`, `drops a result whose caller signal was aborted`, `resets every field on clear` |
| A/B snapshots with identical WAN names keep separate systems, rates, buffers and selections | `stores/dashboard.test.ts`: `keeps device snapshots, rates and selections separate` |
| Updates, deletion, eviction and retention affect only the named device | `stores/dashboard.test.ts`: `applies updates only to their explicit device`, `deletes, evicts and retains only the intended device records` |
| Readiness, freshness, `isLive` and reset semantics are per device | `stores/dashboard.test.ts`: `tracks readiness and freshness per device and drops reset payloads from live`, `stores the safe protocol error code for the device` |
| Probe snapshots/updates are global and survive device changes | `stores/dashboard.test.ts`: `applies host-level probe state without any device`; `stores/websocket.test.ts`: `applies service frames with no device selected and never touches device state` |
| Live selection writes only the active record | `stores/dashboard.test.ts`: `writes WAN and interface selections only to the active record`, `clears every device record and the global probe state` |
| One service subscription on open; a device subscribe only for a desired device | `stores/websocket.test.ts`: `subscribes the service stream only when no device is desired`, `subscribes the desired device with a fresh token after opening` |
| Every selection, including A -> B -> A, uses a fresh token; stale frames are ignored | `stores/websocket.test.ts`: `uses a fresh token for every selection, including A -> B -> A`, `ignores frames from a replaced subscription` |
| Generation, sequence, reset-before-snapshot and recovery cursors hold | `stores/websocket.test.ts`: `applies cursor, generation and reset rules`, `applies an initial connection status baseline without a payload` |
| A reconnect creates a new session with fresh tokens and drops the old session | `stores/websocket.test.ts`: `resubscribes a new socket session with fresh tokens and ignores the old session` |
| Deletion clears the device record, overrides and selection and subscribes nothing | `stores/websocket.test.ts`: `clears a deleted device without selecting or subscribing another one` |
| One transport socket regardless of subscription changes; offline and backoff behavior preserved | `stores/websocket.test.ts`: `keeps one transport socket across subscription changes`, `keeps reconnecting beyond the old ten-attempt limit`, `pauses while offline and reconnects immediately when the browser recovers`, `resets reconnect backoff only after a valid device snapshot`, `resets reconnect backoff after a connection remains stable`, `stops reconnecting and exposes session expiry after policy close`, `rechecks authentication after an abnormal handshake close and stops when revoked` |
| History requests include the explicit device and canonical selector; live points merge only for the same scope | `components/dashboard/TrafficChart.test.ts`: `requests history for the selected device and its canonical selector`, `merges live points over history for overlapping timestamps` |
| A late success or error from the previous device never appears under the new one | `components/dashboard/TrafficChart.test.ts`: `drops a late response from the previously selected device`, `drops a late error from the previously selected device` |
| Duplicate interface names stay on the WAN fallback; unique names resolve canonically | `components/dashboard/TrafficChart.test.ts`: `resolves a WAN name to a unique interface key and keeps duplicates on the WAN fallback` |
| No selection issues no history request and shows the empty notice | `components/dashboard/TrafficChart.test.ts`: `issues no request without a selected device` |
| Traffic view uses the registry selection, drops late results, and scopes CSV | `views/TrafficView.test.ts`: `queries the explicitly selected managed device`, `shows an explicit notice and loads nothing when no device is managed`, `requires an explicit selection when several devices are managed`, `reports a managed device that has no traffic history`, `discards a late response for a previous device selection`, `exports CSV for the selected device with the exact-point ceiling`, `never downloads a CSV whose device was switched away`, `announces a localized empty-history error`, `disambiguates duplicate names and queries by canonical interface id` |
| Override names/types stay independent per device for the same MAC | `composables/useDeviceOverrides.test.ts`: `keeps the same MAC independent per device`, `reconciles only the device whose authoritative state arrived`, `clears pending state when an authoritative REST list arrives` |
| A save survives a selection change, dies on clear/session reset, and a load aborts another device's load | `composables/useDeviceOverrides.test.ts`: `keeps a save bound to its device across a selection change`, `never recreates an entry after the device was cleared`, `aborts a load for another device`, `discards pending writes and controllers on session reset`, `rejects writes without an explicit device` |
| Terminal detail edits and notices follow the explicit selection | `composables/useDeviceOverrides.test.ts`: `updates the detail panel for the selected device after a successful edit`, `disables terminal edits without a selected device` |
| Startup loads the registry, selects the sole device, connects `/ws/v2` and subscribes; multiple devices stay unselected | `App.test.ts`: `loads the registry, selects the sole device and subscribes over /ws/v2`, `does not select a device when several are managed` |
| Logout clears registry/dashboard/overrides, disconnects, and a stale startup load is discarded | `App.test.ts`: `discards a startup load that finished after logout`, `retains device state and overrides for the managed registry` |
| Dashboard view renders the selected device and the explicit scope notices without a selector | `views/DashboardView.test.ts`: `renders the selected device model and rates without a scope banner`, `announces an empty registry without a device selector`, `announces selection-required without a device selector` |
| Override API calls forward abort signals | `api/index.test.ts`: `scopes override reads and writes to one device and forwards abort signals`, `propagates an override read abort to the underlying request` |
| Settings connection status follows the selected device | `views/SettingsView.test.ts`: `shows the actual health contract and reacts to router connection changes` |

RV-010 verification ran the frontend matrix with the available toolchain
(`node v24.18.0`, `pnpm 10.24.0`; the repository pins Node `24.4.0`, so the Node
version differs from the pinned one by patch/minor):

- `pnpm --dir frontend install --frozen-lockfile` - pass, no lockfile change.
- `pnpm --dir frontend typecheck` - pass (`vue-tsc --noEmit` and the node
  project).
- `pnpm --dir frontend test --run` - 25 files, 186 tests passed, including the
  focused store, chart, view, override, App and API suites listed above.
- `pnpm --dir frontend build` - pass, including the bundle-budget check
  (869.65 kB JavaScript / 293.01 kB gzip, 343.56 kB CSS / 141.19 kB gzip).
- `git diff --check` - pass.
- Static sweep for the removed single-device helpers and singleton actions
  (`resolveSingleManagedDeviceScope`, `SingleManagedDeviceScope`,
  `handleSnapshot`, `handleUpdate`, `handleConnectionStatus`, `scopeDeviceId`,
  `scopeState`) returns no matches; `new WebSocket` appears once
  (`stores/websocket.ts`); the only WebSocket URL the frontend builds is
  `/ws/v2`.

No backend command was run because no backend file changed. No live RouterOS
device, browser session, or Compose deployment was exercised: the observable
protocol and view behaviors above are covered by the mocked transport and
component tests, and the isolated Compose deployment test remains blocked by the
absence of a Docker engine in the build environment.

### Remaining work after RV-010

- **RV-011:** completed; see `## RV-011 implementation status` below.
- **RV-012:** browser URL/history device context and the device selector and
  navigation surfaces; selection remains in-memory and is lost on reload.
  Delivered by RV-012 - see `## RV-012 implementation status`: canonical
  `/managed-devices/:deviceId` routes, the selector, the directory and
  device-aware navigation now carry that context.
- **RV-014:** remove `/ws`, and delete the remaining singleton compatibility
  paths and helpers.

## RV-011 implementation status

RV-011 implements ADR D2 for the existing Settings and Wizard editors. A
configuration mutation stays bound to the device and editing session that
created it, so a later selection change can never retarget a pending request,
its `expected_revision`, or the form it updates. It is frontend-only: the backend
CAS contract (`PUT /api/managed-devices/{device_id}/config` with
`expected_revision`, HTTP 409 on a stale or moved revision) is authoritative and
unchanged.

**Ownership model.** `frontend/src/api/index.ts` keeps the service revision,
mutation epoch and queue as service-scoped variables, and each device ID owns one
`{ revision, mutationEpoch, queue }` entry in a single map. Reads and writes go
through `requireManagedDeviceConfigState`, which creates an entry on demand and
rejects any tombstoned ID with a local `409 device_config_invalidated` error
without an HTTP request. `isCurrentManagedDeviceConfigState` requires the same
global `configSessionEpoch`, the same map-entry identity and no tombstone, and
never creates or restores an entry. Revisions advance only upward
(`advanceRevision`), so a read that resolves after a newer write cannot lower a
known revision; the service revision follows the same advance-only rule.

**Queue scheduling.** `updateManagedDeviceConfig` captures the device state, the
session epoch and that device's `mutationEpoch` before enqueueing, then
re-validates them before its first request and after any internal revision fetch.
Each device serializes its own queue, and a blocked device never delays another:
per-device chains are independent. A 409 bumps only that device's epoch, refetches
only that device and rethrows without replaying the patch, so work queued before
the conflict is rejected with `409 stale_config_mutation`. A settled chain is
written back only while the map still maps that ID to the same state object, so a
deleted or reset device cannot receive a resurrected queue. In-flight requests may
finish against their captured device, but they cannot advance a revision after
deletion or logout.

**Lifecycle exports.** `invalidateQueuedManagedDeviceConfig(deviceId)` bumps one
epoch and keeps the revision, which ends an edit session while allowing
already-sent work to complete. `invalidateManagedDeviceConfig(deviceId)` bumps
the epoch, deletes the entry and tombstones the ID. `retainManagedDeviceConfig`
bounds state by the managed registry and clears tombstones for allowed IDs, and
`resetConfigState` is the logout/session-expiry boundary that bumps the global
session epoch, resets the service revision, epoch and queue, and clears every
device entry and tombstone. `__resetApiStateForTests` delegates to
`resetConfigState`.

**Editor lifecycle.** `frontend/src/utils/configEditSession.ts` provides a
`{ deviceId, generation }` tracker whose `begin`/`end` increment a counter, so
A -> B -> A yields a new A generation and a late response from the first A
session never matches. `SettingsView` captures one session per device, aborts the
previous device load, and applies a response only when its session still matches
and its controller is not aborted; `applyDeviceConfig` always clears the password
draft and test/save feedback, so no draft crosses devices. Device field saves
capture the session and use `session.deviceId`; feedback timers are session-scoped;
service field saves use a separate `serviceEditGeneration`, and a service conflict
reloads only service configuration. Leaving a session (switch, unmount, deletion,
conflict reload) aborts loads and tests, clears device drafts and timers, and
invalidates unsent queued device work. `activeDeviceId` derives from the registry
selection, never promotes another device when the selection is missing or unknown,
and the multi-device notice now appears only while no device is selected, so a
programmatically selected device can be edited without adding a selector.
`WizardView` captures the target device ID and a load generation before its first
await, checks the generation after every await, and never re-reads
`deviceConfig.value` after awaiting. Unmount stops saves and navigation, clears the
password and invalidates unsent queued device work.

RV-012 update: the selector, canonical device routes and directory now supply
that navigation, and Settings gained an explicit `global` scope for the service
page. The editing-leave policy above is unchanged and is stated in
`## RV-012 implementation status`.

**Deletion and logout wiring.** `frontend/src/App.vue` calls `resetConfigState()`
before the started guard in `stopApplication`, so logout and session expiry clear
configuration state even when startup never completed, and its managed-registry
watcher calls `retainManagedDeviceConfig`. `frontend/src/stores/websocket.ts`
calls `invalidateManagedDeviceConfig` on `device_deleted` and on the fatal device
admission errors (`device_deleted`, `unknown_device`, `not_managed`).
`stores/deviceRegistry.ts` is unchanged: it owns selection, not configuration.

**Backend contract.** No backend file changed. The device revision remains the
`number` from `ManagedDeviceConfigView.revision` /
`ManagedDeviceSummary.config_revision`; there is no second revision store and no
frontend-only revision format.

### RV-011 acceptance

| Scenario | Coverage |
| --- | --- |
| A mutation sends the revision of its captured target device, never another device's | `api/index.test.ts`: `sends each queued mutation to its explicit device endpoint` |
| Two mutations for one device serialize and the second uses the first's revision | `api/index.test.ts`: `serializes queued device mutations and advances only their own revision` |
| A blocked device mutation never blocks another device | `api/index.test.ts`: `runs a blocked device mutation without blocking another device` |
| A 409 rejects work queued before the conflict without replaying it | `api/index.test.ts`: `rejects device mutations queued before a device conflict` |
| A read that resolves late never lowers a known revision | `api/index.test.ts`: `never regresses a device revision when an older read finishes after a newer write` |
| A new editing session for the same device is distinguishable | `utils/configEditSession.test.ts`: `distinguishes a new editing session for the same device` |
| A late response from the first A session is not applied after A -> B -> A | `views/SettingsView.test.ts`: `never applies a late response from the first A editing session after A to B to A` |
| Leaving a session keeps in-flight work on its device and rejects unsent work | `api/index.test.ts`: `keeps a late in-flight write bound to its captured device after queued-edit invalidation` |
| Deletion rejects queued and future mutations without a request | `api/index.test.ts`: `invalidates queued and future mutations when a device is deleted` |
| A late read after deletion cannot recreate device state | `api/index.test.ts`: `does not recreate evicted device state from a late read after deletion` |
| Logout/session expiry clears every configuration session without regression | `api/index.test.ts`: `resetConfigState clears every configuration session without regressing a later fetch`; `App.test.ts`: `discards a startup load that finished after logout`, `resets every configuration revision when the session expires over the websocket` |
| Service configuration stays independent of device invalidation and selection | `api/index.test.ts`: `keeps service configuration revisions independent of device invalidation`; `views/SettingsView.test.ts`: `keeps global service settings independent when the selected device changes` |
| A device switch drops the pending save and the password draft of the previous device | `views/SettingsView.test.ts`: `keeps device A pending save and password out of device B`, `drops a late device load when the registry refresh selects another device` |
| Connection save is atomic, clears the draft, and field patches carry no password | `views/SettingsView.test.ts`: `clears sensitive drafts on device switch and after a successful connection save` |
| The wizard binds to its loaded device and stops after editor disposal | `views/WizardView.test.ts`: `captures the loaded device id and stops after editor disposal` |
| A stale wizard load cannot overwrite a newer reload | `views/WizardView.test.ts`: `ignores a stale load result after a newer reload` |
| Deletion and registry retention drive configuration invalidation | `stores/websocket.test.ts`: `clears a deleted device without selecting or subscribing another one`; `App.test.ts`: `retains device state and overrides for the managed registry` |

RV-011 verification ran the frontend matrix with the available toolchain
(`node v24.18.0`, pnpm `10.24.0` via the repository `packageManager` pin; the
repository pins Node `24.4.0`, so the Node version differs by patch/minor):

- `pnpm --dir frontend install --frozen-lockfile` - pass, lockfile already up to
  date, no lockfile change.
- `pnpm --dir frontend typecheck` - pass (`vue-tsc --noEmit` and the node
  project).
- `pnpm --dir frontend test --run` - 26 files, 205 tests passed, including the
  focused API, edit-session, Settings, Wizard, App and WebSocket suites listed
  above.
- `pnpm --dir frontend build` - pass, including the bundle-budget check
  (873.81 kB JavaScript / 294.33 kB gzip, 343.56 kB CSS / 141.19 kB gzip).
- `git diff --check` - pass.

No backend command was run because no backend file changed. No live RouterOS
device, browser session, or Compose deployment was exercised: no router, route,
container or CSS behavior changed, and the only template change (editor
visibility under a pre-existing registry selection) is covered by the component
tests, since RV-012 owns the selector.

## RV-012 implementation status

RV-012 exposes the completed multi-device model through normal use: canonical
device-aware URLs, a compact selector, a managed-device directory with the
supported management actions, route-owned Dashboard/Traffic/Terminals/Settings
context, and Settings scopes. It is frontend-only; no backend, schema, REST or
WebSocket protocol change was required.

**Canonical routes.** `/managed-devices` is the managed-router namespace because
`/devices` already means discovered terminal clients (ADR C1/D1).

| Path | Name | Component | Meta |
| --- | --- | --- | --- |
| `/managed-devices` | `managed-devices` | `ManagedDevicesView.vue` (lazy) | `受管设备`, auth, no wizard gate |
| `/managed-devices/new` | `managed-device-add` | `ManagedDeviceAddView.vue` (lazy) | `添加受管设备`, auth, `manage_devices` |
| `/managed-devices/:deviceId` | - | `DeviceRouteLayout.vue` (lazy) | auth, wizard gate, `deviceScoped` |
| `.../dashboard` | `device-dashboard` | `DashboardView.vue` | `网络概况` |
| `.../traffic` | `device-traffic` | `TrafficView.vue` | `流量历史` |
| `.../terminals` | `device-terminals` | `DevicesView.vue` | `终端设备` |
| `.../settings` | `device-settings` | `SettingsView.vue` (`scope: 'device'`) | `设备设置`, `configure` |

The parent device record redirects its empty path to `device-dashboard` with the
same `deviceId`. `/settings` stays the global service page (`scope: 'global'`,
`configure`) and is not a device route. The directory deliberately has no wizard
gate so a zero-device installation can reach the directory and Add Device.

**Legacy redirects.** `/` (`dashboard`), `/traffic` (`traffic`) and `/devices`
(`devices`) keep their components and names as fallbacks with
`meta.legacyDeviceTarget`. `deviceNavigationGuard` force-loads the directory and
redirects to `device-<target>` only when exactly one managed device exists; zero
or several devices redirect to `managed-devices`. Selection, recency, list order
and any default are never used to pick a device. A failed directory read also
goes to `managed-devices` instead of inventing a target.

**Direction of authority.** Route -> registry -> WebSocket/overrides.

- `stores/deviceRegistry.ts` is the only device-scope authority and never writes
  a route. `resolveDeviceRoute(deviceId)` owns the URL-to-selection decision:
  empty/unknown ids classify as `unknown` without a request; a terminal state for
  the same id is reused so section navigation and history are cheap; every
  `await` is followed by both a generation and an id check, so a stale
  completion writes nothing.
- Resolution order: `ensureLoaded()` (coalesced load), managed -> select,
  otherwise one forced `load()` to pick up devices created by a wizard or another
  session, then `fetchManagedDevice` classification: `deleted` lifecycle ->
  `deleted`, 404 -> `unknown`, 409 `not_managed` -> `history_only`, a managed row
  the directory still omits -> `error` with
  `设备列表尚未包含该设备，请重试`, anything else -> `error`. A managed id is never
  selected outside the registry list.
- `unknown`, `deleted` and `history_only` clear the selection and suppress the
  sole-device bootstrap, so an invalid URL never leaves another device live
  behind it. `deleted` also sets the unavailable notice.
- `routeDeviceState` reports `deleted` when a route that had already resolved is
  removed by a later refresh or `removeDevice`; the URL is not rewritten.
- `ensureLoaded()` returns `ready -> true`, `error -> false` (an explicit
  `load()` or a forced resolution retries) and otherwise joins the in-flight
  promise; a guard, App startup and the route shell therefore share one list
  request instead of aborting each other.
- App keeps one idempotent `applySelection(deviceId)` guarded by
  `appliedSelection`; it applies the startup/deep-link selection once after
  `/ws/v2` connects, evicts the previous device's live buffers, moves the
  subscription and loads or cancels overrides. A route change alone no longer
  reloads the registry, so navigation cannot abort a resolution.

**Shell states.** `DeviceRouteLayout.vue` renders the child only for `selected`
and otherwise one status card with a directory link: resolving, `error` (with
`重试` forcing a resolution), `unknown`, `deleted` (history is retained) and
`history_only`.

**Selector and directory.** `DeviceSelector.vue` is a native
`<select aria-label="选择受管设备">` listing only `registry.devices` (trimmed
display name, else `设备 <id8>`; full id in `title`). It shows `加载设备…`,
`暂无受管设备` or a non-selectable `选择受管设备` placeholder in those states,
never invents a device option, and pushes `device-<current section>` without
calling `selectDevice`. The RouterOS readiness label (`在线`, `数据已过期`,
`未连接`, `启动中`, `已停止`, `状态未知`) stays separate from transport state. A
`管理受管设备` link is always present and the unavailable notice appears as a
compact warning button while nothing is selected. `useNavigation` derives all
three section links from the selection (directory when none) and leaves the
directory unhighlighted. `TopNavbar` passes a `LiveIndicator` title naming the
exact missing layer.

`ManagedDevicesView.vue` lists the directory with refresh, loading, error and
empty states, per-row name, short id, onboarding state and readiness. Actions:
`打开`, `配置` (`configure`), `测试连接` (`manage_devices`, uses the saved
connection and renders success with model/version or the failure text in that
row), and `删除` (`manage_devices`) behind one inline `role="alertdialog"`
confirmation that focuses the confirm button, returns focus to the trigger on
cancel/Escape and sends nothing before confirmation. Action state, controllers
and results are keyed by device id, so one pending action never blocks another
and a removed device aborts its test. A successful delete calls
`registry.removeDevice` and keeps the directory; `503 device_drain_failed` is
reported and the registry is refreshed without claiming success. A deletion that
leaves one unselected device shows the suppressed auto-selection notice.

The supported connectivity operation is testing the saved connection. A
reconnect action is omitted because no reconnect endpoint exists.

`ManagedDeviceAddView.vue` registers a device with the exact
`RegisterManagedDeviceRequest` fields (no hardware identity, endpoint or device
id). It reads only `allow_insecure_router_http` from the service config and falls
back to HTTPS-only with a notice when that read fails. Validation mirrors the
wizard (host/username/password byte limits, password <= 1024 bytes, integer port
1..65535, poll interval 1..30). The connection test binds to a draft generation,
submit stays disabled until that exact draft succeeded, and any draft change
invalidates the test. Submit suppresses duplicates, ignores stale completions,
reloads the registry, selects the created device if visible, and replaces the
route with `device-dashboard` even when the refresh failed (the route guard then
retries and classifies). The password is cleared on success, on failure and on
unmount, and failures render `ApiError.detail.message` in `role="alert"`.

**Settings scopes.** `SettingsView.vue` takes `scope?: 'auto' | 'device' |
'global'` (default `auto`, the pre-RV-012 behavior). `global` fetches only the
service config: no `listManagedDevices`, no `fetchManagedDeviceConfig`, no
`activateDevice`, no device inputs. Its `RouterOS 连接` section states that device
connections belong to a managed device and links to the selected device's
`device-settings`, or to the directory when nothing is selected. Theme, probe
targets, retention, revisions and health stay global. `device` and `auto` keep
the existing device editor, which still edits the registry selection and never
re-reads the route after an await.

Editing-leave policy (unchanged from RV-011, now reachable through routes):
leaving a device settings session — A -> B, directory, global settings, unmount,
logout, deletion — calls `endDeviceSession`, aborting loads and tests, clearing
drafts and the password, and invalidating unsent queued patches. Already-sent
writes stay bound to the captured device id and never update another device's
form; conflicts reload only the captured device or the service config. A device
that is deleted ends the editor and no remaining device is promoted.

**Auto-selection.** RV-011's suppression rule is preserved and now exposed as
`registry.autoSelectionSuppressed`: after any removal, or when a selected id
disappears, the sole-device bootstrap stays suppressed for the session and the
directory explains that the surviving device is not selected automatically. The
Wizard and Settings multi-device notices now point at the selector and directory
instead of an unimplemented navigation surface.

### RV-012 acceptance

| Behavior | Coverage |
| --- | --- |
| Managed detail and DELETE helpers parse, encode the id and classify 404/409/503 | `api/index.test.ts`: `parses managed and deleted detail and classifies unavailable devices`, `deletes one device by encoded id and accepts the empty 204 body`, `propagates a delete failure without claiming success` |
| A managed deep link selects exactly that device; nothing is reported unavailable before resolution completes | `stores/deviceRegistry.test.ts`: `selects exactly the device named by a managed deep link`, `reports no unavailable state while the resolution is still loading` |
| Deleted/unknown/history-only classification clears the selection and only `deleted` notifies | `stores/deviceRegistry.test.ts`: `classifies a deleted device, clears the selection and notifies removal`, `classifies an unknown device without selecting anything`, `classifies a history-only device and clears the previous selection` |
| A managed id missing from the directory is never selected | `stores/deviceRegistry.test.ts`: `never selects a managed device that the directory still omits` |
| A stale A resolution cannot overwrite B | `stores/deviceRegistry.test.ts`: `ignores a stale A resolution once B started resolving` |
| Failed loads retry only on a forced resolution; aborted loads stay unresolved | `stores/deviceRegistry.test.ts`: `retries a failed directory load only when the resolution is forced`, `reports an aborted caller load as unresolved instead of selecting` |
| Removal exposes suppression and the notice; a refresh marks the routed device deleted | `stores/deviceRegistry.test.ts`: `exposes auto-selection suppression and a notice after a removal`, `reports the routed device as deleted when a refresh removes it` |
| Concurrent startup/guard/recovery loads share one request | `stores/deviceRegistry.test.ts`: `shares one directory request between concurrent ensureLoaded callers` |
| Legacy paths redirect canonically for one device and to the directory for zero or several | `router/deviceRoutes.test.ts`: `redirects legacy device paths to the canonical URL for one device`, `sends legacy paths to the directory with zero devices`, `never redirects a legacy path from an existing selection with several devices` |
| A bare device URL opens the dashboard section | `router/deviceRoutes.test.ts`: `redirects a bare device URL to its dashboard section` |
| A deep link sets the selection; an unknown URL keeps its URL and state; history moves the selection | `router/deviceRoutes.test.ts`: `selects the deep-linked device and keeps an unknown URL with its state`, `follows history between two devices and back to the first` |
| A deferred directory load resolves only the latest navigation | `router/deviceRoutes.test.ts`: `resolves only the latest device when a deferred directory load completes` |
| A device deep link survives login as the redirect target; non-device routes release device scope | `router/deviceRoutes.test.ts`: `keeps a device deep link as the login redirect for anonymous sessions`, `releases device scope when a non-device route is opened` |
| Traffic section navigation moves the selection; a deleted URL is not rewritten | `router/deviceRoutes.test.ts`: `updates the selection when the traffic section moves to another device`, `keeps the deleted device URL and selects nothing else` |
| The shell renders loading, error+retry, unknown, deleted and history-only states and reveals the child only when selected | `components/layout/DeviceRouteLayout.test.ts`: `renders a resolving status before the store knows the route device`, `retries a failed resolution and renders the child afterwards`, `explains an unknown device and links back to the directory`, `states that history survives after a device is deleted`, `reports a history-only device without device controls`, `renders the child route once the device is selected`, `switches to the deleted status when the selected device is removed` |
| The selector lists only managed devices, exposes load/empty/unselected states and never selects directly | `components/layout/DeviceSelector.test.ts`: `lists only the managed devices with their trimmed names`, `disables the select while the directory is loading`, `reports an empty directory without inventing an option`, `shows a non-selectable placeholder while nothing is selected`, `pushes the same section for the newly chosen device without selecting it`, `defaults to the dashboard section outside a device route`, `ignores a value that is not a managed device` |
| Selector readiness text/tone and the removal notice button | `components/layout/DeviceSelector.test.ts`: `shows the RouterOS readiness of the selected device`, `offers the removal notice only while nothing is selected` |
| Navigation items follow the selection and the directory highlights nothing | `composables/useNavigation.test.ts`: `points every device section at the directory without a selection`, `builds section routes from the selected device`, `maps canonical route names to section ids and leaves others unhighlighted`, `shows settings only for a capability that may configure it` |
| Startup applies a pre-mount selection once; A -> B -> A moves the subscription without a route rewrite | `App.test.ts`: `applies a registry selection made before mount exactly once`, `moves the subscription with A to B to A and never rewrites the route` |
| Logout during a pending startup load leaves no subscription and a late load cannot select | `App.test.ts`: `discards a startup load that finished after logout` |
| Directory empty/viewer/add and row readiness/onboarding rendering | `views/ManagedDevicesView.test.ts`: `offers the add-device path in an empty installation`, `asks a viewer to contact an administrator instead of adding devices`, `lists every device with its readiness and onboarding state` |
| Per-row test results stay in their row; unrelated actions run independently | `views/ManagedDevicesView.test.ts`: `shows test success and failure in their own rows`, `runs unrelated per-device actions independently` |
| Delete requires confirmation, clears the selection, never promotes the survivor, reports drain failure, and manages focus | `views/ManagedDevicesView.test.ts`: `deletes only after inline confirmation and never promotes the survivor`, `reports a drain failure and keeps the device listed`, `moves focus to the confirmation and returns it to the trigger on cancel` |
| Directory load failure retries | `views/ManagedDevicesView.test.ts`: `retries a failed directory load` |
| Add form validation, exact-draft test requirement, draft invalidation and duplicate-submit suppression | `views/ManagedDeviceAddView.test.ts`: `keeps the draft unusable until every required field is valid`, `requires a successful test of the exact current draft`, `suppresses duplicate submits while the first one is pending` |
| Registration payload has no hardware field; refresh failure still navigates; password cleared; API error rendered | `views/ManagedDeviceAddView.test.ts`: `registers the canonical draft and opens the created device`, `navigates even when the directory refresh fails`, `shows the API error, keeps the form usable and clears the password` |
| Add view honours the deployment HTTP policy and the policy-read failure | `views/ManagedDeviceAddView.test.ts`: `keeps plain HTTP disabled when the deployment policy forbids it`, `enables plain HTTP when the deployment policy allows it`, `falls back to HTTPS-only when the deployment policy cannot be read` |
| Global settings read no device state and link to the device editor or directory | `views/SettingsView.test.ts`: `renders the global page without reading any device state`, `links the global page to the selected device editor`, `keeps global service edits independent while devices exist` |
| Device scope edits the registry-selected device after A -> B | `views/SettingsView.test.ts`: `edits the registry-selected device in device scope` |
| Deletion, session clear and unmount end the editor without promoting another device | `views/SettingsView.test.ts`: `ends the editor when the active device is deleted and promotes nothing`, `drops a pending device edit when the session is cleared`, `invalidates unsent device edits when the view unmounts` |
| Terminals follow the selection and never resurrect the previous device's selection | `views/DevicesView.test.ts`: `renders only the selected device terminals and replaces them on a switch`, `shows no terminals and the scope notice without a selection` |
| WebSocket, RouterOS and stale-data conditions stay distinguishable | `views/DashboardView.test.ts`: `names a missing WebSocket transport`, `names an unreachable RouterOS device while the transport is up`, `reports stale live data when both layers are up` |

### RV-012 verification

Run from the repository root with Node `24.18.0` and pnpm `10.28.0` (the
repository pins Node `24.4.0` and pnpm `10.24.0`; the toolchain available here
differs by patch/minor):

- `pnpm --dir frontend install --frozen-lockfile` - pass, no lockfile change.
- `pnpm --dir frontend typecheck` - pass (`vue-tsc --noEmit` and the node
  project).
- `pnpm --dir frontend test --run` - 33 files, 282 tests passed.
- `pnpm --dir frontend build` - pass, including the bundle-budget check:
  899.84 kB JavaScript / 304.42 kB gzip and 356.62 kB CSS / 144.50 kB gzip.
  The JavaScript budget stays at 900,000 bytes and its headroom is now consumed:
  the new lazy views (directory 7.3 kB, add view 8.4 kB, route shell 2.4 kB) plus
  the selector, router and registry code add ~26 kB over the 873.81 kB baseline.
  No threshold was raised.
- `git diff --check` - pass.
- The new views build as separate chunks (`ManagedDevicesView`, `ManagedDeviceAddView`,
  `DeviceRouteLayout`), and `DeviceSelector` stays inside the shared index chunk
  with registry-only imports (no dashboard store).

Runtime smoke (no Docker engine here, so no Compose/Caddy deployment): a
throwaway backend was started from `target/debug/routerview-backend` with a
temporary database, master key and setup token under `/tmp/rv012-smoke`,
`PUBLIC_ORIGIN=http://localhost:5173` on port 3001, plus `pnpm dev` on port 5173.
It was driven with a real Chromium-family browser at 1024x879 and 390x844:

- An anonymous `/managed-devices` deep link landed on
  `/login?redirect=/managed-devices`, and after login returned to the directory.
- The empty directory showed `尚未添加受管设备`, the disabled
  `暂无受管设备` selector and the `添加设备` link; the add form kept submit
  disabled, reported the failed `192.0.2.1` test (`Router connection failed`) and
  kept submit disabled afterwards.
- Two devices created through the REST API rendered as directory rows; the
  selector listed both, switched to device B and produced
  `/managed-devices/<B>/dashboard` with device-scoped sidebar links and the
  `未连接` readiness label.
- A direct `.../traffic` deep link survived a full reload with the same
  selection; sidebar section navigation, `back`, `forward` and a selector-driven
  A -> B switch all landed on the canonical URLs and moved the selection back
  with history.
- The row test action rendered `连接失败：Router connection failed` in its own
  row. The delete dialog showed the mandated copy, focused the confirm button,
  closed on Escape and returned focus to the trigger; confirming removed the row,
  showed `已删除受管设备。历史流量仍可查询。` plus
  `已删除一台设备；剩余设备不会自动选中，请手动选择。`, and left the selector on
  the placeholder.
- With one completed device, `/`, `/devices` and `/traffic` redirected to
  `.../dashboard`, `.../terminals` and `.../traffic`; with two devices they
  redirected to `/managed-devices`.
- The deleted device URL kept its address and rendered `受管设备已删除` with the
  history copy; an unknown id rendered `受管设备不存在`.
- `/settings` rendered only global sections with the device-connection notice and
  a `/managed-devices` link, while `.../settings` for device B prefilled its host,
  name and poll interval.
- At 390x844 the directory collapsed to one column with wrapped actions, no
  horizontal overflow, and the selector capped at 120 px.

No backend command was run because no backend file changed. Compose, Caddy and
GHCR verification remain unavailable without a container engine.

### Remaining work after RV-012

- **RV-013:** delivered. See
  [RV-013 implementation status](#rv-013-implementation-status). The
  legacy-single-device to multi-device transition now has an explicit
  single-device export, rehearsed backup/restore/rollback evidence, and an
  operator acceptance matrix.
- **RV-014:** delivered. See
  [RV-014 implementation status](#rv-014-implementation-status). The unscoped
  `/ws` stream, the singleton publisher and the durable legacy designation are
  gone, and `/ws/v2` is the only realtime endpoint. The `/`, `/devices` and
  `/traffic` redirects are intentionally retained under the RV-014 acceptance
  rules: they are URL compatibility that resolves to a canonical device route or
  to `/managed-devices`, not legacy runtime device selection.

## RV-013 implementation status

RV-013 is operational readiness, not new runtime surface: no schema, WebSocket,
frontend, Workspace or Topology change. It closes the one production gap in the
transition path and proves the rest against real files.

### Legacy export selection

`db export-legacy` now takes an explicit device. The selection rules:

| Source state | `--router` omitted | `--router DEVICE_ID` |
| --- | --- | --- |
| `user_version` below 4 | Unscoped projection, unchanged | Rejected: `--router requires schema version 4 or newer` |
| No routers | Unscoped projection | `unknown router identity for legacy export: {id}` |
| Exactly one router | That router is selected | Must match its `internal_uuid` |
| More than one router | Rejected: `found {count} router identities; pass --router DEVICE_ID to export exactly one` | The matching router, or the unknown-identity error |

Error contract: a router identity must be 1 to 64 bytes
(`legacy export router identity must be 1..=64 bytes`); `--router` without a
value, empty, oversized or repeated is rejected by the CLI
(`--router requires a value`, `--router must be 1..=64 bytes`,
`--router may only be specified once`); and `--router` with any command other
than `export-legacy` fails with `--router is only valid for db export-legacy`.

Exact samples, minute rollups, their `routerview_traffic_quality` rows and, from
schema version 8, `device_overrides` are copied for the selected integer router
ID only. Unscoped `traffic_points` and `traffic_1m` rows are copied only when the
database holds at most one router, so a narrowly selected projection never
merges another device's history. Versions 4 through 7 keep one global override
table; a multi-router export from them omits overrides rather than attributing
them to the selected device. The export metadata records `source_router_id` for
the selected device and a `projection_notice` whenever unscoped rows were
excluded.

### Rehearsed upgrade and rollback evidence

`db::legacy_import_tests::rv013_legacy_upgrade_backup_restore_and_failed_upgrade_rehearsal`
runs the production functions against temporary files:

1. A v7 fixture is created on disk and switched to WAL with
   `wal_autocheckpoint=0`; a `backup_marker` row stays uncheckpointed.
2. `backup_database` produces a v7 snapshot that contains the marker, and the
   source file remains v7.
3. `restore_database` puts the snapshot into a new file and `migrate_database`
   takes it from 7 to 8 with a verified pre-migration backup.
4. The import binds `managed_import_completion.router_id = 42`, marks 42
   `managed` and 43 `history_only`, keeps sample 101, rollup 202, gap 303,
   counter checkpoints, interface 77 and every integer/public ID unchanged,
   assigns the lowercase MAC override to router 42 only, keeps `db-user` at
   revision 9, and leaves only the canonical
   `device_password_slot("opaque/router:legacy")` secret, which decrypts to the
   original password.
5. Re-running `migrate_database` reports `from_version = 8`, no backup, and
   unchanged table counts.
6. `ConfigStore::load` plus two startup `list_managed_runtime_devices` calls
   return exactly one runtime device bound to router 42 with the decrypted
   password and monotonic generations; router 43 is never activated.
7. A restore into a separate file plus `migrate_database` under the wrong key
   fails, keeps `user_version = 7`, and leaves the table snapshot byte-identical.
8. `SecretCipher::from_file` on a missing path fails instead of minting a key.
9. A restore over that failed database keeps a pre-restore recovery backup equal
   to the v7 snapshot, `verify_key` counts one secret with the matching key, the
   wrong key fails, and the restored file still migrates to v8.
10. None of the backup or migrated files contains the plaintext credential.

`db::scoped_config_tests::restart_of_a_two_device_database_does_not_reimport_legacy_state`
registers two devices on a real file, reopens it through
`TrafficDb::open_for_bootstrap`, loads service configuration with
`legacy_connection_intent`, a different host and a non-empty password, and shows
the same two devices, their own decrypted passwords, and the original
empty-import completion row with no third or reactivated device.

### Evidence limits

Automated: the data path above, export selection and its error contract, the
restart contract, and the full workspace test suite.

Not executed in this environment, and therefore an external deployment gate:
Docker/Compose configuration and container health, Caddy TLS and proxy routing,
every browser interaction, live RouterOS polling and exact sampling, and
starting the previous production binary on a restored database. A data restore
with the current binary is verified; previous-binary execution is not.
`docs/release-acceptance.md` records the matrix and the rollout procedure.

### RV-013 acceptance

| Requirement | Evidence |
| --- | --- |
| Multi-device legacy export selects one explicit device | `db::maintenance::tests::legacy_export_requires_an_explicit_router_and_filters_one_device` |
| Single-device export behavior is unchanged | `db::maintenance::tests::legacy_export_filters_sensitive_config_and_writes_verified_manifest`, `db::maintenance::tests::legacy_export_records_the_actual_source_schema_version` |
| CLI parses and bounds `--router` and rejects it elsewhere | `tests::database_cli_parses_export_router_option` |
| Online backup captures uncheckpointed WAL state | rehearsal steps 1-3 |
| Upgrade preserves traffic, identities, overrides and credentials | rehearsal step 4, `db::legacy_import_tests::atomic_import_preserves_all_traffic_and_binds_config_secret_mac_once` |
| Repeat migration is a no-op | rehearsal step 5 |
| Startup activates only imported managed devices | rehearsal step 6, `db::scoped_config_tests::restart_of_a_two_device_database_does_not_reimport_legacy_state` |
| Failed upgrade rolls back completely and silently | rehearsal steps 7-8, `db::legacy_import_tests::every_import_failure_restores_complete_schema_and_data` |
| Restore preserves a recoverable copy and stays upgradable | rehearsal steps 8-10 |
| Backup artifact contract, consistency and verification are documented | `docs/operations.md` `## Database backup and restore` |
| Rollback rules and stop triggers are documented | `docs/operations.md` `### Rollback rules`, `### Stop and rollback triggers` |
| Release acceptance matrix and rollout exist | `docs/release-acceptance.md` |

## RV-014 implementation status

RV-014 is the cutover, not new surface: no Workspace, Site, Topology, aggregate
cross-device dashboard, schema migration or version bump is introduced.

### Removed runtime paths

| Removed | Replacement or reason |
| --- | --- |
| `GET /ws` route, `ws::session` module, its `run_session`, `WsProtocol` selector and `ws_upgrade` handler | `/ws/v2` is the only upgrade handler; `/ws` hits the JSON 404 fallback |
| `AppState::broadcast_tx`, `ws::protocol::ServerMessage`, the coordinator/worker broadcast sender and `DeviceRuntimeSpec::legacy_publish` | Every device publishes only into its own `SnapshotCache` entry and v2 broadcast buffer |
| `CachedDeviceSnapshot.legacy`, `.sequence`, `SnapshotCache::next_sequence` and `read_legacy` | The per-device `stream_sequence` cursor is the only retained sequence |
| `ensure_legacy_device_designation`, `legacy_device_id`, the `legacy_device_id` config write in `register_managed_device`, and the `ConfigStore::load` backfill call | Registration commits the device, its config and its scoped credential only; existing databases may keep the now-ignored config row |
| `/ws` Caddy matcher, `/ws` development proxy, `/ws` branch of the WebSocket `Origin` check | Caddy and Vite proxy `/ws/v2`; only `/ws/v2` requires the WebSocket `Origin` policy |
| `is_client_data_message` and its unit test | The v2 session handles binary frames inline; `transport.rs` is the shared v2 policy |

### Preserved compatibility

- Schema v8, the atomic legacy import, completion rows, tombstones, historical
  identities, interface/counter identity, exact/estimated bytes, rollups, gaps,
  scoped credentials, `encrypted_secrets` rotation, export selection, and the
  backup/restore/rollback rules are unchanged.
- An existing `legacy_device_id` config row is left in place and ignored; no
  migration rewrites it.
- The `/`, `/devices` and `/traffic` redirects remain URL compatibility only.

### Multi-device startup semantics

`main` loads `list_managed_runtime_devices(true, ...)`, maps every row through
`DeviceRuntimeSpec::from_device_config`, and reconciles each spec with
`CoordinatorControl::upsert_device`. Only `management_state='managed'` rows with
a configuration row are returned; `history_only`, tombstones and configuration-
less sources are never scheduled. Each worker owns its adapter, reconnect state,
counters, snapshot diff, readiness and device-scoped publication.

### Test evidence

| Requirement | Evidence |
| --- | --- |
| `/ws` is gone and v2 still works | `router::tests::legacy_ws_route_is_not_available` |
| An override publishes only to its own device's v2 subscription | `router::tests::terminal_override_publishes_only_the_scoped_device_snapshot` |
| Startup activates every eligible configured device and skips a configured `history_only` source | `poller::coordinator::tests::startup_activates_every_configured_managed_device` |
| Deletion, replacement and lag recovery stay device-scoped | `router::tests::v2_deletion_evicts_the_subscription_and_preserves_b`, `ws::session_v2::tests::device_deleted_clears_subscription_and_late_events_are_ignored`, `ws::session_v2::tests::device_lag_recovery_after_replacement_emits_reset_then_snapshot`, `poller::coordinator::tests::deletion_evicts_only_the_deleted_devices_stream` |
| Fenced observations never republish an evicted snapshot | `poller::coordinator::tests::observation_blocked_before_the_sample_transaction_is_fenced`, `poller::coordinator::tests::publish_hook_after_tombstone_discards_cache_and_readiness` |
| Two devices keep independent scoped secrets and no reimport | `db::scoped_config_tests::second_registration_keeps_scoped_secrets`, `db::scoped_config_tests::restart_of_a_two_device_database_does_not_reimport_legacy_state` |
| Upgrade, backup, restore and failed-upgrade rollback still hold | `db::legacy_import_tests::rv013_legacy_upgrade_backup_restore_and_failed_upgrade_rehearsal` |
| Tombstoning retires the owner and clears scoped state | `db::scoped_config_tests::tombstone_retires_the_owner_and_clears_scoped_state` |

Earlier status sections of this ADR cite test names that were retired together
with the stream: `terminal_override_broadcasts_only_for_the_legacy_publisher`,
`v2_messages_never_reach_the_legacy_broadcast`,
`non_legacy_worker_polls_without_emitting_or_publishing_legacy`,
`only_the_designated_worker_contributes_to_the_legacy_view`,
`non_legacy_devices_never_reach_the_legacy_snapshot`,
`legacy_view_still_uses_only_the_designated_snapshot`,
`legacy_designation_backfills_exactly_one_existing_device`,
`imported_owner_is_the_legacy_device_without_a_config_key` and the
legacy-designation assertions in the registration, restart and import tests.

### Verification

`cargo fmt --all --check`, `cargo clippy --workspace --all-targets
--all-features --locked -- -D warnings`, `cargo test --workspace --all-targets
--all-features --locked` (362 passed), `cargo build --workspace --all-targets
--all-features --locked`, `pnpm --dir frontend typecheck`, `pnpm --dir frontend
test --run` (283 passed) and `pnpm --dir frontend build` (bundle budget passed:
JavaScript 899.84 kB / 900.00 kB, CSS 356.62 kB / 375.00 kB) all passed. The
production-backend smoke recorded in `docs/release-acceptance.md` additionally
proved `/ws` 404, anonymous `/ws/v2` 401, authenticated `/ws/v2` 101, two
independent devices, restart persistence and scoped deletion against a real
binary, database and key file.

### Evidence limits

Docker/Compose, Caddy TLS and proxy routing, browser interaction, live RouterOS
polling, and starting the previous production binary on a restored database were
not executed here: `docker`, `caddy` and browser binaries are absent and no
router is reachable. Frame-level WebSocket behavior was exercised by the Rust
in-process suites, not by the external smoke, because Node 24's global
`WebSocket` cannot set the session cookie or `Origin`. Those remain external
deployment gates.

## Verification of the original RV-002 ADR

The RV-002 delivery was documentation-only. Source paths/symbols and behavior
were inspected at the stated baseline; alternatives, schema/routes/protocols,
issue gates and acceptance tests below were design requirements, not executed tests.
No application, migration, deployment, UI or multi-device scenario was exercised
for this ADR. Documentation validation checks local links, section/issue coverage
and dependency order, and runs `git diff --check`; production test suites are
intentionally not required for this non-executable change.
