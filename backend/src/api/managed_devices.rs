use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{extract::State, http::StatusCode, Json};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::backends::{RouterBackend, RouterConnectionConfig, RouterType};
use crate::db::device_config::{
    validate_connection, ManagedDeviceConfig, ManagedDeviceConnection, ManagedDeviceRow,
};
use crate::db::ManagedRouterBinding;
use crate::error::{ApiJson, ApiPath, AppError};
use crate::poller::coordinator::{DeviceDeleteError, DeviceDeletion, DeviceRuntimeSpec};
use crate::poller::{PollReadiness, PollReadinessState};
use crate::secrets::device_password_slot;
use crate::state::AppState;

const DEFAULT_POLL_INTERVAL_SECS: u64 = 3;
const DISPLAY_NAME_MAX_BYTES: usize = 80;
const PASSWORD_MAX_BYTES: usize = 1024;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum PasswordMode {
    Keep,
    Replace,
    Clear,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum BoolValue {
    Bool(bool),
    Text(String),
}

impl BoolValue {
    fn get(&self, field: &str) -> Result<bool, AppError> {
        match self {
            Self::Bool(value) => Ok(*value),
            Self::Text(value) if value == "true" || value == "1" => Ok(true),
            Self::Text(value) if value == "false" || value == "0" => Ok(false),
            _ => Err(AppError::InvalidData(format!("{field} must be a boolean"))),
        }
    }
}

/// Registration always carries a complete connection and credential. Hardware
/// identity is observed, never accepted from a client.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterManagedDeviceRequest {
    router_type: Option<RouterType>,
    #[serde(alias = "routeros_host")]
    router_host: String,
    #[serde(alias = "routeros_port")]
    router_port: u16,
    #[serde(alias = "routeros_scheme")]
    router_scheme: String,
    #[serde(alias = "routeros_username")]
    router_username: String,
    #[serde(alias = "routeros_password")]
    router_password: String,
    accept_invalid_certs: Option<BoolValue>,
    poll_interval_secs: Option<u64>,
    display_name: Option<String>,
    /// Explicit owning workspace. Omitted or null uses the v9 implicit
    /// resolution (designated default, then a sole workspace, else fail
    /// closed); an explicit value never falls back.
    workspace_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateManagedDeviceConfigRequest {
    expected_revision: u64,
    router_type: Option<RouterType>,
    #[serde(alias = "routeros_host")]
    router_host: Option<String>,
    #[serde(alias = "routeros_port")]
    router_port: Option<u16>,
    #[serde(alias = "routeros_scheme")]
    router_scheme: Option<String>,
    #[serde(alias = "routeros_username")]
    router_username: Option<String>,
    #[serde(alias = "routeros_password")]
    router_password: Option<String>,
    accept_invalid_certs: Option<BoolValue>,
    poll_interval_secs: Option<u64>,
    display_name: Option<String>,
    password_mode: Option<PasswordMode>,
    wizard_completed: Option<BoolValue>,
    onboarding_state: Option<String>,
}

/// Explicit connection draft for a test. An empty draft means "use the saved
/// device credential"; a non-empty draft never borrows saved fields.
#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ConnectionDraft {
    router_type: Option<RouterType>,
    #[serde(alias = "routeros_host")]
    router_host: Option<String>,
    #[serde(alias = "routeros_port")]
    router_port: Option<u16>,
    #[serde(alias = "routeros_scheme")]
    router_scheme: Option<String>,
    #[serde(alias = "routeros_username")]
    router_username: Option<String>,
    #[serde(alias = "routeros_password")]
    router_password: Option<String>,
    accept_invalid_certs: Option<bool>,
}

impl ConnectionDraft {
    fn is_empty(&self) -> bool {
        self.router_type.is_none()
            && self.router_host.is_none()
            && self.router_port.is_none()
            && self.router_scheme.is_none()
            && self.router_username.is_none()
            && self.router_password.is_none()
            && self.accept_invalid_certs.is_none()
    }
}

fn router_type_tag(value: RouterType) -> &'static str {
    match value {
        RouterType::RouterOs => "routeros",
    }
}

fn display_name(value: Option<&str>) -> Result<Option<String>, AppError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let value = value.trim();
    if value.len() > DISPLAY_NAME_MAX_BYTES {
        return Err(AppError::InvalidData(format!(
            "display_name must contain at most {DISPLAY_NAME_MAX_BYTES} bytes"
        )));
    }
    Ok(Some(value.to_string()))
}

fn require_password(password: &str) -> Result<(), AppError> {
    if password.is_empty() || password.len() > PASSWORD_MAX_BYTES || password == "********" {
        return Err(AppError::InvalidData(format!(
            "router_password must contain 1 to {PASSWORD_MAX_BYTES} bytes"
        )));
    }
    Ok(())
}

fn router_type_from(value: &str) -> Result<RouterType, AppError> {
    match value {
        "routeros" => Ok(RouterType::RouterOs),
        _ => Err(AppError::Internal("unsupported managed router type".into())),
    }
}

/// Enforce the deployment HTTP policy on a connection that is about to be
/// stored or tested. `RouterOsClient::test_connection` repeats it defensively.
fn enforce_scheme_policy(
    connection: &ManagedDeviceConnection,
    allow_insecure_http: bool,
) -> Result<(), AppError> {
    validate_connection(connection)
        .map_err(|_| AppError::InvalidData("invalid router connection fields".into()))?;
    if connection.scheme != "https" && !(connection.scheme == "http" && allow_insecure_http) {
        return Err(AppError::InvalidData(
            "HTTP router management is disabled by deployment policy".into(),
        ));
    }
    Ok(())
}

/// Saved connection for one device. Never borrows another device or env values.
fn saved_connection(
    config: &ManagedDeviceConfig,
    allow_insecure_http: bool,
) -> Result<RouterConnectionConfig, AppError> {
    let password = config
        .password
        .as_ref()
        .ok_or_else(|| AppError::InvalidRequest {
            status: StatusCode::CONFLICT,
            code: "not_configured",
            message: "the managed device has no stored credential".into(),
        })?;
    Ok(RouterConnectionConfig {
        router_type: router_type_from(&config.router_type)?,
        host: config.host.clone(),
        port: config.port,
        scheme: config.scheme.clone(),
        username: config.username.clone(),
        password: String::from_utf8(password.clone())
            .map_err(|_| AppError::Secret("router password is not valid UTF-8".into()))?,
        accept_invalid_certs: config.accept_invalid_certs,
        allow_insecure_http,
    })
}

/// Complete draft connection. Every connection field is required so a partial
/// draft can never inherit a saved value.
fn draft_connection(
    draft: &ConnectionDraft,
    allow_insecure_http: bool,
) -> Result<RouterConnectionConfig, AppError> {
    let required = |value: Option<String>, field: &str| {
        value
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                AppError::InvalidData(format!(
                    "{field} is required when testing a connection draft"
                ))
            })
    };
    Ok(RouterConnectionConfig {
        router_type: draft.router_type.unwrap_or(RouterType::RouterOs),
        host: required(draft.router_host.clone(), "router_host")?,
        port: draft.router_port.ok_or_else(|| {
            AppError::InvalidData("router_port is required when testing a connection draft".into())
        })?,
        scheme: required(draft.router_scheme.clone(), "router_scheme")?.to_ascii_lowercase(),
        username: required(draft.router_username.clone(), "router_username")?,
        password: required(draft.router_password.clone(), "router_password")?,
        accept_invalid_certs: draft.accept_invalid_certs.unwrap_or(false),
        allow_insecure_http,
    })
}

fn stale_after_secs(poll_interval_secs: Option<u64>) -> u64 {
    poll_interval_secs
        .unwrap_or(DEFAULT_POLL_INTERVAL_SECS)
        .saturating_mul(3)
        .max(15)
}

fn readiness_state_details(
    readiness: &PollReadiness,
    stale_after_secs: u64,
    now: Instant,
) -> (&'static str, &'static str, bool) {
    let fresh = readiness
        .last_successful_at
        .map(|last| now.saturating_duration_since(last) <= Duration::from_secs(stale_after_secs))
        .unwrap_or(false);
    let (state, reason) = match readiness.state {
        PollReadinessState::Starting => ("starting", "starting"),
        PollReadinessState::Ready if fresh => ("ready", "ready"),
        PollReadinessState::Ready => ("degraded", "stale"),
        PollReadinessState::Degraded => ("degraded", "degraded"),
        PollReadinessState::Stopped => ("stopped", "stopped"),
    };
    (state, reason, fresh)
}

/// Readiness bucket used by the workspace overview counts. The mapping is the
/// same one the managed-device detail payload exposes.
pub(crate) fn readiness_state(
    readiness: Option<&PollReadiness>,
    poll_interval_secs: Option<u64>,
    now: Instant,
) -> &'static str {
    readiness
        .map(|readiness| {
            readiness_state_details(readiness, stale_after_secs(poll_interval_secs), now).0
        })
        .unwrap_or("stopped")
}

fn readiness_body(
    readiness: Option<PollReadiness>,
    poll_interval_secs: Option<u64>,
    now: Instant,
) -> Value {
    let stale_after_secs = stale_after_secs(poll_interval_secs);
    let Some(readiness) = readiness else {
        return json!({
            "state": "stopped",
            "reason": "not_started",
            "fresh": false,
            "router_connected": false,
            "consecutive_failures": 0,
            "last_successful_poll": null,
            "stale_after_secs": stale_after_secs,
            "last_error": null,
        });
    };
    let (state, reason, fresh) = readiness_state_details(&readiness, stale_after_secs, now);
    json!({
        "state": state,
        "reason": reason,
        "fresh": fresh,
        "router_connected": readiness.router_connected,
        "consecutive_failures": readiness.consecutive_failures,
        "last_successful_poll": readiness.last_successful_poll,
        "stale_after_secs": stale_after_secs,
        "last_error": readiness.last_error,
    })
}

/// Managed-device detail. Deleted devices expose no configuration or readiness.
pub(crate) fn detail_body(
    row: &ManagedDeviceRow,
    readiness: Option<PollReadiness>,
    now: Instant,
) -> Value {
    let configured = row.config_revision.is_some()
        && row
            .host
            .as_deref()
            .is_some_and(|host| !host.trim().is_empty())
        && row
            .username
            .as_deref()
            .is_some_and(|username| !username.is_empty())
        && row.password_set;
    json!({
        "device_id": row.device_id,
        "display_name": row.display_name,
        "lifecycle": row.management_state,
        "hardware_identity": row.hardware_identity,
        "configured": configured,
        "onboarding_complete": row.onboarding_state.as_deref() == Some("complete"),
        "config_revision": row.config_revision,
        "poll_interval_secs": row.poll_interval_secs,
        "deleted_at_ms": row.deleted_at_ms,
        // The v9 membership row is the only workspace source; a tombstoned
        // device has none.
        "workspace_id": row.workspace_id,
        // The v10 asset is created with registration and removed by the
        // tombstone, so a deleted identity reports null.
        "asset_id": row.asset_id,
        "readiness": if row.management_state == "deleted" {
            Value::Null
        } else {
            readiness_body(readiness, row.poll_interval_secs, now)
        },
    })
}

fn config_view(
    device_id: &str,
    config: &ManagedDeviceConfig,
    allow_insecure_router_http: bool,
) -> Value {
    json!({
        "device_id": device_id,
        "display_name": config.display_name,
        "revision": config.revision,
        "router_type": config.router_type,
        "router_host": config.host,
        "router_port": config.port,
        "router_scheme": config.scheme,
        "router_username": config.username,
        "password_set": config.password.is_some(),
        "accept_invalid_certs": config.accept_invalid_certs,
        "poll_interval_secs": config.poll_interval_secs,
        "onboarding_state": config.onboarding_state,
        "wizard_completed": config.onboarding_state == "complete",
        "allow_insecure_router_http": allow_insecure_router_http,
    })
}

async fn runtime_spec(
    state: &AppState,
    binding: ManagedRouterBinding,
    device_id: &str,
) -> Result<DeviceRuntimeSpec, AppError> {
    let config = state
        .traffic_db
        .load_managed_device_config(
            binding.router_id,
            device_id,
            &state.instance_id,
            &state.secret_cipher,
        )?
        .ok_or_else(|| AppError::Conflict("the managed device has no configuration row".into()))?;
    let allow_insecure_http = state.config.read().await.allow_insecure_router_http;
    DeviceRuntimeSpec::from_device_config(
        device_id.to_string(),
        binding,
        &config,
        allow_insecure_http,
    )
}

fn managed_row(state: &AppState, device_id: &str) -> Result<ManagedDeviceRow, AppError> {
    let Some(row) = state.traffic_db.find_managed_device(device_id)? else {
        return Err(AppError::NotFound);
    };
    match row.management_state.as_str() {
        "managed" => Ok(row),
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

/// GET /api/managed-devices
pub async fn list_devices(State(state): State<Arc<AppState>>) -> Result<Json<Value>, AppError> {
    let now = Instant::now();
    let devices = state
        .traffic_db
        .list_managed_devices()?
        .into_iter()
        .map(|row| {
            let readiness = state.device_coordinator.readiness_for(&row.device_id);
            detail_body(&row, readiness, now)
        })
        .collect::<Vec<_>>();
    Ok(Json(Value::Array(devices)))
}

/// POST /api/managed-devices
pub async fn register_device(
    State(state): State<Arc<AppState>>,
    ApiJson(body): ApiJson<RegisterManagedDeviceRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let allow_insecure_http = state.config.read().await.allow_insecure_router_http;
    let display_name = display_name(body.display_name.as_deref())?;
    let connection = ManagedDeviceConnection {
        router_type: router_type_tag(body.router_type.unwrap_or_default()).to_string(),
        host: body.router_host.trim().to_string(),
        port: body.router_port,
        scheme: body.router_scheme.to_ascii_lowercase(),
        username: body.router_username.trim().to_string(),
        accept_invalid_certs: body
            .accept_invalid_certs
            .as_ref()
            .map(|value| value.get("accept_invalid_certs"))
            .transpose()?
            .unwrap_or(false),
        poll_interval_secs: body
            .poll_interval_secs
            .unwrap_or(DEFAULT_POLL_INTERVAL_SECS),
    };
    enforce_scheme_policy(&connection, allow_insecure_http)?;
    require_password(&body.router_password)?;

    // The public identity is allocated before any connection attempt and the
    // device command queue serializes registration against later updates.
    let device_id = uuid::Uuid::new_v4().to_string();
    let command = state
        .device_coordinator
        .begin_device_command(&device_id)
        .await
        .map_err(AppError::Internal)?;
    let secret = state
        .secret_cipher
        .encrypt(
            &state.instance_id,
            &device_password_slot(&device_id),
            body.router_password.as_bytes(),
        )
        .map_err(|error| AppError::Secret(error.to_string()))?;
    let registration = state.traffic_db.register_managed_device(
        &device_id,
        body.workspace_id.as_deref(),
        display_name.as_deref(),
        &connection,
        &secret,
        chrono::Utc::now().timestamp_millis(),
    )?;
    let spec = runtime_spec(
        &state,
        ManagedRouterBinding {
            router_id: registration.router_id,
            runtime_generation: registration.runtime_generation,
        },
        &device_id,
    )
    .await?;
    // Observation seam: the registration owns the command queue after its commit
    // and before its runtime install, so a concurrent password clear is ordered.
    #[cfg(test)]
    state.traffic_db.hooks.run_before_runtime_reconcile();
    if let Err(error) = command.reconcile(spec).await {
        tracing::error!(%error, "Committed managed device could not be activated");
        return Err(AppError::Internal(
            "the committed managed device could not be activated".into(),
        ));
    }
    let row = state
        .traffic_db
        .find_managed_device(&device_id)?
        .ok_or(AppError::NotFound)?;
    let readiness = state.device_coordinator.readiness_for(&device_id);
    Ok((
        StatusCode::CREATED,
        Json(detail_body(&row, readiness, Instant::now())),
    ))
}

/// GET /api/managed-devices/{device_id}
pub async fn get_device(
    State(state): State<Arc<AppState>>,
    ApiPath(device_id): ApiPath<String>,
) -> Result<Json<Value>, AppError> {
    let Some(row) = state.traffic_db.find_managed_device(&device_id)? else {
        return Err(AppError::NotFound);
    };
    match row.management_state.as_str() {
        "managed" => {
            let readiness = state.device_coordinator.readiness_for(&device_id);
            Ok(Json(detail_body(&row, readiness, Instant::now())))
        }
        "deleted" => Ok(Json(detail_body(&row, None, Instant::now()))),
        _ => Err(AppError::InvalidRequest {
            status: StatusCode::CONFLICT,
            code: "not_managed",
            message: "the device is not managed".into(),
        }),
    }
}

/// GET /api/managed-devices/{device_id}/config
pub async fn get_config(
    State(state): State<Arc<AppState>>,
    ApiPath(device_id): ApiPath<String>,
) -> Result<Json<Value>, AppError> {
    let row = managed_row(&state, &device_id)?;
    let config = state
        .traffic_db
        .load_managed_device_config(
            row.router_id,
            &device_id,
            &state.instance_id,
            &state.secret_cipher,
        )?
        .ok_or_else(|| AppError::Conflict("the managed device has no configuration row".into()))?;
    let allow_insecure_http = state.config.read().await.allow_insecure_router_http;
    Ok(Json(config_view(&device_id, &config, allow_insecure_http)))
}

/// PUT /api/managed-devices/{device_id}/config
pub async fn put_config(
    State(state): State<Arc<AppState>>,
    ApiPath(device_id): ApiPath<String>,
    ApiJson(body): ApiJson<UpdateManagedDeviceConfigRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let allow_insecure_http = state.config.read().await.allow_insecure_router_http;
    let row = managed_row(&state, &device_id)?;
    let current = state
        .traffic_db
        .load_managed_device_config(
            row.router_id,
            &device_id,
            &state.instance_id,
            &state.secret_cipher,
        )?
        .ok_or_else(|| AppError::Conflict("the managed device has no configuration row".into()))?;

    let mut saved: Vec<&'static str> = Vec::new();
    let mut connection = ManagedDeviceConnection {
        router_type: current.router_type.clone(),
        host: current.host.clone(),
        port: current.port,
        scheme: current.scheme.clone(),
        username: current.username.clone(),
        accept_invalid_certs: current.accept_invalid_certs,
        poll_interval_secs: current.poll_interval_secs,
    };
    let mut connection_changed = false;
    if let Some(value) = body.router_type {
        let value = router_type_tag(value).to_string();
        connection_changed |= value != connection.router_type;
        connection.router_type = value;
        saved.push("router_type");
    }
    if let Some(value) = body.router_host.as_deref() {
        let value = value.trim().to_string();
        connection_changed |= value != connection.host;
        connection.host = value;
        saved.push("router_host");
    }
    if let Some(value) = body.router_port {
        connection_changed |= value != connection.port;
        connection.port = value;
        saved.push("router_port");
    }
    if let Some(value) = body.router_scheme.as_deref() {
        let value = value.to_ascii_lowercase();
        connection_changed |= value != connection.scheme;
        connection.scheme = value;
        saved.push("router_scheme");
    }
    if let Some(value) = body.router_username.as_deref() {
        let value = value.trim().to_string();
        connection_changed |= value != connection.username;
        connection.username = value;
        saved.push("router_username");
    }
    if let Some(value) = body.accept_invalid_certs.as_ref() {
        let value = value.get("accept_invalid_certs")?;
        connection_changed |= value != connection.accept_invalid_certs;
        connection.accept_invalid_certs = value;
        saved.push("accept_invalid_certs");
    }
    if let Some(value) = body.poll_interval_secs {
        connection.poll_interval_secs = value;
        saved.push("poll_interval_secs");
    }
    let display_name = match body.display_name.as_deref() {
        Some(value) => {
            saved.push("display_name");
            display_name(Some(value))?
        }
        None => current.display_name.clone(),
    };
    let onboarding_state = match (
        body.onboarding_state.as_deref(),
        body.wizard_completed
            .as_ref()
            .map(|value| value.get("wizard_completed"))
            .transpose()?,
    ) {
        (Some(state), Some(complete)) => {
            let expected = if complete { "complete" } else { "pending" };
            if state != expected {
                return Err(AppError::InvalidData(
                    "onboarding_state and wizard_completed disagree".into(),
                ));
            }
            saved.push("wizard_completed");
            Some(state.to_string())
        }
        (Some(state), None) => {
            if !matches!(state, "pending" | "complete") {
                return Err(AppError::InvalidData(
                    "onboarding_state must be pending or complete".into(),
                ));
            }
            saved.push("onboarding_state");
            Some(state.to_string())
        }
        (None, Some(complete)) => {
            saved.push("wizard_completed");
            Some(if complete { "complete" } else { "pending" }.to_string())
        }
        (None, None) => None,
    };
    if connection_changed
        || body.password_mode.is_some()
        || body.router_password.is_some()
        || body.poll_interval_secs.is_some()
    {
        enforce_scheme_policy(&connection, allow_insecure_http)?;
    }

    let password_mode = body.password_mode.unwrap_or_else(|| {
        if body
            .router_password
            .as_deref()
            .is_some_and(|value| !value.is_empty() && value != "********")
        {
            PasswordMode::Replace
        } else {
            PasswordMode::Keep
        }
    });
    let mut secret = None;
    let mut clear_secret = false;
    match password_mode {
        PasswordMode::Keep => {
            if connection_changed {
                return Err(AppError::InvalidData(
                    "changing router connection fields requires password_mode=replace and a complete credential"
                        .into(),
                ));
            }
        }
        PasswordMode::Replace => {
            let password = body.router_password.as_deref().ok_or_else(|| {
                AppError::InvalidData(
                    "router_password is required when password_mode=replace".into(),
                )
            })?;
            require_password(password)?;
            secret = Some(
                state
                    .secret_cipher
                    .encrypt(
                        &state.instance_id,
                        &device_password_slot(&device_id),
                        password.as_bytes(),
                    )
                    .map_err(|error| AppError::Secret(error.to_string()))?,
            );
            saved.push("router_password");
        }
        PasswordMode::Clear => {
            if connection_changed {
                return Err(AppError::InvalidData(
                    "changing router connection fields requires a replacement credential".into(),
                ));
            }
            clear_secret = true;
            saved.push("router_password");
        }
    }

    let mut values: Vec<(&str, String)> = Vec::new();
    if connection_changed {
        values.push(("router_type", connection.router_type.clone()));
        values.push(("host", connection.host.clone()));
        values.push(("port", connection.port.to_string()));
        values.push(("scheme", connection.scheme.clone()));
        values.push(("username", connection.username.clone()));
        values.push((
            "accept_invalid_certs",
            if connection.accept_invalid_certs {
                "1".into()
            } else {
                "0".into()
            },
        ));
    }
    if body.poll_interval_secs.is_some() {
        values.push((
            "poll_interval_secs",
            connection.poll_interval_secs.to_string(),
        ));
    }
    if body.display_name.is_some() {
        values.push(("display_name", display_name.clone().unwrap_or_default()));
    }
    if let Some(state) = onboarding_state.as_deref() {
        values.push(("onboarding_state", state.to_string()));
    }
    let value_refs = values
        .iter()
        .map(|(key, value)| (*key, value.as_str()))
        .collect::<Vec<_>>();

    let credential_changed = secret.is_some() || clear_secret;
    let command = state
        .device_coordinator
        .begin_device_command(&device_id)
        .await
        .map_err(AppError::Internal)?;
    let update = {
        // The commit and the runtime install are separated by this gate: no
        // worker result can be applied against the pre-commit state.
        let _gate = command.apply().await;
        state
            .traffic_db
            .save_managed_device_config(
                row.router_id,
                &device_id,
                body.expected_revision,
                &value_refs,
                secret.as_ref(),
                clear_secret,
                connection_changed || credential_changed,
            )?
            .ok_or_else(|| {
                AppError::Conflict("configuration was modified by another request".into())
            })?
    };
    let spec = runtime_spec(
        &state,
        ManagedRouterBinding {
            router_id: row.router_id,
            runtime_generation: update.runtime_generation,
        },
        &device_id,
    )
    .await?;
    // The configuration and revision are committed; a failed reconciliation is
    // reported but never rolled back.
    if let Err(error) = command.reconcile(spec).await {
        tracing::error!(%error, "Committed device configuration could not be reconciled");
        return Err(AppError::Internal(
            "the committed device configuration could not be activated".into(),
        ));
    }

    saved.sort_unstable();
    saved.dedup();
    Ok((
        StatusCode::OK,
        Json(json!({
            "saved": saved,
            "requires_restart": [],
            "revision": update.revision,
        })),
    ))
}

/// DELETE /api/managed-devices/{device_id}
pub async fn delete_device(
    State(state): State<Arc<AppState>>,
    ApiPath(device_id): ApiPath<String>,
) -> Result<StatusCode, AppError> {
    match state.device_coordinator.delete_device(&device_id).await {
        Ok(DeviceDeletion::Deleted | DeviceDeletion::AlreadyDeleted) => Ok(StatusCode::NO_CONTENT),
        Err(DeviceDeleteError::NotFound) => Err(AppError::NotFound),
        Err(DeviceDeleteError::NotManaged) => Err(AppError::InvalidRequest {
            status: StatusCode::CONFLICT,
            code: "not_managed",
            message: "the device is not managed".into(),
        }),
        Err(DeviceDeleteError::Database(error)) => {
            tracing::error!(%error, "Managed device deletion failed");
            Err(AppError::Internal(
                "the managed device could not be deleted".into(),
            ))
        }
        Err(DeviceDeleteError::DrainFailed(error)) => {
            tracing::error!(%error, "Managed device runtime did not drain");
            Err(AppError::InvalidRequest {
                status: StatusCode::SERVICE_UNAVAILABLE,
                code: "device_drain_failed",
                message: "the device was retired but its runtime did not drain; retry the deletion"
                    .into(),
            })
        }
    }
}

async fn run_connection_test(
    connection: RouterConnectionConfig,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let result = match connection.router_type {
        RouterType::RouterOs => {
            crate::backends::routeros::client::RouterOsClient::test_connection(&connection).await?
        }
    };
    Ok((StatusCode::OK, Json(serde_json::to_value(result)?)))
}

/// POST /api/managed-devices/test-connection
pub async fn test_draft_connection(
    State(state): State<Arc<AppState>>,
    ApiJson(draft): ApiJson<ConnectionDraft>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let allow_insecure_http = state.config.read().await.allow_insecure_router_http;
    if draft.is_empty() {
        return Err(AppError::InvalidData(
            "a complete connection draft is required".into(),
        ));
    }
    run_connection_test(draft_connection(&draft, allow_insecure_http)?).await
}

/// POST /api/managed-devices/{device_id}/test-connection
pub async fn test_saved_connection(
    State(state): State<Arc<AppState>>,
    ApiPath(device_id): ApiPath<String>,
    ApiJson(draft): ApiJson<ConnectionDraft>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let allow_insecure_http = state.config.read().await.allow_insecure_router_http;
    let connection = if draft.is_empty() {
        let row = managed_row(&state, &device_id)?;
        let config = state
            .traffic_db
            .load_managed_device_config(
                row.router_id,
                &device_id,
                &state.instance_id,
                &state.secret_cipher,
            )?
            .ok_or_else(|| {
                AppError::Conflict("the managed device has no configuration row".into())
            })?;
        saved_connection(&config, allow_insecure_http)?
    } else {
        draft_connection(&draft, allow_insecure_http)?
    };
    run_connection_test(connection).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved_config(password: Option<&str>) -> ManagedDeviceConfig {
        ManagedDeviceConfig {
            router_type: "routeros".into(),
            display_name: None,
            host: "saved.example".into(),
            port: 443,
            scheme: "https".into(),
            username: "saved-admin".into(),
            accept_invalid_certs: false,
            poll_interval_secs: 7,
            onboarding_state: "pending".into(),
            revision: 4,
            password: password.map(|value| value.as_bytes().to_vec()),
        }
    }

    #[test]
    fn saved_connection_uses_only_the_stored_device_fields() {
        let connection = saved_connection(&saved_config(Some("saved-secret")), false).unwrap();
        assert_eq!(connection.host, "saved.example");
        assert_eq!(connection.port, 443);
        assert_eq!(connection.username, "saved-admin");
        assert_eq!(connection.password, "saved-secret");
        assert!(!connection.allow_insecure_http);

        let missing = saved_connection(&saved_config(None), false).unwrap_err();
        assert!(matches!(
            missing,
            AppError::InvalidRequest {
                status: StatusCode::CONFLICT,
                code: "not_configured",
                ..
            }
        ));
    }

    #[test]
    fn complete_draft_never_borrows_saved_fields() {
        let draft: ConnectionDraft = serde_json::from_value(json!({
            "routeros_host": "draft.example",
            "routeros_port": 8443,
            "routeros_scheme": "HTTPS",
            "routeros_username": "draft-admin",
            "routeros_password": "draft-secret",
            "accept_invalid_certs": true
        }))
        .unwrap();
        let connection = draft_connection(&draft, false).unwrap();
        assert_eq!(connection.host, "draft.example");
        assert_eq!(connection.port, 8443);
        assert_eq!(connection.scheme, "https");
        assert_eq!(connection.username, "draft-admin");
        assert_eq!(connection.password, "draft-secret");
        assert!(connection.accept_invalid_certs);
    }

    #[test]
    fn incomplete_draft_is_rejected_instead_of_filled_from_saved_config() {
        for value in [
            json!({}),
            json!({"router_host": "draft.example"}),
            json!({
                "router_host": "draft.example",
                "router_port": 443,
                "router_scheme": "https",
                "router_username": "draft-admin"
            }),
        ] {
            let draft: ConnectionDraft = serde_json::from_value(value.clone()).unwrap();
            assert!(
                draft_connection(&draft, false).is_err(),
                "{value} must not resolve"
            );
        }
        let draft: ConnectionDraft = serde_json::from_value(json!({})).unwrap();
        assert!(draft.is_empty());
    }

    #[test]
    fn http_draft_keeps_the_deployment_policy_flag() {
        fn draft() -> ConnectionDraft {
            serde_json::from_value(json!({
                "router_host": "draft.example",
                "router_port": 80,
                "router_scheme": "http",
                "router_username": "draft-admin",
                "router_password": "draft-secret"
            }))
            .unwrap()
        }
        assert!(
            !draft_connection(&draft(), false)
                .unwrap()
                .allow_insecure_http
        );
        assert!(
            draft_connection(&draft(), true)
                .unwrap()
                .allow_insecure_http
        );

        let connection = ManagedDeviceConnection {
            router_type: "routeros".into(),
            host: "draft.example".into(),
            port: 80,
            scheme: "http".into(),
            username: "draft-admin".into(),
            accept_invalid_certs: false,
            poll_interval_secs: 3,
        };
        assert!(enforce_scheme_policy(&connection, false).is_err());
        assert!(enforce_scheme_policy(&connection, true).is_ok());
    }

    #[test]
    fn readiness_maps_freshness_and_missing_runtime() {
        let now = Instant::now();
        let mut readiness = PollReadiness::starting();
        readiness.state = PollReadinessState::Ready;
        readiness.router_connected = true;
        readiness.last_successful_at = Some(now - Duration::from_secs(10));
        let body = readiness_body(Some(readiness.clone()), Some(3), now);
        assert_eq!(body["state"], "ready");
        assert_eq!(body["reason"], "ready");
        assert_eq!(body["stale_after_secs"], 15);
        assert_eq!(body["fresh"], true);

        readiness.last_successful_at = Some(now - Duration::from_secs(16));
        let body = readiness_body(Some(readiness), Some(3), now);
        assert_eq!(body["state"], "degraded");
        assert_eq!(body["reason"], "stale");

        let body = readiness_body(None, Some(10), now);
        assert_eq!(body["state"], "stopped");
        assert_eq!(body["reason"], "not_started");

        let body = readiness_body(None, Some(10), now);
        assert_eq!(body["stale_after_secs"], 30);
    }
}
