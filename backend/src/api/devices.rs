use std::sync::Arc;

use axum::{extract::State, http::StatusCode, Json};
use serde::{Deserialize, Serialize};

use crate::db;
use crate::error::{ApiJson, ApiPath, ApiQuery, AppError};
use crate::state::AppState;
use crate::ws::protocol::ServerMessage;

/// Request body for PUT /api/devices/:mac
#[derive(Deserialize)]
pub struct UpdateOverrideRequest {
    pub custom_name: Option<String>,
    pub custom_type: Option<String>,
}

/// Required device scope for the terminal override namespace.
#[derive(Debug, Deserialize)]
pub struct DeviceScopeParams {
    pub device_id: String,
}

/// Response item for GET /api/devices
#[derive(Serialize)]
pub struct DeviceOverrideResponse {
    pub mac: String,
    pub custom_name: Option<String>,
    pub custom_type: Option<String>,
    pub updated_at: i64,
}

fn scoped_device_id(raw: &str) -> Result<&str, AppError> {
    let device_id = raw.trim();
    if device_id.is_empty() || device_id.len() > 64 {
        return Err(AppError::InvalidRequest {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_query",
            message: "device_id must contain between 1 and 64 bytes".into(),
        });
    }
    Ok(device_id)
}

/// Resolve the integer binding owned by one explicitly scoped device. The
/// lifecycle state decides the status: unknown, deleted, and not managed are
/// distinct outcomes.
fn terminal_router_id(state: &AppState, device_id: &str) -> Result<i64, AppError> {
    let Some(row) = state.traffic_db.find_managed_device(device_id)? else {
        return Err(AppError::NotFound);
    };
    match row.management_state.as_str() {
        "managed" => state
            .traffic_db
            .managed_router_id(device_id)?
            .ok_or_else(|| AppError::InvalidRequest {
                status: StatusCode::CONFLICT,
                code: "not_managed",
                message: "the device is not managed".into(),
            }),
        "deleted" => Err(AppError::Gone(format!(
            "managed device {device_id} was deleted"
        ))),
        _ => Err(AppError::InvalidRequest {
            status: StatusCode::CONFLICT,
            code: "not_managed",
            message: "the device is not managed".into(),
        }),
    }
}

fn normalized_mac(mac: &str) -> Result<&str, AppError> {
    let mac = mac.trim();
    if mac.is_empty() || mac.len() > 64 {
        return Err(AppError::InvalidRequest {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_path",
            message: "mac must contain between 1 and 64 bytes".into(),
        });
    }
    Ok(mac)
}

/// GET /api/devices?device_id=... — list overrides for one managed device.
pub async fn list_overrides(
    State(state): State<Arc<AppState>>,
    ApiQuery(scope): ApiQuery<DeviceScopeParams>,
) -> Result<Json<Vec<DeviceOverrideResponse>>, AppError> {
    let device_id = scoped_device_id(&scope.device_id)?;
    let router_id = terminal_router_id(&state, device_id)?;
    Ok(Json(
        state
            .traffic_db
            .get_all_device_overrides(router_id)?
            .into_iter()
            .map(override_response)
            .collect(),
    ))
}

fn override_response(o: db::DeviceOverride) -> DeviceOverrideResponse {
    DeviceOverrideResponse {
        mac: o.mac,
        custom_name: o.custom_name,
        custom_type: o.custom_type,
        updated_at: o.updated_at,
    }
}

/// PUT /api/devices/:mac?device_id=... — update or delete a device override.
/// The configuration read guard prevents selection changes during publication.
pub async fn update_override(
    State(state): State<Arc<AppState>>,
    ApiPath(mac): ApiPath<String>,
    ApiQuery(scope): ApiQuery<DeviceScopeParams>,
    ApiJson(body): ApiJson<UpdateOverrideRequest>,
) -> Result<Json<Vec<DeviceOverrideResponse>>, AppError> {
    let device_id = scoped_device_id(&scope.device_id)?;
    let mac = normalized_mac(&mac)?;
    // Fail before the apply gate so a caller never queues a write for an
    // identity that is already unusable.
    terminal_router_id(&state, device_id)?;

    let _config = state.config.read().await;
    #[cfg(test)]
    state.traffic_db.hooks.run_before_override_apply();
    // Persist and publish the override under the same apply gate the worker and
    // the deletion path use, so an older poll cannot undo the committed change.
    let _gate = state
        .device_coordinator
        .lock_device_apply(device_id)
        .await
        .map_err(AppError::Internal)?;
    // The device may have been deleted while this request waited for the gate.
    let router_id = terminal_router_id(&state, device_id)?;
    state.traffic_db.upsert_device_override(
        router_id,
        mac,
        body.custom_name.as_deref(),
        body.custom_type.as_deref(),
    )?;
    let updated = state
        .last_snapshot
        .update_device(device_id, |snapshot| {
            db::apply_device_overrides(&mut snapshot.wifi, &state.traffic_db, router_id);
        })
        .await;
    // Only the designated legacy publisher owns the /ws snapshot stream. A
    // mutation on any other device must not publish through it.
    if updated && state.traffic_db.legacy_device_id()?.as_deref() == Some(device_id) {
        if let Some(snapshot) = state.last_snapshot.read_legacy().await {
            let msg = Arc::new(ServerMessage::Snapshot {
                data: (*snapshot).clone(),
            });
            let _ = state.broadcast_tx.send(msg);
        }
    }

    Ok(Json(
        state
            .traffic_db
            .get_all_device_overrides(router_id)?
            .into_iter()
            .map(override_response)
            .collect(),
    ))
}
