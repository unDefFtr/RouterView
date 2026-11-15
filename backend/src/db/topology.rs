use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};

use super::traffic_v4::require_managed_binding;
use super::types::DatabaseResult;
use super::{ManagedRouterBinding, TrafficDb};

/// Manual admission limits. Backfill, registration and polling never apply
/// them; they bound only operator-created inventory.
pub const MAX_MANUAL_ASSETS_PER_WORKSPACE: i64 = 500;
pub const MAX_MANUAL_PORTS_PER_ASSET: i64 = 256;
pub const MAX_MANUAL_LINKS_PER_WORKSPACE: i64 = 2000;
pub const MAX_LAYOUT_ASSETS: i64 = 500;

/// Bounded read budgets. Totals are aggregate queries, never materialized.
pub const MAX_ASSETS_PAGE: usize = 500;
pub const DEFAULT_ASSETS_PAGE: usize = 500;
pub const MAX_PORTS_PAGE: usize = 500;
pub const DEFAULT_PORTS_PAGE: usize = 200;
pub const MAX_LINKS_PAGE: usize = 2000;
pub const DEFAULT_LINKS_PAGE: usize = 2000;

/// Snapshot page budgets from the workspace topology ADR. Assets and incident
/// links are bounded independently because one asset can be incident to many
/// links without making the asset page large.
pub const MAX_SNAPSHOT_ASSETS_PAGE: usize = MAX_ASSETS_PAGE;
pub const DEFAULT_SNAPSHOT_ASSETS_PAGE: usize = DEFAULT_ASSETS_PAGE;
pub const MAX_SNAPSHOT_LINKS_PAGE: usize = MAX_LINKS_PAGE;
pub const DEFAULT_SNAPSHOT_LINKS_PAGE: usize = DEFAULT_LINKS_PAGE;

/// Managed-device batch size for overview readiness aggregation. The device
/// inventory is never materialized as one vector: one reusable keyset batch is
/// handed to the caller and cleared before the next query, so peak resident
/// devices stay at or below this bound regardless of Workspace size.
pub(crate) const WORKSPACE_OVERVIEW_DEVICE_BATCH: usize = 500;

pub const DEFAULT_VIEW_KEY: &str = "default";

const ASSET_KINDS: [&str; 6] = [
    "router",
    "switch",
    "access_point",
    "server",
    "host",
    "unknown",
];
const PORT_MEDIA: [&str; 5] = ["copper", "fiber", "wireless", "virtual", "unknown"];
const LINK_RELATIONS: [&str; 7] = [
    "physical",
    "wireless",
    "lag",
    "vlan_trunk",
    "tunnel",
    "logical",
    "unknown",
];
const LINK_LAYERS: [&str; 2] = ["physical", "logical"];

const ASSET_NAME_MAX_CHARS: usize = 128;
const ASSET_TEXT_MAX_CHARS: usize = 128;
const DESCRIPTION_MAX_CHARS: usize = 500;
const MANAGEMENT_ADDRESS_MAX_CHARS: usize = 253;
const PORT_LABEL_MAX_CHARS: usize = 128;
const LINK_LABEL_MAX_CHARS: usize = 128;
const LINK_EVIDENCE_MAX_CHARS: usize = 256;
const LAYOUT_COORDINATE_MAX: f64 = 10_000_000.0;
const LAYOUT_MIN_ZOOM: f64 = 0.1;
const LAYOUT_MAX_ZOOM: f64 = 8.0;

type LayoutRow = (i64, String, String, i64, f64, f64, f64, i64);
type LinkUpdateRow = (
    i64,
    String,
    String,
    Option<String>,
    String,
    Option<String>,
    String,
    String,
    Option<String>,
    Option<String>,
    i64,
);

/// Topology persistence failures. HTTP status and envelope codes are mapped by
/// the API layer; this module never builds a response.
#[derive(Debug, thiserror::Error)]
pub enum TopologyError {
    #[error("workspace {0} was not found")]
    WorkspaceNotFound(String),
    #[error("asset {0} was not found")]
    AssetNotFound(String),
    #[error("port {0} was not found")]
    PortNotFound(String),
    #[error("link {0} was not found")]
    LinkNotFound(String),
    #[error("topology layout was not found")]
    LayoutNotFound,
    #[error("revision does not match")]
    RevisionConflict,
    #[error("the manual asset limit of {limit} has been reached")]
    AssetLimitReached { limit: i64 },
    #[error("the manual port limit of {limit} has been reached")]
    PortLimitReached { limit: i64 },
    #[error("the manual link limit of {limit} has been reached")]
    LinkLimitReached { limit: i64 },
    #[error("layout write requires at most {limit} assets, found {assets}")]
    LayoutCapacityExceeded { assets: i64, limit: i64 },
    #[error("managed assets are removed with their device")]
    ManagedAssetImmutable,
    #[error("observed ports are maintained by polling")]
    ObservedPortImmutable,
    #[error("observed and inferred links are not editable")]
    LinkNotManual,
    #[error("invalid topology data: {0}")]
    Invalid(String),
    #[error("topology invariant failed: {0}")]
    Verification(String),
    #[error("topology query was cancelled")]
    Cancelled,
    #[error("topology query exceeded its processing deadline")]
    TimedOut,
    #[error(transparent)]
    Database(#[from] rusqlite::Error),
}

pub type TopologyResult<T> = Result<T, TopologyError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkAsset {
    pub internal_id: i64,
    pub asset_id: String,
    pub workspace_id: String,
    pub kind: String,
    pub name: String,
    pub description: Option<String>,
    pub vendor: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub management_address: Option<String>,
    pub managed: bool,
    pub device_id: Option<String>,
    pub revision: u64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetPage {
    pub assets: Vec<NetworkAsset>,
    pub total: u64,
    pub next_after_asset_id: Option<String>,
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetPort {
    pub internal_id: i64,
    pub port_id: String,
    pub asset_id: String,
    pub label: String,
    pub medium: String,
    pub observed: bool,
    pub active: bool,
    pub interface_key: Option<String>,
    pub notes: Option<String>,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortPage {
    pub ports: Vec<AssetPort>,
    pub total: u64,
    pub next_after_port_id: Option<String>,
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkEndpoint {
    pub asset_id: String,
    pub port_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TopologyLink {
    pub internal_id: i64,
    pub link_id: String,
    pub workspace_id: String,
    pub source: LinkEndpoint,
    pub target: LinkEndpoint,
    pub relation: String,
    pub layer: String,
    pub provenance: String,
    pub confidence: Option<f64>,
    pub evidence: Option<String>,
    pub label: Option<String>,
    pub notes: Option<String>,
    pub first_seen_at_ms: Option<i64>,
    pub last_seen_at_ms: Option<i64>,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LinkPage {
    pub links: Vec<TopologyLink>,
    pub total: u64,
    pub next_after_link_id: Option<String>,
    pub complete: bool,
}

/// Identity of an off-page link endpoint. Deliberately narrower than
/// `NetworkAsset`: it is enough to render the edge, not to make inventory
/// decisions from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphAssetRef {
    pub asset_id: String,
    pub name: String,
    pub kind: String,
    pub managed: bool,
}

/// One paged graph snapshot. Every field is read from a single SQLite read
/// transaction, so assets, incident links, references, totals and layout
/// positions cannot disagree with each other.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphSnapshot {
    pub workspace_id: String,
    pub assets: Vec<NetworkAsset>,
    pub links: Vec<TopologyLink>,
    pub asset_refs: Vec<GraphAssetRef>,
    pub asset_total: u64,
    pub link_total: u64,
    pub next_after_asset_id: Option<String>,
    pub has_more: bool,
    pub links_complete: bool,
    pub graph_complete: bool,
    pub layout: TopologyLayout,
}

/// One member managed device and the poll interval used to decide whether its
/// readiness sample is fresh. Readiness itself is runtime state, not SQLite
/// state, and is therefore combined by the API layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceOverviewDevice {
    pub device_id: String,
    pub poll_interval_secs: Option<u64>,
}

/// Workspace-local inventory counts for the overview endpoint. Counts are
/// aggregate queries; managed devices are streamed to the caller in bounded
/// keyset batches and are never materialized as one inventory vector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceOverview {
    pub asset_counts: BTreeMap<String, u64>,
    pub unmonitored_asset_count: u64,
    pub link_counts: BTreeMap<String, u64>,
}

/// Cooperative control for topology reads. SQLite cannot be interrupted by a
/// timer, so the database helpers check this between bounded stages exactly as
/// the traffic history query does.
#[derive(Debug, Clone)]
pub struct TopologyQueryControl {
    cancelled: Arc<AtomicBool>,
    deadline: Option<Instant>,
}

impl TopologyQueryControl {
    pub fn with_deadline(cancelled: Arc<AtomicBool>, deadline: Instant) -> Self {
        Self {
            cancelled,
            deadline: Some(deadline),
        }
    }

    /// Control that never interrupts a caller. Used by the synchronous helpers
    /// that tests and non-HTTP callers use.
    pub fn unbounded() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            deadline: None,
        }
    }

    pub(crate) fn check(&self) -> TopologyResult<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(TopologyError::Cancelled);
        }
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err(TopologyError::TimedOut);
        }
        Ok(())
    }
}

impl Default for TopologyQueryControl {
    fn default() -> Self {
        Self::unbounded()
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NewAsset<'a> {
    pub kind: &'a str,
    pub name: &'a str,
    pub description: Option<&'a str>,
    pub vendor: Option<&'a str>,
    pub model: Option<&'a str>,
    pub serial: Option<&'a str>,
    pub management_address: Option<&'a str>,
}

/// `Some(None)` clears a nullable field; `None` leaves it unchanged.
#[derive(Debug, Clone, Copy, Default)]
pub struct AssetUpdate<'a> {
    pub kind: Option<&'a str>,
    pub name: Option<&'a str>,
    pub description: Option<Option<&'a str>>,
    pub vendor: Option<Option<&'a str>>,
    pub model: Option<Option<&'a str>>,
    pub serial: Option<Option<&'a str>>,
    pub management_address: Option<Option<&'a str>>,
}

#[derive(Debug, Clone, Copy)]
pub struct NewPort<'a> {
    pub label: &'a str,
    pub medium: Option<&'a str>,
    pub notes: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PortUpdate<'a> {
    pub label: Option<&'a str>,
    pub medium: Option<&'a str>,
    pub notes: Option<Option<&'a str>>,
}

#[derive(Debug, Clone)]
pub struct NewLink<'a> {
    pub source: &'a LinkEndpoint,
    pub target: &'a LinkEndpoint,
    pub relation: &'a str,
    pub layer: Option<&'a str>,
    pub label: Option<&'a str>,
    pub notes: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct LinkUpdate<'a> {
    pub source: Option<&'a LinkEndpoint>,
    pub target: Option<&'a LinkEndpoint>,
    pub relation: Option<&'a str>,
    pub layer: Option<&'a str>,
    pub label: Option<Option<&'a str>>,
    pub notes: Option<Option<&'a str>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LayoutPosition {
    pub asset_id: String,
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TopologyLayout {
    pub layout_id: String,
    pub workspace_id: String,
    pub view_key: String,
    pub revision: u64,
    pub viewport_x: f64,
    pub viewport_y: f64,
    pub viewport_zoom: f64,
    pub updated_at_ms: i64,
    pub positions: Vec<LayoutPosition>,
    pub stored_count: u64,
    pub asset_count: u64,
    pub complete: bool,
}

#[derive(Debug, Clone)]
pub struct LayoutUpdate {
    pub expected_revision: u64,
    pub viewport_x: f64,
    pub viewport_y: f64,
    pub viewport_zoom: f64,
    pub positions: Vec<LayoutPosition>,
}

/// Deterministic managed-asset name for registration and the v10 backfill.
/// Candidates are tried in order; candidates that are empty after NUL removal
/// and Unicode trimming fall through. The selected candidate is truncated to
/// 128 code points, then trimmed again because truncation can expose trailing
/// whitespace.
pub(crate) fn normalize_asset_name(
    display_name: Option<&str>,
    fallback_target: &str,
    internal_uuid: &str,
) -> String {
    let device_fallback = {
        let internal_uuid = strip_nul(internal_uuid);
        if internal_uuid.is_empty() {
            String::new()
        } else {
            format!("device-{internal_uuid}")
        }
    };
    for candidate in [
        display_name.unwrap_or_default(),
        fallback_target,
        device_fallback.as_str(),
    ] {
        let candidate = strip_nul(candidate);
        let trimmed = candidate.trim();
        if !trimmed.is_empty() {
            return truncate_trimmed(trimmed, ASSET_NAME_MAX_CHARS);
        }
    }
    "device".to_string()
}

/// Observed-port label normalization: remove NUL code points, trim Unicode
/// whitespace, cap at 128 code points, and fall back to the interface key.
/// `port` is the final deterministic fallback for a key that is also empty. The
/// truncated result is trimmed again because truncation can expose trailing
/// whitespace.
pub(crate) fn normalize_observed_port_label(name: &str, interface_key: &str) -> String {
    let name = strip_nul(name);
    let name = name.trim();
    let key;
    let candidate = if name.is_empty() {
        key = strip_nul(interface_key);
        key.trim()
    } else {
        name
    };
    let candidate = if candidate.is_empty() {
        "port"
    } else {
        candidate
    };
    truncate_trimmed(candidate, PORT_LABEL_MAX_CHARS)
}

/// Derived graph labels must not contain NUL. SQLite `length()` stops at the
/// first NUL, so a value such as `"\0Edge"` has text length 0 and would fail
/// the label CHECK constraints even though the Rust string is non-empty. Source
/// router and interface fields are never rewritten; only derived names and
/// labels pass through this helper.
fn strip_nul(value: &str) -> Cow<'_, str> {
    if value.contains('\0') {
        Cow::Owned(value.replace('\0', ""))
    } else {
        Cow::Borrowed(value)
    }
}

/// `value` must already be trimmed. Only trailing whitespace can be exposed by
/// the truncation boundary, so the mutated string stays non-empty.
fn truncate_trimmed(value: &str, max_chars: usize) -> String {
    let mut truncated: String = value.chars().take(max_chars).collect();
    let end = truncated.trim_end().len();
    truncated.truncate(end);
    truncated
}

fn validate_trimmed(value: &str, max_chars: usize, field: &str) -> TopologyResult<String> {
    let value = value.trim();
    // SQLite's text functions stop at the first NUL while its CHECK length
    // counts differently, so a NUL-bearing manual value would fail late as a
    // database error. Reject it as operator input instead of mutating it.
    if value.contains('\0') {
        return Err(TopologyError::Invalid(format!(
            "{field} must not contain NUL characters"
        )));
    }
    let length = value.chars().count();
    if length == 0 || length > max_chars {
        return Err(TopologyError::Invalid(format!(
            "{field} must contain 1 to {max_chars} characters"
        )));
    }
    Ok(value.to_string())
}

fn validate_optional(
    value: Option<&str>,
    max_chars: usize,
    field: &str,
) -> TopologyResult<Option<String>> {
    match value {
        None => Ok(None),
        Some(value) if value.chars().count() > max_chars => Err(TopologyError::Invalid(format!(
            "{field} must contain at most {max_chars} characters"
        ))),
        Some(value) => Ok(Some(value.to_string())),
    }
}

fn validate_enum(value: &str, allowed: &[&str], field: &str) -> TopologyResult<String> {
    if allowed.contains(&value) {
        Ok(value.to_string())
    } else {
        Err(TopologyError::Invalid(format!(
            "{field} must be one of {}",
            allowed.join(", ")
        )))
    }
}

fn revision_from_db(value: i64) -> rusqlite::Result<u64> {
    u64::try_from(value).map_err(|_| rusqlite::Error::InvalidQuery)
}

fn require_workspace_internal(conn: &Connection, workspace_id: &str) -> TopologyResult<i64> {
    conn.query_row(
        "SELECT id FROM workspaces WHERE workspace_id = ?1",
        [workspace_id],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| TopologyError::WorkspaceNotFound(workspace_id.to_string()))
}

fn asset_internal_for_router(conn: &Connection, router_id: i64) -> TopologyResult<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM network_assets WHERE router_id = ?1",
            [router_id],
            |row| row.get(0),
        )
        .optional()?)
}

fn scoped_asset_internal(
    conn: &Connection,
    workspace_internal: i64,
    asset_id: &str,
) -> TopologyResult<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT a.id FROM network_assets a
             LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
             JOIN workspaces w ON w.id = COALESCE(a.workspace_id, wd.workspace_id)
             WHERE a.asset_id = ?1 AND w.id = ?2",
            params![asset_id, workspace_internal],
            |row| row.get(0),
        )
        .optional()?)
}

/// Effective asset total for one Workspace: managed assets through their
/// membership plus unmanaged assets stored on the Workspace row.
///
/// The unmanaged branch forces `idx_network_assets_workspace`. Without the
/// hint SQLite prefers the `router_id` unique autoindex for `router_id IS
/// NULL` and estimates at most one row, because it treats `IS NULL` as an
/// equality on a unique index even though SQLite unique indexes allow any
/// number of NULL keys. The chosen plan then walks every unmanaged asset in
/// the database instead of the target Workspace.
pub(crate) const WORKSPACE_ASSET_COUNT_SELECT: &str = "SELECT
         (SELECT COUNT(*) FROM workspace_devices wd
          JOIN network_assets a ON a.router_id = wd.router_id
          WHERE wd.workspace_id = ?1)
       + (SELECT COUNT(*) FROM network_assets a INDEXED BY idx_network_assets_workspace
          WHERE a.workspace_id = ?1 AND a.router_id IS NULL)";

pub(crate) fn workspace_asset_count_conn(
    conn: &Connection,
    workspace_internal: i64,
) -> TopologyResult<u64> {
    let count: i64 = conn.query_row(WORKSPACE_ASSET_COUNT_SELECT, [workspace_internal], |row| {
        row.get(0)
    })?;
    Ok(u64::try_from(count).unwrap_or(0))
}

const ASSET_SELECT: &str =
    "SELECT a.id, a.asset_id, w.workspace_id, a.kind, a.name, a.description, a.vendor,
            a.model, a.serial, a.management_address, a.revision, a.created_at_ms,
            a.updated_at_ms, a.router_id, r.internal_uuid
     FROM network_assets a
     LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
     JOIN workspaces w ON w.id = COALESCE(a.workspace_id, wd.workspace_id)
     LEFT JOIN routers r ON r.id = a.router_id";

/// Candidate discovery is driven by the two indexed ownership paths before
/// ordering and pagination, so a page never walks unrelated global inventory.
/// Managed assets resolve scope through membership; unmanaged assets use their
/// stored workspace. The branches are disjoint by the asset ownership CHECK.
pub(crate) const ASSET_PAGE_SELECT: &str =
    "SELECT a.id, a.asset_id, w.workspace_id, a.kind, a.name, a.description, a.vendor,
            a.model, a.serial, a.management_address, a.revision, a.created_at_ms,
            a.updated_at_ms, a.router_id, r.internal_uuid
     FROM (
         SELECT a2.id, a2.asset_id, a2.router_id, a2.kind, a2.name, a2.description,
                a2.vendor, a2.model, a2.serial, a2.management_address, a2.revision,
                a2.created_at_ms, a2.updated_at_ms, wd2.workspace_id AS effective_workspace
         FROM workspace_devices wd2 INDEXED BY idx_workspace_devices_workspace
         CROSS JOIN network_assets a2 ON a2.router_id = wd2.router_id
         WHERE wd2.workspace_id = ?1 AND (?2 IS NULL OR a2.asset_id > ?2)
         UNION ALL
         SELECT a3.id, a3.asset_id, a3.router_id, a3.kind, a3.name, a3.description,
                a3.vendor, a3.model, a3.serial, a3.management_address, a3.revision,
                a3.created_at_ms, a3.updated_at_ms, a3.workspace_id
         FROM network_assets a3 INDEXED BY idx_network_assets_workspace
         WHERE a3.workspace_id = ?1 AND a3.router_id IS NULL
           AND (?2 IS NULL OR a3.asset_id > ?2)
     ) a
     JOIN workspaces w ON w.id = a.effective_workspace
     LEFT JOIN routers r ON r.id = a.router_id
     ORDER BY a.asset_id
     LIMIT ?3";

fn asset_from_row(row: &Row<'_>) -> rusqlite::Result<NetworkAsset> {
    Ok(NetworkAsset {
        internal_id: row.get(0)?,
        asset_id: row.get(1)?,
        workspace_id: row.get(2)?,
        kind: row.get(3)?,
        name: row.get(4)?,
        description: row.get(5)?,
        vendor: row.get(6)?,
        model: row.get(7)?,
        serial: row.get(8)?,
        management_address: row.get(9)?,
        revision: revision_from_db(row.get::<_, i64>(10)?)?,
        created_at_ms: row.get(11)?,
        updated_at_ms: row.get(12)?,
        managed: row.get::<_, Option<i64>>(13)?.is_some(),
        device_id: row.get(14)?,
    })
}

fn load_asset(conn: &Connection, internal_id: i64) -> TopologyResult<NetworkAsset> {
    conn.query_row(
        &format!("{ASSET_SELECT} WHERE a.id = ?1"),
        [internal_id],
        asset_from_row,
    )
    .optional()?
    .ok_or_else(|| TopologyError::Verification("asset disappeared".into()))
}

const PORT_SELECT: &str =
    "SELECT p.id, p.port_id, a.asset_id, p.label, p.medium, p.notes, p.revision,
            i.interface_key, i.retired_at_ms
     FROM asset_ports p
     JOIN network_assets a ON a.id = p.asset_id
     LEFT JOIN router_interfaces i ON i.id = p.interface_id";

fn port_from_row(row: &Row<'_>) -> rusqlite::Result<AssetPort> {
    let observed = row.get::<_, Option<String>>(7)?.is_some();
    let retired_at_ms: Option<i64> = row.get(8)?;
    Ok(AssetPort {
        internal_id: row.get(0)?,
        port_id: row.get(1)?,
        asset_id: row.get(2)?,
        label: row.get(3)?,
        medium: row.get(4)?,
        observed,
        active: !observed || retired_at_ms.is_none(),
        interface_key: row.get(7)?,
        notes: row.get(5)?,
        revision: revision_from_db(row.get::<_, i64>(6)?)?,
    })
}

fn load_port(conn: &Connection, internal_id: i64) -> TopologyResult<AssetPort> {
    conn.query_row(
        &format!("{PORT_SELECT} WHERE p.id = ?1"),
        [internal_id],
        port_from_row,
    )
    .optional()?
    .ok_or_else(|| TopologyError::Verification("port disappeared".into()))
}

const LINK_COLUMNS: &str = "SELECT l.id, l.link_id, w.workspace_id,
            sa.asset_id, sp.port_id, ta.asset_id, tp.port_id,
            l.relation, l.layer, l.provenance, l.confidence, l.evidence, l.label, l.notes,
            l.first_seen_at_ms, l.last_seen_at_ms, l.revision";

fn link_select() -> String {
    format!(
        "{LINK_COLUMNS}
         FROM topology_links l
         JOIN workspaces w ON w.id = l.workspace_id
         JOIN network_assets sa ON sa.id = l.source_asset_id
         JOIN network_assets ta ON ta.id = l.target_asset_id
         LEFT JOIN asset_ports sp ON sp.id = l.source_port_id
         LEFT JOIN asset_ports tp ON tp.id = l.target_port_id"
    )
}

fn link_from_row(row: &Row<'_>) -> rusqlite::Result<TopologyLink> {
    Ok(TopologyLink {
        internal_id: row.get(0)?,
        link_id: row.get(1)?,
        workspace_id: row.get(2)?,
        source: LinkEndpoint {
            asset_id: row.get(3)?,
            port_id: row.get(4)?,
        },
        target: LinkEndpoint {
            asset_id: row.get(5)?,
            port_id: row.get(6)?,
        },
        relation: row.get(7)?,
        layer: row.get(8)?,
        provenance: row.get(9)?,
        confidence: row.get(10)?,
        evidence: row.get(11)?,
        label: row.get(12)?,
        notes: row.get(13)?,
        first_seen_at_ms: row.get(14)?,
        last_seen_at_ms: row.get(15)?,
        revision: revision_from_db(row.get::<_, i64>(16)?)?,
    })
}

fn resolve_endpoint(
    conn: &Connection,
    workspace_internal: i64,
    endpoint: &LinkEndpoint,
) -> TopologyResult<(i64, Option<i64>)> {
    let asset_internal = scoped_asset_internal(conn, workspace_internal, &endpoint.asset_id)?
        .ok_or_else(|| TopologyError::AssetNotFound(endpoint.asset_id.clone()))?;
    let port_internal = match endpoint.port_id.as_deref() {
        None => None,
        Some(port_id) => Some(
            conn.query_row(
                "SELECT id FROM asset_ports WHERE port_id = ?1 AND asset_id = ?2",
                params![port_id, asset_internal],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| {
                TopologyError::Invalid(format!(
                    "port {port_id} does not belong to asset {}",
                    endpoint.asset_id
                ))
            })?,
        ),
    };
    Ok((asset_internal, port_internal))
}

/// Inserts the managed asset created by registration. The caller has already
/// inserted the device membership, which the database trigger requires.
pub(crate) fn insert_managed_asset(
    tx: &Transaction<'_>,
    router_id: i64,
    name: &str,
    now_ms: i64,
) -> TopologyResult<String> {
    let name = validate_trimmed(name, ASSET_NAME_MAX_CHARS, "name")?;
    let asset_id = uuid::Uuid::new_v4().to_string();
    tx.execute(
        "INSERT INTO network_assets(
             asset_id, router_id, workspace_id, kind, name, description, vendor, model,
             serial, management_address, revision, created_at_ms, updated_at_ms
         ) VALUES(?1, ?2, NULL, 'router', ?3, NULL, NULL, NULL, NULL, NULL, 0, ?4, ?4)",
        params![asset_id, router_id, name, now_ms],
    )?;
    Ok(asset_id)
}

/// Registration post-condition: exactly one router asset for the managed
/// device. Returns its public id.
pub(crate) fn verify_managed_asset(tx: &Transaction<'_>, router_id: i64) -> TopologyResult<String> {
    let assets = tx
        .prepare("SELECT asset_id, kind FROM network_assets WHERE router_id = ?1")?
        .query_map([router_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let memberships: i64 = tx.query_row(
        "SELECT COUNT(*) FROM workspace_devices WHERE router_id = ?1",
        [router_id],
        |row| row.get(0),
    )?;
    match assets.as_slice() {
        [(asset_id, kind)] if kind == "router" && memberships == 1 => Ok(asset_id.clone()),
        _ => Err(TopologyError::Verification(format!(
            "router {router_id} must own exactly one router asset and one membership \
             (assets={}, memberships={memberships})",
            assets.len()
        ))),
    }
}

/// True when the device's asset is an endpoint of any topology link. Used by
/// the membership move to reject `device_has_links` inside the transaction.
pub(crate) const DEVICE_LINK_GUARD_SELECT: &str = "SELECT EXISTS(
         SELECT 1 FROM network_assets a
         WHERE a.router_id = ?1
           AND (EXISTS (SELECT 1 FROM topology_links l
                        WHERE l.source_asset_id = a.id)
                OR EXISTS (SELECT 1 FROM topology_links l
                           WHERE l.target_asset_id = a.id))
     )";

pub(crate) fn device_asset_has_links(conn: &Connection, router_id: i64) -> TopologyResult<bool> {
    Ok(conn.query_row(DEVICE_LINK_GUARD_SELECT, [router_id], |row| row.get(0))?)
}

/// Removes only the moved asset's positions from the source workspace's
/// layouts. Assets that stay behind keep their positions.
pub(crate) fn remove_source_layout_positions(
    tx: &Transaction<'_>,
    router_id: i64,
    source_workspace_internal: i64,
) -> TopologyResult<usize> {
    let changed = tx.execute(
        "DELETE FROM topology_layout_nodes
         WHERE asset_id = (SELECT id FROM network_assets WHERE router_id = ?1)
           AND layout_id IN (
               SELECT id FROM topology_layouts WHERE workspace_id = ?2
           )",
        params![router_id, source_workspace_internal],
    )?;
    Ok(changed)
}

/// Deletes the managed asset inside the tombstone transaction. Cascades remove
/// ports, incident links and layout positions.
pub(crate) fn delete_managed_assets(
    tx: &Transaction<'_>,
    router_id: i64,
) -> TopologyResult<Vec<i64>> {
    let asset_ids = tx
        .prepare("SELECT id FROM network_assets WHERE router_id = ?1 ORDER BY id")?
        .query_map([router_id], |row| row.get::<_, i64>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    tx.execute(
        "DELETE FROM network_assets WHERE router_id = ?1",
        [router_id],
    )?;
    Ok(asset_ids)
}

/// Tombstone post-condition: no asset, link endpoint or layout position may
/// survive for the retired device.
pub(crate) fn verify_no_device_topology_scope(
    tx: &Transaction<'_>,
    router_id: i64,
    asset_ids: &[i64],
) -> TopologyResult<()> {
    let assets: i64 = tx.query_row(
        "SELECT COUNT(*) FROM network_assets WHERE router_id = ?1",
        [router_id],
        |row| row.get(0),
    )?;
    let mut links = 0_i64;
    let mut positions = 0_i64;
    for asset_id in asset_ids {
        links += tx.query_row(
            "SELECT COUNT(*) FROM topology_links
             WHERE source_asset_id = ?1 OR target_asset_id = ?1",
            [asset_id],
            |row| row.get::<_, i64>(0),
        )?;
        positions += tx.query_row(
            "SELECT COUNT(*) FROM topology_layout_nodes WHERE asset_id = ?1",
            [asset_id],
            |row| row.get::<_, i64>(0),
        )?;
    }
    if assets != 0 || links != 0 || positions != 0 {
        return Err(TopologyError::Verification(format!(
            "tombstoned router {router_id} still has graph scope \
             (assets={assets}, links={links}, positions={positions})"
        )));
    }
    Ok(())
}

pub(crate) fn insert_default_layout(
    conn: &Connection,
    workspace_internal: i64,
    now_ms: i64,
) -> TopologyResult<()> {
    conn.execute(
        "INSERT INTO topology_layouts(
             layout_id, workspace_id, view_key, revision, viewport_x, viewport_y,
             viewport_zoom, updated_at_ms
         ) VALUES(?1, ?2, ?3, 0, 0, 0, 1, ?4)",
        params![
            uuid::Uuid::new_v4().to_string(),
            workspace_internal,
            DEFAULT_VIEW_KEY,
            now_ms
        ],
    )?;
    Ok(())
}

fn load_layout(
    conn: &Connection,
    workspace_internal: i64,
    workspace_id: &str,
    view_key: &str,
) -> TopologyResult<TopologyLayout> {
    let row: Option<LayoutRow> = conn
        .query_row(
            "SELECT id, layout_id, view_key, revision, viewport_x, viewport_y,
                    viewport_zoom, updated_at_ms
             FROM topology_layouts
             WHERE workspace_id = ?1 AND view_key = ?2",
            params![workspace_internal, view_key],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            },
        )
        .optional()?;
    let Some((layout_internal, layout_id, stored_view_key, revision, x, y, zoom, updated_at_ms)) =
        row
    else {
        return Err(TopologyError::LayoutNotFound);
    };

    let asset_count = workspace_asset_count_conn(conn, workspace_internal)?;
    let stored_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM topology_layout_nodes n
         JOIN topology_layouts l ON l.id = n.layout_id
         JOIN network_assets a ON a.id = n.asset_id
         LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
         WHERE n.layout_id = ?1
           AND COALESCE(a.workspace_id, wd.workspace_id) = l.workspace_id",
        [layout_internal],
        |row| row.get(0),
    )?;
    let stored_count = u64::try_from(stored_count).unwrap_or(0);
    let mut positions = conn
        .prepare(
            "SELECT a.asset_id, n.x, n.y
             FROM topology_layout_nodes n
             JOIN topology_layouts l ON l.id = n.layout_id
             JOIN network_assets a ON a.id = n.asset_id
             LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
             WHERE n.layout_id = ?1
               AND COALESCE(a.workspace_id, wd.workspace_id) = l.workspace_id
             ORDER BY a.asset_id
             LIMIT ?2",
        )?
        .query_map(params![layout_internal, MAX_LAYOUT_ASSETS], |row| {
            Ok(LayoutPosition {
                asset_id: row.get(0)?,
                x: row.get(1)?,
                y: row.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    positions.truncate(usize::try_from(MAX_LAYOUT_ASSETS).unwrap_or(usize::MAX));
    let complete = stored_count <= u64::try_from(MAX_LAYOUT_ASSETS).unwrap_or(u64::MAX)
        && stored_count == asset_count;
    Ok(TopologyLayout {
        layout_id,
        workspace_id: workspace_id.to_string(),
        view_key: stored_view_key,
        revision: revision_from_db(revision)?,
        viewport_x: x,
        viewport_y: y,
        viewport_zoom: zoom,
        updated_at_ms,
        positions,
        stored_count,
        asset_count,
        complete,
    })
}

fn validate_coordinate(value: f64, field: &str) -> TopologyResult<()> {
    if !value.is_finite() || !(-LAYOUT_COORDINATE_MAX..=LAYOUT_COORDINATE_MAX).contains(&value) {
        return Err(TopologyError::Invalid(format!(
            "{field} must be finite and within ±{LAYOUT_COORDINATE_MAX}"
        )));
    }
    Ok(())
}

/// Incident-link query for one snapshot page. The page's internal asset ids are
/// the only driver; each branch probes an endpoint index, so a workspace with
/// many links that do not touch the page never contributes rows. `UNION`
/// deduplicates a link whose two endpoints are both on the page.
pub(crate) fn snapshot_incident_links_sql(asset_count: usize) -> String {
    let placeholders = (2..2 + asset_count)
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{LINK_COLUMNS}
         FROM (
             SELECT l2.id FROM topology_links l2 INDEXED BY idx_topology_links_source_asset
             WHERE l2.workspace_id = ?1 AND l2.source_asset_id IN ({placeholders})
             UNION
             SELECT l3.id FROM topology_links l3 INDEXED BY idx_topology_links_target_asset
             WHERE l3.workspace_id = ?1 AND l3.target_asset_id IN ({placeholders})
         ) incident
         JOIN topology_links l ON l.id = incident.id
         JOIN workspaces w ON w.id = l.workspace_id
         JOIN network_assets sa ON sa.id = l.source_asset_id
         JOIN network_assets ta ON ta.id = l.target_asset_id
         LEFT JOIN asset_ports sp ON sp.id = l.source_port_id
         LEFT JOIN asset_ports tp ON tp.id = l.target_port_id
         ORDER BY l.link_id
         LIMIT ?{}",
        2 + asset_count
    )
}

/// Asset references for returned link endpoints that are not on the page.
/// Bounded by two endpoints per returned link and ordered by public id.
fn snapshot_asset_refs_sql(ref_count: usize) -> String {
    let placeholders = (2..2 + ref_count)
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "SELECT a.asset_id, a.name, a.kind, (a.router_id IS NOT NULL)
         FROM network_assets a
         LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
         JOIN workspaces w ON w.id = COALESCE(a.workspace_id, wd.workspace_id)
         WHERE a.asset_id IN ({placeholders}) AND w.id = ?1
         ORDER BY a.asset_id"
    )
}

fn load_snapshot_links(
    conn: &Connection,
    workspace_internal: i64,
    page_asset_ids: &[i64],
    link_limit: usize,
    control: &TopologyQueryControl,
) -> TopologyResult<(Vec<TopologyLink>, bool)> {
    if page_asset_ids.is_empty() {
        return Ok((Vec::new(), true));
    }
    control.check()?;
    let fetch_limit = i64::try_from(link_limit.saturating_add(1)).unwrap_or(i64::MAX);
    let sql = snapshot_incident_links_sql(page_asset_ids.len());
    let mut values = Vec::with_capacity(page_asset_ids.len() + 2);
    values.push(rusqlite::types::Value::Integer(workspace_internal));
    values.extend(
        page_asset_ids
            .iter()
            .map(|asset_id| rusqlite::types::Value::Integer(*asset_id)),
    );
    values.push(rusqlite::types::Value::Integer(fetch_limit));
    let mut links = conn
        .prepare(&sql)?
        .query_map(rusqlite::params_from_iter(values), link_from_row)?
        .collect::<Result<Vec<_>, _>>()?;
    control.check()?;
    let complete = links.len() <= link_limit;
    if !complete {
        links.truncate(link_limit);
    }
    Ok((links, complete))
}

fn load_snapshot_asset_refs(
    conn: &Connection,
    workspace_internal: i64,
    links: &[TopologyLink],
    page_asset_ids: &HashSet<&str>,
    control: &TopologyQueryControl,
) -> TopologyResult<Vec<GraphAssetRef>> {
    let mut needed = BTreeSet::new();
    for link in links {
        for endpoint in [&link.source, &link.target] {
            if !page_asset_ids.contains(endpoint.asset_id.as_str()) {
                needed.insert(endpoint.asset_id.clone());
            }
        }
    }
    if needed.is_empty() {
        return Ok(Vec::new());
    }
    control.check()?;
    let sql = snapshot_asset_refs_sql(needed.len());
    let mut values = Vec::with_capacity(needed.len() + 1);
    values.push(rusqlite::types::Value::Integer(workspace_internal));
    values.extend(
        needed
            .iter()
            .map(|asset_id| rusqlite::types::Value::Text(asset_id.clone())),
    );
    let refs = conn
        .prepare(&sql)?
        .query_map(rusqlite::params_from_iter(values), |row| {
            Ok(GraphAssetRef {
                asset_id: row.get(0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
                managed: row.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    control.check()?;
    Ok(refs)
}

fn load_workspace_overview<F>(
    conn: &Connection,
    workspace_internal: i64,
    control: &TopologyQueryControl,
    mut visit_devices: F,
) -> TopologyResult<WorkspaceOverview>
where
    F: FnMut(&[WorkspaceOverviewDevice]),
{
    let mut asset_counts = BTreeMap::new();
    let mut push_counts = |rows: Vec<(String, i64)>| {
        for (kind, count) in rows {
            *asset_counts.entry(kind).or_insert(0_u64) += u64::try_from(count).unwrap_or(0);
        }
    };
    control.check()?;
    push_counts(
        conn.prepare(
            "SELECT a.kind, COUNT(*)
             FROM workspace_devices wd
             JOIN network_assets a ON a.router_id = wd.router_id
             WHERE wd.workspace_id = ?1
             GROUP BY a.kind",
        )?
        .query_map([workspace_internal], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?,
    );
    control.check()?;
    let unmanaged = conn
        .prepare(
            "SELECT a.kind, COUNT(*)
             FROM network_assets a INDEXED BY idx_network_assets_workspace
             WHERE a.workspace_id = ?1 AND a.router_id IS NULL
             GROUP BY a.kind",
        )?
        .query_map([workspace_internal], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    let unmonitored_asset_count = unmanaged
        .iter()
        .map(|(_, count)| u64::try_from(*count).unwrap_or(0))
        .sum();
    push_counts(unmanaged);
    control.check()?;
    let link_counts = conn
        .prepare(
            "SELECT provenance, COUNT(*)
             FROM topology_links
             WHERE workspace_id = ?1
             GROUP BY provenance",
        )?
        .query_map([workspace_internal], |row| {
            Ok((
                row.get::<_, String>(0)?,
                u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
            ))
        })?
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    control.check()?;
    // Walk the membership index in keyset order. Each batch is bounded, is
    // consumed by the caller (readiness aggregation), and is cleared before the
    // next query; no offset scan revisits preceding inventory.
    let mut after_router_id = 0_i64;
    let mut devices = Vec::with_capacity(WORKSPACE_OVERVIEW_DEVICE_BATCH);
    let mut statement = conn.prepare(
        "SELECT wd.router_id, r.internal_uuid, c.poll_interval_secs
         FROM workspace_devices wd
         JOIN routers r ON r.id = wd.router_id
         LEFT JOIN managed_device_config c ON c.router_id = r.id
         WHERE wd.workspace_id = ?1
           AND wd.router_id > ?2
           AND r.management_state = 'managed'
           AND r.deleted_at_ms IS NULL
         ORDER BY wd.router_id
         LIMIT ?3",
    )?;
    loop {
        control.check()?;
        devices.clear();
        let mut last_router_id = after_router_id;
        {
            let rows = statement.query_map(
                params![
                    workspace_internal,
                    after_router_id,
                    i64::try_from(WORKSPACE_OVERVIEW_DEVICE_BATCH).unwrap_or(i64::MAX)
                ],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        WorkspaceOverviewDevice {
                            device_id: row.get(1)?,
                            poll_interval_secs: row.get(2)?,
                        },
                    ))
                },
            )?;
            for row in rows {
                let (router_id, device) = row?;
                last_router_id = router_id;
                devices.push(device);
            }
        }
        let full_batch = devices.len() == WORKSPACE_OVERVIEW_DEVICE_BATCH;
        if !devices.is_empty() {
            // A cancellation that arrived while the batch was being read must
            // stop readiness work before it touches the next batch.
            control.check()?;
            visit_devices(&devices);
            after_router_id = last_router_id;
        }
        if !full_batch {
            break;
        }
    }
    control.check()?;
    Ok(WorkspaceOverview {
        asset_counts,
        unmonitored_asset_count,
        link_counts,
    })
}

impl TrafficDb {
    pub fn create_unmanaged_asset(
        &self,
        workspace_id: &str,
        asset: NewAsset<'_>,
        now_ms: i64,
    ) -> TopologyResult<NetworkAsset> {
        let kind = validate_enum(asset.kind, &ASSET_KINDS, "kind")?;
        let name = validate_trimmed(asset.name, ASSET_NAME_MAX_CHARS, "name")?;
        let description =
            validate_optional(asset.description, DESCRIPTION_MAX_CHARS, "description")?;
        let vendor = validate_optional(asset.vendor, ASSET_TEXT_MAX_CHARS, "vendor")?;
        let model = validate_optional(asset.model, ASSET_TEXT_MAX_CHARS, "model")?;
        let serial = validate_optional(asset.serial, ASSET_TEXT_MAX_CHARS, "serial")?;
        let management_address = validate_optional(
            asset.management_address,
            MANAGEMENT_ADDRESS_MAX_CHARS,
            "management_address",
        )?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let workspace_internal = require_workspace_internal(&tx, workspace_id)?;
        let manual: i64 = tx.query_row(
            "SELECT COUNT(*) FROM network_assets a
             INDEXED BY idx_network_assets_workspace
             WHERE a.workspace_id = ?1 AND a.router_id IS NULL",
            [workspace_internal],
            |row| row.get(0),
        )?;
        if manual >= MAX_MANUAL_ASSETS_PER_WORKSPACE {
            return Err(TopologyError::AssetLimitReached {
                limit: MAX_MANUAL_ASSETS_PER_WORKSPACE,
            });
        }
        let asset_id = uuid::Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO network_assets(
                 asset_id, router_id, workspace_id, kind, name, description, vendor, model,
                 serial, management_address, revision, created_at_ms, updated_at_ms
             ) VALUES(?1, NULL, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, ?10)",
            params![
                asset_id,
                workspace_internal,
                kind,
                name,
                description,
                vendor,
                model,
                serial,
                management_address,
                now_ms
            ],
        )?;
        let asset = load_asset(&tx, tx.last_insert_rowid())?;
        tx.commit()?;
        Ok(asset)
    }

    pub fn get_asset(&self, workspace_id: &str, asset_id: &str) -> TopologyResult<NetworkAsset> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let workspace_internal = require_workspace_internal(&conn, workspace_id)?;
        let internal = scoped_asset_internal(&conn, workspace_internal, asset_id)?
            .ok_or_else(|| TopologyError::AssetNotFound(asset_id.to_string()))?;
        load_asset(&conn, internal)
    }

    pub fn list_assets(
        &self,
        workspace_id: &str,
        limit: usize,
        after_asset_id: Option<&str>,
    ) -> TopologyResult<AssetPage> {
        self.list_assets_controlled(
            workspace_id,
            limit,
            after_asset_id,
            &TopologyQueryControl::unbounded(),
        )
    }

    /// One bounded page plus its total from one read transaction. The total is
    /// an aggregate over the workspace-local ownership indexes, and the page is
    /// always `LIMIT`-bounded.
    pub(crate) fn list_assets_controlled(
        &self,
        workspace_id: &str,
        limit: usize,
        after_asset_id: Option<&str>,
        control: &TopologyQueryControl,
    ) -> TopologyResult<AssetPage> {
        let limit = limit.clamp(1, MAX_ASSETS_PAGE);
        control.check()?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let workspace_internal = require_workspace_internal(&tx, workspace_id)?;
        control.check()?;
        let total = workspace_asset_count_conn(&tx, workspace_internal)?;
        control.check()?;
        let fetch_limit = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);
        let mut assets = tx
            .prepare(ASSET_PAGE_SELECT)?
            .query_map(
                params![workspace_internal, after_asset_id, fetch_limit],
                asset_from_row,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        control.check()?;
        let complete = assets.len() <= limit;
        let next_after_asset_id = if complete {
            None
        } else {
            assets.truncate(limit);
            assets.last().map(|asset| asset.asset_id.clone())
        };
        tx.commit()?;
        Ok(AssetPage {
            assets,
            total,
            next_after_asset_id,
            complete,
        })
    }

    pub fn update_asset(
        &self,
        workspace_id: &str,
        asset_id: &str,
        update: AssetUpdate<'_>,
        expected_revision: u64,
        now_ms: i64,
    ) -> TopologyResult<NetworkAsset> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let workspace_internal = require_workspace_internal(&tx, workspace_id)?;
        let internal = scoped_asset_internal(&tx, workspace_internal, asset_id)?
            .ok_or_else(|| TopologyError::AssetNotFound(asset_id.to_string()))?;
        let current = load_asset(&tx, internal)?;
        if current.revision != expected_revision {
            return Err(TopologyError::RevisionConflict);
        }
        let kind = match update.kind {
            Some(kind) => {
                let kind = validate_enum(kind, &ASSET_KINDS, "kind")?;
                if current.managed && kind != "router" {
                    return Err(TopologyError::Invalid(
                        "a managed asset always has kind router".into(),
                    ));
                }
                kind
            }
            None => current.kind.clone(),
        };
        let name = match update.name {
            Some(name) => validate_trimmed(name, ASSET_NAME_MAX_CHARS, "name")?,
            None => current.name.clone(),
        };
        let description = update
            .description
            .map(|value| validate_optional(value, DESCRIPTION_MAX_CHARS, "description"))
            .transpose()?
            .unwrap_or(current.description);
        let vendor = update
            .vendor
            .map(|value| validate_optional(value, ASSET_TEXT_MAX_CHARS, "vendor"))
            .transpose()?
            .unwrap_or(current.vendor);
        let model = update
            .model
            .map(|value| validate_optional(value, ASSET_TEXT_MAX_CHARS, "model"))
            .transpose()?
            .unwrap_or(current.model);
        let serial = update
            .serial
            .map(|value| validate_optional(value, ASSET_TEXT_MAX_CHARS, "serial"))
            .transpose()?
            .unwrap_or(current.serial);
        let management_address = update
            .management_address
            .map(|value| {
                validate_optional(value, MANAGEMENT_ADDRESS_MAX_CHARS, "management_address")
            })
            .transpose()?
            .unwrap_or(current.management_address);
        let revision = current
            .revision
            .checked_add(1)
            .ok_or_else(|| TopologyError::Verification("asset revision overflow".into()))?;
        let updated = tx.execute(
            "UPDATE network_assets
             SET kind = ?1, name = ?2, description = ?3, vendor = ?4, model = ?5,
                 serial = ?6, management_address = ?7, revision = ?8, updated_at_ms = ?9
             WHERE id = ?10 AND revision = ?11",
            params![
                kind,
                name,
                description,
                vendor,
                model,
                serial,
                management_address,
                i64::try_from(revision).unwrap_or(i64::MAX),
                now_ms,
                internal,
                i64::try_from(expected_revision).unwrap_or(i64::MAX)
            ],
        )?;
        if updated != 1 {
            return Err(TopologyError::RevisionConflict);
        }
        let asset = load_asset(&tx, internal)?;
        tx.commit()?;
        Ok(asset)
    }

    pub fn delete_asset(
        &self,
        workspace_id: &str,
        asset_id: &str,
        expected_revision: u64,
    ) -> TopologyResult<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let workspace_internal = require_workspace_internal(&tx, workspace_id)?;
        let internal = scoped_asset_internal(&tx, workspace_internal, asset_id)?
            .ok_or_else(|| TopologyError::AssetNotFound(asset_id.to_string()))?;
        let current = load_asset(&tx, internal)?;
        if current.managed {
            return Err(TopologyError::ManagedAssetImmutable);
        }
        if current.revision != expected_revision {
            return Err(TopologyError::RevisionConflict);
        }
        let deleted = tx.execute(
            "DELETE FROM network_assets WHERE id = ?1 AND revision = ?2",
            params![
                internal,
                i64::try_from(expected_revision).unwrap_or(i64::MAX)
            ],
        )?;
        if deleted != 1 {
            return Err(TopologyError::RevisionConflict);
        }
        tx.commit()?;
        Ok(())
    }

    pub fn assets_in_workspace(&self, workspace_id: &str) -> TopologyResult<u64> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let workspace_internal = require_workspace_internal(&conn, workspace_id)?;
        workspace_asset_count_conn(&conn, workspace_internal)
    }

    pub fn create_manual_port(
        &self,
        workspace_id: &str,
        asset_id: &str,
        port: NewPort<'_>,
        now_ms: i64,
    ) -> TopologyResult<AssetPort> {
        let label = validate_trimmed(port.label, PORT_LABEL_MAX_CHARS, "label")?;
        let medium = match port.medium {
            Some(medium) => validate_enum(medium, &PORT_MEDIA, "medium")?,
            None => "unknown".to_string(),
        };
        let notes = validate_optional(port.notes, DESCRIPTION_MAX_CHARS, "notes")?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let workspace_internal = require_workspace_internal(&tx, workspace_id)?;
        let asset_internal = scoped_asset_internal(&tx, workspace_internal, asset_id)?
            .ok_or_else(|| TopologyError::AssetNotFound(asset_id.to_string()))?;
        let manual: i64 = tx.query_row(
            "SELECT COUNT(*) FROM asset_ports
             WHERE asset_id = ?1 AND interface_id IS NULL",
            [asset_internal],
            |row| row.get(0),
        )?;
        if manual >= MAX_MANUAL_PORTS_PER_ASSET {
            return Err(TopologyError::PortLimitReached {
                limit: MAX_MANUAL_PORTS_PER_ASSET,
            });
        }
        let port_id = uuid::Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO asset_ports(
                 port_id, asset_id, interface_id, label, medium, notes, revision,
                 created_at_ms, updated_at_ms
             ) VALUES(?1, ?2, NULL, ?3, ?4, ?5, 0, ?6, ?6)",
            params![port_id, asset_internal, label, medium, notes, now_ms],
        )?;
        let port = load_port(&tx, tx.last_insert_rowid())?;
        tx.commit()?;
        Ok(port)
    }

    pub fn list_ports(
        &self,
        workspace_id: &str,
        asset_id: &str,
        limit: usize,
        after_port_id: Option<&str>,
    ) -> TopologyResult<PortPage> {
        self.list_ports_controlled(
            workspace_id,
            asset_id,
            limit,
            after_port_id,
            &TopologyQueryControl::unbounded(),
        )
    }

    /// One bounded port page plus its total from one read transaction. Ports
    /// are workspace- and asset-scoped before any ordering, and the response is
    /// always `LIMIT`-bounded.
    pub(crate) fn list_ports_controlled(
        &self,
        workspace_id: &str,
        asset_id: &str,
        limit: usize,
        after_port_id: Option<&str>,
        control: &TopologyQueryControl,
    ) -> TopologyResult<PortPage> {
        let limit = limit.clamp(1, MAX_PORTS_PAGE);
        control.check()?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let workspace_internal = require_workspace_internal(&tx, workspace_id)?;
        let asset_internal = scoped_asset_internal(&tx, workspace_internal, asset_id)?
            .ok_or_else(|| TopologyError::AssetNotFound(asset_id.to_string()))?;
        control.check()?;
        let total: i64 = tx.query_row(
            "SELECT COUNT(*) FROM asset_ports WHERE asset_id = ?1",
            [asset_internal],
            |row| row.get(0),
        )?;
        control.check()?;
        let fetch_limit = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);
        let mut ports = tx
            .prepare(&format!(
                "{PORT_SELECT}
                 WHERE p.asset_id = ?1 AND (?2 IS NULL OR p.port_id > ?2)
                 ORDER BY p.port_id
                 LIMIT ?3"
            ))?
            .query_map(
                params![asset_internal, after_port_id, fetch_limit],
                port_from_row,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        control.check()?;
        let complete = ports.len() <= limit;
        let next_after_port_id = if complete {
            None
        } else {
            ports.truncate(limit);
            ports.last().map(|port| port.port_id.clone())
        };
        tx.commit()?;
        Ok(PortPage {
            ports,
            total: u64::try_from(total).unwrap_or(0),
            next_after_port_id,
            complete,
        })
    }

    pub fn update_port(
        &self,
        workspace_id: &str,
        asset_id: &str,
        port_id: &str,
        update: PortUpdate<'_>,
        expected_revision: u64,
        now_ms: i64,
    ) -> TopologyResult<AssetPort> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let workspace_internal = require_workspace_internal(&tx, workspace_id)?;
        let asset_internal = scoped_asset_internal(&tx, workspace_internal, asset_id)?
            .ok_or_else(|| TopologyError::AssetNotFound(asset_id.to_string()))?;
        let internal: Option<i64> = tx
            .query_row(
                "SELECT id FROM asset_ports WHERE port_id = ?1 AND asset_id = ?2",
                params![port_id, asset_internal],
                |row| row.get(0),
            )
            .optional()?;
        let internal = internal.ok_or_else(|| TopologyError::PortNotFound(port_id.to_string()))?;
        let current = load_port(&tx, internal)?;
        if current.observed {
            return Err(TopologyError::ObservedPortImmutable);
        }
        if current.revision != expected_revision {
            return Err(TopologyError::RevisionConflict);
        }
        let label = match update.label {
            Some(label) => validate_trimmed(label, PORT_LABEL_MAX_CHARS, "label")?,
            None => current.label.clone(),
        };
        let medium = match update.medium {
            Some(medium) => validate_enum(medium, &PORT_MEDIA, "medium")?,
            None => current.medium.clone(),
        };
        let notes = update
            .notes
            .map(|value| validate_optional(value, DESCRIPTION_MAX_CHARS, "notes"))
            .transpose()?
            .unwrap_or(current.notes);
        let revision = current
            .revision
            .checked_add(1)
            .ok_or_else(|| TopologyError::Verification("port revision overflow".into()))?;
        let updated = tx.execute(
            "UPDATE asset_ports
             SET label = ?1, medium = ?2, notes = ?3, revision = ?4, updated_at_ms = ?5
             WHERE id = ?6 AND revision = ?7",
            params![
                label,
                medium,
                notes,
                i64::try_from(revision).unwrap_or(i64::MAX),
                now_ms,
                internal,
                i64::try_from(expected_revision).unwrap_or(i64::MAX)
            ],
        )?;
        if updated != 1 {
            return Err(TopologyError::RevisionConflict);
        }
        let port = load_port(&tx, internal)?;
        tx.commit()?;
        Ok(port)
    }

    pub fn delete_port(
        &self,
        workspace_id: &str,
        asset_id: &str,
        port_id: &str,
        expected_revision: u64,
    ) -> TopologyResult<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let workspace_internal = require_workspace_internal(&tx, workspace_id)?;
        let asset_internal = scoped_asset_internal(&tx, workspace_internal, asset_id)?
            .ok_or_else(|| TopologyError::AssetNotFound(asset_id.to_string()))?;
        let internal: Option<i64> = tx
            .query_row(
                "SELECT id FROM asset_ports WHERE port_id = ?1 AND asset_id = ?2",
                params![port_id, asset_internal],
                |row| row.get(0),
            )
            .optional()?;
        let internal = internal.ok_or_else(|| TopologyError::PortNotFound(port_id.to_string()))?;
        let current = load_port(&tx, internal)?;
        if current.observed {
            return Err(TopologyError::ObservedPortImmutable);
        }
        if current.revision != expected_revision {
            return Err(TopologyError::RevisionConflict);
        }
        let deleted = tx.execute(
            "DELETE FROM asset_ports WHERE id = ?1 AND revision = ?2",
            params![
                internal,
                i64::try_from(expected_revision).unwrap_or(i64::MAX)
            ],
        )?;
        if deleted != 1 {
            return Err(TopologyError::RevisionConflict);
        }
        tx.commit()?;
        Ok(())
    }

    pub fn create_manual_link(
        &self,
        workspace_id: &str,
        link: NewLink<'_>,
        now_ms: i64,
    ) -> TopologyResult<TopologyLink> {
        let relation = validate_enum(link.relation, &LINK_RELATIONS, "relation")?;
        let layer = match link.layer {
            Some(layer) => validate_enum(layer, &LINK_LAYERS, "layer")?,
            None => "physical".to_string(),
        };
        let label = validate_optional(link.label, LINK_LABEL_MAX_CHARS, "label")?;
        let notes = validate_optional(link.notes, DESCRIPTION_MAX_CHARS, "notes")?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let workspace_internal = require_workspace_internal(&tx, workspace_id)?;
        let (source_asset, source_port) = resolve_endpoint(&tx, workspace_internal, link.source)?;
        let (target_asset, target_port) = resolve_endpoint(&tx, workspace_internal, link.target)?;
        if source_asset == target_asset {
            return Err(TopologyError::Invalid(
                "a link must connect two distinct assets".into(),
            ));
        }
        let manual: i64 = tx.query_row(
            "SELECT COUNT(*) FROM topology_links
             WHERE workspace_id = ?1 AND provenance = 'manual'",
            [workspace_internal],
            |row| row.get(0),
        )?;
        if manual >= MAX_MANUAL_LINKS_PER_WORKSPACE {
            return Err(TopologyError::LinkLimitReached {
                limit: MAX_MANUAL_LINKS_PER_WORKSPACE,
            });
        }
        let link_id = uuid::Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO topology_links(
                 link_id, workspace_id, source_asset_id, target_asset_id,
                 source_port_id, target_port_id, relation, layer, provenance,
                 confidence, evidence, label, notes, first_seen_at_ms, last_seen_at_ms,
                 revision, created_at_ms, updated_at_ms
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'manual',
                      NULL, NULL, ?9, ?10, NULL, NULL, 0, ?11, ?11)",
            params![
                link_id,
                workspace_internal,
                source_asset,
                target_asset,
                source_port,
                target_port,
                relation,
                layer,
                label,
                notes,
                now_ms
            ],
        )?;
        let link = tx.query_row(
            &format!("{} WHERE l.id = ?1", link_select()),
            [tx.last_insert_rowid()],
            link_from_row,
        )?;
        tx.commit()?;
        Ok(link)
    }

    pub fn list_links(
        &self,
        workspace_id: &str,
        limit: usize,
        after_link_id: Option<&str>,
    ) -> TopologyResult<LinkPage> {
        let limit = limit.clamp(1, MAX_LINKS_PAGE);
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let workspace_internal = require_workspace_internal(&conn, workspace_id)?;
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM topology_links WHERE workspace_id = ?1",
            [workspace_internal],
            |row| row.get(0),
        )?;
        let fetch_limit = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);
        let mut links = conn
            .prepare(&format!(
                "{}
                 WHERE l.workspace_id = ?1 AND (?2 IS NULL OR l.link_id > ?2)
                 ORDER BY l.link_id
                 LIMIT ?3",
                link_select()
            ))?
            .query_map(
                params![workspace_internal, after_link_id, fetch_limit],
                link_from_row,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        let complete = links.len() <= limit;
        let next_after_link_id = if complete {
            None
        } else {
            links.truncate(limit);
            links.last().map(|link| link.link_id.clone())
        };
        Ok(LinkPage {
            links,
            total: u64::try_from(total).unwrap_or(0),
            next_after_link_id,
            complete,
        })
    }

    /// One paged graph snapshot assembled entirely inside one deferred read
    /// transaction. SQLite in WAL mode pins that transaction to the state at its
    /// first read, so a concurrent writer can commit between stages without any
    /// later stage observing a different asset, link, reference or layout set.
    ///
    /// Completeness is derived only from what this response returned: a
    /// response never claims `graph_complete` while omitting an asset or an
    /// incident link.
    pub(crate) fn topology_snapshot(
        &self,
        workspace_id: &str,
        limit: usize,
        after_asset_id: Option<&str>,
        link_limit: usize,
        control: &TopologyQueryControl,
    ) -> TopologyResult<GraphSnapshot> {
        let limit = limit.clamp(1, MAX_SNAPSHOT_ASSETS_PAGE);
        let link_limit = link_limit.clamp(1, MAX_SNAPSHOT_LINKS_PAGE);
        control.check()?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let workspace_internal = require_workspace_internal(&tx, workspace_id)?;
        control.check()?;
        let asset_total = workspace_asset_count_conn(&tx, workspace_internal)?;
        let link_total: i64 = tx.query_row(
            "SELECT COUNT(*) FROM topology_links WHERE workspace_id = ?1",
            [workspace_internal],
            |row| row.get(0),
        )?;
        control.check()?;
        let fetch_limit = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);
        let mut assets = tx
            .prepare(ASSET_PAGE_SELECT)?
            .query_map(
                params![workspace_internal, after_asset_id, fetch_limit],
                asset_from_row,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        let has_more = assets.len() > limit;
        if has_more {
            assets.truncate(limit);
        }
        let next_after_asset_id = if has_more {
            assets.last().map(|asset| asset.asset_id.clone())
        } else {
            None
        };
        #[cfg(test)]
        self.hooks.run_before_snapshot_links();
        control.check()?;
        let page_asset_ids = assets
            .iter()
            .map(|asset| asset.internal_id)
            .collect::<Vec<_>>();
        let (links, links_complete) = load_snapshot_links(
            &tx,
            workspace_internal,
            &page_asset_ids,
            link_limit,
            control,
        )?;
        let page_asset_public = assets
            .iter()
            .map(|asset| asset.asset_id.as_str())
            .collect::<HashSet<_>>();
        let asset_refs =
            load_snapshot_asset_refs(&tx, workspace_internal, &links, &page_asset_public, control)?;
        control.check()?;
        let layout = load_layout(&tx, workspace_internal, workspace_id, DEFAULT_VIEW_KEY)?;
        let mut positions = layout.positions;
        positions.retain(|position| page_asset_public.contains(position.asset_id.as_str()));
        control.check()?;
        let graph_complete = !has_more
            && links_complete
            && u64::try_from(assets.len()).unwrap_or(u64::MAX) == asset_total;
        let layout = TopologyLayout {
            positions,
            ..layout
        };
        tx.commit()?;
        Ok(GraphSnapshot {
            workspace_id: workspace_id.to_string(),
            assets,
            links,
            asset_refs,
            asset_total,
            link_total: u64::try_from(link_total).unwrap_or(0),
            next_after_asset_id,
            has_more,
            links_complete,
            graph_complete,
            layout,
        })
    }

    /// Workspace-local inventory counts from one read transaction. Managed
    /// devices are streamed in bounded keyset batches to `visit_devices`, where
    /// the caller combines live runtime readiness because it is not SQLite
    /// state. The transaction snapshot guarantees the membership set and counts
    /// describe one database state; readiness is sampled per batch while that
    /// snapshot is being read.
    pub(crate) fn workspace_overview<F>(
        &self,
        workspace_id: &str,
        control: &TopologyQueryControl,
        visit_devices: F,
    ) -> TopologyResult<WorkspaceOverview>
    where
        F: FnMut(&[WorkspaceOverviewDevice]),
    {
        control.check()?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let workspace_internal = require_workspace_internal(&tx, workspace_id)?;
        let overview = load_workspace_overview(&tx, workspace_internal, control, visit_devices)?;
        control.check()?;
        tx.commit()?;
        Ok(overview)
    }

    pub fn update_manual_link(
        &self,
        workspace_id: &str,
        link_id: &str,
        update: LinkUpdate<'_>,
        expected_revision: u64,
        now_ms: i64,
    ) -> TopologyResult<TopologyLink> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let workspace_internal = require_workspace_internal(&tx, workspace_id)?;
        let current: Option<LinkUpdateRow> = tx
            .query_row(
                "SELECT l.id, l.provenance, sa.asset_id, sp.port_id, ta.asset_id, tp.port_id,
                        l.relation, l.layer, l.label, l.notes, l.revision
                 FROM topology_links l
                 JOIN network_assets sa ON sa.id = l.source_asset_id
                 JOIN network_assets ta ON ta.id = l.target_asset_id
                 LEFT JOIN asset_ports sp ON sp.id = l.source_port_id
                 LEFT JOIN asset_ports tp ON tp.id = l.target_port_id
                 WHERE l.link_id = ?1 AND l.workspace_id = ?2",
                params![link_id, workspace_internal],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                        row.get(9)?,
                        row.get(10)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            internal,
            provenance,
            current_source_asset,
            current_source_port,
            current_target_asset,
            current_target_port,
            current_relation,
            current_layer,
            current_label,
            current_notes,
            revision,
        )) = current
        else {
            return Err(TopologyError::LinkNotFound(link_id.to_string()));
        };
        if provenance != "manual" {
            return Err(TopologyError::LinkNotManual);
        }
        if revision_from_db(revision)? != expected_revision {
            return Err(TopologyError::RevisionConflict);
        }
        // Omitted fields keep the stored value; an explicit null on a required
        // field is rejected by the API before reaching this helper.
        let stored_source = LinkEndpoint {
            asset_id: current_source_asset,
            port_id: current_source_port,
        };
        let stored_target = LinkEndpoint {
            asset_id: current_target_asset,
            port_id: current_target_port,
        };
        let source = update.source.unwrap_or(&stored_source);
        let target = update.target.unwrap_or(&stored_target);
        let relation = validate_enum(
            update.relation.unwrap_or(&current_relation),
            &LINK_RELATIONS,
            "relation",
        )?;
        let layer = validate_enum(
            update.layer.unwrap_or(&current_layer),
            &LINK_LAYERS,
            "layer",
        )?;
        let label = update
            .label
            .map(|value| validate_optional(value, LINK_LABEL_MAX_CHARS, "label"))
            .transpose()?
            .unwrap_or(current_label);
        let notes = update
            .notes
            .map(|value| validate_optional(value, DESCRIPTION_MAX_CHARS, "notes"))
            .transpose()?
            .unwrap_or(current_notes);
        let (source_asset, source_port) = resolve_endpoint(&tx, workspace_internal, source)?;
        let (target_asset, target_port) = resolve_endpoint(&tx, workspace_internal, target)?;
        if source_asset == target_asset {
            return Err(TopologyError::Invalid(
                "a link must connect two distinct assets".into(),
            ));
        }
        let next_revision = expected_revision
            .checked_add(1)
            .ok_or_else(|| TopologyError::Verification("link revision overflow".into()))?;
        let updated = tx.execute(
            "UPDATE topology_links
             SET source_asset_id = ?1, target_asset_id = ?2,
                 source_port_id = ?3, target_port_id = ?4,
                 relation = ?5, layer = ?6, label = ?7, notes = ?8,
                 revision = ?9, updated_at_ms = ?10
             WHERE id = ?11 AND revision = ?12",
            params![
                source_asset,
                target_asset,
                source_port,
                target_port,
                relation,
                layer,
                label,
                notes,
                i64::try_from(next_revision).unwrap_or(i64::MAX),
                now_ms,
                internal,
                revision
            ],
        )?;
        if updated != 1 {
            return Err(TopologyError::RevisionConflict);
        }
        let link = tx.query_row(
            &format!("{} WHERE l.id = ?1", link_select()),
            [internal],
            link_from_row,
        )?;
        tx.commit()?;
        Ok(link)
    }

    pub fn delete_link(
        &self,
        workspace_id: &str,
        link_id: &str,
        expected_revision: u64,
    ) -> TopologyResult<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let workspace_internal = require_workspace_internal(&tx, workspace_id)?;
        let current: Option<(i64, i64)> = tx
            .query_row(
                "SELECT id, revision FROM topology_links
                 WHERE link_id = ?1 AND workspace_id = ?2",
                params![link_id, workspace_internal],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((internal, revision)) = current else {
            return Err(TopologyError::LinkNotFound(link_id.to_string()));
        };
        if revision_from_db(revision)? != expected_revision {
            return Err(TopologyError::RevisionConflict);
        }
        let deleted = tx.execute(
            "DELETE FROM topology_links WHERE id = ?1 AND revision = ?2",
            params![internal, revision],
        )?;
        if deleted != 1 {
            return Err(TopologyError::RevisionConflict);
        }
        tx.commit()?;
        Ok(())
    }

    pub fn get_layout(&self, workspace_id: &str, view_key: &str) -> TopologyResult<TopologyLayout> {
        self.get_layout_controlled(workspace_id, view_key, &TopologyQueryControl::unbounded())
    }

    /// Layout revision, viewport, positions and completeness inside one read
    /// transaction, so the counts cannot disagree with the returned set.
    pub(crate) fn get_layout_controlled(
        &self,
        workspace_id: &str,
        view_key: &str,
        control: &TopologyQueryControl,
    ) -> TopologyResult<TopologyLayout> {
        control.check()?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let workspace_internal = require_workspace_internal(&tx, workspace_id)?;
        let layout = load_layout(&tx, workspace_internal, workspace_id, view_key)?;
        control.check()?;
        tx.commit()?;
        Ok(layout)
    }

    pub fn put_layout(
        &self,
        workspace_id: &str,
        view_key: &str,
        update: LayoutUpdate,
        now_ms: i64,
    ) -> TopologyResult<TopologyLayout> {
        validate_coordinate(update.viewport_x, "viewport.x")?;
        validate_coordinate(update.viewport_y, "viewport.y")?;
        if !update.viewport_zoom.is_finite()
            || !(LAYOUT_MIN_ZOOM..=LAYOUT_MAX_ZOOM).contains(&update.viewport_zoom)
        {
            return Err(TopologyError::Invalid(format!(
                "viewport.zoom must be between {LAYOUT_MIN_ZOOM} and {LAYOUT_MAX_ZOOM}"
            )));
        }
        let mut seen = HashSet::with_capacity(update.positions.len());
        for position in &update.positions {
            validate_coordinate(position.x, "positions[].x")?;
            validate_coordinate(position.y, "positions[].y")?;
            if !seen.insert(position.asset_id.as_str()) {
                return Err(TopologyError::Invalid(format!(
                    "layout positions repeat asset_id {}",
                    position.asset_id
                )));
            }
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let workspace_internal = require_workspace_internal(&tx, workspace_id)?;
        let layout: Option<(i64, i64)> = tx
            .query_row(
                "SELECT id, revision FROM topology_layouts
                 WHERE workspace_id = ?1 AND view_key = ?2",
                params![workspace_internal, view_key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((layout_internal, revision)) = layout else {
            return Err(TopologyError::LayoutNotFound);
        };
        if revision_from_db(revision)? != update.expected_revision {
            return Err(TopologyError::RevisionConflict);
        }
        let assets = workspace_asset_count_conn(&tx, workspace_internal)?;
        let asset_count = i64::try_from(assets).unwrap_or(i64::MAX);
        if asset_count > MAX_LAYOUT_ASSETS {
            return Err(TopologyError::LayoutCapacityExceeded {
                assets: asset_count,
                limit: MAX_LAYOUT_ASSETS,
            });
        }
        for position in &update.positions {
            if scoped_asset_internal(&tx, workspace_internal, &position.asset_id)?.is_none() {
                return Err(TopologyError::Invalid(format!(
                    "layout position references unknown asset {}",
                    position.asset_id
                )));
            }
        }
        tx.execute(
            "DELETE FROM topology_layout_nodes WHERE layout_id = ?1",
            [layout_internal],
        )?;
        {
            let mut insert = tx.prepare(
                "INSERT INTO topology_layout_nodes(layout_id, asset_id, x, y)
                 SELECT ?1, a.id, ?2, ?3 FROM network_assets a
                 LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
                 JOIN workspaces w ON w.id = COALESCE(a.workspace_id, wd.workspace_id)
                 WHERE a.asset_id = ?4 AND w.id = ?5",
            )?;
            for position in &update.positions {
                let inserted = insert.execute(params![
                    layout_internal,
                    position.x,
                    position.y,
                    position.asset_id,
                    workspace_internal
                ])?;
                if inserted != 1 {
                    return Err(TopologyError::Invalid(format!(
                        "layout position references unknown asset {}",
                        position.asset_id
                    )));
                }
            }
        }
        let next_revision = update
            .expected_revision
            .checked_add(1)
            .ok_or_else(|| TopologyError::Verification("layout revision overflow".into()))?;
        let updated = tx.execute(
            "UPDATE topology_layouts
             SET revision = ?1, viewport_x = ?2, viewport_y = ?3, viewport_zoom = ?4,
                 updated_at_ms = ?5
             WHERE id = ?6 AND revision = ?7",
            params![
                i64::try_from(next_revision).unwrap_or(i64::MAX),
                update.viewport_x,
                update.viewport_y,
                update.viewport_zoom,
                now_ms,
                layout_internal,
                revision
            ],
        )?;
        if updated != 1 {
            return Err(TopologyError::RevisionConflict);
        }
        let layout = load_layout(&tx, workspace_internal, workspace_id, view_key)?;
        tx.commit()?;
        Ok(layout)
    }

    /// Best-effort observed-port projection. Runs in its own fenced transaction
    /// after the interface upsert has committed; a missing asset is a no-op.
    pub(crate) fn project_observed_port(
        &self,
        binding: ManagedRouterBinding,
        interface_id: i64,
        interface_name: &str,
        interface_key: &str,
        observed_at_ms: i64,
    ) -> DatabaseResult<bool> {
        if interface_key == "__aggregate__" {
            return Ok(false);
        }
        let label = normalize_observed_port_label(interface_name, interface_key);
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_managed_binding(&tx, binding)?;
        let inserted = tx.execute(
            "INSERT INTO asset_ports(
                 port_id, asset_id, interface_id, label, medium, notes, revision,
                 created_at_ms, updated_at_ms
             )
             SELECT ?1, a.id, i.id, ?2, 'unknown', NULL, 0, ?3, ?3
             FROM network_assets a
             JOIN router_interfaces i ON i.router_id = a.router_id
             WHERE a.router_id = ?4 AND i.id = ?5
             ON CONFLICT(interface_id) DO UPDATE SET
                 label = excluded.label,
                 updated_at_ms = excluded.updated_at_ms",
            params![
                uuid::Uuid::new_v4().to_string(),
                label,
                observed_at_ms,
                binding.router_id,
                interface_id
            ],
        )?;
        tx.commit()?;
        Ok(inserted != 0)
    }

    /// Best-effort interface retirement. Never creates or retires the aggregate
    /// interface and never deletes rows. Runs under the managed-device fence.
    pub(crate) fn retire_absent_interfaces(
        &self,
        binding: ManagedRouterBinding,
        active_interface_keys: &[String],
        observed_at_ms: i64,
    ) -> DatabaseResult<usize> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_managed_binding(&tx, binding)?;
        let mut changed = tx.execute(
            "UPDATE router_interfaces SET retired_at_ms = ?1
             WHERE router_id = ?2 AND interface_key <> '__aggregate__'
               AND retired_at_ms IS NULL",
            params![observed_at_ms, binding.router_id],
        )?;
        let mut seen = HashSet::with_capacity(active_interface_keys.len());
        let active_keys = active_interface_keys
            .iter()
            .filter(|key| !key.is_empty() && seen.insert(key.as_str()))
            .collect::<Vec<_>>();
        for chunk in active_keys.chunks(500) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "UPDATE router_interfaces SET retired_at_ms = NULL
                 WHERE router_id = ? AND interface_key <> '__aggregate__'
                   AND interface_key IN ({placeholders})"
            );
            let mut values = Vec::with_capacity(chunk.len() + 1);
            values.push(rusqlite::types::Value::Integer(binding.router_id));
            values.extend(
                chunk
                    .iter()
                    .map(|key| rusqlite::types::Value::Text((*key).to_string())),
            );
            changed += tx.execute(&sql, rusqlite::params_from_iter(values))?;
        }
        tx.commit()?;
        Ok(changed)
    }
}
