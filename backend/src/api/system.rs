use std::sync::Arc;

use axum::{extract::State, http::StatusCode, Json};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::config_store::ServiceConfig;
use crate::error::{ApiJson, AppError};
use crate::state::AppState;

/// Liveness is `/api/health`; this endpoint reports service readiness only.
/// Device inventory, connectivity, and per-device errors never gate it.
pub async fn readiness_check(State(state): State<Arc<AppState>>) -> (StatusCode, Json<Value>) {
    let readiness = match state.traffic_db.health_check() {
        Ok(()) => state.device_coordinator.service_readiness(),
        Err(_) => crate::poller::coordinator::ServiceReadiness {
            ready: false,
            reason: "database_unavailable",
        },
    };
    (
        if readiness.ready {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        Json(json!({
            "status": if readiness.ready { "ready" } else { "not_ready" },
            "reason": readiness.reason,
            "version": env!("CARGO_PKG_VERSION"),
        })),
    )
}

pub async fn config_info(
    State(state): State<Arc<AppState>>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let cfg = state.config.read().await;
    Ok((StatusCode::OK, Json(config_info_body(&cfg))))
}

fn config_info_body(cfg: &ServiceConfig) -> Value {
    json!({
        "revision": cfg.revision,
        "probe_interval_secs": cfg.probe_interval_secs,
        "db_raw_retention_days": cfg.db_raw_retention_days,
        "db_total_retention_days": cfg.db_total_retention_days,
        "latency_good_ms": cfg.latency_good_ms,
        "latency_poor_ms": cfg.latency_poor_ms,
        "theme": cfg.theme,
        "allow_insecure_router_http": cfg.allow_insecure_router_http,
    })
}

/// Service-only configuration patch. Device connection fields, onboarding,
/// device polling, and the deployment HTTP policy are rejected as unknown.
#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ConfigUpdateRequest {
    expected_revision: Option<u64>,
    probe_interval_secs: Option<u64>,
    db_raw_retention_days: Option<u64>,
    db_total_retention_days: Option<u64>,
    latency_good_ms: Option<u64>,
    latency_poor_ms: Option<u64>,
    theme: Option<String>,
}

pub async fn update_config(
    State(state): State<Arc<AppState>>,
    ApiJson(body): ApiJson<ConfigUpdateRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let mut config_guard = state.config.write().await;
    let current = config_guard.clone();
    let expected_revision = body.expected_revision.ok_or_else(|| {
        AppError::InvalidData("expected_revision is required for configuration updates".into())
    })?;
    if expected_revision != current.revision {
        return Err(AppError::Conflict(format!(
            "configuration revision changed (expected {expected_revision}, current {})",
            current.revision
        )));
    }
    let mut next = current.clone();
    let mut saved = Vec::new();

    if let Some(value) = body.probe_interval_secs {
        next.probe_interval_secs = value;
        saved.push("probe_interval_secs");
    }
    if let Some(value) = body.db_raw_retention_days {
        next.db_raw_retention_days = value;
        saved.push("db_raw_retention_days");
    }
    if let Some(value) = body.db_total_retention_days {
        next.db_total_retention_days = value;
        saved.push("db_total_retention_days");
    }
    if let Some(value) = body.latency_good_ms {
        next.latency_good_ms = value;
        saved.push("latency_good_ms");
    }
    if let Some(value) = body.latency_poor_ms {
        next.latency_poor_ms = value;
        saved.push("latency_poor_ms");
    }
    if let Some(value) = body.theme.as_deref() {
        next.theme = value.to_ascii_lowercase();
        saved.push("theme");
    }
    next.validate()?;

    let service_values = [
        ("probe_interval_secs", next.probe_interval_secs.to_string()),
        (
            "db_raw_retention_days",
            next.db_raw_retention_days.to_string(),
        ),
        (
            "db_total_retention_days",
            next.db_total_retention_days.to_string(),
        ),
        ("latency_good_ms", next.latency_good_ms.to_string()),
        ("latency_poor_ms", next.latency_poor_ms.to_string()),
        ("theme", next.theme.clone()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect::<Vec<_>>();
    let revision = state
        .traffic_db
        .save_service_config(&service_values, expected_revision)?
        .ok_or_else(|| {
            AppError::Conflict("configuration was modified by another request".into())
        })?;
    next.revision = revision;
    *config_guard = next;

    saved.sort_unstable();
    saved.dedup();
    Ok((
        StatusCode::OK,
        Json(json!({
            "saved": saved,
            "requires_restart": [],
            "revision": revision,
        })),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service_config() -> ServiceConfig {
        ServiceConfig {
            revision: 3,
            probe_interval_secs: 60,
            server_port: 3001,
            db_raw_retention_days: 7,
            db_total_retention_days: 90,
            theme: "system".into(),
            latency_good_ms: 30,
            latency_poor_ms: 100,
            allow_insecure_router_http: true,
        }
    }

    #[test]
    fn service_config_info_has_no_device_fields() {
        let body = config_info_body(&service_config());
        assert_eq!(body["allow_insecure_router_http"], true);
        assert_eq!(body["revision"], 3);
        for field in [
            "router_type",
            "router_host",
            "router_port",
            "router_scheme",
            "router_username",
            "router_password",
            "accept_invalid_certs",
            "poll_interval_secs",
            "wizard_completed",
            "password_set",
        ] {
            assert!(body.get(field).is_none(), "{field} must not be exposed");
        }
    }

    #[test]
    fn device_and_deployment_fields_are_rejected_by_the_service_update() {
        for field in [
            json!({"expected_revision": 3, "router_host": "192.168.88.1"}),
            json!({"expected_revision": 3, "poll_interval_secs": 5}),
            json!({"expected_revision": 3, "accept_invalid_certs": true}),
            json!({"expected_revision": 3, "allow_insecure_router_http": false}),
            json!({"expected_revision": 3, "server_port": 1234}),
            json!({"expected_revision": 3, "wizard_completed": true}),
        ] {
            assert!(
                serde_json::from_value::<ConfigUpdateRequest>(field.clone()).is_err(),
                "{field} must be rejected"
            );
        }
        assert!(serde_json::from_value::<ConfigUpdateRequest>(json!({
            "expected_revision": 3,
            "theme": "dark",
            "probe_interval_secs": 60
        }))
        .is_ok());
    }

    fn test_state(config: ServiceConfig) -> Arc<AppState> {
        use crate::auth::AuthSecurity;
        use crate::db::TrafficDb;
        use crate::oidc::OidcManager;
        use crate::poller::coordinator::{CoordinatorOptions, DeviceCoordinator};
        use crate::poller::snapshot_cache::SnapshotCache;
        use crate::secrets::SecretCipher;
        use crate::ws::limits::{
            WsConnectionLimiter, MAX_CONNECTIONS_GLOBAL, MAX_CONNECTIONS_PER_SESSION,
            MAX_CONNECTIONS_PER_SOURCE,
        };
        use crate::ws::protocol::ServerMessage;
        use crate::ws::tracker::WsSessionTracker;

        let db = Arc::new(TrafficDb::open(std::path::Path::new(":memory:")).unwrap());
        let instance_id = db.instance_id().unwrap();
        let config = Arc::new(tokio::sync::RwLock::new(config));
        let (broadcast_tx, _) = tokio::sync::broadcast::channel::<Arc<ServerMessage>>(8);
        let last_snapshot = SnapshotCache::new();
        let probe_targets = Arc::new(tokio::sync::RwLock::new(Vec::new()));
        let connector: crate::poller::worker::BackendConnector =
            Arc::new(|_| Box::pin(async { Err(AppError::RouterUnreachable) }));
        let coordinator = DeviceCoordinator::new_with_connector(
            config.clone(),
            broadcast_tx.clone(),
            last_snapshot.clone(),
            db.clone(),
            probe_targets.clone(),
            connector,
            CoordinatorOptions::default(),
        );
        let (shutdown_tx, _) = tokio::sync::watch::channel(false);
        let (setup_shutdown_tx, _) = tokio::sync::watch::channel(false);
        Arc::new(AppState {
            config,
            broadcast_tx,
            ws_connections: Arc::new(WsConnectionLimiter::new(
                MAX_CONNECTIONS_GLOBAL,
                MAX_CONNECTIONS_PER_SESSION,
                MAX_CONNECTIONS_PER_SOURCE,
            )),
            ws_sessions: Arc::new(WsSessionTracker::new()),
            last_snapshot,
            traffic_db: db,
            probe_targets,
            secret_cipher: Arc::new(SecretCipher::from_bytes([7; 32])),
            instance_id,
            public_origin: "https://routerview.test".into(),
            auth_security: Arc::new(AuthSecurity::new(Vec::new()).unwrap()),
            oidc: Arc::new(OidcManager::new(None).unwrap()),
            setup_token_path: std::env::temp_dir()
                .join(format!("routerview-rv007-{}", uuid::Uuid::new_v4()))
                .join("setup-token"),
            setup_token_lock: std::sync::Mutex::new(()),
            setup_shutdown_tx,
            device_coordinator: coordinator.control(),
            shutdown_tx,
            traffic_query_limit: Arc::new(tokio::sync::Semaphore::new(2)),
        })
    }

    #[tokio::test]
    async fn service_readiness_is_independent_of_device_inventory() {
        let state = test_state(service_config());
        let (status, body) = readiness_check(State(state.clone())).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.0["status"], "ready");
        assert_eq!(body.0["reason"], "ready");
        assert!(body.0.get("poller").is_none());
        assert!(body.0.get("devices").is_none());

        state
            .device_coordinator
            .report_unexpected_exit("device coordinator panicked");
        let (status, body) = readiness_check(State(state)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body.0["reason"], "supervisor_failed");
    }

    #[tokio::test]
    async fn service_config_update_advances_only_the_service_revision() {
        let mut initial = service_config();
        initial.revision = 0;
        let state = test_state(initial);
        let (status, body) = update_config(
            State(state.clone()),
            ApiJson(
                serde_json::from_value(json!({
                    "expected_revision": 0,
                    "theme": "dark",
                    "latency_good_ms": 25
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.0["revision"], 1);
        assert_eq!(body.0["saved"], json!(["latency_good_ms", "theme"]));
        assert_eq!(body.0["requires_restart"], json!([]));

        let stored = state.traffic_db.get_all_config().unwrap();
        assert_eq!(stored.get("config_revision").map(String::as_str), Some("1"));
        assert_eq!(stored.get("theme").map(String::as_str), Some("dark"));

        let stale = update_config(
            State(state.clone()),
            ApiJson(
                serde_json::from_value(json!({"expected_revision": 0, "theme": "light"})).unwrap(),
            ),
        )
        .await;
        assert!(matches!(stale, Err(AppError::Conflict(_))));
        let (_, info) = config_info(State(state)).await.unwrap();
        assert_eq!(info.0["theme"], "dark");
        assert_eq!(info.0["revision"], 1);
    }
}
