use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use axum::{extract::State, http::StatusCode, Json};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::managed_devices::detail_body;
use crate::db::device_config::ManagedDeviceRow;
use crate::db::{
    Workspace, WorkspaceError, WorkspaceMetadataUpdate, DEFAULT_WORKSPACE_DEVICES_PAGE,
    MAX_WORKSPACE_DEVICES_PAGE,
};
use crate::error::{ApiJson, ApiPath, ApiQuery, AppError};
use crate::state::AppState;

/// Member-device cursors are opaque, versioned and validated on decode. The
/// payload is the last returned public device id, which is also the page
/// ordering key. Pages are stable for an unchanged dataset but are not a
/// snapshot across requests: concurrent membership insertion, deletion or
/// movement can skip or repeat entries between pages. The `wm1:` prefix makes
/// any other cursor scheme (including the pre-release `wd1:` form) invalid.
const CURSOR_PREFIX: &str = "wm1:";
/// Bounds the decode path before it allocates or parses anything.
const CURSOR_MAX_LEN: usize = 512;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn encode_cursor(device_id: &str) -> String {
    encode_cursor_with_prefix(CURSOR_PREFIX, device_id)
}

fn decode_cursor(raw: &str) -> Result<String, AppError> {
    decode_cursor_with_prefix(CURSOR_PREFIX, raw)
}

/// Opaque, versioned cursors. The prefix makes another endpoint's cursor scheme
/// invalid instead of silently reinterpretable. The payload is the last
/// returned public id, which is also the page ordering key.
pub(crate) fn encode_cursor_with_prefix(prefix: &str, key: &str) -> String {
    format!("{prefix}{}", URL_SAFE_NO_PAD.encode(key.as_bytes()))
}

pub(crate) fn decode_cursor_with_prefix(prefix: &str, raw: &str) -> Result<String, AppError> {
    let invalid = || AppError::InvalidData("cursor is invalid".into());
    if raw.len() > CURSOR_MAX_LEN {
        return Err(invalid());
    }
    let encoded = raw.strip_prefix(prefix).ok_or_else(invalid)?;
    if encoded.is_empty() {
        return Err(invalid());
    }
    let bytes = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| invalid())?;
    String::from_utf8(bytes).map_err(|_| invalid())
}

/// Server-generated workspace identifiers are UUIDs. Malformed or oversized
/// path ids are rejected as 400 `invalid_path` before any database work; a
/// syntactically valid but unknown id stays 404. Device identifiers are
/// deliberately not constrained here because legacy device ids are not UUIDs.
pub(crate) fn workspace_path_id(raw: &str) -> Result<&str, AppError> {
    uuid_path_id(raw, "workspace_id")
}

pub(super) fn uuid_path_id<'a>(raw: &'a str, field: &str) -> Result<&'a str, AppError> {
    if raw.len() > 64 || uuid::Uuid::parse_str(raw).is_err() {
        return Err(AppError::InvalidRequest {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_path",
            message: format!("{field} must be a UUID"),
        });
    }
    Ok(raw)
}

/// Workspace summary/detail payload. `asset_count` is the effective total:
/// managed assets through their membership plus unmanaged assets stored on the
/// workspace row.
fn workspace_body(workspace: &Workspace, device_count: u64, asset_count: u64) -> Value {
    json!({
        "workspace_id": workspace.workspace_id,
        "name": workspace.name,
        "description": workspace.description,
        "revision": workspace.revision,
        "device_count": device_count,
        "asset_count": asset_count,
        "created_at_ms": workspace.created_at_ms,
        "updated_at_ms": workspace.updated_at_ms,
    })
}

fn missing_workspace(workspace_id: &str) -> AppError {
    WorkspaceError::NotFound(workspace_id.to_string()).into()
}

/// GET /api/workspaces
pub async fn list_workspaces(State(state): State<Arc<AppState>>) -> Result<Json<Value>, AppError> {
    let summaries = state.traffic_db.list_workspace_summaries()?;
    Ok(Json(Value::Array(
        summaries
            .iter()
            .map(|summary| {
                workspace_body(
                    &summary.workspace,
                    summary.device_count,
                    summary.asset_count,
                )
            })
            .collect(),
    )))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateWorkspaceRequest {
    name: String,
    #[serde(default)]
    description: Option<String>,
}

/// POST /api/workspaces
pub async fn create_workspace(
    State(state): State<Arc<AppState>>,
    ApiJson(body): ApiJson<CreateWorkspaceRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let workspace =
        state
            .traffic_db
            .create_workspace(&body.name, body.description.as_deref(), now_ms())?;
    Ok((StatusCode::CREATED, Json(workspace_body(&workspace, 0, 0))))
}

/// GET /api/workspaces/{workspace_id}
pub async fn get_workspace(
    State(state): State<Arc<AppState>>,
    ApiPath(workspace_id): ApiPath<String>,
) -> Result<Json<Value>, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let workspace = state
        .traffic_db
        .get_workspace(workspace_id)?
        .ok_or_else(|| missing_workspace(workspace_id))?;
    let device_count = state.traffic_db.workspace_device_count(workspace_id)?;
    let asset_count = state.traffic_db.workspace_asset_count(workspace_id)?;
    Ok(Json(workspace_body(&workspace, device_count, asset_count)))
}

/// Distinguishes an omitted field (`None`) from an explicit null
/// (`Some(None)`); serde's own `Option` handling collapses both to `None`.
pub(super) fn deserialize_nullable<'de, D, T>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

pub(super) fn non_null_patch<T>(
    value: Option<Option<T>>,
    field: &str,
) -> Result<Option<T>, AppError> {
    match value {
        None => Ok(None),
        Some(None) => Err(AppError::InvalidData(format!(
            "{field} must not be null; omit it to keep the stored value"
        ))),
        Some(Some(value)) => Ok(Some(value)),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateWorkspaceRequest {
    /// Omitted keeps the stored value; explicit null is invalid.
    #[serde(default, deserialize_with = "deserialize_nullable")]
    name: Option<Option<String>>,
    /// Omitted keeps the stored value; explicit null clears it.
    #[serde(default, deserialize_with = "deserialize_nullable")]
    description: Option<Option<String>>,
    expected_revision: u64,
}

/// PUT /api/workspaces/{workspace_id}
pub async fn update_workspace(
    State(state): State<Arc<AppState>>,
    ApiPath(workspace_id): ApiPath<String>,
    ApiJson(body): ApiJson<UpdateWorkspaceRequest>,
) -> Result<Json<Value>, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let name = non_null_patch(body.name, "name")?;
    let update = WorkspaceMetadataUpdate {
        name: name.as_deref(),
        description: body.description.as_ref().map(|value| value.as_deref()),
    };
    let workspace = state.traffic_db.update_workspace(
        workspace_id,
        update,
        body.expected_revision,
        now_ms(),
    )?;
    let device_count = state.traffic_db.workspace_device_count(workspace_id)?;
    let asset_count = state.traffic_db.workspace_asset_count(workspace_id)?;
    Ok(Json(workspace_body(&workspace, device_count, asset_count)))
}

#[derive(Debug, Deserialize)]
pub struct ExpectedRevisionQuery {
    expected_revision: u64,
}

/// DELETE /api/workspaces/{workspace_id}
pub async fn delete_workspace(
    State(state): State<Arc<AppState>>,
    ApiPath(workspace_id): ApiPath<String>,
    ApiQuery(query): ApiQuery<ExpectedRevisionQuery>,
) -> Result<StatusCode, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    state
        .traffic_db
        .delete_workspace(workspace_id, query.expected_revision)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct WorkspaceDeviceQuery {
    limit: Option<usize>,
    cursor: Option<String>,
}

pub(super) fn page_limit(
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

/// GET /api/workspaces/{workspace_id}/devices
pub async fn list_workspace_devices(
    State(state): State<Arc<AppState>>,
    ApiPath(workspace_id): ApiPath<String>,
    ApiQuery(query): ApiQuery<WorkspaceDeviceQuery>,
) -> Result<Json<Value>, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    let limit = page_limit(
        query.limit,
        DEFAULT_WORKSPACE_DEVICES_PAGE,
        MAX_WORKSPACE_DEVICES_PAGE,
        "limit",
    )?;
    let after_device_id = query.cursor.as_deref().map(decode_cursor).transpose()?;
    let traffic_db = state.traffic_db.clone();
    let workspace = workspace_id.to_string();
    // Membership page, total and the page's managed-device rows come from one
    // bounded read under the topology query limit, so the reported total always
    // describes the same membership set as the returned entries.
    let (page, rows) = crate::api::topology::run_topology_read(&state, move |control| {
        let page = traffic_db.list_workspace_devices_controlled(
            &workspace,
            limit,
            after_device_id.as_deref(),
            &control,
        )?;
        let router_ids = page
            .devices
            .iter()
            .map(|member| member.router_id)
            .collect::<Vec<_>>();
        let rows = traffic_db.live_managed_device_rows(&router_ids)?;
        Ok::<_, WorkspaceError>((page, rows))
    })
    .await?;
    let mut rows = rows
        .into_iter()
        .map(|row| (row.router_id, row))
        .collect::<HashMap<i64, ManagedDeviceRow>>();
    let now = Instant::now();
    let mut devices = Vec::with_capacity(page.devices.len());
    for member in &page.devices {
        // A device tombstoned between the membership read and this bounded
        // detail read is no longer an active member of any page.
        let Some(row) = rows.remove(&member.router_id) else {
            continue;
        };
        let readiness = state.device_coordinator.readiness_for(&row.device_id);
        let mut body = detail_body(&row, readiness, now);
        // The page's scope is authoritative for the entries it returns.
        body["workspace_id"] = json!(workspace_id);
        body["added_at_ms"] = json!(member.added_at_ms);
        devices.push(body);
    }
    let next_cursor = page.next_after_device_id.as_deref().map(encode_cursor);
    Ok(Json(json!({
        "devices": devices,
        "total": page.total,
        "page": {
            "limit": limit,
            "cursor": query.cursor,
            "next_cursor": next_cursor,
            "has_more": next_cursor.is_some(),
        },
    })))
}

/// Empty membership-move body. Unknown fields are rejected so a client cannot
/// smuggle connection or credential changes into a scope change.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveDeviceRequest {}

/// PUT /api/workspaces/{workspace_id}/devices/{device_id}
pub async fn move_workspace_device(
    State(state): State<Arc<AppState>>,
    ApiPath((workspace_id, device_id)): ApiPath<(String, String)>,
    ApiJson(_body): ApiJson<MoveDeviceRequest>,
) -> Result<Json<Value>, AppError> {
    let workspace_id = workspace_path_id(&workspace_id)?;
    match state
        .traffic_db
        .move_device(workspace_id, &device_id, now_ms())
    {
        Ok(_) => Ok(Json(json!({
            "workspace_id": workspace_id,
            "device_id": device_id,
        }))),
        // A tombstoned identity is gone on membership routes; a history-only
        // identity keeps the existing not-managed conflict.
        Err(WorkspaceError::DeviceNotManaged(id)) => {
            let deleted = state
                .traffic_db
                .find_managed_device(&id)?
                .is_some_and(|row| row.management_state == "deleted");
            if deleted {
                Err(AppError::Gone(format!("managed device {id} was deleted")))
            } else {
                Err(WorkspaceError::DeviceNotManaged(id).into())
            }
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::{decode_cursor, encode_cursor, workspace_path_id};
    use crate::error::AppError;
    use axum::http::StatusCode;

    #[test]
    fn cursor_round_trips_public_ids_and_rejects_foreign_values() {
        for device_id in [
            "8f0f0f6a-1c5f-4d4e-9b3a-2f9f1e6a1c2d",
            "router/a_b",
            "legacy:device/001",
            "legacy-ü-device",
        ] {
            assert_eq!(decode_cursor(&encode_cursor(device_id)).unwrap(), device_id);
        }
        let long = "x".repeat(200);
        assert_eq!(decode_cursor(&encode_cursor(&long)).unwrap(), long);

        // The pre-release internal-key scheme, unversioned payloads, empty
        // payloads, invalid base64, invalid UTF-8 and oversized values are all
        // rejected instead of being reinterpreted.
        for raw in [
            "wd1:1f".to_string(),
            "1f".to_string(),
            "wm1:".to_string(),
            "wm1:!!".to_string(),
            "wm1:_w".to_string(),
            format!("wm1:{}", "A".repeat(600)),
        ] {
            assert!(
                matches!(decode_cursor(&raw), Err(AppError::InvalidData(_))),
                "{raw}"
            );
        }
    }

    #[test]
    fn workspace_path_id_accepts_only_bounded_uuid_syntax() {
        let valid = "8f0f0f6a-1c5f-4d4e-9b3a-2f9f1e6a1c2d";
        assert_eq!(workspace_path_id(valid).unwrap(), valid);
        // Syntactically valid but unknown ids pass the syntax gate and reach
        // the database, which reports 404.
        let unknown = "8f0f0f6a-1c5f-4d4e-9b3a-2f9f1e6a1c2e";
        assert_eq!(workspace_path_id(unknown).unwrap(), unknown);

        for invalid in [
            "not-a-uuid".to_string(),
            String::new(),
            "device/A".to_string(),
            "a".repeat(65),
            "x".repeat(4096),
        ] {
            let error = workspace_path_id(&invalid).unwrap_err();
            assert!(
                matches!(
                    error,
                    AppError::InvalidRequest {
                        status: StatusCode::BAD_REQUEST,
                        code: "invalid_path",
                        ..
                    }
                ),
                "{invalid}"
            );
        }
    }
}
