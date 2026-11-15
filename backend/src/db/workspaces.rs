use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};

use super::topology::{self, TopologyError, TopologyQueryControl};
use super::TrafficDb;

/// Manual workspace-creation admission limit. The v9 backfill never applies it.
pub const MAX_WORKSPACES: i64 = 64;
/// Maximum member-device page size.
pub const MAX_WORKSPACE_DEVICES_PAGE: usize = 500;
/// Default member-device page size.
pub const DEFAULT_WORKSPACE_DEVICES_PAGE: usize = 200;

const NAME_MAX_CHARS: usize = 64;
const DESCRIPTION_MAX_CHARS: usize = 500;

/// Workspace persistence failures. HTTP status and envelope codes are mapped
/// in `error.rs`; this module never builds a response.
#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
    #[error("no workspace exists")]
    Required,
    #[error("workspace_id is required when no default workspace applies")]
    Ambiguous,
    #[error("workspace {0} was not found")]
    NotFound(String),
    #[error("registration workspace {0} was not found")]
    RegistrationWorkspaceNotFound(String),
    #[error("workspace name is already in use")]
    NameConflict,
    #[error("workspace revision does not match")]
    RevisionConflict,
    #[error("workspace still has {devices} member devices and {assets} unmanaged assets")]
    NotEmpty { devices: u64, assets: u64 },
    #[error("the device's asset has topology links")]
    DeviceHasLinks,
    #[error("the workspace limit of {limit} has been reached")]
    LimitReached { limit: i64 },
    #[error("invalid workspace metadata: {0}")]
    Invalid(String),
    #[error("managed device {0} was not found")]
    DeviceNotFound(String),
    #[error("device {0} is not managed")]
    DeviceNotManaged(String),
    #[error("workspace invariant failed: {0}")]
    Verification(String),
    #[error("workspace query was cancelled")]
    Cancelled,
    #[error("workspace query exceeded its processing deadline")]
    TimedOut,
    #[error(transparent)]
    Database(#[from] rusqlite::Error),
}

pub type WorkspaceResult<T> = Result<T, WorkspaceError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub workspace_id: String,
    pub name: String,
    pub description: Option<String>,
    pub revision: u64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// One managed-device membership row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceDevice {
    pub router_id: i64,
    pub device_id: String,
    pub added_at_ms: i64,
}

/// One bounded member-device page ordered by the public device id. The cursor
/// is the last returned device id; pages are keyset-paginated and are not a
/// snapshot across separate requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceDevicePage {
    pub devices: Vec<WorkspaceDevice>,
    pub total: u64,
    pub next_after_device_id: Option<String>,
    pub complete: bool,
}

/// Partial metadata update. `Some(None)` clears the description.
#[derive(Debug, Clone, Copy, Default)]
pub struct WorkspaceMetadataUpdate<'a> {
    pub name: Option<&'a str>,
    pub description: Option<Option<&'a str>>,
}

/// One workspace plus its member-device count, for the Workspace list route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceSummary {
    pub workspace: Workspace,
    pub device_count: u64,
    pub asset_count: u64,
}

fn map_topology_error(error: TopologyError) -> WorkspaceError {
    match error {
        TopologyError::Database(error) => WorkspaceError::Database(error),
        TopologyError::Cancelled => WorkspaceError::Cancelled,
        TopologyError::TimedOut => WorkspaceError::TimedOut,
        other => WorkspaceError::Verification(other.to_string()),
    }
}

fn aliased_workspace_columns(alias: &str) -> String {
    WORKSPACE_COLUMNS
        .split(", ")
        .map(|column| format!("{alias}.{column}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn workspace_from_row(row: &Row<'_>) -> rusqlite::Result<Workspace> {
    let revision: i64 = row.get(3)?;
    Ok(Workspace {
        workspace_id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        revision: u64::try_from(revision).map_err(|_| rusqlite::Error::InvalidQuery)?,
        created_at_ms: row.get(4)?,
        updated_at_ms: row.get(5)?,
    })
}

const WORKSPACE_COLUMNS: &str =
    "workspace_id, name, description, revision, created_at_ms, updated_at_ms";

fn internal_workspace_id(conn: &Connection, workspace_id: &str) -> WorkspaceResult<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM workspaces WHERE workspace_id = ?1",
            [workspace_id],
            |row| row.get(0),
        )
        .optional()?)
}

fn default_internal_workspace_id(tx: &Transaction<'_>) -> WorkspaceResult<Option<i64>> {
    Ok(tx
        .query_row(
            "SELECT d.workspace_id FROM workspace_defaults d
             JOIN workspaces w ON w.id = d.workspace_id
             WHERE d.id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?)
}

fn validate_name(name: &str) -> WorkspaceResult<String> {
    let name = name.trim();
    if !(1..=NAME_MAX_CHARS).contains(&name.chars().count()) {
        return Err(WorkspaceError::Invalid(format!(
            "name must contain 1 to {NAME_MAX_CHARS} characters"
        )));
    }
    Ok(name.to_string())
}

fn validate_description(description: Option<&str>) -> WorkspaceResult<Option<String>> {
    if description.is_some_and(|value| value.chars().count() > DESCRIPTION_MAX_CHARS) {
        return Err(WorkspaceError::Invalid(format!(
            "description must contain at most {DESCRIPTION_MAX_CHARS} characters"
        )));
    }
    Ok(description.map(str::to_string))
}

fn name_taken(tx: &Transaction<'_>, name: &str, excluding: Option<i64>) -> WorkspaceResult<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM workspaces
             WHERE name COLLATE NOCASE = ?1 AND (?2 IS NULL OR id <> ?2)
         )",
        params![name, excluding],
        |row| row.get(0),
    )?)
}

fn load_workspace_by_id(
    tx: &Transaction<'_>,
    internal_id: i64,
) -> WorkspaceResult<Option<Workspace>> {
    Ok(tx
        .query_row(
            &format!("SELECT {WORKSPACE_COLUMNS} FROM workspaces WHERE id = ?1"),
            [internal_id],
            workspace_from_row,
        )
        .optional()?)
}

impl TrafficDb {
    pub fn create_workspace(
        &self,
        name: &str,
        description: Option<&str>,
        now_ms: i64,
    ) -> WorkspaceResult<Workspace> {
        let name = validate_name(name)?;
        let description = validate_description(description)?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM workspaces", [], |row| row.get(0))?;
        if count >= MAX_WORKSPACES {
            return Err(WorkspaceError::LimitReached {
                limit: MAX_WORKSPACES,
            });
        }
        if name_taken(&tx, &name, None)? {
            return Err(WorkspaceError::NameConflict);
        }
        let workspace_id = uuid::Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO workspaces(workspace_id, name, description, revision, created_at_ms,
                                    updated_at_ms)
             VALUES(?1, ?2, ?3, 0, ?4, ?4)",
            params![workspace_id, name, description, now_ms],
        )?;
        let internal_id = tx.last_insert_rowid();
        topology::insert_default_layout(&tx, internal_id, now_ms).map_err(map_topology_error)?;
        let workspace = load_workspace_by_id(&tx, internal_id)?
            .ok_or_else(|| WorkspaceError::Verification("created workspace is missing".into()))?;
        tx.commit()?;
        Ok(workspace)
    }

    pub fn get_workspace(&self, workspace_id: &str) -> WorkspaceResult<Option<Workspace>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        Ok(conn
            .query_row(
                &format!("SELECT {WORKSPACE_COLUMNS} FROM workspaces WHERE workspace_id = ?1"),
                [workspace_id],
                workspace_from_row,
            )
            .optional()?)
    }

    pub fn list_workspaces(&self) -> WorkspaceResult<Vec<Workspace>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let mut statement = conn.prepare(&format!(
            "SELECT {WORKSPACE_COLUMNS} FROM workspaces
             ORDER BY name COLLATE NOCASE, id
             LIMIT ?1"
        ))?;
        let rows = statement.query_map([MAX_WORKSPACES], workspace_from_row)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Workspace list projection with the member-device count computed by one
    /// aggregate subquery per row. Totals never materialize membership rows.
    pub fn list_workspace_summaries(&self) -> WorkspaceResult<Vec<WorkspaceSummary>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let mut statement = conn.prepare(&format!(
            "SELECT {}, (SELECT COUNT(*) FROM workspace_devices wd
                          WHERE wd.workspace_id = w.id),
                    (SELECT COUNT(*) FROM workspace_devices wd
                     JOIN network_assets a ON a.router_id = wd.router_id
                     WHERE wd.workspace_id = w.id)
                  + (SELECT COUNT(*) FROM network_assets a
                     INDEXED BY idx_network_assets_workspace
                     WHERE a.workspace_id = w.id AND a.router_id IS NULL)
             FROM workspaces w
             ORDER BY w.name COLLATE NOCASE, w.id
             LIMIT ?1",
            aliased_workspace_columns("w")
        ))?;
        let rows = statement.query_map([MAX_WORKSPACES], |row| {
            Ok(WorkspaceSummary {
                workspace: workspace_from_row(row)?,
                device_count: u64::try_from(row.get::<_, i64>(6)?).unwrap_or(0),
                asset_count: u64::try_from(row.get::<_, i64>(7)?).unwrap_or(0),
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn default_workspace(&self) -> WorkspaceResult<Option<Workspace>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        Ok(conn
            .query_row(
                &format!(
                    "SELECT {} FROM workspaces w
                     JOIN workspace_defaults d ON d.workspace_id = w.id
                     WHERE d.id = 1",
                    aliased_workspace_columns("w")
                ),
                [],
                workspace_from_row,
            )
            .optional()?)
    }

    pub fn update_workspace(
        &self,
        workspace_id: &str,
        update: WorkspaceMetadataUpdate<'_>,
        expected_revision: u64,
        now_ms: i64,
    ) -> WorkspaceResult<Workspace> {
        let requested_name = update.name.map(validate_name).transpose()?;
        let requested_description = update
            .description
            .map(|value| validate_description(value))
            .transpose()?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: Option<(i64, String, Option<String>, i64)> = tx
            .query_row(
                "SELECT id, name, description, revision FROM workspaces WHERE workspace_id = ?1",
                [workspace_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((internal_id, current_name, current_description, revision)) = current else {
            return Err(WorkspaceError::NotFound(workspace_id.to_string()));
        };
        if u64::try_from(revision).ok() != Some(expected_revision) {
            return Err(WorkspaceError::RevisionConflict);
        }
        let name = requested_name.unwrap_or(current_name);
        let description = requested_description.unwrap_or(current_description);
        if name_taken(&tx, &name, Some(internal_id))? {
            return Err(WorkspaceError::NameConflict);
        }
        tx.execute(
            "UPDATE workspaces
             SET name = ?1, description = ?2, revision = revision + 1, updated_at_ms = ?3
             WHERE id = ?4",
            params![name, description, now_ms, internal_id],
        )?;
        let workspace = load_workspace_by_id(&tx, internal_id)?
            .ok_or_else(|| WorkspaceError::Verification("updated workspace is missing".into()))?;
        tx.commit()?;
        Ok(workspace)
    }

    /// Deletes an empty workspace. The default marker cascades, so an unscoped
    /// registration afterwards falls back to a sole workspace or fails closed.
    pub fn delete_workspace(
        &self,
        workspace_id: &str,
        expected_revision: u64,
    ) -> WorkspaceResult<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: Option<(i64, i64)> = tx
            .query_row(
                "SELECT id, revision FROM workspaces WHERE workspace_id = ?1",
                [workspace_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((internal_id, revision)) = current else {
            return Err(WorkspaceError::NotFound(workspace_id.to_string()));
        };
        if u64::try_from(revision).ok() != Some(expected_revision) {
            return Err(WorkspaceError::RevisionConflict);
        }
        // Foreign keys also refuse a non-empty delete, but the backend must
        // report both counts and the specific conflict code.
        let devices: i64 = tx.query_row(
            "SELECT COUNT(*) FROM workspace_devices WHERE workspace_id = ?1",
            [internal_id],
            |row| row.get(0),
        )?;
        let assets: i64 = tx.query_row(
            "SELECT COUNT(*) FROM network_assets a
             INDEXED BY idx_network_assets_workspace
             WHERE a.workspace_id = ?1 AND a.router_id IS NULL",
            [internal_id],
            |row| row.get(0),
        )?;
        if devices != 0 || assets != 0 {
            return Err(WorkspaceError::NotEmpty {
                devices: u64::try_from(devices).unwrap_or(u64::MAX),
                assets: u64::try_from(assets).unwrap_or(u64::MAX),
            });
        }
        tx.execute("DELETE FROM workspaces WHERE id = ?1", [internal_id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn workspace_count(&self) -> WorkspaceResult<u64> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM workspaces", [], |row| row.get(0))?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    pub fn workspace_device_count(&self, workspace_id: &str) -> WorkspaceResult<u64> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let internal_id: Option<i64> = conn
            .query_row(
                "SELECT id FROM workspaces WHERE workspace_id = ?1",
                [workspace_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(internal_id) = internal_id else {
            return Err(WorkspaceError::NotFound(workspace_id.to_string()));
        };
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM workspace_devices WHERE workspace_id = ?1",
            [internal_id],
            |row| row.get(0),
        )?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    /// Effective asset count for one workspace: managed assets through their
    /// membership plus unmanaged assets stored on the workspace row.
    pub fn workspace_asset_count(&self, workspace_id: &str) -> WorkspaceResult<u64> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let internal_id = internal_workspace_id(&conn, workspace_id)?
            .ok_or_else(|| WorkspaceError::NotFound(workspace_id.to_string()))?;
        topology::workspace_asset_count_conn(&conn, internal_id).map_err(map_topology_error)
    }

    /// Explicit membership lookup for one managed identity. Returns `None` for
    /// unknown, history-only, deleted, and never-registered identities.
    pub fn workspace_for_device(&self, device_id: &str) -> WorkspaceResult<Option<Workspace>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        Ok(conn
            .query_row(
                &format!(
                    "SELECT {} FROM workspaces w
                     JOIN workspace_devices wd ON wd.workspace_id = w.id
                     JOIN routers r ON r.id = wd.router_id
                     WHERE r.internal_uuid = ?1",
                    aliased_workspace_columns("w")
                ),
                [device_id],
                workspace_from_row,
            )
            .optional()?)
    }

    /// One bounded membership page ordered by the public device id, which is
    /// the ADR ordering key. The query reads only the requested workspace's
    /// membership index and probes `routers` by primary key; ordering is then
    /// resolved inside that bounded row set, so the work is proportional to
    /// the workspace's member count and never to the global device table, and
    /// the response is always `LIMIT`-bounded.
    ///
    /// The page is stable for an unchanged dataset only. Concurrent membership
    /// insertion, deletion or movement can skip or repeat entries between
    /// separate requests; there is no snapshot token.
    pub fn list_workspace_devices(
        &self,
        workspace_id: &str,
        limit: usize,
        after_device_id: Option<&str>,
    ) -> WorkspaceResult<WorkspaceDevicePage> {
        self.list_workspace_devices_controlled(
            workspace_id,
            limit,
            after_device_id,
            &TopologyQueryControl::unbounded(),
        )
    }

    /// Membership page and total from one read transaction.
    pub(crate) fn list_workspace_devices_controlled(
        &self,
        workspace_id: &str,
        limit: usize,
        after_device_id: Option<&str>,
        control: &TopologyQueryControl,
    ) -> WorkspaceResult<WorkspaceDevicePage> {
        let limit = limit.clamp(1, MAX_WORKSPACE_DEVICES_PAGE);
        control.check().map_err(map_topology_error)?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let internal_id: Option<i64> = tx
            .query_row(
                "SELECT id FROM workspaces WHERE workspace_id = ?1",
                [workspace_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(internal_id) = internal_id else {
            return Err(WorkspaceError::NotFound(workspace_id.to_string()));
        };
        control.check().map_err(map_topology_error)?;
        let total: i64 = tx.query_row(
            "SELECT COUNT(*) FROM workspace_devices WHERE workspace_id = ?1",
            [internal_id],
            |row| row.get(0),
        )?;
        control.check().map_err(map_topology_error)?;
        let mut statement = tx.prepare(
            "SELECT wd.router_id, r.internal_uuid, wd.added_at_ms
             FROM routers r
             JOIN workspace_devices wd ON wd.router_id = r.id
             WHERE wd.workspace_id = ?1 AND (?2 IS NULL OR r.internal_uuid > ?2)
             ORDER BY r.internal_uuid
             LIMIT ?3",
        )?;
        let fetch_limit = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);
        let rows =
            statement.query_map(params![internal_id, after_device_id, fetch_limit], |row| {
                Ok(WorkspaceDevice {
                    router_id: row.get(0)?,
                    device_id: row.get(1)?,
                    added_at_ms: row.get(2)?,
                })
            })?;
        let mut devices = rows.collect::<Result<Vec<_>, _>>()?;
        drop(statement);
        control.check().map_err(map_topology_error)?;
        let complete = devices.len() <= limit;
        let next_after_device_id = if complete {
            None
        } else {
            devices.truncate(limit);
            devices.last().map(|device| device.device_id.clone())
        };
        tx.commit()?;
        Ok(WorkspaceDevicePage {
            devices,
            total: u64::try_from(total).unwrap_or(0),
            next_after_device_id,
            complete,
        })
    }

    /// Moves one managed device to another workspace without touching its
    /// identity, configuration, credentials, runtime generation or history.
    ///
    /// Graph scope moves atomically: a linked asset refuses the move with
    /// `device_has_links`, and source-workspace layout positions for the moved
    /// asset are removed in the same transaction. Repeating the same move is
    /// idempotent and leaves stored positions intact.
    pub fn move_device(
        &self,
        target_workspace_id: &str,
        device_id: &str,
        _now_ms: i64,
    ) -> WorkspaceResult<Workspace> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let target_internal = internal_workspace_id(&tx, target_workspace_id)?
            .ok_or_else(|| WorkspaceError::NotFound(target_workspace_id.to_string()))?;
        let router: Option<(i64, String, Option<i64>)> = tx
            .query_row(
                "SELECT id, management_state, deleted_at_ms FROM routers
                 WHERE internal_uuid = ?1",
                [device_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((router_id, management_state, deleted_at_ms)) = router else {
            return Err(WorkspaceError::DeviceNotFound(device_id.to_string()));
        };
        if management_state != "managed" || deleted_at_ms.is_some() {
            return Err(WorkspaceError::DeviceNotManaged(device_id.to_string()));
        }
        let current: Option<i64> = tx
            .query_row(
                "SELECT workspace_id FROM workspace_devices WHERE router_id = ?1",
                [router_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(current) = current else {
            return Err(WorkspaceError::Verification(format!(
                "managed device {device_id} has no workspace membership"
            )));
        };
        if current != target_internal {
            if topology::device_asset_has_links(&tx, router_id).map_err(map_topology_error)? {
                return Err(WorkspaceError::DeviceHasLinks);
            }
            topology::remove_source_layout_positions(&tx, router_id, current)
                .map_err(map_topology_error)?;
            let updated = tx.execute(
                "UPDATE workspace_devices SET workspace_id = ?1 WHERE router_id = ?2",
                params![target_internal, router_id],
            )?;
            if updated != 1 {
                return Err(WorkspaceError::Verification(
                    "workspace membership changed during move".into(),
                ));
            }
        }
        verify_membership(&tx, router_id, target_internal)?;
        topology::verify_managed_asset(&tx, router_id).map_err(map_topology_error)?;
        let workspace = load_workspace_by_id(&tx, target_internal)?
            .ok_or_else(|| WorkspaceError::NotFound(target_workspace_id.to_string()))?;
        tx.commit()?;
        Ok(workspace)
    }
}

/// Resolves the owning workspace for a registration inside its transaction.
/// Explicit ids are validated, never repaired; the implicit path is the
/// designated default, then a sole workspace, then a fail-closed error.
pub(crate) fn resolve_registration_workspace(
    tx: &Transaction<'_>,
    explicit_workspace_id: Option<&str>,
) -> WorkspaceResult<i64> {
    if let Some(workspace_id) = explicit_workspace_id {
        if workspace_id.trim().is_empty() {
            return Err(WorkspaceError::Invalid(
                "workspace_id must not be empty".into(),
            ));
        }
        return internal_workspace_id(tx, workspace_id)?.ok_or_else(|| {
            WorkspaceError::RegistrationWorkspaceNotFound(workspace_id.to_string())
        });
    }
    if let Some(workspace_id) = default_internal_workspace_id(tx)? {
        return Ok(workspace_id);
    }
    let mut statement = tx.prepare("SELECT id FROM workspaces ORDER BY id LIMIT 2")?;
    let workspaces = statement
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    match workspaces.as_slice() {
        [] => Err(WorkspaceError::Required),
        [workspace_id] => Ok(*workspace_id),
        _ => Err(WorkspaceError::Ambiguous),
    }
}

pub(crate) fn insert_registration_membership(
    tx: &Transaction<'_>,
    router_id: i64,
    workspace_id: i64,
    now_ms: i64,
) -> WorkspaceResult<()> {
    tx.execute(
        "INSERT INTO workspace_devices(router_id, workspace_id, added_at_ms)
         VALUES(?1, ?2, ?3)",
        params![router_id, workspace_id, now_ms],
    )?;
    Ok(())
}

/// Registration/move post-condition: the router is managed and owns exactly
/// one membership row, pointing at the expected workspace.
pub(crate) fn verify_membership(
    tx: &Transaction<'_>,
    router_id: i64,
    workspace_id: i64,
) -> WorkspaceResult<()> {
    let state: Option<String> = tx
        .query_row(
            "SELECT management_state FROM routers WHERE id = ?1",
            [router_id],
            |row| row.get(0),
        )
        .optional()?;
    let memberships: i64 = tx.query_row(
        "SELECT COUNT(*) FROM workspace_devices WHERE router_id = ?1",
        [router_id],
        |row| row.get(0),
    )?;
    let points_at_target: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM workspace_devices
                       WHERE router_id = ?1 AND workspace_id = ?2)",
        params![router_id, workspace_id],
        |row| row.get(0),
    )?;
    if state.as_deref() != Some("managed") || memberships != 1 || !points_at_target {
        return Err(WorkspaceError::Verification(format!(
            "router {router_id} is not managed with exactly one membership in workspace \
             {workspace_id} (state={state:?}, memberships={memberships})"
        )));
    }
    Ok(())
}
