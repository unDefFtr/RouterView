# Workspace frontend (RV-019, RV-022)

Nexora's Workspace foundation uses the existing RouterView frontend and schema
v10 APIs. It adds organizational navigation and the Workspace-scoped topology
canvas, not a second copy of device monitoring/configuration state. The current
product branding, device selector, sidebar, and legacy Settings UI remain
transitional.

## Navigation

| URL | Behavior |
| --- | --- |
| `/workspaces` | Always the Workspace Directory. Zero Workspaces show the create/empty state, one is listed normally for explicit entry, and several require explicit selection. No count-based redirect exists. |
| `/workspaces?directory=1` | Backward-compatible directory URL with the same behavior as `/workspaces`. Workspace shells and recovery screens link here. |
| `/workspaces/:workspaceId` | Redirects to that exact Workspace's `/topology` URL. |
| `/workspaces/:workspaceId/topology` | SVG topology canvas; `?asset=` selects an asset on the loaded page. |
| `/workspaces/:workspaceId/devices` | Managed members, readiness where available, refresh, paginated load-more, device links, and administrator movement controls. |
| `/workspaces/:workspaceId/settings` | Basic metadata, revision-aware editing, and eligible empty-Workspace deletion; read-only for viewers. |
| `/managed-devices/new?workspace=:workspaceId` | Existing registration form with the explicit destination preselected. |

Workspace entry is always an explicit user action: opening a directory row,
selecting a Workspace after creation, or following a URL that names one. The
frontend never redirects from `/workspaces` merely because the directory
contains one row. `?directory=1` remains accepted so existing links and the
Workspace shell's directory action keep working; it changes no behavior beyond
being a valid directory URL.

The URL supplies Workspace identity. No default marker is exposed or invented.
A missing/deleted ID never selects another Workspace, even if only one remains.
Resolution failure offers retry or a directory link. Deleting the open
Workspace leaves its URL in a deleted state rather than silently entering
another Workspace. After a fresh session/reload, an absent ID can only be
classified as unknown, not distinguished from a previously deleted ID.

Direct links retain their destination through login. Refresh restores the
URL's Workspace; browser back/forward resolves each destination independently.
Authentication and global administrator authorization are unchanged. Viewers
can browse directory, members, and metadata, but cannot create, edit, delete,
move, or register devices. The backend remains the authorization authority.

## Directory and membership

Administrators can create a Workspace using the directory's inline form and
enter it immediately. Creation and metadata forms validate 1-64 code points for
names after Rust-compatible Unicode `White_Space` edge trimming, and 0-500 code
points for descriptions without trimming because the backend stores them
verbatim. The frontend helper uses the Unicode `White_Space` property, not
ECMAScript `trim`, so U+0085 is removed while U+FEFF is preserved as a real
code point. Neither form uses UTF-16-based HTML `maxlength`, and backend
validation remains authoritative.

A delayed create response is applied only while its deletion tombstone is still
absent. If a directory read or metadata response settled first, that newer
entry is kept instead of being overwritten by the older create payload. An
unapplied create result never selects the deleted Workspace; the directory
reports the concurrent deletion instead.

A creation that is still pending when the directory starts leaving may commit
on the server, and the registry keeps that result for the current session. The
completion handler does not push a route when a departure was attempted during
the create request; the newer navigation remains authoritative. If that
departure is cancelled, the directory is still mounted and lists the created
Workspace, so the result is discoverable without replaying the stale push.
Success, failure and busy-state effects are also gated by the mounted view and
authentication session; a response from an unmounted view or replaced session
cannot update the interface.

Directory reads are view-owned. A leave attempt does not abort the active read:
the request is cancelled only when the component actually unmounts, when the
authentication session changes, or when a committed query update starts its
replacement read. A cancelled departure therefore settles into loaded data,
loading feedback, an error with retry, or the legitimate empty state instead of
a permanently idle blank directory. Directory and membership views have
loading, empty, failure, retry, and refresh states. Workspace shells show the
name, description, member count, and links back to the directory, devices, and
basic metadata.

Member links open the existing canonical device Dashboard, Traffic, Terminals,
or device Settings page. The member directory uses the backend's `next_cursor`
and `has_more`, appends deduplicated results, and displays loaded/total counts.
It does not promise a snapshot-consistent enumeration across requests: other
sessions can move, register, or delete devices. Refresh starts from the first
page. A successful local move invalidates pending pages and refreshes membership
and directory counts; it never changes device credentials or configuration.
Readiness is a device snapshot, not topology or link-health evidence.

Registration without a selection omits `workspace_id` and retains backend
implicit resolution. Explicit IDs are submitted unchanged. The route query is
observed reactively, so a reused registration component follows browser
back/forward and consecutive registration URLs instead of keeping the first
destination. A manual `<select>` choice survives while the query does not
change, and the destination is captured when submission starts rather than
being reread after awaits. An unavailable, empty, null-valued, or repeated
explicit query does not silently become an implicit destination: select another
Workspace or deliberately choose automatic resolution. A directory-read
failure preserves the explicit target and offers retry. Connection testing and
the existing successful registration/device navigation flow remain in place.

## Metadata and API semantics

`frontend/src/api/index.ts` provides typed Workspace summaries/details,
creation and revision-aware updates/deletes, member pages, device moves, and
Workspace-scoped registration through the existing authenticated API client.
It reuses CSRF, cancellation, timeouts, schema errors, session invalidation,
and the shared API error envelope. Required response fields remain required.

- Updates and deletes send `expected_revision`; conflicts are never retried
  automatically. The metadata editor pins the revision of its editing baseline,
  even when background directory metadata refreshes.
- An omitted description preserves it; explicit `description: null` clears it.
  Unchanged fields are omitted. A conflict fetches latest metadata, preserves
  edited fields, and shows the competing values/revision for an explicit next
  save. If that fetch fails, reload is required before saving again.
- Nonempty deletion is blocked locally where known, and backend
  `workspace_not_empty` remains visible when cached counts are stale.
- Registration accepts omitted or null `workspace_id` for backend resolution;
  explicit IDs are not normalized into another identity.
- Managed-device parsing preserves nullable `workspace_id` and `asset_id`.
  Schema v10 returns the persisted asset for a live managed device and null for
  a deleted or history-only identity; the UI invents no asset ID.
- Membership cursors are opaque `wm1:` values. They are forwarded unchanged,
  never decoded or constructed from Device IDs. Previously issued valid cursors
  are not assumed to expire. Server cursor errors are surfaced, not retried with
  a fabricated cursor. Inconsistent pagination metadata and wrong-scope members
  are rejected as malformed responses.

## Topology canvas (RV-022)

`/workspaces/:workspaceId/topology` is the default Workspace destination and
the only topology view. It renders the RV-021 snapshot as an SVG graph in the
route's lazy chunk; no graph or canvas dependency was added. Assets are nodes,
links are colored lines (solid manual, dashed observed, dotted inferred), and
`asset_refs` are dashed "off-page" labels that are readable but not selectable
inventory records. Links to off-page assets stay visible on the current page.

The view consumes `graph_complete`, `links_complete`, `totals`, `page.has_more`,
`page.next_cursor`, `asset_refs` and the page-filtered layout positions
literally. A page is never presented as the whole network: the summary reports
"showing N of M assets", the partial banner states that unloaded assets are not
deletions, and `links_complete=false` reports the returned link count. Next-page
navigation replaces the rendered page rather than accumulating an unbounded
client graph. `asset` selection is store-owned and never calls the device
registry; `?asset=` is synchronized with `router.replace`, and a deep link that
is not on the loaded page is reported rather than fabricated.

Layout is presentation state. Positions absent from the snapshot are
materialized deterministically by sorted `asset_id` on a grid once per
snapshot, then treated as stable presentation positions for that editing
session. Dragging or nudging one node updates only that asset, so an unplaced
neighbour cannot jump because fallback placement was recomputed from a
partially edited layout. A later snapshot, page change or Workspace switch
replaces the materialized set. Full saves include the materialized page
positions and stored off-page positions; they never omit an asset because the
canvas held only partial coordinates.

The first view for an unplaced page uses a deterministic zoom by asset count;
the persisted viewport is restored on later loads. Pan, wheel, and zoom controls
update a workspace-keyed viewport. Layout editing is enabled only for
administrators, only on the first page, and only while the Workspace has at most
500 assets; a larger Workspace is read-only with a visible capacity notice.
Snapshot loading also disables layout mutations and viewport persistence in both
the view and the store. While a snapshot is loading, the store rejects every
user viewport mutation, persistent or not, before assigning it, so pan, wheel,
zoom controls and keyboard shortcuts cannot move the view or mark it dirty.
Only a successfully adopted server snapshot may replace the viewport, and
normal interaction resumes when loading ends. A refresh never starts while
positions are dirty, and a refresh response cannot overwrite positions entered
while it was in flight. Saves are full replacements, debounced, and
revision-checked. A 409 `revision_conflict` never overwrites the newer layout:
the canvas keeps the optimistic positions, stops saving, and offers an explicit
snapshot reload. If a request times out, the connection drops, or a successful
response cannot be decoded, the save may already have reached the server.
The canvas keeps the latest edits and pauses autosave until an authorized user
explicitly retries with the original revision. A failed snapshot read can be
retried on the requested page. A failed conflict reload keeps local changes
and the write block until a server snapshot is adopted. A 404/410 stops
writes and offers the Workspace Directory. A 403 keeps the layout read-only
until the session is refreshed by reloading the page. Capacity and validation
errors offer a fresh snapshot without resubmitting the rejected layout.

Each rendered link is available through one native, accessible link list with a
stable Link ID value. Every option has a distinct accessible name built from the
source and target asset names, endpoint port discriminators when present, the
link label or relation, and the stable Link ID, so parallel links with otherwise
identical metadata remain distinguishable. The select has one tab stop for
dense graphs and uses the native select keyboard behavior; the selected option
is bound to the store's selected Link ID and the rendered stroke uses the same
selection state. Links sharing an asset pair receive deterministic offsets
derived from sorted Link IDs, with an endpoint-order-independent direction, so
parallel and reversed links remain visually distinct and individually hit
testable. Coincident or near-coincident endpoints, which have no usable
direction, receive deterministic concentric loop paths instead; each loop is
sized by the same stable offset so its geometry is stable across link order and
extends beyond the overlapping node hit targets. Visible strokes and pointer
hit targets use the same path geometry and the same transformed canvas group.

A drag or pan belongs to the pointer that started it. Secondary pointer
movement, release, cancellation or capture loss cannot move or end the primary
gesture; only the owning pointer commits a drag. Pointer cancellation abandons
that drag, while unmount and gesture termination release capture and clear the
active state.

Every topology read and write captures the Workspace ID, an epoch, a request
generation and the authentication lifetime before awaiting. A late response can
only update its captured workspace record and is dropped after release, route
change, logout or session replacement. A released load leaves its record
reloadable, so entering A, switching A -> B while A's read is pending, returning
to A, and then receiving A's old response starts and keeps a fresh A snapshot
instead of stranding A in `loading`. Entering A, switching A -> B with stale
responses in flight, refreshing a direct route, deleting the active Workspace,
and unmounting all therefore keep the active graph isolated. The canvas uses no
second device identity, WebSocket subscription, store, icon library, or styling
system.

At the historical RV-022S baseline, the topology route chunk measured 26,268 B
raw / 9,453 B gzip, with 5,386 B / 1,259 B scoped CSS. Aggregate JS measured
899,033 B / 310,000 B gzip and CSS measured 357,803 B / 136,264 B gzip. That
build used the full JS gzip allowance. For subsequent measurements, see the
[budget baseline](frontend-bundle.md#budget-baseline).
The canvas contributes no new CSS variable or dependency. The
JetBrains Mono imports were narrowed to the Latin subsets to keep raw CSS
headroom while preserving the MiSans CJK stack.

## Device compatibility and asynchronous isolation

Canonical device operations remain under
`/managed-devices/:deviceId/{dashboard,traffic,terminals,settings}`. There is no
second Workspace-nested URL for the same operation. Existing device bookmarks
and the global `/managed-devices` directory remain usable. The legacy `/`,
`/devices`, and `/traffic` redirect rule is unchanged: one managed device opens
its canonical page; otherwise navigation goes to `/managed-devices`. Global
`/settings` remains service settings, separate from device settings and
Workspace metadata.

`workspaceRegistry` owns only directory/metadata and route resolution. Device
registry, device configuration queues, Dashboard snapshots, traffic history,
terminal overrides, and WebSocket transport retain their existing ownership.
Entering a Workspace does not select one of its devices or mutate the previous
device's configuration. Opening a member's canonical page resolves that exact
Device ID through the existing device guard and subscription lifecycle.

### Freshness ownership (RV-019R)

These mechanisms are independent; a metadata revision is not a membership or
request revision:

| Mechanism | Owner and purpose |
| --- | --- |
| Authentication generation | The existing auth store advances the shared transport lifetime on authentication attempts/refresh, accepted identity replacement, logout, and HTTP/WebSocket expiry. Transport captures it synchronously before awaiting. Only a current-generation 401 emits session invalidation; obsolete requests still reject normally. An ordinary 403 does not expire authentication. |
| Authentication cookie queue | Password login, setup, pairing, and logout are serialized through actual fetch settlement within one JavaScript document, because the browser applies `Set-Cookie` before the JavaScript continuation. A queued operation superseded by a newer auth lifecycle or cookie intent is skipped before dispatch; logout always dispatches so server-side revocation is not lost. A failed or aborted fetch releases the barrier only after settlement. OIDC completion is a full-document navigation whose cookie is written before the new document's queue exists. |
| Directory view lifetime | `/workspaces` always renders the directory; no guard or component redirects by Workspace count. The mounted view owns its directory read and aborts it only on unmount, session replacement, or when a committed query update starts a replacement. A leave attempt increments a departure generation that prevents a pending create completion from pushing over the newer navigation; it does not abort the read or roll back the create. |
| Registry session epoch | `workspaceRegistry.clear()` invalidates every outstanding organizational read/write. The registry also watches auth generation synchronously, including same-account replacement without an authenticated-boolean change. |
| Directory load generation | Only the latest directory request can replace directory membership/count snapshots. Create/delete invalidates older directory reads only when no newer read started; metadata completion does not. A create response arriving after a directory/metadata result preserves that newer entry. |
| Per-Workspace metadata read generation | Only the latest refresh for that ID can apply. Settings supplies a view-owned abort signal; a superseded, cancelled, deleted, or older-revision response returns `null`, never a successful reload. Unrelated Workspaces do not suppress one another. |
| Metadata revision | Backend CAS protects metadata updates/deletes. Metadata reads and mutation responses merge name, description, revision, and update time, retaining directory-owned device/asset counts. An older-revision directory response can refresh counts without regressing cached metadata. |
| View/route/member generations | Immutable IDs and lifecycle epochs protect success, failure, and finally handlers across A-to-B-to-A navigation, unmount, movement, and session changes. Workspace guards recheck authentication/session lifetime after asynchronous resolution. |

Cookie ordering is document-local. The authentication cookie queue serializes operations issued by one page; it does not provide browser-wide session isolation or linearizable cookie writes across tabs. Each tab has its own queue, so a delayed logout or pairing request in one tab can still clear or replace the shared cookie after another tab has observed its own state. The authentication generation fences this document's JavaScript work after a newer session attempt, but it cannot reverse a cookie write already performed by another document. OIDC completion inherits the same boundary: its cookie is written during a full-document navigation before the new document's queue exists.

A superseded directory load is not automatically a route failure. Resolution
uses a newer ready directory, joins an existing replacement load, or takes
ownership of one replacement after a view-owned cancellation leaves no usable
cache. Genuine request failures remain errors; no arbitrary Workspace fallback
or automatic error-retry loop is introduced. A successful deletion records a
tombstone and keeps the selected deleted route terminal.

Counts remain directory snapshots, not live membership revisions. Refresh and
successful local movement reconcile them; backend deletion constraints are
always authoritative. View cancellation is not server-side mutation rollback:
a dispatched write can commit after unmount, update only its captured Workspace
within the same session, and require observation on a subsequent refresh.

## Deliberately deferred

RV-020 (schema v10 assets), RV-021 (graph APIs) and RV-022 (topology canvas)
are implemented. RV-022 makes `/topology` the default Workspace destination.
RV-023 adds inspectors; RV-024 adds Workspace overview; RV-025 adds live-state
integration; RV-026 owns broader migration/release hardening. RV-027 owns final
Workspace-centric navigation, settings, responsive consolidation, and retirement
of the transitional device selector. None of those deferred features,
per-Workspace RBAC, discovery, new monitoring adapters, or cross-device
orchestration is implemented here.

The existing visual system and local assets are reused, without runtime
dependencies or a new state-management framework. Basic Workspace metadata at
RV-019 is intentionally not the comprehensive RV-027 Settings redesign.
