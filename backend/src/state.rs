use crate::auth::AuthSecurity;
use crate::config_store::ServiceConfig;
use crate::db::TrafficDb;
use crate::oidc::OidcManager;
use crate::poller::snapshot_cache::SnapshotCache;
use crate::poller::CoordinatorControl;
use crate::secrets::SecretCipher;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::{watch, RwLock, Semaphore};

use crate::ws::limits::WsConnectionLimiter;
use crate::ws::tracker::WsSessionTracker;

/// Shared application state accessible by all handlers.
pub struct AppState {
    /// Runtime configuration (env defaults + DB overrides), mutable for hot-reload.
    pub config: Arc<RwLock<ServiceConfig>>,
    /// Global, per-session and per-source WebSocket connection accounting.
    pub ws_connections: Arc<WsConnectionLimiter>,
    /// Tracks upgraded WebSocket tasks so process shutdown can await them.
    pub ws_sessions: Arc<WsSessionTracker>,
    /// Latest published snapshot per managed device, updated on every
    /// successful poll and cleared when that device is deleted.
    pub last_snapshot: Arc<SnapshotCache>,
    /// SQLite traffic history database.
    pub traffic_db: Arc<TrafficDb>,
    /// Shared probe target list — hot-reloaded on API changes, read by the probe service.
    pub probe_targets: Arc<RwLock<Vec<(String, String, String)>>>,
    /// Credential encryption context loaded from the deployment secret.
    pub secret_cipher: Arc<SecretCipher>,
    /// Stable installation identifier used as AEAD context.
    pub instance_id: String,
    /// Exact browser origin accepted for WebSocket and mutating requests.
    pub public_origin: String,
    /// Process-wide limits and timing defenses for password authentication.
    pub auth_security: Arc<AuthSecurity>,
    /// Optional OIDC provider, discovery state and bounded login transactions.
    pub oidc: Arc<OidcManager>,
    /// Location of the one-time setup token delivered through the filesystem.
    pub setup_token_path: PathBuf,
    /// Serializes setup token publication and expiry cleanup.
    pub setup_token_lock: Mutex<()>,
    /// Stops the loopback setup listener after initial setup succeeds.
    pub setup_shutdown_tx: watch::Sender<bool>,
    /// Device coordinator readiness and shutdown control owned by the process supervisor.
    pub device_coordinator: CoordinatorControl,
    /// Process-wide shutdown notification used by upgraded WebSocket sessions.
    pub shutdown_tx: watch::Sender<bool>,
    /// Bounds expensive historical traffic queries independently of request count.
    pub traffic_query_limit: Arc<Semaphore>,
    /// Bounds graph, port, layout, overview and member-device reads
    /// independently of request count.
    pub topology_query_limit: Arc<Semaphore>,
}

#[cfg(test)]
impl AppState {
    pub(crate) fn for_test(
        config: ServiceConfig,
        connector: crate::poller::worker::BackendConnector,
    ) -> Self {
        use crate::poller::coordinator::{CoordinatorOptions, DeviceCoordinator};
        use crate::ws::limits::{
            MAX_CONNECTIONS_GLOBAL, MAX_CONNECTIONS_PER_SESSION, MAX_CONNECTIONS_PER_SOURCE,
        };

        let traffic_db = Arc::new(TrafficDb::open(std::path::Path::new(":memory:")).unwrap());
        let instance_id = traffic_db.instance_id().unwrap();
        let config = Arc::new(RwLock::new(config));
        let last_snapshot = SnapshotCache::new();
        let probe_targets = Arc::new(RwLock::new(Vec::new()));
        let coordinator = DeviceCoordinator::new_with_connector(
            config.clone(),
            last_snapshot.clone(),
            traffic_db.clone(),
            probe_targets.clone(),
            connector,
            CoordinatorOptions::default(),
        );
        Self {
            config,
            ws_connections: Arc::new(WsConnectionLimiter::new(
                MAX_CONNECTIONS_GLOBAL,
                MAX_CONNECTIONS_PER_SESSION,
                MAX_CONNECTIONS_PER_SOURCE,
            )),
            ws_sessions: Arc::new(WsSessionTracker::new()),
            last_snapshot,
            traffic_db,
            probe_targets,
            secret_cipher: Arc::new(SecretCipher::from_bytes([7; 32])),
            instance_id,
            public_origin: "https://routerview.test".into(),
            auth_security: Arc::new(AuthSecurity::new(Vec::new()).unwrap()),
            oidc: Arc::new(OidcManager::new(None).unwrap()),
            setup_token_path: std::env::temp_dir()
                .join(format!("routerview-test-{}", uuid::Uuid::new_v4()))
                .join("setup-token"),
            setup_token_lock: Mutex::new(()),
            setup_shutdown_tx: watch::channel(false).0,
            device_coordinator: coordinator.control(),
            shutdown_tx: watch::channel(false).0,
            traffic_query_limit: Arc::new(Semaphore::new(2)),
            topology_query_limit: Arc::new(Semaphore::new(2)),
        }
    }
}
