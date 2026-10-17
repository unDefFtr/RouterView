# Device-scoped WebSocket v2 protocol

`/ws/v2` is an additive, explicit-subscription stream. It carries state for one
selected managed device or the one host-level service probe stream. The bundled
frontend now uses it through `frontend/src/stores/websocket.ts`. The legacy
unscoped `/ws` stream is unchanged and remains available for existing clients;
its removal is RV-014.

## Endpoint, authentication, and transport

- Route: `GET /ws/v2` on the backend, proxied by Caddy under the same
  `/ws`-style WebSocket handler.
- Authentication: the same session cookie as every protected route. The upgrade
  requires an active session and the exact configured `Origin`, identical to
  `/ws`; no cookie is `401`, a wrong `Origin` is `403`.
- Connection accounting: the existing global (64), per-session (4) and per-source
  (16) WebSocket limits apply. An upgrade beyond a limit returns `429`.
- Frame bounds: 4 KiB maximum client frame and 4 KiB maximum client message. A
  larger message ends that connection without affecting other sessions.
- Frames are single JSON objects in WebSocket text frames. A binary client frame
  closes the socket with code `1008` and reason
  `binary client messages are not supported`.
- An unknown or malformed text command is answered with a `protocol` error and
  the socket stays usable. The server never sends a device or service state
  frame before an explicit subscribe.
- Session revalidation runs every 30 seconds; a revoked or expired session
  closes the socket with code `1008`.
- Graceful process shutdown closes the socket with code `1001`.

## Client messages

```json
{"type":"subscribe","device_id":"<opaque-device-id>","subscription_id":"<fresh-token>"}
{"type":"unsubscribe"}
{"type":"subscribe_service","subscription_id":"<fresh-token>"}
{"type":"unsubscribe_service"}
```

Rules:

- One connection has at most one active device subscription and at most one
  active service subscription.
- A successful `subscribe` replaces the previous subscription of the same scope.
  A rejected subscribe leaves the previous subscription untouched.
- `subscription_id` is required, 1..=128 bytes, and may contain only ASCII
  alphanumerics plus `-`, `_`, `.`, `:`. Reusing the token of the currently
  active subscription of the same scope is rejected with
  `subscription_id_reused`; every selection must use a fresh token.
- `device_id` is opaque, 1..=64 bytes, and is never defaulted to the first,
  current, most recent, or legacy device.
- `unsubscribe` and `unsubscribe_service` are idempotent. They clear the scope
  and reply with `unsubscribed`; `subscription_id` is included only when a
  subscription was active.
- Commands are parsed and processed sequentially. There is no client command
  queue and no wildcard or multi-device fan-out.

## Device server messages

Every device state frame carries `device_id`, the active `subscription_id`, a
`runtime_generation`, and a per-device/per-generation `sequence`. Device payloads
never contain the host-level probe results (`latency_probes`) or the probe
stability window (`stability`); those belong to the service stream.

```json
{
  "type": "snapshot",
  "device_id": "dev-a",
  "subscription_id": "tok-1",
  "runtime_generation": 3,
  "sequence": 12,
  "data": {
    "system": {}, "gateway": {}, "interfaces": {}, "isp": {},
    "traffic": {"points": []}, "wifi": {},
    "interface_statuses": [], "timestamp": "2026-10-17T00:00:00Z",
    "wans": [], "wans_isp": [], "wan_traffic_points": []
  }
}
```

```json
{
  "type": "update",
  "device_id": "dev-a",
  "subscription_id": "tok-1",
  "runtime_generation": 3,
  "sequence": 13,
  "data": {
    "system": null, "gateway": null, "interfaces": null, "isp": null,
    "traffic": null, "wifi": null, "interface_statuses": null,
    "timestamp": "2026-10-17T00:00:05Z",
    "wans": null, "wans_isp": null, "wan_traffic_points": null
  }
}
```

```json
{"type":"connection_status","device_id":"dev-a","subscription_id":"tok-1",
 "runtime_generation":3,"sequence":14,"connected":false,"last_poll":null}
```

```json
{"type":"reset","device_id":"dev-a","subscription_id":"tok-1",
 "runtime_generation":3,"sequence":15,"reason":"runtime_replaced"}
```

```json
{"type":"device_deleted","device_id":"dev-a","subscription_id":"tok-1",
 "runtime_generation":4,"sequence":16}
```

`reset.reason` is `runtime_replaced` or `lag`. A reset describes the generation
being ended, and its `runtime_generation` is that ending generation. The
following new-generation snapshot starts a new sequence series.

`device_deleted` ends the subscription: the server clears the subscription and
all device state before any new subscribe. A frame already queued from the old
subscription can only be interpreted with the old `subscription_id`.

## Service server messages

The service stream carries no device identity. It is one global stream and is
never multiplied per device or embedded in a device payload.

```json
{
  "type": "service_snapshot",
  "service": "probes",
  "subscription_id": "svc-1",
  "sequence": 7,
  "data": {
    "latency_probes": [],
    "stability": {"online_rate": 100.0, "segments": [], "window_minutes": 30},
    "timestamp": "2026-10-17T00:00:00Z"
  }
}
```

```json
{"type":"service_update","service":"probes","subscription_id":"svc-1",
 "sequence":8,"data":{"latency_probes":[],"stability":{},
 "timestamp":"2026-10-17T00:00:30Z"}}
```

A subscription with no probe cycle yet receives an empty `service_snapshot` at
sequence `0`. A lagging service subscriber recovers from the same global
baseline and receives `service_snapshot`, never a device snapshot.

## Acknowledgements and errors

```json
{"type":"unsubscribed","scope":"device","subscription_id":"tok-1"}
{"type":"unsubscribed","scope":"service","subscription_id":"svc-1"}
{"type":"error","scope":"device","device_id":"dev-x","subscription_id":"tok-x",
 "code":"unknown_device","status":404,"message":"unknown managed device"}
{"type":"error","scope":"service","service":"probes","subscription_id":"svc-x",
 "code":"invalid_subscription_id","status":400,
 "message":"subscription_id must be 1-128 characters from [A-Za-z0-9._:-]"}
{"type":"error","scope":"protocol","code":"invalid_command","status":400,
 "message":"client message is not a valid v2 command"}
```

Errors carry no generation or sequence. `device_id`, `subscription_id`, and
`service` are omitted when not known. Messages are fixed safe strings; SQL
errors, I/O errors, and credentials never appear in a frame.

## Admission and error codes

Admission is resolved under the same per-device apply gate the REST API and the
deletion path use, using the same lifecycle distinction as the scoped APIs.

| Condition | `code` | `status` |
| --- | --- | --- |
| Missing, empty, or oversized `device_id` | `invalid_device_id` | 400 |
| Missing `subscription_id` | `missing_subscription_id` | 400 |
| Invalid token characters or length | `invalid_subscription_id` | 400 |
| Active token reused | `subscription_id_reused` | 409 |
| Identity not present in `routers` | `unknown_device` | 404 |
| `management_state='deleted'` or `deleted_at_ms` set | `device_deleted` | 410 |
| `history_only` or another non-managed state | `not_managed` | 409 |
| Database or apply-gate failure | `subscription_unavailable` | 503 |
| Device broadcast closed unexpectedly | `device_stream_closed` | 503 |
| Service broadcast closed unexpectedly | `service_stream_closed` | 503 |

## Sequence, generation, and cursor rules

- Each device has one bounded broadcast stream (capacity 64) and one
  per-device/per-generation `sequence`: 1, 2, 3, ... for emitted state frames.
  A cache-only publication consumes no sequence.
- On generation replacement the server emits `reset` for the old generation
  (sequence = old last + 1), clears the cached snapshot, and the next state
  publication forces a full `snapshot`. If the durable generation advances, the
  new generation starts at sequence 1; an equal-generation runtime replacement
  keeps the sequence monotonic.
- A subscription baseline is `(runtime_generation, sequence, optional snapshot)`
  captured atomically with receiver registration. Without a cached snapshot the
  server sends `connection_status` at the baseline sequence instead. A device
  that has never published has baseline sequence 0; its first emitted frame is
  sequence 1.
- Client rules:
  - Ignore events with a lower generation; accept `reset` and `snapshot` for the
    current or a newer generation.
  - Never apply `update` unless its generation equals the current generation, a
    snapshot for that generation has been applied, and `sequence > cursor`.
  - `snapshot` is authoritative and replaces state and cursor, except an older
    same-generation snapshot arriving after a newer one, which is dropped.
  - Apply `connection_status` only for the current generation and only when
    `sequence > cursor`.
  - Clear the subscription and all device state on `device_deleted`.

## Recovery behavior

- **Lag:** recover only the subscribed device from its current cache entry. If
  the device was deleted, emit `device_deleted`; if the generation advanced,
  emit `reset` (reason `lag`) then a fresh snapshot or status; otherwise emit a
  fresh snapshot or status. The legacy view is never used for recovery.
- **Service lag:** recover from the single service realtime baseline and emit
  `service_snapshot`.
- **Replacement:** the coordinator ends the replaced generation with a reset
  before the old worker stops, so a stale publication cannot recreate a
  snapshot.
- **Deletion:** the durable tombstone and the realtime eviction commit under the
  device apply gate before the worker is stopped. A failed drain still leaves
  the device tombstoned and its stream evicted.
- **Reconnect:** every new connection starts a new session with no
  subscriptions and receives a fresh baseline only after subscribing.

## Compatibility

- `/ws` is unchanged for legacy clients but is no longer the bundled
  frontend's stream, and it is still fed only by the durable legacy publisher
  (`legacy_device_id`). A v2 publication never reaches the unscoped broadcast.
- `/ws/v2` is additive for explicit subscribers. There is no wildcard
  subscription, no multi-device fan-out, and no v1/v2 translation.
- `/ws` removal is RV-014.

## Implementation map

- `backend/src/ws/protocol_v2.rs` - wire types, token validation, borrow-only
  payload views.
- `backend/src/ws/session_v2.rs` - commands, subscription state, cursor rules,
  lag recovery, service stream.
- `backend/src/ws/transport.rs` - shutdown notification, bounded sends, close
  frames, client data-message policy shared with the legacy session.
- `backend/src/poller/snapshot_cache.rs` - per-device baseline, sequence,
  replacement reset, tombstone eviction, bounded event fan-out.
- `backend/src/poller/services.rs` - single `ServiceRealtime` baseline for probe
  results.
- `backend/src/ws/handler.rs`, `backend/src/router.rs`, `backend/src/auth.rs` -
  shared connection permit, route, and exact `Origin`/session enforcement.
- `frontend/src/stores/websocket.ts` - one transport socket, at most one device
  plus one service subscription, a fresh token per selection or reconnect, and
  the generation/sequence cursor rules above.
- `frontend/src/stores/deviceRegistry.ts` - managed directory and the explicit
  `DeviceId | null` selection.
- `frontend/src/stores/dashboard.ts` - device-keyed dashboard records with
  explicit `apply*` writes and read-only active selectors.
