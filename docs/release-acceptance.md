# RouterView Release Acceptance

This document is the release gate for the multi-device RouterView line. It maps
each operational scenario to automated evidence, to a browser check, and to a
live RouterOS check, and it lists the rollout and rollback procedure an operator
must follow. `docs/operations.md` remains the source of truth for commands,
backup artifacts, restore, migration, and rollback rules.

Validate a release in this order: automated evidence first, then a browser pass
against a disposable stack, then live RouterOS against a disposable stack, and
only then the production rollout.

## Acceptance matrix

| Scenario | Automated evidence | Browser verification | Live RouterOS |
| --- | --- | --- | --- |
| 1. Fresh install with zero managed devices | `db::legacy_import_tests::empty_import_and_override_placeholder_are_durable_without_env_inheritance`, `db::scoped_config_tests::registration_allocates_identity_config_and_secret_atomically`, `router::tests::offline_registration_reports_degraded_readiness_and_survives_listing` | First-run setup, login, empty device directory with an Add Device action, explicit unavailable state on `/` and `/traffic` | Not required |
| 2. Existing single-device installation upgrade | `db::legacy_import_tests::rv013_legacy_upgrade_backup_restore_and_failed_upgrade_rehearsal`, `db::legacy_import_tests::every_import_failure_restores_complete_schema_and_data`, `db::legacy_import_tests::atomic_import_preserves_all_traffic_and_binds_config_secret_mac_once` | Login after upgrade, device directory shows the imported device, scoped history and terminals match pre-upgrade totals | One real device polls and produces an exact sample |
| 3. Existing multi-device installation restart | `db::scoped_config_tests::restart_of_a_two_device_database_does_not_reimport_legacy_state`, `db::scoped_config_tests::second_registration_keeps_scoped_secrets` | Restart the stack, confirm the same two devices, per-device settings, and no third device | Both routers keep their own credential and poll independently |
| 4. One managed device offline, another online | `router::tests::service_readiness_ignores_device_inventory_and_offline_state`, `poller::coordinator::tests::devices_keep_independent_counters_and_readiness`, `router::tests::offline_registration_reports_degraded_readiness_and_survives_listing` | `/api/ready` stays 200; the offline device shows `degraded`, the online device keeps updating | Power off or block one router, confirm the other keeps sampling |
| 5. Device deletion with preserved history | `db::traffic_v4::tests::tombstone_retires_live_state_and_keeps_history_readable`, `router::tests::deletion_contract_is_terminal_and_idempotent`, `poller::coordinator::tests::tombstoned_device_is_never_restarted_from_a_stale_spec`, `poller::coordinator::tests::deletion_evicts_only_the_deleted_devices_stream` | Delete a device, confirm the directory shows the tombstone, scoped history still loads, connection settings return 410 | Not required |
| 6. History-only source remains read-only | `router::tests::traffic_history_requires_and_isolates_explicit_router_scope`, `router::tests::terminal_overrides_require_scope_and_isolate_same_mac`, `router::tests::v2_subscription_rejects_missing_unknown_deleted_and_history_only` | Open a `history_only` route: history renders, realtime, terminals and connection settings are refused | Not required |
| 7. Login, logout, and session recovery | `auth::tests::csrf_requires_one_matching_header_and_cookie`, `auth::tests::login_failures_back_off_and_remain_bounded`, `router::tests::managed_routes_enforce_authentication_origin_csrf_and_roles`, `router::tests::terminal_routes_enforce_authentication_origin_csrf_and_roles`, `router::tests::v2_revoked_session_closes_the_socket` | Log in, reload, revoke the session elsewhere, log out; confirm redirect, CSRF rejection and backoff text | Not required |
| 8. `/ws/v2` only; legacy `/ws` retired | `router::tests::legacy_ws_route_is_not_available`, `router::tests::terminal_override_publishes_only_the_scoped_device_snapshot`, `router::tests::v2_requires_authentication_and_exact_origin`, `router::tests::v2_subscription_rejects_missing_unknown_deleted_and_history_only`, `router::tests::v2_device_and_service_streams_are_independent`, `ws::session_v2::tests::device_deleted_clears_subscription_and_late_events_are_ignored`, `ws::session_v2::tests::device_lag_recovery_after_replacement_emits_reset_then_snapshot`, `poller::coordinator::tests::startup_activates_every_configured_managed_device` | `/ws/v2` updates the scoped dashboard and an override reaches only its own device; `/ws` fails with 404 | Realtime traffic reaches `/ws/v2` only |
| 9. Caddy/Compose routing and environment configuration | Static: `deploy/Caddyfile`, `compose.yaml`, and the environment validation below | HTTPS frontend, `/api/*` and `/ws/v2` proxied by Caddy, no backend host port | Not required |

Browser verification and the live RouterOS checks are operator actions in this
matrix; the automated evidence column is what CI can prove.

## MVP cutover acceptance checklist

The three states below are strictly separated. A check is only listed under a
state after it actually ran in that form; nothing is promoted by inference.

### Implementation complete

- Removed the unscoped `/ws` route, its session module, the `WsProtocol`
  selector, and the singleton publisher path (`AppState::broadcast_tx`, the
  coordinator and worker broadcast sender, `ServerMessage`, and the cache's
  `read_legacy`/`legacy`/`sequence` machinery).
- Removed the durable first-device legacy designation
  (`ensure_legacy_device_designation`, `legacy_device_id`, and the
  `legacy_device_id` config write in registration).
- `/ws/v2` is the only realtime endpoint; `/ws` returns the JSON 404 fallback,
  and only `/ws/v2` receives the WebSocket `Origin` check.
- Every eligible managed device (managed state plus a configuration row) is
  scheduled at startup; `history_only`, tombstoned and configuration-less
  sources never are.
- Device-scoped REST, terminal overrides, scoped history and the device-keyed
  frontend state are unchanged; a terminal override publishes only to that
  device's own v2 subscription.
- `/`, `/devices` and `/traffic` convenience redirects are retained as URL
  compatibility only, with the existing one-device/zero-or-many rules.
- Schema v8, the atomic import, tombstones, scoped credentials, export
  selection, backup/restore and key rotation are untouched; no migration or
  version bump is introduced.

### Laboratory verified

Commands run on branch `feat/rv-014-integrated-cutover` with Rust 1.91.1 and
Node 24.18.0 / pnpm 10.28.0 (the repository pins Node 24.4.0 and pnpm 10.24.0;
the local toolchain is newer in both cases, and `pnpm install
--frozen-lockfile` reported the lockfile up to date).

- `cargo fmt --all --check` - clean.
- `cargo clippy --workspace --all-targets --all-features --locked -- -D
  warnings` - clean.
- `cargo test --workspace --all-targets --all-features --locked` - 362 passed,
  0 failed.
- `cargo build --workspace --all-targets --all-features --locked` - clean.
- `pnpm --dir frontend typecheck` - clean.
- `pnpm --dir frontend test --run` - 283 passed in 33 files, 0 failed.
- `pnpm --dir frontend build` - clean, bundle budget passed:
  JavaScript 899.84 kB / 900.00 kB (gzip 304.42 kB / 310.00 kB), largest raw
  `trafficScope` 466.67 kB / 500.00 kB, largest gzip 156.55 kB / 170.00 kB; CSS
  356.62 kB / 375.00 kB (gzip 144.50 kB / 160.00 kB).
- Focused checks: `router::tests::legacy_ws_route_is_not_available`,
  `router::tests::terminal_override_publishes_only_the_scoped_device_snapshot`,
  `poller::coordinator::tests::startup_activates_every_configured_managed_device`,
  `db::legacy_import_tests::rv013_legacy_upgrade_backup_restore_and_failed_upgrade_rehearsal`,
  and
  `db::scoped_config_tests::restart_of_a_two_device_database_does_not_reimport_legacy_state`
  all passed.
- Production-backend smoke against the built debug binary, a throwaway
  directory, master key file and ports (no Compose, no Caddy): `/api/health`
  200; loopback setup token issued; setup 201 with session and CSRF cookies;
  `/api/ready` 200 and an empty device list before registration; two
  registrations at unreachable RFC 5737 addresses returned 201 with distinct
  ids, both listed, both readiness `degraded`, `/api/ready` still 200; `/ws`
  upgrade 404; anonymous `/ws/v2` upgrade 401; authenticated `/ws/v2` upgrade
  101; a restart on the same database and key kept both ids and readiness 200
  with no third device; `DELETE` of the first device returned 204 with the
  second still managed and the deleted configuration endpoint returning 410.
- WebSocket frame execution was verified only by the Rust in-process suites
  (`router::tests::v2_*`, `ws::session_v2::tests::*`): Node 24's global
  `WebSocket` cannot set the session cookie or the `Origin` header, so the
  external smoke only exercised the HTTP upgrade handshake.
- Migration, backup and restore behavior is covered by the RV-013 in-process
  rehearsal (real files, real WAL state, real failed-upgrade rollback), which
  passed unchanged after this cutover.

### Production validated

None of the following ran in this environment, and none may be claimed until it
does:

- Compose, Caddy, TLS and container hardening: `docker` and `caddy` are not
  installed here, so `docker compose --env-file .env.compose.example config
  --quiet`, `caddy validate`, `caddy fmt`, healthchecks, the read-only root
  filesystem, capability set, and `TRUSTED_PROXY_CIDRS` behavior all remain an
  operator gate.
- Browser verification of the whole matrix: no browser binary is available in
  this environment, so the RV-012 browser pass stays the reference evidence and
  must be repeated for this release.
- Live RouterOS: no router is reachable, so real polling, counter resets and
  per-device credentials remain an operator gate.
- Previous-binary rollback: restoring with the current binary is verified;
  starting the previous release on a restored database is still a
  rehearsal-gated production step under the R0/R1/R2 rules.

## Rollout procedure

1. Record the running release: `docker compose config --images`, the backend
   `db check` output (`user_version`, migration state), and the frontend bundle
   version.
2. Create the backup artifact set from `docs/operations.md`: database plus
   `.sha256` manifest, the matching master key copied to a separate private
   location, `.env` without plaintext credentials, the exact `COMPOSE_FILE`
   overlays, the OIDC client secret and CA files, and the recorded image list.
3. Verify the copy, not the original: `sha256sum -c` on the manifest and
   `db check --path` on the copied database.
4. Rehearse the restore on a disposable path or project: `db restore`,
   `db migrate`, `db check`, `keys verify`, then start it and log in.
5. Quiesce: `docker compose stop caddy backend`. The daemon holds the lifetime
   writer lock, so every writer command below runs as a one-shot container.
6. Deploy the matched backend and Caddy/frontend release together.
7. Run `db migrate` and observe it: it must report the expected
   `migrated_from`/`migrated_to`, and the pre-migration backup must exist.
8. Confirm `db check`, `keys verify`, `/api/health`, `/api/ready`, and the
   managed-device directory. Confirm the imported device identity is the
   expected one and the history totals match the pre-upgrade record.
9. Verify one real device end to end before enabling the rest: scoped history,
   realtime updates, terminal overrides, and a fresh exact sample.
10. Apply the stop and rollback triggers from `docs/operations.md`
    (`## Stop and rollback triggers`). If none fire, keep the pre-upgrade artifact
    set offline until the retention window has rolled over.

## Evidence status

Automated evidence in this document is executed by
`cargo test --workspace --all-targets --all-features --locked`.

The data path is verified, not assumed. For RV-013 the following ran against
real files with real filesystem and SQLite behavior:

- an online backup of a v7 database whose committed frames were still only in
  the WAL, restored from the snapshot and migrated to v8;
- a failed upgrade under the wrong master key that left the v7 file
  byte-identical, followed by a restore that preserved a recovery copy and by a
  successful retry with the matching key;
- a missing master key file that failed closed instead of generating a new key;
- a restart of a two-device database that kept both scoped credentials and did
  not create or reactivate a device.

Still unverified by automation, and therefore an external deployment gate:

- Docker, Compose, Caddy and browser execution: the RV-013 environment has no
  `docker` or `caddy` binary, so `docker compose --env-file .env.compose.example
  config --quiet`, `caddy validate --config deploy/Caddyfile --adapter caddyfile`,
  container health, TLS, proxy routing, and every browser column above remain
  operator checks.
- Live RouterOS: no router is reachable from the RV-013 environment, so exact
  sampling, counter resets, and per-device credentials against real hardware
  remain an operator check.
- Previous-release execution: restoring a database with the current binary is
  verified, but starting the previous production binary on the restored
  database was not executed. Rule R0/R2 in `docs/operations.md` describes the
  procedure; treat the first production rollback as a rehearsal-gated step.
