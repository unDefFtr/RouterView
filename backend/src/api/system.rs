use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{extract::State, http::StatusCode, Json};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::backends::{RouterBackend, RouterConnectionConfig, RouterType};
use crate::config_store::MergedConfig;
use crate::error::{ApiJson, AppError};
use crate::poller::PollReadinessState;
use crate::state::AppState;

pub async fn readiness_check(State(state): State<Arc<AppState>>) -> (StatusCode, Json<Value>) {
    let readiness = state.device_coordinator.readiness();
    let poll_interval_secs = state.config.read().await.poll_interval_secs;
    let (status, body) = readiness_response(&readiness, poll_interval_secs, Instant::now());
    (status, Json(body))
}

fn readiness_response(
    readiness: &crate::poller::PollReadiness,
    poll_interval_secs: u64,
    now: Instant,
) -> (StatusCode, Value) {
    let stale_after_secs = poll_interval_secs.saturating_mul(3).max(15);
    let fresh = readiness
        .last_successful_at
        .map(|last_success| {
            now.saturating_duration_since(last_success) <= Duration::from_secs(stale_after_secs)
        })
        .unwrap_or(false);
    let ready = readiness.state == PollReadinessState::Ready && fresh;
    let reason = match readiness.state {
        PollReadinessState::Starting => "poller_starting",
        PollReadinessState::Degraded => "poller_degraded",
        PollReadinessState::Stopped => "poller_stopped",
        PollReadinessState::Ready if !fresh => "poller_stale",
        PollReadinessState::Ready => "ready",
    };
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        json!({
            "status": if ready { "ready" } else { "not_ready" },
            "reason": reason,
            "version": env!("CARGO_PKG_VERSION"),
            "poller": {
                "state": readiness.state,
                "router_connected": readiness.router_connected,
                "consecutive_failures": readiness.consecutive_failures,
                "last_successful_poll": readiness.last_successful_poll,
                "stale_after_secs": stale_after_secs,
            },
        }),
    )
}

pub async fn config_info(
    State(state): State<Arc<AppState>>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let cfg = state.config.read().await;
    let wizard_completed = state
        .traffic_db
        .singleton_managed_device_id()?
        .map(|id| state.traffic_db.managed_device_onboarding_complete(id))
        .transpose()?
        .unwrap_or(false);
    Ok((
        StatusCode::OK,
        Json(config_info_body(&cfg, wizard_completed)),
    ))
}

fn config_info_body(cfg: &MergedConfig, wizard_completed: bool) -> Value {
    let password_set = cfg.has_connection_config();
    let password_hint = if password_set { "********" } else { "" };
    json!({
        "router_type": cfg.router_type,
        "revision": cfg.revision,
        "router_host": cfg.router_host,
        "router_port": cfg.router_port,
        "router_scheme": cfg.router_scheme,
        "router_username": cfg.router_username,
        "password_set": password_set,
        "router_configured": password_set,
        "routeros_host": cfg.router_host,
        "routeros_port": cfg.router_port,
        "routeros_scheme": cfg.router_scheme,
        "routeros_username": cfg.router_username,
        "routeros_password": password_hint,
        "routeros_configured": password_set,
        "accept_invalid_certs": cfg.accept_invalid_certs,
        "allow_insecure_router_http": cfg.allow_insecure_router_http,
        "poll_interval_secs": cfg.poll_interval_secs,
        "probe_interval_secs": cfg.probe_interval_secs,
        "db_raw_retention_days": cfg.db_raw_retention_days,
        "db_total_retention_days": cfg.db_total_retention_days,
        "latency_good_ms": cfg.latency_good_ms,
        "latency_poor_ms": cfg.latency_poor_ms,
        "theme": cfg.theme,
        "wizard_completed": wizard_completed,
    })
}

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

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ConfigUpdateRequest {
    expected_revision: Option<u64>,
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
    password_mode: Option<PasswordMode>,
    accept_invalid_certs: Option<BoolValue>,
    poll_interval_secs: Option<u64>,
    probe_interval_secs: Option<u64>,
    db_raw_retention_days: Option<u64>,
    db_total_retention_days: Option<u64>,
    latency_good_ms: Option<u64>,
    latency_poor_ms: Option<u64>,
    theme: Option<String>,
    wizard_completed: Option<BoolValue>,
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

    if let Some(value) = body.router_type {
        next.router_type = value;
        saved.push("router_type");
    }
    if let Some(value) = body.router_host.as_deref() {
        next.router_host = value.trim().to_string();
        saved.push("router_host");
    }
    if let Some(value) = body.router_port {
        next.router_port = value;
        saved.push("router_port");
    }
    if let Some(value) = body.router_scheme.as_deref() {
        next.router_scheme = value.to_ascii_lowercase();
        saved.push("router_scheme");
    }
    if let Some(value) = body.router_username.as_deref() {
        next.router_username = value.trim().to_string();
        saved.push("router_username");
    }
    if let Some(value) = body.accept_invalid_certs.as_ref() {
        next.accept_invalid_certs = value.get("accept_invalid_certs")?;
        saved.push("accept_invalid_certs");
    }
    if let Some(value) = body.poll_interval_secs {
        next.poll_interval_secs = value;
        saved.push("poll_interval_secs");
    }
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

    let connection_changed = next.router_type != current.router_type
        || next.router_host != current.router_host
        || next.router_port != current.router_port
        || next.router_scheme != current.router_scheme
        || next.router_username != current.router_username
        || next.accept_invalid_certs != current.accept_invalid_certs;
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

    let (router_id, device_id) = match state.traffic_db.singleton_device_for_update()? {
        Some((id, public_id)) => (Some(id), public_id),
        None => (None, uuid::Uuid::new_v4().to_string()),
    };
    // Every configuration command, including first-device creation, owns the
    // device command queue until its runtime is reconciled. Otherwise a later
    // password clear can commit between this command's durable write and its
    // runtime install, and a stale credentialed spec would replace the cleared one.
    let command = state
        .device_coordinator
        .begin_device_command(&device_id)
        .await
        .map_err(AppError::Internal)?;
    let mut encrypted_password = None;
    let mut delete_password = false;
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
            if password.is_empty() || password.len() > 1024 || password == "********" {
                return Err(AppError::InvalidData(
                    "router_password must contain 1 to 1024 bytes".into(),
                ));
            }
            next.router_password = password.to_string();
            let slot = crate::secrets::device_password_slot(&device_id);
            encrypted_password = Some(
                state
                    .secret_cipher
                    .encrypt(&state.instance_id, &slot, password.as_bytes())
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
            next.router_password.clear();
            delete_password = true;
            saved.push("router_password");
        }
    }
    next.validate()?;
    let mut device_owned = vec![
        ("router_type", "routeros".to_string()),
        ("host", next.router_host.clone()),
        ("port", next.router_port.to_string()),
        ("scheme", next.router_scheme.clone()),
        ("username", next.router_username.clone()),
        (
            "accept_invalid_certs",
            if next.accept_invalid_certs { "1" } else { "0" }.into(),
        ),
        ("poll_interval_secs", next.poll_interval_secs.to_string()),
    ];
    if let Some(value) = body.wizard_completed.as_ref() {
        device_owned.push((
            "onboarding_state",
            if value.get("wizard_completed")? {
                "complete".into()
            } else {
                "pending".into()
            },
        ));
        saved.push("wizard_completed");
    }
    let device_values: Vec<(&str, &str)> = device_owned
        .iter()
        .map(|(key, value)| (*key, value.as_str()))
        .collect();
    let service_values = vec![
        (
            "probe_interval_secs".to_string(),
            next.probe_interval_secs.to_string(),
        ),
        (
            "db_raw_retention_days".to_string(),
            next.db_raw_retention_days.to_string(),
        ),
        (
            "db_total_retention_days".to_string(),
            next.db_total_retention_days.to_string(),
        ),
        (
            "latency_good_ms".to_string(),
            next.latency_good_ms.to_string(),
        ),
        (
            "latency_poor_ms".to_string(),
            next.latency_poor_ms.to_string(),
        ),
        ("theme".to_string(), next.theme.clone()),
    ];
    let revision = {
        // Hold the result-application gate only for the commit and publication
        // window so no worker result is applied against the pre-commit state.
        let gate = command.apply().await;
        let revision = state
            .traffic_db
            .save_managed_device_config(
                router_id,
                &device_id,
                expected_revision,
                &device_values,
                &service_values,
                encrypted_password.as_ref(),
                delete_password,
                connection_changed || encrypted_password.is_some() || delete_password,
            )?
            .ok_or_else(|| {
                AppError::Conflict("configuration was modified by another request".into())
            })?;
        next.revision = revision;
        *config_guard = next.clone();
        drop(config_guard);
        if delete_password {
            state.last_snapshot.clear_device(&device_id).await;
        }
        drop(gate);
        revision
    };
    let runtime_spec = match state.traffic_db.singleton_runtime_binding(false)? {
        Some(binding) => {
            let device_id = state.traffic_db.managed_device_id(binding.router_id)?;
            Some(crate::poller::coordinator::DeviceRuntimeSpec::from_merged(
                device_id, binding, &next,
            ))
        }
        None => None,
    };
    // The configuration and revision are committed at this point; a failed
    // reconciliation is reported but never rolled back, so the next read shows the
    // committed revision.
    let reconciled = match runtime_spec {
        Some(spec) => command.reconcile(spec).await,
        None => {
            drop(command);
            Ok(())
        }
    };
    if let Err(error) = reconciled {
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
            "revision": revision,
        })),
    ))
}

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

pub async fn test_connection(
    State(state): State<Arc<AppState>>,
    ApiJson(body): ApiJson<ConnectionDraft>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let cfg = state.config.read().await;
    let conn_config = if body.is_empty() {
        RouterConnectionConfig {
            router_type: cfg.router_type,
            host: cfg.router_host.clone(),
            port: cfg.router_port,
            scheme: cfg.router_scheme.clone(),
            username: cfg.router_username.clone(),
            password: cfg.router_password.clone(),
            accept_invalid_certs: cfg.accept_invalid_certs,
            allow_insecure_http: cfg.allow_insecure_router_http,
        }
    } else {
        let required = |value: Option<String>, field: &str| {
            value
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    AppError::InvalidData(format!(
                        "{field} is required when testing a connection draft"
                    ))
                })
        };
        RouterConnectionConfig {
            router_type: body.router_type.unwrap_or(RouterType::RouterOs),
            host: required(body.router_host, "router_host")?,
            port: body.router_port.ok_or_else(|| {
                AppError::InvalidData(
                    "router_port is required when testing a connection draft".into(),
                )
            })?,
            scheme: required(body.router_scheme, "router_scheme")?.to_ascii_lowercase(),
            username: required(body.router_username, "router_username")?,
            password: required(body.router_password, "router_password")?,
            accept_invalid_certs: body.accept_invalid_certs.unwrap_or(false),
            allow_insecure_http: cfg.allow_insecure_router_http,
        }
    };
    drop(cfg);

    let result = match conn_config.router_type {
        RouterType::RouterOs => {
            crate::backends::routeros::client::RouterOsClient::test_connection(&conn_config).await?
        }
    };
    Ok((StatusCode::OK, Json(serde_json::to_value(result)?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn readiness(
        state: PollReadinessState,
        last_successful_at: Option<Instant>,
    ) -> crate::poller::PollReadiness {
        crate::poller::PollReadiness {
            state,
            router_connected: state == PollReadinessState::Ready,
            consecutive_failures: 0,
            last_successful_poll: Some("2026-07-10T00:00:00Z".into()),
            last_successful_at,
            last_error: Some("private router or database detail".into()),
        }
    }

    #[test]
    fn readiness_uses_monotonic_freshness_and_hides_internal_errors() {
        let now = Instant::now();
        let (fresh_status, fresh_body) = readiness_response(
            &readiness(
                PollReadinessState::Ready,
                Some(now - Duration::from_secs(15)),
            ),
            5,
            now,
        );
        assert_eq!(fresh_status, StatusCode::OK);
        assert_eq!(fresh_body["reason"], "ready");
        assert!(!fresh_body.to_string().contains("private router"));

        let (stale_status, stale_body) = readiness_response(
            &readiness(
                PollReadinessState::Ready,
                Some(now - Duration::from_secs(16)),
            ),
            5,
            now,
        );
        assert_eq!(stale_status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(stale_body["reason"], "poller_stale");

        let (degraded_status, degraded_body) =
            readiness_response(&readiness(PollReadinessState::Degraded, Some(now)), 5, now);
        assert_eq!(degraded_status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(degraded_body["reason"], "poller_degraded");
    }

    #[test]
    fn legacy_connection_fields_deserialize_into_canonical_draft() {
        let draft: ConnectionDraft = serde_json::from_value(json!({
            "routeros_host": "192.168.88.1",
            "routeros_port": 443,
            "routeros_scheme": "https",
            "routeros_username": "admin",
            "routeros_password": "secret"
        }))
        .unwrap();
        assert_eq!(draft.router_host.as_deref(), Some("192.168.88.1"));
        assert_eq!(draft.router_port, Some(443));
    }

    #[test]
    fn rejects_unknown_config_keys() {
        let result = serde_json::from_value::<ConfigUpdateRequest>(json!({
            "server_port": 1
        }));
        assert!(result.is_err());
    }

    #[test]
    fn insecure_http_policy_is_exposed_but_cannot_be_updated() {
        let cfg = MergedConfig {
            revision: 3,
            router_type: RouterType::RouterOs,
            router_host: "192.168.88.1".into(),
            router_port: 443,
            router_scheme: "https".into(),
            router_username: "admin".into(),
            router_password: "secret".into(),
            accept_invalid_certs: false,
            poll_interval_secs: 3,
            probe_interval_secs: 60,
            server_port: 3001,
            db_raw_retention_days: 7,
            db_total_retention_days: 90,
            theme: "system".into(),
            latency_good_ms: 30,
            latency_poor_ms: 100,
            allow_insecure_router_http: true,
        };

        let response = config_info_body(&cfg, false);
        assert_eq!(response["allow_insecure_router_http"], true);
        assert!(serde_json::from_value::<ConfigUpdateRequest>(json!({
            "expected_revision": 3,
            "allow_insecure_router_http": false
        }))
        .is_err());
    }

    fn race_test_config() -> MergedConfig {
        MergedConfig {
            revision: 0,
            router_type: RouterType::RouterOs,
            router_host: "192.168.88.1".into(),
            router_port: 443,
            router_scheme: "https".into(),
            router_username: "admin".into(),
            router_password: String::new(),
            accept_invalid_certs: false,
            poll_interval_secs: 3,
            probe_interval_secs: 60,
            server_port: 3001,
            db_raw_retention_days: 7,
            db_total_retention_days: 90,
            theme: "system".into(),
            latency_good_ms: 30,
            latency_poor_ms: 100,
            allow_insecure_router_http: false,
        }
    }

    /// Blocks the first caller until the test observes it and opens the gate.
    #[derive(Default)]
    struct BindingGate {
        open: std::sync::Mutex<bool>,
        changed: std::sync::Condvar,
        reached: std::sync::atomic::AtomicBool,
    }

    impl BindingGate {
        fn signal_and_wait(&self) {
            self.reached
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let mut open = self
                .open
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while !*open {
                open = self
                    .changed
                    .wait(open)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        }

        fn reached(&self) -> bool {
            self.reached.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn open(&self) {
            *self
                .open
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
            self.changed.notify_all();
        }
    }

    async fn wait_until(mut condition: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while !condition() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("condition timed out");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn first_device_creation_does_not_reactivate_cleared_credentials() {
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
        db.test_connection()
            .execute(
                "INSERT INTO managed_import_completion(id,router_id,no_device,completed_at_ms) VALUES(1,NULL,1,0)",
                [],
            )
            .unwrap();

        let config = Arc::new(tokio::sync::RwLock::new(race_test_config()));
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
            CoordinatorOptions {
                drain_timeout: Duration::from_secs(2),
                ..CoordinatorOptions::default()
            },
        );
        let (shutdown_tx, _) = tokio::sync::watch::channel(false);
        let (setup_shutdown_tx, _) = tokio::sync::watch::channel(false);
        let state = Arc::new(AppState {
            config,
            broadcast_tx,
            ws_connections: Arc::new(WsConnectionLimiter::new(
                MAX_CONNECTIONS_GLOBAL,
                MAX_CONNECTIONS_PER_SESSION,
                MAX_CONNECTIONS_PER_SOURCE,
            )),
            ws_sessions: Arc::new(WsSessionTracker::new()),
            last_snapshot,
            traffic_db: db.clone(),
            probe_targets,
            secret_cipher: Arc::new(SecretCipher::from_bytes([7; 32])),
            instance_id,
            public_origin: "https://routerview.test".into(),
            auth_security: Arc::new(AuthSecurity::new(Vec::new()).unwrap()),
            oidc: Arc::new(OidcManager::new(None).unwrap()),
            setup_token_path: std::env::temp_dir()
                .join(format!("routerview-rv006-{}", uuid::Uuid::new_v4()))
                .join("setup-token"),
            setup_token_lock: std::sync::Mutex::new(()),
            setup_shutdown_tx,
            device_coordinator: coordinator.control(),
            shutdown_tx,
            traffic_query_limit: Arc::new(tokio::sync::Semaphore::new(2)),
        });

        let gate = Arc::new(BindingGate::default());
        let hook_gate = gate.clone();
        db.hooks
            .set_before_runtime_binding(Some(Arc::new(move || hook_gate.signal_and_wait())));

        let create = tokio::spawn({
            let state = state.clone();
            async move {
                update_config(
                    State(state),
                    ApiJson(
                        serde_json::from_value(json!({
                            "expected_revision": 0,
                            "password_mode": "replace",
                            "router_password": "stale-secret"
                        }))
                        .unwrap(),
                    ),
                )
                .await
            }
        });

        wait_until(|| gate.reached()).await;
        let (_, device_id) = state
            .traffic_db
            .singleton_device_for_update()
            .unwrap()
            .unwrap();
        let creation_holds_command = state
            .device_coordinator
            .device_command_is_locked(&device_id);

        let clear = tokio::spawn({
            let state = state.clone();
            async move {
                update_config(
                    State(state),
                    ApiJson(
                        serde_json::from_value(json!({
                            "expected_revision": 1,
                            "password_mode": "clear"
                        }))
                        .unwrap(),
                    ),
                )
                .await
            }
        });

        // The branch is chosen by the observed command-guard ownership, never by
        // timing: when creation owns the queue the clear cannot interleave.
        let ordering = async {
            if creation_holds_command {
                gate.open();
                let created = create.await.unwrap().unwrap();
                assert_eq!(created.0, StatusCode::OK);
                let cleared = clear.await.unwrap().unwrap();
                assert_eq!(cleared.0, StatusCode::OK);
            } else {
                let cleared = clear.await.unwrap().unwrap();
                assert_eq!(cleared.0, StatusCode::OK);
                gate.open();
                let created = create.await.unwrap().unwrap();
                assert_eq!(created.0, StatusCode::OK);
            }
        };
        if tokio::time::timeout(Duration::from_secs(10), ordering)
            .await
            .is_err()
        {
            gate.open();
            panic!("creation/clear interleaving deadlocked");
        }

        let runtime = state
            .device_coordinator
            .runtime_connection_for(&device_id)
            .expect("runtime must be installed");
        assert!(
            runtime.password.is_empty(),
            "password clear must not be undone by the stale creation spec"
        );
        assert!(state
            .traffic_db
            .load_secret(&crate::secrets::device_password_slot(&device_id))
            .unwrap()
            .is_none());
        let generation: i64 = state
            .traffic_db
            .test_connection()
            .query_row(
                "SELECT runtime_generation FROM routers WHERE internal_uuid=?1",
                [&device_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(generation, 2);
    }
}
