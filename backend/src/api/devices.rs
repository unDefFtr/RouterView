use std::sync::Arc;

use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};

use crate::db;
use crate::error::{ApiJson, ApiPath, AppError};
use crate::state::AppState;
use crate::ws::protocol::{DashboardSnapshot, ServerMessage};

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

/// GET /api/devices — list overrides for the selected managed router.
pub async fn list_overrides(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<DeviceOverrideResponse>>, AppError> {
    let Some(router_id) = state.traffic_db.singleton_managed_device_id()? else {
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
    let router_id = state
        .traffic_db
        .singleton_managed_device_id()?
        .ok_or_else(|| AppError::Conflict("No managed router is selected".into()))?;
    // Serialize committed override mutations with snapshot application/publication.
    let mut cache = state.last_snapshot.write().await;
    state.traffic_db.upsert_device_override(
        router_id,
        &mac,
        body.custom_name.as_deref(),
        body.custom_type.as_deref(),
    )?;

    let updated_snapshot = {
        match &*cache {
            Some(snapshot_arc) => {
                let mut snapshot: DashboardSnapshot = (**snapshot_arc).clone();
                db::apply_device_overrides(&mut snapshot.wifi, &state.traffic_db, router_id);
                Some(Arc::new(snapshot))
            }
            None => None,
        }
    };
    if let Some(new_snapshot_arc) = updated_snapshot {
        *cache = Some(new_snapshot_arc.clone());
        let msg = Arc::new(ServerMessage::Snapshot {
            data: (*new_snapshot_arc).clone(),
        });
        let _ = state.broadcast_tx.send(msg);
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
