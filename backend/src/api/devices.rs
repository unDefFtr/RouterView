use std::sync::Arc;

use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};

use crate::db;
use crate::error::{ApiJson, ApiPath, AppError};
use crate::state::AppState;
use crate::ws::protocol::ServerMessage;

/// Request body for PUT /api/devices/:mac
#[derive(Deserialize)]
pub struct UpdateOverrideRequest {
    pub custom_name: Option<String>,
    pub custom_type: Option<String>,
}

/// Response item for GET /api/devices
#[derive(Serialize)]
pub struct DeviceOverrideResponse {
    pub mac: String,
    pub custom_name: Option<String>,
    pub custom_type: Option<String>,
    pub updated_at: i64,
}

/// GET /api/devices — list overrides for the legacy managed router.
pub async fn list_overrides(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<DeviceOverrideResponse>>, AppError> {
    let Some(device_id) = state.traffic_db.legacy_device_id()? else {
        return Ok(Json(Vec::new()));
    };
    let Some(router_id) = state.traffic_db.managed_router_id(&device_id)? else {
        return Ok(Json(Vec::new()));
    };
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

/// PUT /api/devices/:mac — update or delete a device override.
/// The configuration read guard prevents selection changes during publication.
pub async fn update_override(
    State(state): State<Arc<AppState>>,
    ApiPath(mac): ApiPath<String>,
    ApiJson(body): ApiJson<UpdateOverrideRequest>,
) -> Result<Json<Vec<DeviceOverrideResponse>>, AppError> {
    let _config = state.config.read().await;
    let device_id = state
        .traffic_db
        .legacy_device_id()?
        .ok_or_else(|| AppError::Conflict("No managed router is selected".into()))?;
    let router_id = state
        .traffic_db
        .managed_router_id(&device_id)?
        .ok_or_else(|| AppError::Conflict("No managed router is selected".into()))?;
    // Persist and publish the override under the same apply gate the worker and
    // the deletion path use, so an older poll cannot undo the committed change.
    let _gate = state
        .device_coordinator
        .lock_device_apply(&device_id)
        .await
        .map_err(AppError::Internal)?;
    state.traffic_db.upsert_device_override(
        router_id,
        &mac,
        body.custom_name.as_deref(),
        body.custom_type.as_deref(),
    )?;
    let updated = state
        .last_snapshot
        .update_device(&device_id, |snapshot| {
            db::apply_device_overrides(&mut snapshot.wifi, &state.traffic_db, router_id);
        })
        .await;
    if updated {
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
