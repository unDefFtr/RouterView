use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{extract::State, http::StatusCode, Json};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::api::managed_devices::readiness_state;
use crate::api::workspaces::{
    decode_cursor_with_prefix, encode_cursor_with_prefix, workspace_path_id,
};
use crate::db::{
    AssetPage, AssetUpdate, GraphAssetRef, GraphSnapshot, LayoutPosition, LayoutUpdate,
    LinkEndpoint, LinkUpdate, NetworkAsset, NewAsset, NewLink, NewPort, PortPage, PortUpdate,
    TopologyLayout, TopologyLink, TopologyQueryControl, DEFAULT_PORTS_PAGE,
    DEFAULT_SNAPSHOT_ASSETS_PAGE, DEFAULT_SNAPSHOT_LINKS_PAGE, DEFAULT_VIEW_KEY, MAX_PORTS_PAGE,
    MAX_SNAPSHOT_ASSETS_PAGE, MAX_SNAPSHOT_LINKS_PAGE,
};
use crate::error::{
    topology_query_cancelled, topology_query_timeout, ApiJson, ApiPath, ApiQuery, AppError,
};
use crate::state::AppState;

/// Deadline shared by every bounded topology read. The wrapping HTTP handler
/// races it and the database helper checks it between stages.
const TOPOLOGY_QUERY_DEADLINE: Duration = Duration::from_secs(10);

/// Cursor schemes. Distinct prefixes make another endpoint's cursor invalid
/// instead of silently reinterpreted, matching the ADR's foreign-scheme rule.
const ASSET_CURSOR_PREFIX: &str = "wa1:";
const PORT_CURSOR_PREFIX: &str = "wp1:";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn uuid_path_id<'a>(raw: &'a str, field: &str) -> Result<&'a str, AppError> {
    if raw.len() > 64 || uuid::Uuid::parse_str(raw).is_err() {
        return Err(AppError::InvalidRequest {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_path",
            message: format!("{field} must be a UUID"),
        });
    }
    Ok(raw)
}

fn page_limit(
    raw: Option<usize>,
    default: usize,
    maximum: usize,
    field: &str,
) -> Result<usize, AppError> {
    match raw {
        None => Ok(default),
        Some(limit) if (1..=maximum).contains(&limit) => Ok(limit),
        Some(_) => Err(AppError::InvalidData(format!(
            "{field} must be between 1 and {maximum}"
        ))),
    }
}

fn asset_cursor_cursor(raw: Option<String>) -> Result<Option<String>, AppError> {
    raw.map(|raw| decode_cursor_with_prefix(ASSET_CURSOR_PREFIX, &raw))
        .transpose()
}

fn port_cursor_cursor(raw: Option<String>) -> Result<Option<String>, AppError> {
    raw.map(|raw| decode_cursor_with_prefix(PORT_CURSOR_PREFIX, &raw))
        .transpose()
}

/// Distinguishes an omitted field (`None`) from an explicit null
/// (`Some(None)`); serde's own `Option` handling collapses both to `None`.
fn deserialize_nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Presence-only capture for fields a manual link request must never carry.
/// An explicit null still counts as carrying the field.
fn deserialize_present<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

fn required_string(value: Option<Option<String>>, field: &str) -> Result<Option<String>, AppError> {
    match value {
        None => Ok(None),
        Some(None) => Err(AppError::InvalidData(format!(
            "{field} must not be null; omit it to keep the stored value"
        ))),
        Some(Some(value)) => Ok(Some(value)),
    }
}

fn optional_enum(value: Option<Option<String>>, field: &str) -> Result<Option<String>, AppError> {
    match value {
        None => Ok(None),
        Some(None) => Err(AppError::InvalidData(format!("{field} must not be null"))),
        Some(Some(value)) => Ok(Some(value)),
    }
}

fn reject_observed_link_fields(fields: &[(&str, &Option<Value>)]) -> Result<(), AppError> {
    let present = fields
        .iter()
        .filter(|(_, value)| value.is_some())
        .map(|(field, _)| *field)
        .collect::<Vec<_>>();
    if present.is_empty() {
        Ok(())
    } else {
        Err(AppError::InvalidData(format!(
            "manual links cannot carry {}; provenance is always manual",
            present.join(", ")
        )))
    }
}

// ── Payloads ─────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
struct PagePayload {
    limit: usize,
    cursor: Option<String>,
    next_cursor: Option<String>,
    has_more: bool,
}

impl PagePayload {
    fn new(limit: usize, cursor: Option<String>, next_cursor: Option<String>) -> Self {
        Self {
            limit,
            cursor,
            has_more: next_cursor.is_some(),
            next_cursor,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct AssetPayload {
    asset_id: String,
    workspace_id: String,
    kind: String,
    name: String,
    description: Option<String>,
    vendor: Option<String>,
    model: Option<String>,
    serial: Option<String>,
    management_address: Option<String>,
    managed: bool,
    device_id: Option<String>,
    revision: u64,
    created_at_ms: i64,
    updated_at_ms: i64,
}

impl From<NetworkAsset> for AssetPayload {
    fn from(asset: NetworkAsset) -> Self {
        Self {
            asset_id: asset.asset_id,
            workspace_id: asset.workspace_id,
            kind: asset.kind,
            name: asset.name,
            description: asset.description,
            vendor: asset.vendor,
            model: asset.model,
            serial: asset.serial,
            management_address: asset.management_address,
            managed: asset.managed,
            device_id: asset.device_id,
            revision: asset.revision,
            created_at_ms: asset.created_at_ms,
            updated_at_ms: asset.updated_at_ms,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct PortPayload {
    port_id: String,
    asset_id: String,
    label: String,
    medium: String,
    observed: bool,
    active: bool,
    interface_key: Option<String>,
    notes: Option<String>,
    revision: u64,
}

impl From<crate::db::AssetPort> for PortPayload {
    fn from(port: crate::db::AssetPort) -> Self {
        Self {
            port_id: port.port_id,
            asset_id: port.asset_id,
            label: port.label,
            medium: port.medium,
            observed: port.observed,
            active: port.active,
            interface_key: port.interface_key,
            notes: port.notes,
            revision: port.revision,
        }
    }
}

#[derive(Debug, Serialize)]
struct LinkEndpointPayload {
    asset_id: String,
    port_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct LinkPayload {
    link_id: String,
    workspace_id: String,
    source: LinkEndpointPayload,
    target: LinkEndpointPayload,
    relation: String,
    layer: String,
    provenance: String,
    confidence: Option<f64>,
    evidence: Option<String>,
    label: Option<String>,
    notes: Option<String>,
    first_seen_at_ms: Option<i64>,
    last_seen_at_ms: Option<i64>,
    revision: u64,
}

impl From<TopologyLink> for LinkPayload {
    fn from(link: TopologyLink) -> Self {
        Self {
            link_id: link.link_id,
            workspace_id: link.workspace_id,
            source: LinkEndpointPayload {
                asset_id: link.source.asset_id,
                port_id: link.source.port_id,
            },
            target: LinkEndpointPayload {
                asset_id: link.target.asset_id,
                port_id: link.target.port_id,
            },
            relation: link.relation,
            layer: link.layer,
            provenance: link.provenance,
            confidence: link.confidence,
            evidence: link.evidence,
            label: link.label,
            notes: link.notes,
            first_seen_at_ms: link.first_seen_at_ms,
            last_seen_at_ms: link.last_seen_at_ms,
            revision: link.revision,
        }
    }
}

#[derive(Debug, Serialize)]
struct ViewportPayload {
    x: f64,
    y: f64,
    zoom: f64,
}

#[derive(Debug, Serialize)]
struct LayoutPositionPayload {
    asset_id: String,
    x: f64,
    y: f64,
}

#[derive(Debug, Serialize)]
pub struct LayoutPayload {
    layout_id: String,
    revision: u64,
    viewport: ViewportPayload,
    positions: Vec<LayoutPositionPayload>,
    stored_count: u64,
    asset_count: u64,
    complete: bool,
}

impl From<TopologyLayout> for LayoutPayload {
    fn from(layout: TopologyLayout) -> Self {
        Self {
            layout_id: layout.layout_id,
            revision: layout.revision,
            viewport: ViewportPayload {
                x: layout.viewport_x,
                y: layout.viewport_y,
                zoom: layout.viewport_zoom,
            },
            positions: layout
                .positions
                .into_iter()
                .map(|position| LayoutPositionPayload {
                    asset_id: position.asset_id,
                    x: position.x,
                    y: position.y,
                })
                .collect(),
            stored_count: layout.stored_count,
            asset_count: layout.asset_count,
            complete: layout.complete,
        }
    }
}

#[derive(Debug, Serialize)]
struct AssetRefPayload {
    asset_id: String,
    name: String,
    kind: String,
    managed: bool,
}

impl From<GraphAssetRef> for AssetRefPayload {
    fn from(reference: GraphAssetRef) -> Self {
        Self {
            asset_id: reference.asset_id,
            name: reference.name,
            kind: reference.kind,
            managed: reference.managed,
        }
    }
}

#[derive(Debug, Serialize)]
struct SnapshotTotals {
    asset_count: u64,
    link_count: u64,
}

#[derive(Debug, Serialize)]
pub struct TopologySnapshotPayload {
    workspace_id: String,
    page: PagePayload,
    totals: SnapshotTotals,
    graph_complete: bool,
    assets: Vec<AssetPayload>,
    links: Vec<LinkPayload>,
    asset_refs: Vec<AssetRefPayload>,
    links_complete: bool,
    layout: LayoutPayload,
}

impl From<(GraphSnapshot, PagePayload)> for TopologySnapshotPayload {
    fn from((snapshot, page): (GraphSnapshot, PagePayload)) -> Self {
        Self {
            workspace_id: snapshot.workspace_id,
            page,
            totals: SnapshotTotals {
                asset_count: snapshot.asset_total,
                link_count: snapshot.link_total,
            },
            graph_complete: snapshot.graph_complete,
            assets: snapshot
                .assets
                .into_iter()
                .map(AssetPayload::from)
                .collect(),
            links: snapshot.links.into_iter().map(LinkPayload::from).collect(),
            asset_refs: snapshot
                .asset_refs
                .into_iter()
                .map(AssetRefPayload::from)
                .collect(),
            links_complete: snapshot.links_complete,
            layout: LayoutPayload::from(snapshot.layout),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct AssetPagePayload {
    assets: Vec<AssetPayload>,
    total: u64,
    page: PagePayload,
}

#[derive(Debug, Serialize)]
pub struct PortPagePayload {
    ports: Vec<PortPayload>,
    total: u64,
    page: PagePayload,
}

#[derive(Debug, Serialize, Default)]
struct AssetCountPayload {
    router: u64,
    switch: u64,
    access_point: u64,
    server: u64,
    host: u64,
    unknown: u64,
}

#[derive(Debug, Serialize, Default)]
struct ManagedDeviceCountPayload {
    ready: u64,
    degraded: u64,
    starting: u64,
    stopped: u64,
}

#[derive(Debug, Serialize, Default)]
struct LinkCountPayload {
    manual: u64,
    observed: u64,
    inferred: u64,
}

#[derive(Debug, Serialize)]
pub struct WorkspaceOverviewPayload {
    workspace_id: String,
    asset_counts: AssetCountPayload,
    managed_device_counts: ManagedDeviceCountPayload,
    unmonitored_asset_count: u64,
    link_counts: LinkCountPayload,
}

fn count_of(counts: &BTreeMap<String, u64>, key: &str) -> u64 {
    counts.get(key).copied().unwrap_or(0)
}

// ── Requests ─────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct PageQuery {
    limit: Option<usize>,
    cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SnapshotQuery {
    limit: Option<usize>,
    cursor: Option<String>,
    link_limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct RevisionQuery {
    expected_revision: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateAssetRequest {
    kind: String,
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    vendor: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    serial: Option<String>,
    #[serde(default)]
    management_address: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateAssetRequest {
    #[serde(default, deserialize_with = "deserialize_nullable")]
    kind: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    name: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    description: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    vendor: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    model: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    serial: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    management_address: Option<Option<String>>,
    expected_revision: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreatePortRequest {
    label: String,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    medium: Option<Option<String>>,
    #[serde(default)]
    notes: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdatePortRequest {
    #[serde(default, deserialize_with = "deserialize_nullable")]
    label: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    medium: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    notes: Option<Option<String>>,
    expected_revision: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkEndpointRequest {
    asset_id: String,
    #[serde(default)]
    port_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateLinkRequest {
    source: LinkEndpointRequest,
    target: LinkEndpointRequest,
    relation: String,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    layer: Option<Option<String>>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default, deserialize_with = "deserialize_present")]
    provenance: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_present")]
    confidence: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_present")]
    evidence: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_present")]
    first_seen_at_ms: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_present")]
    last_seen_at_ms: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateLinkRequest {
    #[serde(default, deserialize_with = "deserialize_nullable")]
    source: Option<Option<LinkEndpointRequest>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    target: Option<Option<LinkEndpointRequest>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    relation: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    layer: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    label: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    notes: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_present")]
    provenance: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_present")]
    confidence: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_present")]
    evidence: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_present")]
    first_seen_at_ms: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_present")]
    last_seen_at_ms: Option<Value>,
    expected_revision: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewportRequest {
    x: f64,
    y: f64,
    zoom: f64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PositionRequest {
    asset_id: String,
    x: f64,
    y: f64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutWriteRequest {
    expected_revision: u64,
    viewport: ViewportRequest,
    positions: Vec<PositionRequest>,
}

// ── Read control ─────────────────────────────────────────────────────

struct CancellationGuard {
    cancelled: Arc<AtomicBool>,
    armed: bool,
}

impl CancellationGuard {
    fn new(cancelled: Arc<AtomicBool>) -> Self {
        Self {
            cancelled,
            armed: true,
        }
    }

    fn cancel(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.armed = false;
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancellationGuard {
    fn drop(&mut self) {
        if self.armed {
            self.cancelled.store(true, Ordering::Relaxed);
        }
    }
}

async fn wait_for_shutdown(mut shutdown_rx: tokio::sync::watch::Receiver<bool>) {
    if *shutdown_rx.borrow() {
        return;
    }
    while shutdown_rx.changed().await.is_ok() {
        if *shutdown_rx.borrow() {
            return;
        }
    }
}

/// Runs one bounded topology read under the dedicated semaphore and deadline.
/// The blocking closure keeps its permit until the query actually stops, even
/// when the HTTP waiter is cancelled, so permit accounting cannot leak.
pub(crate) async fn run_topology_read<T, E, F>(
    state: &Arc<AppState>,
    operation: F,
) -> Result<T, AppError>
where
    T: Send + 'static,
    E: Into<AppError> + Send + 'static,
    F: FnOnce(TopologyQueryControl) -> Result<T, E> + Send + 'static,
{
    let permit = state
        .topology_query_limit
        .clone()
        .try_acquire_owned()
        .map_err(|_| AppError::RateLimited {
            retry_after_secs: 1,
        })?;
    let cancellation = Arc::new(AtomicBool::new(false));
    let query_cancellation = cancellation.clone();
    let mut cancellation_guard = CancellationGuard::new(cancellation);
    let deadline_at = Instant::now() + TOPOLOGY_QUERY_DEADLINE;
    let shutdown_rx = state.shutdown_tx.subscribe();
    let query_task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        operation(TopologyQueryControl::with_deadline(
            query_cancellation,
            deadline_at,
        ))
    });
    tokio::pin!(query_task);
    let query_deadline = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline_at));
    tokio::pin!(query_deadline);
    let query_result = tokio::select! {
        result = &mut query_task => result,
        () = wait_for_shutdown(shutdown_rx) => {
            cancellation_guard.cancel();
            return Err(topology_query_cancelled());
        }
        () = &mut query_deadline => {
            cancellation_guard.cancel();
            return Err(topology_query_timeout());
        }
    };
    cancellation_guard.disarm();
    let value = query_result
        .map_err(|error| AppError::Internal(format!("topology query task failed: {error}")))?
        .map_err(Into::into)?;
    Ok(value)
}

// ── Snapshot ─────────────────────────────────────────────────────────

/// GET /api/workspaces/{workspace_id}/topology
pub async fn topology_snapshot(
    State(state): State<Arc<AppState>>,
    ApiPath(workspace_id): ApiPath<String>,
    ApiQuery(query): ApiQuery<SnapshotQuery>,
) -> Result<Json<TopologySnapshotPayload>, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let limit = page_limit(
        query.limit,
        DEFAULT_SNAPSHOT_ASSETS_PAGE,
        MAX_SNAPSHOT_ASSETS_PAGE,
        "limit",
    )?;
    let link_limit = page_limit(
        query.link_limit,
        DEFAULT_SNAPSHOT_LINKS_PAGE,
        MAX_SNAPSHOT_LINKS_PAGE,
        "link_limit",
    )?;
    let after_asset_id = asset_cursor_cursor(query.cursor.clone())?;
    let traffic_db = state.traffic_db.clone();
    let workspace = workspace_id.to_string();
    let snapshot = run_topology_read(&state, move |control| {
        traffic_db.topology_snapshot(
            &workspace,
            limit,
            after_asset_id.as_deref(),
            link_limit,
            &control,
        )
    })
    .await?;
    let next_cursor = snapshot
        .next_after_asset_id
        .as_deref()
        .map(|asset_id| encode_cursor_with_prefix(ASSET_CURSOR_PREFIX, asset_id));
    let page = PagePayload::new(limit, query.cursor, next_cursor);
    Ok(Json(TopologySnapshotPayload::from((snapshot, page))))
}

// ── Assets ───────────────────────────────────────────────────────────

/// GET /api/workspaces/{workspace_id}/assets
pub async fn list_assets(
    State(state): State<Arc<AppState>>,
    ApiPath(workspace_id): ApiPath<String>,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> Result<Json<AssetPagePayload>, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let limit = page_limit(
        query.limit,
        DEFAULT_SNAPSHOT_ASSETS_PAGE,
        MAX_SNAPSHOT_ASSETS_PAGE,
        "limit",
    )?;
    let after_asset_id = asset_cursor_cursor(query.cursor.clone())?;
    let traffic_db = state.traffic_db.clone();
    let workspace = workspace_id.to_string();
    let page: AssetPage = run_topology_read(&state, move |control| {
        traffic_db.list_assets_controlled(&workspace, limit, after_asset_id.as_deref(), &control)
    })
    .await?;
    let next_cursor = page
        .next_after_asset_id
        .as_deref()
        .map(|asset_id| encode_cursor_with_prefix(ASSET_CURSOR_PREFIX, asset_id));
    Ok(Json(AssetPagePayload {
        assets: page.assets.into_iter().map(AssetPayload::from).collect(),
        total: page.total,
        page: PagePayload::new(limit, query.cursor, next_cursor),
    }))
}

/// POST /api/workspaces/{workspace_id}/assets
pub async fn create_asset(
    State(state): State<Arc<AppState>>,
    ApiPath(workspace_id): ApiPath<String>,
    ApiJson(body): ApiJson<CreateAssetRequest>,
) -> Result<(StatusCode, Json<AssetPayload>), AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let asset = state.traffic_db.create_unmanaged_asset(
        workspace_id,
        NewAsset {
            kind: &body.kind,
            name: &body.name,
            description: body.description.as_deref(),
            vendor: body.vendor.as_deref(),
            model: body.model.as_deref(),
            serial: body.serial.as_deref(),
            management_address: body.management_address.as_deref(),
        },
        now_ms(),
    )?;
    Ok((StatusCode::CREATED, Json(AssetPayload::from(asset))))
}

/// GET /api/workspaces/{workspace_id}/assets/{asset_id}
pub async fn get_asset(
    State(state): State<Arc<AppState>>,
    ApiPath((workspace_id, asset_id)): ApiPath<(String, String)>,
) -> Result<Json<AssetPayload>, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let asset_id = uuid_path_id(&asset_id, "asset_id")?;
    let asset = state.traffic_db.get_asset(workspace_id, asset_id)?;
    Ok(Json(AssetPayload::from(asset)))
}

/// PUT /api/workspaces/{workspace_id}/assets/{asset_id}
pub async fn update_asset(
    State(state): State<Arc<AppState>>,
    ApiPath((workspace_id, asset_id)): ApiPath<(String, String)>,
    ApiJson(body): ApiJson<UpdateAssetRequest>,
) -> Result<Json<AssetPayload>, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let asset_id = uuid_path_id(&asset_id, "asset_id")?;
    let kind = required_string(body.kind, "kind")?;
    let name = required_string(body.name, "name")?;
    let update = AssetUpdate {
        kind: kind.as_deref(),
        name: name.as_deref(),
        description: body.description.as_ref().map(|value| value.as_deref()),
        vendor: body.vendor.as_ref().map(|value| value.as_deref()),
        model: body.model.as_ref().map(|value| value.as_deref()),
        serial: body.serial.as_ref().map(|value| value.as_deref()),
        management_address: body
            .management_address
            .as_ref()
            .map(|value| value.as_deref()),
    };
    let asset = state.traffic_db.update_asset(
        workspace_id,
        asset_id,
        update,
        body.expected_revision,
        now_ms(),
    )?;
    Ok(Json(AssetPayload::from(asset)))
}

/// DELETE /api/workspaces/{workspace_id}/assets/{asset_id}
pub async fn delete_asset(
    State(state): State<Arc<AppState>>,
    ApiPath((workspace_id, asset_id)): ApiPath<(String, String)>,
    ApiQuery(query): ApiQuery<RevisionQuery>,
) -> Result<StatusCode, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let asset_id = uuid_path_id(&asset_id, "asset_id")?;
    state
        .traffic_db
        .delete_asset(workspace_id, asset_id, query.expected_revision)?;
    Ok(StatusCode::NO_CONTENT)
}

// ── Ports ────────────────────────────────────────────────────────────

/// GET /api/workspaces/{workspace_id}/assets/{asset_id}/ports
pub async fn list_ports(
    State(state): State<Arc<AppState>>,
    ApiPath((workspace_id, asset_id)): ApiPath<(String, String)>,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> Result<Json<PortPagePayload>, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let asset_id = uuid_path_id(&asset_id, "asset_id")?;
    let limit = page_limit(query.limit, DEFAULT_PORTS_PAGE, MAX_PORTS_PAGE, "limit")?;
    let after_port_id = port_cursor_cursor(query.cursor.clone())?;
    let traffic_db = state.traffic_db.clone();
    let workspace = workspace_id.to_string();
    let asset = asset_id.to_string();
    let page: PortPage = run_topology_read(&state, move |control| {
        traffic_db.list_ports_controlled(
            &workspace,
            &asset,
            limit,
            after_port_id.as_deref(),
            &control,
        )
    })
    .await?;
    let next_cursor = page
        .next_after_port_id
        .as_deref()
        .map(|port_id| encode_cursor_with_prefix(PORT_CURSOR_PREFIX, port_id));
    Ok(Json(PortPagePayload {
        ports: page.ports.into_iter().map(PortPayload::from).collect(),
        total: page.total,
        page: PagePayload::new(limit, query.cursor, next_cursor),
    }))
}

/// POST /api/workspaces/{workspace_id}/assets/{asset_id}/ports
pub async fn create_port(
    State(state): State<Arc<AppState>>,
    ApiPath((workspace_id, asset_id)): ApiPath<(String, String)>,
    ApiJson(body): ApiJson<CreatePortRequest>,
) -> Result<(StatusCode, Json<PortPayload>), AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let asset_id = uuid_path_id(&asset_id, "asset_id")?;
    let medium = optional_enum(body.medium, "medium")?;
    let port = state.traffic_db.create_manual_port(
        workspace_id,
        asset_id,
        NewPort {
            label: &body.label,
            medium: medium.as_deref(),
            notes: body.notes.as_deref(),
        },
        now_ms(),
    )?;
    Ok((StatusCode::CREATED, Json(PortPayload::from(port))))
}

/// PUT /api/workspaces/{workspace_id}/assets/{asset_id}/ports/{port_id}
pub async fn update_port(
    State(state): State<Arc<AppState>>,
    ApiPath((workspace_id, asset_id, port_id)): ApiPath<(String, String, String)>,
    ApiJson(body): ApiJson<UpdatePortRequest>,
) -> Result<Json<PortPayload>, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let asset_id = uuid_path_id(&asset_id, "asset_id")?;
    let port_id = uuid_path_id(&port_id, "port_id")?;
    let label = required_string(body.label, "label")?;
    let medium = required_string(body.medium, "medium")?;
    let update = PortUpdate {
        label: label.as_deref(),
        medium: medium.as_deref(),
        notes: body.notes.as_ref().map(|value| value.as_deref()),
    };
    let port = state.traffic_db.update_port(
        workspace_id,
        asset_id,
        port_id,
        update,
        body.expected_revision,
        now_ms(),
    )?;
    Ok(Json(PortPayload::from(port)))
}

/// DELETE /api/workspaces/{workspace_id}/assets/{asset_id}/ports/{port_id}
pub async fn delete_port(
    State(state): State<Arc<AppState>>,
    ApiPath((workspace_id, asset_id, port_id)): ApiPath<(String, String, String)>,
    ApiQuery(query): ApiQuery<RevisionQuery>,
) -> Result<StatusCode, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let asset_id = uuid_path_id(&asset_id, "asset_id")?;
    let port_id = uuid_path_id(&port_id, "port_id")?;
    state
        .traffic_db
        .delete_port(workspace_id, asset_id, port_id, query.expected_revision)?;
    Ok(StatusCode::NO_CONTENT)
}

// ── Links ────────────────────────────────────────────────────────────

fn endpoint_from_request(request: LinkEndpointRequest) -> LinkEndpoint {
    LinkEndpoint {
        asset_id: request.asset_id,
        port_id: request.port_id,
    }
}

fn optional_endpoint(
    value: Option<Option<LinkEndpointRequest>>,
    field: &str,
) -> Result<Option<LinkEndpoint>, AppError> {
    match value {
        None => Ok(None),
        Some(None) => Err(AppError::InvalidData(format!(
            "{field} must not be null; omit it to keep the stored value"
        ))),
        Some(Some(request)) => Ok(Some(endpoint_from_request(request))),
    }
}

/// POST /api/workspaces/{workspace_id}/links
pub async fn create_link(
    State(state): State<Arc<AppState>>,
    ApiPath(workspace_id): ApiPath<String>,
    ApiJson(body): ApiJson<CreateLinkRequest>,
) -> Result<(StatusCode, Json<LinkPayload>), AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    reject_observed_link_fields(&[
        ("provenance", &body.provenance),
        ("confidence", &body.confidence),
        ("evidence", &body.evidence),
        ("first_seen_at_ms", &body.first_seen_at_ms),
        ("last_seen_at_ms", &body.last_seen_at_ms),
    ])?;
    let layer = optional_enum(body.layer, "layer")?;
    let source = endpoint_from_request(body.source);
    let target = endpoint_from_request(body.target);
    let link = state.traffic_db.create_manual_link(
        workspace_id,
        NewLink {
            source: &source,
            target: &target,
            relation: &body.relation,
            layer: layer.as_deref(),
            label: body.label.as_deref(),
            notes: body.notes.as_deref(),
        },
        now_ms(),
    )?;
    Ok((StatusCode::CREATED, Json(LinkPayload::from(link))))
}

/// PUT /api/workspaces/{workspace_id}/links/{link_id}
pub async fn update_link(
    State(state): State<Arc<AppState>>,
    ApiPath((workspace_id, link_id)): ApiPath<(String, String)>,
    ApiJson(body): ApiJson<UpdateLinkRequest>,
) -> Result<Json<LinkPayload>, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let link_id = uuid_path_id(&link_id, "link_id")?;
    reject_observed_link_fields(&[
        ("provenance", &body.provenance),
        ("confidence", &body.confidence),
        ("evidence", &body.evidence),
        ("first_seen_at_ms", &body.first_seen_at_ms),
        ("last_seen_at_ms", &body.last_seen_at_ms),
    ])?;
    let source = optional_endpoint(body.source, "source")?;
    let target = optional_endpoint(body.target, "target")?;
    let relation = required_string(body.relation, "relation")?;
    let layer = required_string(body.layer, "layer")?;
    let update = LinkUpdate {
        source: source.as_ref(),
        target: target.as_ref(),
        relation: relation.as_deref(),
        layer: layer.as_deref(),
        label: body.label.as_ref().map(|value| value.as_deref()),
        notes: body.notes.as_ref().map(|value| value.as_deref()),
    };
    let link = state.traffic_db.update_manual_link(
        workspace_id,
        link_id,
        update,
        body.expected_revision,
        now_ms(),
    )?;
    Ok(Json(LinkPayload::from(link)))
}

/// DELETE /api/workspaces/{workspace_id}/links/{link_id}
pub async fn delete_link(
    State(state): State<Arc<AppState>>,
    ApiPath((workspace_id, link_id)): ApiPath<(String, String)>,
    ApiQuery(query): ApiQuery<RevisionQuery>,
) -> Result<StatusCode, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let link_id = uuid_path_id(&link_id, "link_id")?;
    state
        .traffic_db
        .delete_link(workspace_id, link_id, query.expected_revision)?;
    Ok(StatusCode::NO_CONTENT)
}

// ── Layout ───────────────────────────────────────────────────────────

/// GET /api/workspaces/{workspace_id}/layout
pub async fn get_layout(
    State(state): State<Arc<AppState>>,
    ApiPath(workspace_id): ApiPath<String>,
) -> Result<Json<LayoutPayload>, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let traffic_db = state.traffic_db.clone();
    let workspace = workspace_id.to_string();
    let layout: TopologyLayout = run_topology_read(&state, move |control| {
        traffic_db.get_layout_controlled(&workspace, DEFAULT_VIEW_KEY, &control)
    })
    .await?;
    Ok(Json(LayoutPayload::from(layout)))
}

/// PUT /api/workspaces/{workspace_id}/layout
pub async fn put_layout(
    State(state): State<Arc<AppState>>,
    ApiPath(workspace_id): ApiPath<String>,
    ApiJson(body): ApiJson<LayoutWriteRequest>,
) -> Result<Json<LayoutPayload>, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let layout = state.traffic_db.put_layout(
        workspace_id,
        DEFAULT_VIEW_KEY,
        LayoutUpdate {
            expected_revision: body.expected_revision,
            viewport_x: body.viewport.x,
            viewport_y: body.viewport.y,
            viewport_zoom: body.viewport.zoom,
            positions: body
                .positions
                .into_iter()
                .map(|position| LayoutPosition {
                    asset_id: position.asset_id,
                    x: position.x,
                    y: position.y,
                })
                .collect(),
        },
        now_ms(),
    )?;
    Ok(Json(LayoutPayload::from(layout)))
}

// ── Overview ─────────────────────────────────────────────────────────

/// GET /api/workspaces/{workspace_id}/overview
pub async fn workspace_overview(
    State(state): State<Arc<AppState>>,
    ApiPath(workspace_id): ApiPath<String>,
) -> Result<Json<WorkspaceOverviewPayload>, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let traffic_db = state.traffic_db.clone();
    let coordinator = state.device_coordinator.clone();
    let workspace = workspace_id.to_string();
    let (overview, managed_device_counts) = run_topology_read(&state, move |control| {
        let now = Instant::now();
        let mut managed_device_counts = ManagedDeviceCountPayload::default();
        let overview = traffic_db.workspace_overview(&workspace, &control, |devices| {
            for device in devices {
                let readiness = coordinator.readiness_for(&device.device_id);
                match readiness_state(readiness.as_ref(), device.poll_interval_secs, now) {
                    "ready" => managed_device_counts.ready += 1,
                    "degraded" => managed_device_counts.degraded += 1,
                    "starting" => managed_device_counts.starting += 1,
                    _ => managed_device_counts.stopped += 1,
                }
            }
        })?;
        Ok::<_, crate::db::TopologyError>((overview, managed_device_counts))
    })
    .await?;
    Ok(Json(WorkspaceOverviewPayload {
        workspace_id: workspace_id.to_string(),
        asset_counts: AssetCountPayload {
            router: count_of(&overview.asset_counts, "router"),
            switch: count_of(&overview.asset_counts, "switch"),
            access_point: count_of(&overview.asset_counts, "access_point"),
            server: count_of(&overview.asset_counts, "server"),
            host: count_of(&overview.asset_counts, "host"),
            unknown: count_of(&overview.asset_counts, "unknown"),
        },
        managed_device_counts,
        unmonitored_asset_count: overview.unmonitored_asset_count,
        link_counts: LinkCountPayload {
            manual: count_of(&overview.link_counts, "manual"),
            observed: count_of(&overview.link_counts, "observed"),
            inferred: count_of(&overview.link_counts, "inferred"),
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::{decode_cursor_with_prefix, encode_cursor_with_prefix, page_limit, uuid_path_id};
    use crate::error::AppError;
    use axum::http::StatusCode;

    #[test]
    fn topology_cursor_schemes_do_not_reinterpret_foreign_values() {
        let encoded = encode_cursor_with_prefix("wa1:", "asset-1");
        assert_eq!(
            decode_cursor_with_prefix("wa1:", &encoded).unwrap(),
            "asset-1"
        );
        for raw in [
            "wp1:YXNzZXQtMQ".to_string(),
            "wm1:YXNzZXQtMQ".to_string(),
            "asset-1".to_string(),
            "wa1:".to_string(),
            "wa1:!!".to_string(),
            format!("wa1:{}", "A".repeat(600)),
        ] {
            assert!(
                matches!(
                    decode_cursor_with_prefix("wa1:", &raw),
                    Err(AppError::InvalidData(_))
                ),
                "{raw}"
            );
        }
    }

    #[test]
    fn topology_path_ids_accept_only_uuid_syntax() {
        let valid = "8f0f0f6a-1c5f-4d4e-9b3a-2f9f1e6a1c2d";
        assert_eq!(uuid_path_id(valid, "asset_id").unwrap(), valid);
        for invalid in ["", "not-a-uuid", "device/A"] {
            assert!(matches!(
                uuid_path_id(invalid, "asset_id"),
                Err(AppError::InvalidRequest {
                    status: StatusCode::BAD_REQUEST,
                    code: "invalid_path",
                    ..
                })
            ));
        }
    }

    #[test]
    fn page_limits_reject_zero_and_values_above_the_budget() {
        assert_eq!(page_limit(None, 500, 500, "limit").unwrap(), 500);
        assert_eq!(page_limit(Some(1), 500, 500, "limit").unwrap(), 1);
        assert_eq!(page_limit(Some(500), 500, 500, "limit").unwrap(), 500);
        for raw in [Some(0), Some(501)] {
            assert!(matches!(
                page_limit(raw, 500, 500, "limit"),
                Err(AppError::InvalidData(_))
            ));
        }
    }
}
