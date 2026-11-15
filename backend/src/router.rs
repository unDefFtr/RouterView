use std::sync::Arc;

use axum::{
    extract::DefaultBodyLimit,
    middleware,
    routing::{delete, get, post, put},
    Router,
};
use tower_http::trace::TraceLayer;

use crate::state::AppState;
use crate::{api, auth, error, oidc};

fn trace_layer() -> TraceLayer<
    tower_http::classify::SharedClassifier<tower_http::classify::ServerErrorsAsFailures>,
    impl Clone + Fn(&axum::http::Request<axum::body::Body>) -> tracing::Span,
> {
    TraceLayer::new_for_http().make_span_with(|request: &axum::http::Request<axum::body::Body>| {
        tracing::info_span!(
            "http_request",
            method = %request.method(),
            path = %request.uri().path(),
        )
    })
}

/// Create the application router with all routes mounted.
pub fn create_router(state: Arc<AppState>) -> Router {
    let protected = Router::new()
        .route(
            "/api/config",
            get(api::system::config_info).put(api::system::update_config),
        )
        .route(
            "/api/workspaces",
            get(api::workspaces::list_workspaces).post(api::workspaces::create_workspace),
        )
        .route(
            "/api/workspaces/{workspace_id}",
            get(api::workspaces::get_workspace)
                .put(api::workspaces::update_workspace)
                .delete(api::workspaces::delete_workspace),
        )
        .route(
            "/api/workspaces/{workspace_id}/devices",
            get(api::workspaces::list_workspace_devices),
        )
        .route(
            "/api/workspaces/{workspace_id}/devices/{device_id}",
            put(api::workspaces::move_workspace_device),
        )
        .route(
            "/api/workspaces/{workspace_id}/assets",
            get(api::topology::list_assets).post(api::topology::create_asset),
        )
        .route(
            "/api/workspaces/{workspace_id}/assets/{asset_id}",
            get(api::topology::get_asset)
                .put(api::topology::update_asset)
                .delete(api::topology::delete_asset),
        )
        .route(
            "/api/workspaces/{workspace_id}/assets/{asset_id}/ports",
            get(api::topology::list_ports).post(api::topology::create_port),
        )
        .route(
            "/api/workspaces/{workspace_id}/assets/{asset_id}/ports/{port_id}",
            put(api::topology::update_port).delete(api::topology::delete_port),
        )
        .route(
            "/api/workspaces/{workspace_id}/topology",
            get(api::topology::topology_snapshot),
        )
        .route(
            "/api/workspaces/{workspace_id}/links",
            post(api::topology::create_link),
        )
        .route(
            "/api/workspaces/{workspace_id}/links/{link_id}",
            put(api::topology::update_link).delete(api::topology::delete_link),
        )
        .route(
            "/api/workspaces/{workspace_id}/layout",
            get(api::topology::get_layout).put(api::topology::put_layout),
        )
        .route(
            "/api/workspaces/{workspace_id}/overview",
            get(api::topology::workspace_overview),
        )
        .route(
            "/api/managed-devices",
            get(api::managed_devices::list_devices).post(api::managed_devices::register_device),
        )
        .route(
            "/api/managed-devices/test-connection",
            post(api::managed_devices::test_draft_connection),
        )
        .route(
            "/api/managed-devices/{device_id}",
            get(api::managed_devices::get_device).delete(api::managed_devices::delete_device),
        )
        .route(
            "/api/managed-devices/{device_id}/config",
            get(api::managed_devices::get_config).put(api::managed_devices::put_config),
        )
        .route(
            "/api/managed-devices/{device_id}/test-connection",
            post(api::managed_devices::test_saved_connection),
        )
        .route(
            "/api/probes",
            get(api::probes::list_probes).put(api::probes::update_probes),
        )
        .route("/api/probes/reset", post(api::probes::reset_probes))
        .route("/api/traffic", get(api::traffic::query_traffic))
        .route(
            "/api/traffic/routers",
            get(api::traffic::list_traffic_routers),
        )
        .route("/api/oui/lookup", get(api::oui::lookup_oui))
        .route("/api/devices", get(api::devices::list_overrides))
        .route("/api/devices/{mac}", put(api::devices::update_override))
        .route("/api/auth/me", get(auth::me))
        .route("/api/auth/logout", post(auth::logout))
        .route("/api/auth/sessions", get(auth::list_sessions))
        .route("/api/auth/sessions/{id}", delete(auth::revoke_session))
        .route("/api/auth/pairings", post(auth::create_pairing))
        .route("/ws/v2", get(crate::ws::handler::ws_v2_upgrade))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_auth,
        ));

    Router::new()
        .route("/api/health", get(auth::health))
        .route("/api/ready", get(api::system::readiness_check))
        .route("/api/auth/status", get(auth::status))
        .route("/api/auth/login", post(auth::login))
        .route(
            "/api/auth/setup",
            post(auth::setup).layer(DefaultBodyLimit::max(4 * 1024)),
        )
        .route("/api/auth/pair", post(auth::pair))
        .route("/api/auth/oidc/start", get(oidc::start))
        .route("/api/auth/oidc/callback", get(oidc::callback))
        .merge(protected)
        .fallback(error::not_found)
        .method_not_allowed_fallback(error::method_not_allowed)
        .layer(trace_layer())
        .with_state(state)
}

/// Router served only on the loopback setup listener.
pub fn create_setup_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/auth/setup-token", post(auth::issue_setup_token_http))
        .route(
            "/api/auth/setup",
            post(auth::setup_legacy).layer(DefaultBodyLimit::max(4 * 1024)),
        )
        .fallback(error::not_found)
        .method_not_allowed_fallback(error::method_not_allowed)
        .layer(trace_layer())
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use axum::http::{header, StatusCode};
    use futures_util::{SinkExt, StreamExt};
    use serde_json::json;
    use std::{future::Future, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};
    use tokio::net::TcpStream;
    use tokio_tungstenite::tungstenite::{
        client::IntoClientRequest, http::header as ws_header, http::HeaderValue,
        Message as WsMessage,
    };
    use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

    use crate::{
        auth::{self, AuthSecurity, CSRF_COOKIE, SESSION_COOKIE},
        config_store::ServiceConfig,
        db::TrafficDb,
        oidc::OidcManager,
        poller::coordinator::{CoordinatorOptions, DeviceCoordinator},
        secrets::SecretCipher,
        state::AppState,
        ws::{
            limits::{
                WsConnectionLimiter, MAX_CONNECTIONS_GLOBAL, MAX_CONNECTIONS_PER_SESSION,
                MAX_CONNECTIONS_PER_SOURCE,
            },
            tracker::WsSessionTracker,
        },
    };

    const PUBLIC_ORIGIN: &str = "https://routerview.test";
    const PASSWORD: &str = "correct horse battery staple";
    /// Syntactically valid UUID that no test workspace uses.
    const UNKNOWN_WORKSPACE: &str = "11111111-1111-4111-8111-111111111111";

    struct TestSetupServer {
        base_url: String,
        state: Arc<AppState>,
        directory: PathBuf,
        handle: tokio::task::JoinHandle<()>,
    }

    impl Drop for TestSetupServer {
        fn drop(&mut self) {
            self.handle.abort();
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }

    fn test_merged_config() -> ServiceConfig {
        ServiceConfig {
            revision: 0,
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

    async fn test_app_state_with_connector(
        directory: &std::path::Path,
        connector: crate::poller::worker::BackendConnector,
    ) -> Arc<AppState> {
        let traffic_db = Arc::new(TrafficDb::open(&PathBuf::from(":memory:")).unwrap());
        let instance_id = traffic_db.instance_id().unwrap();
        let config = Arc::new(tokio::sync::RwLock::new(test_merged_config()));
        let last_snapshot = crate::poller::snapshot_cache::SnapshotCache::new();
        let probe_targets = Arc::new(tokio::sync::RwLock::new(Vec::new()));
        let coordinator = DeviceCoordinator::new_with_connector(
            config.clone(),
            last_snapshot.clone(),
            traffic_db.clone(),
            probe_targets.clone(),
            connector,
            CoordinatorOptions::default(),
        );
        let (shutdown_tx, _) = tokio::sync::watch::channel(false);
        let (setup_shutdown_tx, _) = tokio::sync::watch::channel(false);

        Arc::new(AppState {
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
            public_origin: PUBLIC_ORIGIN.into(),
            auth_security: Arc::new(
                AuthSecurity::new(vec!["127.0.0.1/32".parse().unwrap()]).unwrap(),
            ),
            oidc: Arc::new(OidcManager::new(None).unwrap()),
            setup_token_path: directory.join("setup-token"),
            setup_token_lock: std::sync::Mutex::new(()),
            setup_shutdown_tx,
            device_coordinator: coordinator.control(),
            shutdown_tx,
            traffic_query_limit: Arc::new(tokio::sync::Semaphore::new(2)),
            topology_query_limit: Arc::new(tokio::sync::Semaphore::new(2)),
        })
    }

    /// Reuses every shared runtime handle of `state` but replaces the topology
    /// admission semaphore so tests can observe 429s and permit recovery.
    fn with_topology_query_limit(state: &Arc<AppState>, permits: usize) -> Arc<AppState> {
        Arc::new(AppState {
            config: state.config.clone(),
            ws_connections: state.ws_connections.clone(),
            ws_sessions: state.ws_sessions.clone(),
            last_snapshot: state.last_snapshot.clone(),
            traffic_db: state.traffic_db.clone(),
            probe_targets: state.probe_targets.clone(),
            secret_cipher: state.secret_cipher.clone(),
            instance_id: state.instance_id.clone(),
            public_origin: state.public_origin.clone(),
            auth_security: state.auth_security.clone(),
            oidc: state.oidc.clone(),
            setup_token_path: state.setup_token_path.clone(),
            setup_token_lock: std::sync::Mutex::new(()),
            setup_shutdown_tx: state.setup_shutdown_tx.clone(),
            device_coordinator: state.device_coordinator.clone(),
            shutdown_tx: state.shutdown_tx.clone(),
            traffic_query_limit: state.traffic_query_limit.clone(),
            topology_query_limit: Arc::new(tokio::sync::Semaphore::new(permits)),
        })
    }

    async fn start_setup_server() -> (TestSetupServer, String) {
        start_setup_server_with_connector(crate::poller::worker::routeros_connector()).await
    }

    async fn start_setup_server_with_connector(
        connector: crate::poller::worker::BackendConnector,
    ) -> (TestSetupServer, String) {
        let directory = std::env::temp_dir().join(format!(
            "routerview-setup-router-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let state = test_app_state_with_connector(&directory, connector).await;
        start_server(state, directory).await
    }

    fn offline_connector() -> crate::poller::worker::BackendConnector {
        Arc::new(|_| Box::pin(async { Err(crate::error::AppError::RouterUnreachable) }))
    }

    async fn start_server(state: Arc<AppState>, directory: PathBuf) -> (TestSetupServer, String) {
        let issued = auth::issue_setup_token(&state.traffic_db, &state.setup_token_path)
            .unwrap()
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = super::create_router(state.clone());
        let handle = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });

        (
            TestSetupServer {
                base_url: format!("http://{address}"),
                state,
                directory,
                handle,
            },
            issued.token,
        )
    }

    fn setup_body(token: &str) -> serde_json::Value {
        json!({
            "token": token,
            "username": "Admin",
            "password": PASSWORD,
        })
    }

    fn setup_request(
        client: &reqwest::Client,
        server: &TestSetupServer,
        token: &str,
        source: &str,
    ) -> reqwest::RequestBuilder {
        client
            .post(format!("{}/api/auth/setup", server.base_url))
            .header(header::ORIGIN, PUBLIC_ORIGIN)
            .header("x-real-ip", source)
            .json(&setup_body(token))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn public_setup_route_enforces_the_http_contract() {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let (server, token) = start_setup_server().await;

        let wrong_origin = client
            .post(format!("{}/api/auth/setup", server.base_url))
            .header(header::ORIGIN, "https://routerview.test/")
            .header("x-real-ip", "192.0.2.10")
            .json(&setup_body(&token))
            .send()
            .await
            .unwrap();
        assert_eq!(wrong_origin.status(), StatusCode::FORBIDDEN);

        let invalid_token = "A".repeat(43);
        let invalid = setup_request(&client, &server, &invalid_token, "192.0.2.11")
            .send()
            .await
            .unwrap();
        assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);
        assert!(!invalid.text().await.unwrap().contains(&invalid_token));

        let backed_off = setup_request(&client, &server, &invalid_token, "192.0.2.11")
            .send()
            .await
            .unwrap();
        assert_eq!(backed_off.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(backed_off.headers().contains_key(header::RETRY_AFTER));

        let oversized_token = "B".repeat(5 * 1024);
        let oversized = setup_request(&client, &server, &oversized_token, "192.0.2.12")
            .send()
            .await
            .unwrap();
        assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert!(!oversized.text().await.unwrap().contains(&oversized_token));

        let created = setup_request(&client, &server, &token, "192.0.2.13")
            .send()
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::CREATED);
        assert_eq!(
            created
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|value| value.to_str().ok()),
            Some("no-store")
        );
        let cookies: Vec<_> = created
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap().to_string())
            .collect();
        assert_eq!(cookies.len(), 2);
        assert!(cookies
            .iter()
            .any(|value| value.starts_with(&format!("{SESSION_COOKIE}="))
                && value.contains("; Secure; HttpOnly; SameSite=Strict")));
        assert!(cookies
            .iter()
            .any(|value| value.starts_with(&format!("{CSRF_COOKIE}="))
                && value.contains("; Secure; SameSite=Strict")
                && !value.contains("HttpOnly")));
        assert_eq!(
            created.json::<serde_json::Value>().await.unwrap(),
            json!({
                "username": "admin",
                "display_name": "admin",
                "role": "admin",
                "session_kind": "standard",
                "auth_method": "password",
                "provider_name": null,
                "capabilities": ["read", "configure", "manage_devices", "manage_sessions"],
            })
        );
        assert_eq!(
            server.state.traffic_db.admin().unwrap().unwrap().username,
            "admin"
        );
        assert_eq!(server.state.traffic_db.list_sessions().unwrap().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_public_setup_has_one_created_and_one_conflict() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server().await;

        let first = setup_request(&client, &server, &token, "192.0.2.20").send();
        let second = setup_request(&client, &server, &token, "192.0.2.21").send();
        let (first, second) = tokio::join!(first, second);
        let first = first.unwrap();
        let second = second.unwrap();
        let mut statuses = [first.status(), second.status()];
        statuses.sort_by_key(|status| status.as_u16());

        assert_eq!(statuses, [StatusCode::CREATED, StatusCode::CONFLICT]);
        let response_bodies = [first.text().await.unwrap(), second.text().await.unwrap()];
        assert!(response_bodies.iter().all(|body| !body.contains(&token)));
        assert_eq!(server.state.traffic_db.list_sessions().unwrap().len(), 1);
    }

    // ── Managed device API ───────────────────────────────────────────

    struct TestSession {
        cookie: String,
        csrf: String,
    }

    fn cookie_token(raw: &str) -> String {
        raw.split(';')
            .next()
            .unwrap()
            .split_once('=')
            .unwrap()
            .1
            .to_string()
    }

    fn session_from_response(response: &reqwest::Response) -> TestSession {
        let mut session = None;
        let mut csrf = None;
        for value in response.headers().get_all(header::SET_COOKIE) {
            let raw = value.to_str().unwrap();
            if raw.starts_with(SESSION_COOKIE) {
                session = Some(cookie_token(raw));
            }
            if raw.starts_with(CSRF_COOKIE) {
                csrf = Some(cookie_token(raw));
            }
        }
        let session = session.expect("session cookie");
        let csrf = csrf.expect("csrf cookie");
        TestSession {
            cookie: format!("{SESSION_COOKIE}={session}; {CSRF_COOKIE}={csrf}"),
            csrf,
        }
    }

    async fn setup_admin(
        client: &reqwest::Client,
        server: &TestSetupServer,
        token: &str,
    ) -> TestSession {
        let response = setup_request(client, server, token, "192.0.2.30")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        session_from_response(&response)
    }

    async fn viewer_session(
        client: &reqwest::Client,
        server: &TestSetupServer,
        admin: &TestSession,
    ) -> TestSession {
        let pairing = authed(
            client,
            server,
            admin,
            reqwest::Method::POST,
            "/api/auth/pairings",
        )
        .header("x-csrf-token", &admin.csrf)
        .json(&json!({"label": "viewer", "role": "viewer"}))
        .send()
        .await
        .unwrap();
        assert_eq!(pairing.status(), StatusCode::OK);
        let code = pairing.json::<serde_json::Value>().await.unwrap()["code"]
            .as_str()
            .unwrap()
            .to_string();
        let paired = client
            .post(format!("{}/api/auth/pair", server.base_url))
            .header("x-real-ip", "192.0.2.31")
            .json(&json!({"code": code}))
            .send()
            .await
            .unwrap();
        assert_eq!(paired.status(), StatusCode::OK);
        session_from_response(&paired)
    }

    fn authed(
        client: &reqwest::Client,
        server: &TestSetupServer,
        session: &TestSession,
        method: reqwest::Method,
        path: &str,
    ) -> reqwest::RequestBuilder {
        client
            .request(method, format!("{}{path}", server.base_url))
            .header(header::COOKIE, &session.cookie)
            .header(header::ORIGIN, PUBLIC_ORIGIN)
    }

    fn mutation(
        client: &reqwest::Client,
        server: &TestSetupServer,
        session: &TestSession,
        method: reqwest::Method,
        path: &str,
    ) -> reqwest::RequestBuilder {
        authed(client, server, session, method, path).header("x-csrf-token", &session.csrf)
    }

    fn registration_body(host: &str) -> serde_json::Value {
        json!({
            "router_host": host,
            "router_port": 443,
            "router_scheme": "https",
            "router_username": "admin",
            "router_password": "device-secret",
            "poll_interval_secs": 3
        })
    }

    async fn register(
        client: &reqwest::Client,
        server: &TestSetupServer,
        session: &TestSession,
        host: &str,
    ) -> serde_json::Value {
        let response = mutation(
            client,
            server,
            session,
            reqwest::Method::POST,
            "/api/managed-devices",
        )
        .json(&registration_body(host))
        .send()
        .await
        .unwrap();
        let status = response.status();
        let body = response.json::<serde_json::Value>().await.unwrap();
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body
    }

    async fn get_json(
        client: &reqwest::Client,
        server: &TestSetupServer,
        session: &TestSession,
        path: &str,
    ) -> (StatusCode, serde_json::Value) {
        let response = authed(client, server, session, reqwest::Method::GET, path)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let body = response.json::<serde_json::Value>().await.unwrap();
        (status, body)
    }

    async fn wait_for_async<F, Fut>(mut check: F)
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = bool>,
    {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !check().await {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("condition timed out");
    }

    fn device_secret(server: &TestSetupServer, device_id: &str) -> Option<Vec<u8>> {
        server
            .state
            .traffic_db
            .load_secret(&crate::secrets::device_password_slot(device_id))
            .unwrap()
            .map(|secret| secret.ciphertext)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn managed_routes_enforce_authentication_origin_csrf_and_roles() {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;

        for (method, path) in [
            (reqwest::Method::GET, "/api/managed-devices"),
            (reqwest::Method::GET, "/api/managed-devices/unknown"),
            (reqwest::Method::GET, "/api/managed-devices/unknown/config"),
        ] {
            let response = client
                .request(method, format!("{}{path}", server.base_url))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        }

        let admin = setup_admin(&client, &server, &token).await;

        let missing_csrf = authed(
            &client,
            &server,
            &admin,
            reqwest::Method::POST,
            "/api/managed-devices",
        )
        .json(&registration_body("192.0.2.50"))
        .send()
        .await
        .unwrap();
        assert_eq!(missing_csrf.status(), StatusCode::FORBIDDEN);

        let foreign_origin = client
            .post(format!("{}/api/managed-devices", server.base_url))
            .header(header::COOKIE, &admin.cookie)
            .header("x-csrf-token", &admin.csrf)
            .header(header::ORIGIN, "https://evil.example")
            .json(&registration_body("192.0.2.50"))
            .send()
            .await
            .unwrap();
        assert_eq!(foreign_origin.status(), StatusCode::FORBIDDEN);

        let detail = register(&client, &server, &admin, "192.0.2.50").await;
        let device_id = detail["device_id"].as_str().unwrap().to_string();
        assert!(uuid::Uuid::parse_str(&device_id).is_ok());
        assert_eq!(detail["lifecycle"], "managed");
        assert_eq!(detail["configured"], true);
        assert_eq!(detail["onboarding_complete"], false);
        assert_eq!(detail["config_revision"], 0);
        assert!(detail.get("password_set").is_none());
        assert!(!detail.to_string().contains("device-secret"));

        let viewer = viewer_session(&client, &server, &admin).await;
        let (status, list) = get_json(&client, &server, &viewer, "/api/managed-devices").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list.as_array().unwrap().len(), 1);
        let (status, config) = get_json(
            &client,
            &server,
            &viewer,
            &format!("/api/managed-devices/{device_id}/config"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(config["password_set"], true);
        assert!(config.get("router_password").is_none());

        let viewer_register = mutation(
            &client,
            &server,
            &viewer,
            reqwest::Method::POST,
            "/api/managed-devices",
        )
        .json(&registration_body("192.0.2.51"))
        .send()
        .await
        .unwrap();
        assert_eq!(viewer_register.status(), StatusCode::FORBIDDEN);
        let viewer_put = mutation(
            &client,
            &server,
            &viewer,
            reqwest::Method::PUT,
            &format!("/api/managed-devices/{device_id}/config"),
        )
        .json(&json!({"expected_revision": 0, "display_name": "x"}))
        .send()
        .await
        .unwrap();
        assert_eq!(viewer_put.status(), StatusCode::FORBIDDEN);
        let viewer_delete = mutation(
            &client,
            &server,
            &viewer,
            reqwest::Method::DELETE,
            &format!("/api/managed-devices/{device_id}"),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(viewer_delete.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn offline_registration_reports_degraded_readiness_and_survives_listing() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        let detail = register(&client, &server, &admin, "192.0.2.60").await;
        let device_id = detail["device_id"].as_str().unwrap().to_string();

        wait_for_async(|| {
            let client = &client;
            let server = &server;
            let admin = &admin;
            let path = format!("/api/managed-devices/{device_id}");
            async move {
                let (status, body) = get_json(client, server, admin, &path).await;
                status == StatusCode::OK && body["readiness"]["state"] == "degraded"
            }
        })
        .await;

        let (status, detail) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/managed-devices/{device_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(detail["readiness"]["router_connected"], false);
        assert!(detail["readiness"]["stale_after_secs"].as_u64().unwrap() >= 15);
        let (status, config) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/managed-devices/{device_id}/config"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(config["router_host"], "192.0.2.60");
        assert_eq!(config["password_set"], true);

        let (status, list) = get_json(&client, &server, &admin, "/api/managed-devices").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list.as_array().unwrap().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn multiple_devices_have_no_default_selection() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        server
            .state
            .traffic_db
            .test_connection()
            .execute(
                "INSERT INTO managed_import_completion(id,router_id,no_device,completed_at_ms) VALUES(1,NULL,1,0)",
                [],
            )
            .unwrap();
        let admin = setup_admin(&client, &server, &token).await;
        register(&client, &server, &admin, "192.0.2.61").await;
        register(&client, &server, &admin, "192.0.2.62").await;

        let (status, list) = get_json(&client, &server, &admin, "/api/managed-devices").await;
        assert_eq!(status, StatusCode::OK);
        let list = list.as_array().unwrap();
        assert_eq!(list.len(), 2);
        assert_ne!(list[0]["device_id"], list[1]["device_id"]);
        for item in list {
            assert!(item.get("current").is_none());
            assert!(item.get("default").is_none());
            assert_eq!(item["lifecycle"], "managed");
        }
        assert_eq!(
            server
                .state
                .traffic_db
                .list_managed_devices()
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_config_updates_use_one_device_revision() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        let detail = register(&client, &server, &admin, "192.0.2.63").await;
        let device_id = detail["device_id"].as_str().unwrap().to_string();

        let path = format!("/api/managed-devices/{device_id}/config");
        let request = |name: &'static str| {
            let builder = mutation(&client, &server, &admin, reqwest::Method::PUT, &path)
                .json(&json!({"expected_revision": 0, "display_name": name}));
            async move { builder.send().await.unwrap().status() }
        };
        let (first, second) = tokio::join!(request("first"), request("second"));
        let mut statuses = [first, second];
        statuses.sort_by_key(|status| status.as_u16());
        assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);

        let stale = mutation(&client, &server, &admin, reqwest::Method::PUT, &path)
            .json(&json!({"expected_revision": 0, "display_name": "stale"}))
            .send()
            .await
            .unwrap();
        assert_eq!(stale.status(), StatusCode::CONFLICT);

        let (_, config) = get_json(&client, &server, &admin, &path).await;
        assert_eq!(config["revision"], 1);
        assert!(matches!(
            config["display_name"].as_str(),
            Some("first") | Some("second")
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn device_updates_never_cross_other_devices() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        let a = register(&client, &server, &admin, "192.0.2.64").await;
        let b = register(&client, &server, &admin, "192.0.2.65").await;
        let a_id = a["device_id"].as_str().unwrap().to_string();
        let b_id = b["device_id"].as_str().unwrap().to_string();
        let b_secret = device_secret(&server, &b_id);
        let b_runtime = server
            .state
            .device_coordinator
            .runtime_connection_for(&b_id)
            .unwrap();

        let updated = mutation(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &format!("/api/managed-devices/{a_id}/config"),
        )
        .json(&json!({
            "expected_revision": 0,
            "router_host": "192.0.2.99",
            "password_mode": "replace",
            "router_password": "replaced-secret"
        }))
        .send()
        .await
        .unwrap();
        let status = updated.status();
        let body = updated.json::<serde_json::Value>().await.unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["revision"], 1);

        let (_, a_config) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/managed-devices/{a_id}/config"),
        )
        .await;
        assert_eq!(a_config["router_host"], "192.0.2.99");
        assert_eq!(a_config["password_set"], true);
        assert_eq!(
            server
                .state
                .device_coordinator
                .runtime_connection_for(&a_id)
                .unwrap()
                .password,
            "replaced-secret"
        );
        assert_eq!(
            server
                .state
                .device_coordinator
                .runtime_connection_for(&a_id)
                .unwrap()
                .host,
            "192.0.2.99"
        );

        let (_, b_config) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/managed-devices/{b_id}/config"),
        )
        .await;
        assert_eq!(b_config["router_host"], "192.0.2.65");
        assert_eq!(b_config["revision"], 0);
        assert_eq!(device_secret(&server, &b_id), b_secret);
        let unchanged = server
            .state
            .device_coordinator
            .runtime_connection_for(&b_id)
            .unwrap();
        assert_eq!(unchanged, b_runtime);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn connection_tests_require_complete_drafts_and_saved_credentials() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;

        let literal = |body: serde_json::Value| {
            mutation(
                &client,
                &server,
                &admin,
                reqwest::Method::POST,
                "/api/managed-devices/test-connection",
            )
            .json(&body)
        };
        assert_eq!(
            literal(json!({})).send().await.unwrap().status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            literal(json!({"router_host": "192.0.2.10"}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );

        let detail = register(&client, &server, &admin, "192.0.2.66").await;
        let device_id = detail["device_id"].as_str().unwrap().to_string();
        let saved = || {
            mutation(
                &client,
                &server,
                &admin,
                reqwest::Method::POST,
                &format!("/api/managed-devices/{device_id}/test-connection"),
            )
            .json(&json!({}))
        };
        // The saved credential exists and the target is unreachable, so the
        // request reaches the connector and reports an unsuccessful result.
        let unreachable = saved().send().await.unwrap();
        assert_eq!(unreachable.status(), StatusCode::OK);
        assert_eq!(
            unreachable.json::<serde_json::Value>().await.unwrap()["success"],
            false
        );
        server
            .state
            .traffic_db
            .test_connection()
            .execute(
                "DELETE FROM encrypted_secrets WHERE name=?1",
                [crate::secrets::device_password_slot(&device_id)],
            )
            .unwrap();
        let no_credential = saved().send().await.unwrap();
        assert_eq!(no_credential.status(), StatusCode::CONFLICT);
        assert_eq!(
            no_credential.json::<serde_json::Value>().await.unwrap()["error"]["code"],
            "not_configured"
        );

        let unsafe_target = literal(json!({
            "router_host": "127.0.0.1",
            "router_port": 443,
            "router_scheme": "https",
            "router_username": "admin",
            "router_password": "secret"
        }))
        .send()
        .await
        .unwrap();
        assert_eq!(unsafe_target.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn deletion_contract_is_terminal_and_idempotent() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        let detail = register(&client, &server, &admin, "192.0.2.67").await;
        let device_id = detail["device_id"].as_str().unwrap().to_string();

        let delete = || {
            mutation(
                &client,
                &server,
                &admin,
                reqwest::Method::DELETE,
                &format!("/api/managed-devices/{device_id}"),
            )
            .send()
        };
        assert_eq!(delete().await.unwrap().status(), StatusCode::NO_CONTENT);
        assert_eq!(delete().await.unwrap().status(), StatusCode::NO_CONTENT);

        let (status, config) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/managed-devices/{device_id}/config"),
        )
        .await;
        assert_eq!(status, StatusCode::GONE);
        assert_eq!(config["error"]["code"], "gone");

        let (status, deleted) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/managed-devices/{device_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(deleted["lifecycle"], "deleted");
        assert!(deleted["readiness"].is_null());
        assert!(deleted.get("host").is_none());

        let unknown = mutation(
            &client,
            &server,
            &admin,
            reqwest::Method::DELETE,
            "/api/managed-devices/unknown-device",
        )
        .send()
        .await
        .unwrap();
        assert_eq!(unknown.status(), StatusCode::NOT_FOUND);

        server
            .state
            .traffic_db
            .test_connection()
            .execute(
                "INSERT INTO routers(internal_uuid,fallback_target,identity_source,first_seen_at_ms,last_seen_at_ms,management_state,runtime_generation) VALUES('device-history','192.0.2.69','fallback',1,1,'history_only',0)",
                [],
            )
            .unwrap();
        let history_only = mutation(
            &client,
            &server,
            &admin,
            reqwest::Method::DELETE,
            "/api/managed-devices/device-history",
        )
        .send()
        .await
        .unwrap();
        assert_eq!(history_only.status(), StatusCode::CONFLICT);
        assert_eq!(
            history_only.json::<serde_json::Value>().await.unwrap()["error"]["code"],
            "not_managed"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn service_config_is_device_free_and_revisions_are_independent() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;

        let (status, config) = get_json(&client, &server, &admin, "/api/config").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(config["revision"], 0);
        for field in [
            "router_type",
            "router_host",
            "router_port",
            "router_scheme",
            "router_username",
            "password_set",
            "poll_interval_secs",
            "accept_invalid_certs",
            "wizard_completed",
        ] {
            assert!(
                config.get(field).is_none(),
                "{field} must not be service config"
            );
        }

        for body in [
            json!({"expected_revision": 0, "router_host": "192.0.2.1"}),
            json!({"expected_revision": 0, "poll_interval_secs": 5}),
            json!({"expected_revision": 0, "accept_invalid_certs": true}),
            json!({"expected_revision": 0, "allow_insecure_router_http": true}),
        ] {
            let response = mutation(
                &client,
                &server,
                &admin,
                reqwest::Method::PUT,
                "/api/config",
            )
            .json(&body)
            .send()
            .await
            .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::UNPROCESSABLE_ENTITY,
                "{body}"
            );
        }

        let detail = register(&client, &server, &admin, "192.0.2.70").await;
        let device_id = detail["device_id"].as_str().unwrap().to_string();
        let saved = mutation(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            "/api/config",
        )
        .json(&json!({"expected_revision": 0, "theme": "dark"}))
        .send()
        .await
        .unwrap();
        assert_eq!(saved.status(), StatusCode::OK);
        let (_, config) = get_json(&client, &server, &admin, "/api/config").await;
        assert_eq!(config["revision"], 1);
        assert_eq!(config["theme"], "dark");

        let device_update = mutation(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &format!("/api/managed-devices/{device_id}/config"),
        )
        .json(&json!({"expected_revision": 0, "display_name": "Edge"}))
        .send()
        .await
        .unwrap();
        assert_eq!(device_update.status(), StatusCode::OK);
        let (_, config) = get_json(&client, &server, &admin, "/api/config").await;
        assert_eq!(
            config["revision"], 1,
            "device writes never move service revision"
        );
        let (_, device_config) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/managed-devices/{device_id}/config"),
        )
        .await;
        assert_eq!(device_config["revision"], 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn service_readiness_ignores_device_inventory_and_offline_state() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;

        let ready = client
            .get(format!("{}/api/ready", server.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(ready.status(), StatusCode::OK);
        let body = ready.json::<serde_json::Value>().await.unwrap();
        assert_eq!(body["status"], "ready");
        assert_eq!(body["reason"], "ready");
        assert!(body.get("devices").is_none());
        assert!(body.get("poller").is_none());

        register(&client, &server, &admin, "192.0.2.71").await;
        let offline = client
            .get(format!("{}/api/ready", server.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(offline.status(), StatusCode::OK);
        let body = offline.json::<serde_json::Value>().await.unwrap();
        assert_eq!(body["status"], "ready");
        assert!(!body.to_string().contains("192.0.2.71"));

        server
            .state
            .device_coordinator
            .report_unexpected_exit("device coordinator panicked");
        let failed = client
            .get(format!("{}/api/ready", server.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(failed.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            failed.json::<serde_json::Value>().await.unwrap()["reason"],
            "supervisor_failed"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn delete_drains_a_parked_connect_and_leaves_no_runtime_state() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        use tokio::sync::Semaphore;

        let gate = Arc::new(Semaphore::new(0));
        let connects = Arc::new(AtomicUsize::new(0));
        let connector: crate::poller::worker::BackendConnector = {
            let gate = gate.clone();
            let connects = connects.clone();
            Arc::new(move |_config| {
                let gate = gate.clone();
                let connects = connects.clone();
                Box::pin(async move {
                    connects.fetch_add(1, AtomicOrdering::SeqCst);
                    let _permit = gate.acquire().await;
                    Err(crate::error::AppError::RouterUnreachable)
                })
            })
        };
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(connector).await;
        let admin = setup_admin(&client, &server, &token).await;
        let detail = register(&client, &server, &admin, "192.0.2.73").await;
        let device_id = detail["device_id"].as_str().unwrap().to_string();
        wait_for_async(|| {
            let connects = connects.clone();
            async move { connects.load(AtomicOrdering::SeqCst) > 0 }
        })
        .await;

        let deletion = tokio::spawn({
            let client = client.clone();
            let server_base = server.base_url.clone();
            let cookie = admin.cookie.clone();
            let csrf = admin.csrf.clone();
            let url = format!("{server_base}/api/managed-devices/{device_id}");
            async move {
                client
                    .delete(url)
                    .header(header::COOKIE, cookie)
                    .header(header::ORIGIN, PUBLIC_ORIGIN)
                    .header("x-csrf-token", csrf)
                    .send()
                    .await
                    .unwrap()
                    .status()
            }
        });
        // Draining cancels the awaiting connector. DELETE must not wait for a
        // router that never answers.
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(2), deletion)
                .await
                .expect("DELETE must not wait for the parked connector")
                .unwrap(),
            StatusCode::NO_CONTENT
        );
        gate.add_permits(1);

        let (status, deleted) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/managed-devices/{device_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(deleted["lifecycle"], "deleted");
        assert!(deleted["readiness"].is_null());
        let (status, _config) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/managed-devices/{device_id}/config"),
        )
        .await;
        assert_eq!(status, StatusCode::GONE);
        let (_, list) = get_json(&client, &server, &admin, "/api/managed-devices").await;
        assert!(list.as_array().unwrap().is_empty());

        let router = server
            .state
            .traffic_db
            .find_managed_device(&device_id)
            .unwrap()
            .unwrap();
        assert_eq!(router.management_state, "deleted");
        let samples: i64 = server
            .state
            .traffic_db
            .test_connection()
            .query_row(
                "SELECT count(*) FROM traffic_samples WHERE router_id=?1",
                [router.router_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(samples, 0);
        assert!(server
            .state
            .device_coordinator
            .readiness_for(&device_id)
            .is_none());
        assert!(matches!(
            server.state.last_snapshot.recover(&device_id).await,
            crate::poller::snapshot_cache::DeviceRecovery::Deleted { .. }
        ));
    }

    #[derive(Default)]
    struct ReconcileGate {
        open: std::sync::Mutex<bool>,
        changed: std::sync::Condvar,
        reached: std::sync::atomic::AtomicBool,
    }

    impl ReconcileGate {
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn first_device_registration_is_ordered_against_credential_clear() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        server
            .state
            .traffic_db
            .test_connection()
            .execute(
                "INSERT INTO managed_import_completion(id,router_id,no_device,completed_at_ms) VALUES(1,NULL,1,0)",
                [],
            )
            .unwrap();
        let admin = setup_admin(&client, &server, &token).await;

        let gate = Arc::new(ReconcileGate::default());
        let hook_gate = gate.clone();
        server
            .state
            .traffic_db
            .hooks
            .set_before_runtime_reconcile(Some(Arc::new(move || hook_gate.signal_and_wait())));

        let registration = tokio::spawn({
            let client = client.clone();
            let server_base = server.base_url.clone();
            let cookie = admin.cookie.clone();
            let csrf = admin.csrf.clone();
            async move {
                client
                    .post(format!("{server_base}/api/managed-devices"))
                    .header(header::COOKIE, cookie)
                    .header(header::ORIGIN, PUBLIC_ORIGIN)
                    .header("x-csrf-token", csrf)
                    .json(&registration_body("192.0.2.72"))
                    .send()
                    .await
                    .unwrap()
                    .status()
            }
        });

        let reached = tokio::task::spawn_blocking({
            let gate = gate.clone();
            move || {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while !gate.reached() {
                    if std::time::Instant::now() >= deadline {
                        return false;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                true
            }
        })
        .await
        .unwrap();
        if !reached {
            gate.open();
            panic!("registration never reached the reconcile hook");
        }
        let device_id = server
            .state
            .traffic_db
            .list_managed_devices()
            .unwrap()
            .first()
            .expect("registration committed before reconcile")
            .device_id
            .clone();

        let clear = tokio::spawn({
            let client = client.clone();
            let server_base = server.base_url.clone();
            let cookie = admin.cookie.clone();
            let csrf = admin.csrf.clone();
            let url = format!("{server_base}/api/managed-devices/{device_id}/config");
            async move {
                client
                    .put(url)
                    .header(header::COOKIE, cookie)
                    .header(header::ORIGIN, PUBLIC_ORIGIN)
                    .header("x-csrf-token", csrf)
                    .json(&json!({"expected_revision": 0, "password_mode": "clear"}))
                    .send()
                    .await
                    .unwrap()
                    .status()
            }
        });
        for _ in 0..32 {
            tokio::task::yield_now().await;
        }
        assert!(
            server
                .state
                .device_coordinator
                .device_command_is_locked(&device_id),
            "registration must still own the device command queue"
        );
        assert!(
            !clear.is_finished(),
            "the credential clear must wait for the registration command"
        );
        gate.open();
        assert_eq!(registration.await.unwrap(), StatusCode::CREATED);
        assert_eq!(clear.await.unwrap(), StatusCode::OK);

        let runtime = server
            .state
            .device_coordinator
            .runtime_connection_for(&device_id)
            .expect("runtime must be installed");
        assert!(runtime.password.is_empty());
        assert!(device_secret(&server, &device_id).is_none());
        let generation: i64 = server
            .state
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

    #[allow(clippy::too_many_arguments)]
    fn seed_traffic_interface(
        server: &TestSetupServer,
        device_id: &str,
        interface_key: &str,
        name: &str,
        kind: &str,
        started_at_ms: i64,
        ended_at_ms: i64,
        download_bytes: i64,
        upload_bytes: i64,
    ) -> (i64, i64) {
        let conn = server.state.traffic_db.test_connection();
        let router_id: i64 = conn
            .query_row(
                "SELECT id FROM routers WHERE internal_uuid=?1",
                [device_id],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO router_interfaces(router_id, interface_key, name, kind, hardware_id,
                 first_seen_at_ms, last_seen_at_ms)
             VALUES(?1,?2,?3,?4,NULL,?5,?6)",
            rusqlite::params![
                router_id,
                interface_key,
                name,
                kind,
                started_at_ms,
                ended_at_ms
            ],
        )
        .unwrap();
        let interface_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO traffic_samples(router_id, interface_id, started_at_ms, ended_at_ms,
                 duration_ms, download_bytes, upload_bytes, download_bps, upload_bps, quality,
                 source, created_at_ms)
             VALUES(?1,?2,?3,?4,?5,?6,?7,0,0,'exact','fixture',?4)",
            rusqlite::params![
                router_id,
                interface_id,
                started_at_ms,
                ended_at_ms,
                ended_at_ms - started_at_ms,
                download_bytes,
                upload_bytes
            ],
        )
        .unwrap();
        (router_id, interface_id)
    }

    async fn put_override(
        client: &reqwest::Client,
        server: &TestSetupServer,
        session: &TestSession,
        path: &str,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let response = mutation(client, server, session, reqwest::Method::PUT, path)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let body = response.json::<serde_json::Value>().await.unwrap();
        (status, body)
    }

    fn test_snapshot() -> Arc<crate::ws::protocol::DashboardSnapshot> {
        let value = json!({
            "system": {
                "model": "", "version": "", "uptime": "", "uptime_seconds": 0,
                "cpu_load": 0.0, "free_memory": 0, "total_memory": 0, "total_hdd": 0,
                "free_hdd": 0, "architecture": "", "board_name": ""
            },
            "gateway": {
                "wan_interface": "", "wan_ip": "", "gateway_ip": "", "wan_online": false,
                "ip_allocations": 0
            },
            "interfaces": {
                "ethernet_count": 0, "wifi_count": 0, "connected_devices": 0,
                "wifi_online": false
            },
            "isp": {
                "name": "", "online": false, "monthly_usage_gb": 0.0,
                "download_bps": 0.0, "upload_bps": 0.0
            },
            "traffic": { "points": [] },
            "latency_probes": [],
            "wifi": {
                "interface_count": 0, "client_count": 0, "packet_loss_pct": 0.0,
                "retransmit_pct": 0.0, "devices": []
            },
            "stability": { "online_rate": 0.0, "segments": [] },
            "interface_statuses": [],
            "timestamp": ""
        });
        Arc::new(serde_json::from_value(value).unwrap())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn traffic_history_requires_and_isolates_explicit_router_scope() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        let first = register(&client, &server, &admin, "192.0.2.80").await;
        let second = register(&client, &server, &admin, "192.0.2.81").await;
        let first_id = first["device_id"].as_str().unwrap().to_string();
        let second_id = second["device_id"].as_str().unwrap().to_string();

        let (first_router_id, first_interface_id) = seed_traffic_interface(
            &server,
            &first_id,
            "ether1",
            "WAN",
            "wan",
            0,
            5_000,
            9_007_199_254_740_993,
            4,
        );
        let (second_router_id, second_interface_id) = seed_traffic_interface(
            &server, &second_id, "ether1", "WAN", "wan", 0, 5_000, 7_000, 2_500,
        );
        // The poller always materializes one typed aggregate per device.
        seed_traffic_interface(
            &server,
            &first_id,
            "__aggregate__",
            "Aggregate",
            "aggregate",
            0,
            5_000,
            9_007_199_254_740_993,
            4,
        );
        seed_traffic_interface(
            &server,
            &second_id,
            "__aggregate__",
            "Aggregate",
            "aggregate",
            0,
            5_000,
            7_000,
            2_500,
        );

        let (status, body) =
            get_json(&client, &server, &admin, "/api/traffic?start=0&end=5000").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "invalid_query");

        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            "/api/traffic?start=0&end=5000&router_id=",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "invalid_query");

        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            "/api/traffic?start=0&end=5000&router_id=missing",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(body["error"]["code"], "traffic_history_not_found");

        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/traffic?start=0&end=5000&router_id={first_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["router"]["id"], first_id);
        assert_eq!(body["router"]["lifecycle"], "managed");
        assert!(body["router"]["deleted_at_ms"].is_null());
        assert_eq!(body["interface"]["id"], "__aggregate__");
        assert_eq!(body["totals"]["exact_download_bytes"], "9007199254740993");
        assert_eq!(body["totals"]["exact_upload_bytes"], "4");
        assert_eq!(
            body["points"][0]["started_at_ms"],
            json!(0),
            "identical fixture timestamps must not leak across routers"
        );

        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/traffic?start=0&end=5000&router_id={second_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["router"]["id"], second_id);
        assert_eq!(body["totals"]["exact_download_bytes"], "7000");
        assert_eq!(body["totals"]["exact_upload_bytes"], "2500");

        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/traffic?start=0&end=5000&router_id={first_id}&interface_id=ether1"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["interface"]["id"], "ether1");

        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/traffic?start=0&end=5000&router_id={first_id}&wan_name=WAN"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["interface"]["id"], "ether1");
        assert_eq!(body["totals"]["exact_download_bytes"], "9007199254740993");

        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/traffic?start=5000&end=5000&router_id={first_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/traffic?start=0&end=5000&router_id={first_id}&max_points=0"),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

        seed_traffic_interface(&server, &first_id, "*2", "WAN", "wan", 0, 5_000, 1, 1);
        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/traffic?start=0&end=5000&router_id={first_id}&wan_name=WAN"),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "traffic_interface_ambiguous");

        // The unique selectors still work through their stable identities.
        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/traffic?start=0&end=5000&router_id={first_id}&interface_id=*2"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        assert_ne!(first_router_id, second_router_id);
        assert_ne!(first_interface_id, second_interface_id);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn traffic_directory_exposes_lifecycle_and_no_default() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        let managed = register(&client, &server, &admin, "192.0.2.82").await;
        let deleted = register(&client, &server, &admin, "192.0.2.83").await;
        let history_only = register(&client, &server, &admin, "192.0.2.84").await;
        let managed_id = managed["device_id"].as_str().unwrap().to_string();
        let deleted_id = deleted["device_id"].as_str().unwrap().to_string();
        let history_only_id = history_only["device_id"].as_str().unwrap().to_string();

        for (device_id, key) in [
            (&managed_id, "eth-managed"),
            (&deleted_id, "eth-deleted"),
            (&history_only_id, "eth-history"),
        ] {
            seed_traffic_interface(&server, device_id, key, "WAN", "wan", 0, 5_000, 1_000, 500);
            seed_traffic_interface(
                &server,
                device_id,
                "__aggregate__",
                "Aggregate",
                "aggregate",
                0,
                5_000,
                1_000,
                500,
            );
        }
        let deleted_at = mutation(
            &client,
            &server,
            &admin,
            reqwest::Method::DELETE,
            &format!("/api/managed-devices/{deleted_id}"),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(deleted_at.status(), StatusCode::NO_CONTENT);
        server
            .state
            .traffic_db
            .test_connection()
            .execute(
                "UPDATE routers SET management_state='history_only' WHERE internal_uuid=?1",
                [&history_only_id],
            )
            .unwrap();

        let (status, body) = get_json(&client, &server, &admin, "/api/traffic/routers").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["current_router_id"].is_null());
        let routers = body["routers"].as_array().unwrap();
        assert_eq!(routers.len(), 3);
        let entry = |device_id: &str| {
            routers
                .iter()
                .find(|router| router["router"]["id"] == json!(device_id))
                .unwrap_or_else(|| panic!("missing directory entry for {device_id}"))
        };
        assert_eq!(entry(&managed_id)["router"]["lifecycle"], "managed");
        assert!(entry(&managed_id)["router"]["deleted_at_ms"].is_null());
        assert_eq!(entry(&deleted_id)["router"]["lifecycle"], "deleted");
        assert!(entry(&deleted_id)["router"]["deleted_at_ms"].is_number());
        assert_eq!(
            entry(&history_only_id)["router"]["lifecycle"],
            "history_only"
        );
        assert!(entry(&history_only_id)["router"]["deleted_at_ms"].is_null());

        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/traffic?start=0&end=5000&router_id={deleted_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["router"]["lifecycle"], "deleted");
        assert_eq!(body["totals"]["exact_download_bytes"], "1000");

        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/traffic?start=0&end=5000&router_id={history_only_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["router"]["lifecycle"], "history_only");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn terminal_overrides_require_scope_and_isolate_same_mac() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        let first = register(&client, &server, &admin, "192.0.2.85").await;
        let second = register(&client, &server, &admin, "192.0.2.86").await;
        let first_id = first["device_id"].as_str().unwrap().to_string();
        let second_id = second["device_id"].as_str().unwrap().to_string();

        let (status, body) = get_json(&client, &server, &admin, "/api/devices").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "invalid_query");

        let (status, body) = get_json(&client, &server, &admin, "/api/devices?device_id=").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "invalid_query");

        let (status, body) = put_override(
            &client,
            &server,
            &admin,
            &format!("/api/devices/AA:BB:CC:DD:EE:FF?device_id={first_id}"),
            json!({"custom_name": "Office", "custom_type": "phone"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body.as_array().unwrap().len(), 1);
        assert_eq!(body[0]["mac"], "aa:bb:cc:dd:ee:ff");
        assert_eq!(body[0]["custom_name"], "Office");

        let (status, body) = put_override(
            &client,
            &server,
            &admin,
            &format!("/api/devices/aa:bb:cc:dd:ee:ff?device_id={second_id}"),
            json!({"custom_name": "Lab", "custom_type": "laptop"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body.as_array().unwrap().len(), 1);
        assert_eq!(body[0]["custom_name"], "Lab");

        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/devices?device_id={first_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body.as_array().unwrap().len(), 1);
        assert_eq!(body[0]["custom_name"], "Office");
        assert_eq!(body[0]["custom_type"], "phone");
        assert_eq!(body[0]["mac"], "aa:bb:cc:dd:ee:ff");

        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/devices?device_id={second_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body.as_array().unwrap().len(), 1);
        assert_eq!(body[0]["custom_name"], "Lab");
        assert_eq!(body[0]["custom_type"], "laptop");

        let (status, body) = put_override(
            &client,
            &server,
            &admin,
            &format!("/api/devices/aa:bb:cc:dd:ee:ff?device_id={first_id}"),
            json!({"custom_name": null, "custom_type": null}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.as_array().unwrap().is_empty());

        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/devices?device_id={first_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.as_array().unwrap().is_empty());
        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/devices?device_id={second_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body[0]["custom_name"], "Lab");

        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            "/api/devices?device_id=unknown-device",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        let (status, body) = put_override(
            &client,
            &server,
            &admin,
            "/api/devices/aa:bb:cc:dd:ee:ff?device_id=unknown-device",
            json!({"custom_name": "x"}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

        let deleted = mutation(
            &client,
            &server,
            &admin,
            reqwest::Method::DELETE,
            &format!("/api/managed-devices/{second_id}"),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/devices?device_id={second_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::GONE, "{body}");
        let (status, body) = put_override(
            &client,
            &server,
            &admin,
            &format!("/api/devices/aa:bb:cc:dd:ee:ff?device_id={second_id}"),
            json!({"custom_name": "x"}),
        )
        .await;
        assert_eq!(status, StatusCode::GONE, "{body}");

        server
            .state
            .traffic_db
            .test_connection()
            .execute(
                "INSERT INTO routers(internal_uuid,fallback_target,identity_source,
                     first_seen_at_ms,last_seen_at_ms,management_state,runtime_generation)
                 VALUES('device-history','192.0.2.87','fallback',1,1,'history_only',0)",
                [],
            )
            .unwrap();
        let (status, body) = get_json(
            &client,
            &server,
            &admin,
            "/api/devices?device_id=device-history",
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "not_managed");
        let (status, body) = put_override(
            &client,
            &server,
            &admin,
            "/api/devices/aa:bb:cc:dd:ee:ff?device_id=device-history",
            json!({"custom_name": "x"}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "not_managed");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn terminal_routes_enforce_authentication_origin_csrf_and_roles() {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;

        let anonymous = client
            .get(format!(
                "{}/api/devices?device_id=whatever",
                server.base_url
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

        let admin = setup_admin(&client, &server, &token).await;
        let detail = register(&client, &server, &admin, "192.0.2.88").await;
        let device_id = detail["device_id"].as_str().unwrap().to_string();
        let scope = format!("/api/devices?device_id={device_id}");
        let target = format!("/api/devices/aa:bb:cc:dd:ee:ff?device_id={device_id}");

        let viewer = viewer_session(&client, &server, &admin).await;
        let (status, body) = get_json(&client, &server, &viewer, &scope).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let viewer_put = mutation(&client, &server, &viewer, reqwest::Method::PUT, &target)
            .json(&json!({"custom_name": "viewer"}))
            .send()
            .await
            .unwrap();
        assert_eq!(viewer_put.status(), StatusCode::FORBIDDEN);

        let missing_csrf = authed(&client, &server, &admin, reqwest::Method::PUT, &target)
            .json(&json!({"custom_name": "no-csrf"}))
            .send()
            .await
            .unwrap();
        assert_eq!(missing_csrf.status(), StatusCode::FORBIDDEN);

        let foreign_origin = client
            .put(format!("{}{target}", server.base_url))
            .header(header::COOKIE, &admin.cookie)
            .header("x-csrf-token", &admin.csrf)
            .header(header::ORIGIN, "https://evil.example")
            .json(&json!({"custom_name": "evil"}))
            .send()
            .await
            .unwrap();
        assert_eq!(foreign_origin.status(), StatusCode::FORBIDDEN);

        let (_, body) = get_json(&client, &server, &admin, &scope).await;
        assert!(body.as_array().unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn terminal_override_racing_deletion_is_rejected() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        let detail = register(&client, &server, &admin, "192.0.2.89").await;
        let device_id = detail["device_id"].as_str().unwrap().to_string();

        let gate = Arc::new(ReconcileGate::default());
        let hook_gate = gate.clone();
        server
            .state
            .traffic_db
            .hooks
            .set_before_override_apply(Some(Arc::new(move || hook_gate.signal_and_wait())));

        let request = tokio::spawn({
            let client = client.clone();
            let server_base = server.base_url.clone();
            let cookie = admin.cookie.clone();
            let csrf = admin.csrf.clone();
            let target =
                format!("{server_base}/api/devices/aa:bb:cc:dd:ee:ff?device_id={device_id}");
            async move {
                client
                    .put(target)
                    .header(header::COOKIE, cookie)
                    .header(header::ORIGIN, PUBLIC_ORIGIN)
                    .header("x-csrf-token", csrf)
                    .json(&json!({"custom_name": "racing"}))
                    .send()
                    .await
                    .unwrap()
                    .status()
            }
        });

        let reached = tokio::task::spawn_blocking({
            let gate = gate.clone();
            move || {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while !gate.reached() {
                    if std::time::Instant::now() >= deadline {
                        return false;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                true
            }
        })
        .await
        .unwrap();
        if !reached {
            gate.open();
            panic!("the override request never reached the apply hook");
        }

        let outcome = server
            .state
            .traffic_db
            .tombstone_managed_device(&device_id, chrono::Utc::now().timestamp_millis())
            .unwrap();
        assert!(matches!(
            outcome,
            crate::db::TombstoneOutcome::Tombstoned { .. }
        ));
        gate.open();

        assert_eq!(request.await.unwrap(), StatusCode::GONE);
        let rows: i64 = server
            .state
            .traffic_db
            .test_connection()
            .query_row("SELECT COUNT(*) FROM device_overrides", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows, 0);
    }

    // ── Device-scoped WebSocket v2 ───────────────────────────────────

    type V2Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

    fn ws_request(
        base_url: &str,
        path: &str,
        session: Option<&TestSession>,
        origin: &str,
    ) -> tokio_tungstenite::tungstenite::handshake::client::Request {
        let url = format!("{}{}", base_url.replacen("http://", "ws://", 1), path);
        let mut request = url.into_client_request().unwrap();
        if let Some(session) = session {
            request.headers_mut().insert(
                ws_header::COOKIE,
                HeaderValue::from_str(&session.cookie).unwrap(),
            );
        }
        request
            .headers_mut()
            .insert(ws_header::ORIGIN, HeaderValue::from_str(origin).unwrap());
        // The test server is reached over loopback, which is a trusted proxy
        // source, so the upgrade requires the proxy-overwritten client address.
        request.headers_mut().insert(
            tokio_tungstenite::tungstenite::http::HeaderName::from_static("x-real-ip"),
            HeaderValue::from_static("192.0.2.200"),
        );
        request
    }

    fn v2_request(
        base_url: &str,
        session: Option<&TestSession>,
        origin: &str,
    ) -> tokio_tungstenite::tungstenite::handshake::client::Request {
        ws_request(base_url, "/ws/v2", session, origin)
    }

    fn ws_error_status<T>(result: Result<T, tokio_tungstenite::tungstenite::Error>) -> Option<u16> {
        match result.err() {
            Some(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                Some(response.status().as_u16())
            }
            _ => None,
        }
    }

    async fn v2_connect(server: &TestSetupServer, session: &TestSession) -> V2Socket {
        connect_async(v2_request(&server.base_url, Some(session), PUBLIC_ORIGIN))
            .await
            .expect("v2 upgrade")
            .0
    }

    async fn next_ws_frame(socket: &mut V2Socket) -> WsMessage {
        tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("timed out waiting for a v2 frame")
            .expect("v2 socket closed without a frame")
            .expect("v2 frame error")
    }

    async fn next_json(socket: &mut V2Socket) -> serde_json::Value {
        loop {
            match next_ws_frame(socket).await {
                WsMessage::Text(text) => {
                    return serde_json::from_str(text.as_str()).expect("v2 json frame")
                }
                WsMessage::Ping(_) | WsMessage::Pong(_) => continue,
                other => panic!("unexpected v2 frame: {other:?}"),
            }
        }
    }

    async fn assert_quiet(socket: &mut V2Socket) {
        match tokio::time::timeout(Duration::from_millis(200), socket.next()).await {
            Err(_) => {}
            Ok(Some(Ok(WsMessage::Ping(_)))) | Ok(Some(Ok(WsMessage::Pong(_)))) => {}
            other => panic!("unexpected v2 frame: {other:?}"),
        }
    }

    async fn send_json(socket: &mut V2Socket, value: serde_json::Value) {
        socket
            .send(WsMessage::Text(value.to_string().into()))
            .await
            .expect("send v2 command");
    }

    fn v2_snapshot(model: &str) -> Arc<crate::ws::protocol::DashboardSnapshot> {
        let mut snapshot = (*test_snapshot()).clone();
        snapshot.system.model = model.to_string();
        Arc::new(snapshot)
    }

    fn v2_update() -> Arc<crate::ws::protocol::DashboardUpdate> {
        Arc::new(crate::ws::protocol::DashboardUpdate {
            system: None,
            gateway: None,
            interfaces: None,
            isp: None,
            traffic: None,
            latency_probes: None,
            wifi: None,
            stability: None,
            interface_statuses: None,
            timestamp: "2026-10-17T00:00:05Z".into(),
            wans: None,
            wans_isp: None,
            wan_traffic_points: None,
        })
    }

    fn live_generation(server: &TestSetupServer, device_id: &str) -> i64 {
        server
            .state
            .traffic_db
            .managed_device_runtime(device_id)
            .unwrap()
            .expect("device is managed")
            .runtime_generation
    }

    async fn publish_snapshot(server: &TestSetupServer, device_id: &str, model: &str) {
        let generation = live_generation(server, device_id);
        assert!(
            server
                .state
                .last_snapshot
                .publish(
                    device_id,
                    generation,
                    v2_snapshot(model),
                    Some(crate::poller::snapshot_cache::PublishedChange::Snapshot),
                )
                .await
        );
    }

    async fn publish_update(server: &TestSetupServer, device_id: &str, model: &str) {
        let generation = live_generation(server, device_id);
        assert!(
            server
                .state
                .last_snapshot
                .publish(
                    device_id,
                    generation,
                    v2_snapshot(model),
                    Some(crate::poller::snapshot_cache::PublishedChange::Update(
                        v2_update()
                    )),
                )
                .await
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn legacy_ws_route_is_not_available() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;

        let authenticated = connect_async(ws_request(
            &server.base_url,
            "/ws",
            Some(&admin),
            PUBLIC_ORIGIN,
        ))
        .await;
        assert_eq!(ws_error_status(authenticated), Some(404));

        let anonymous =
            connect_async(ws_request(&server.base_url, "/ws", None, PUBLIC_ORIGIN)).await;
        assert_eq!(ws_error_status(anonymous), Some(404));

        // v2 remains the single realtime stream.
        let mut socket = v2_connect(&server, &admin).await;
        send_json(
            &mut socket,
            json!({"type": "subscribe_service", "subscription_id": "svc-1"}),
        )
        .await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["type"], "service_snapshot");
        assert_eq!(frame["subscription_id"], "svc-1");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v2_requires_authentication_and_exact_origin() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;

        let anonymous = connect_async(v2_request(&server.base_url, None, PUBLIC_ORIGIN)).await;
        assert_eq!(ws_error_status(anonymous), Some(401));

        let wrong_origin = connect_async(v2_request(
            &server.base_url,
            Some(&admin),
            "https://routerview.test/",
        ))
        .await;
        assert_eq!(ws_error_status(wrong_origin), Some(403));

        let mut socket = v2_connect(&server, &admin).await;
        assert_quiet(&mut socket).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v2_sends_no_device_state_before_subscription() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        let device = register(&client, &server, &admin, "192.0.2.100").await;
        let device_id = device["device_id"].as_str().unwrap().to_string();
        publish_snapshot(&server, &device_id, "available").await;

        let mut socket = v2_connect(&server, &admin).await;
        assert_quiet(&mut socket).await;

        send_json(
            &mut socket,
            json!({"type": "subscribe_service", "subscription_id": "svc-1"}),
        )
        .await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["type"], "service_snapshot");
        assert_eq!(frame["service"], "probes");
        assert_eq!(frame["subscription_id"], "svc-1");
        assert_eq!(frame["sequence"], 0);
        assert!(frame.get("device_id").is_none());

        // The cached device snapshot is still not sent until it is selected.
        assert_quiet(&mut socket).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v2_subscription_rejects_missing_unknown_deleted_and_history_only() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;

        let deleted = register(&client, &server, &admin, "192.0.2.101").await;
        let deleted_id = deleted["device_id"].as_str().unwrap().to_string();
        let response = mutation(
            &client,
            &server,
            &admin,
            reqwest::Method::DELETE,
            &format!("/api/managed-devices/{deleted_id}"),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        let history_only = server
            .state
            .traffic_db
            .create_test_router(None, "192.0.2.102", 1_000)
            .unwrap();
        server
            .state
            .traffic_db
            .test_connection()
            .execute(
                "UPDATE routers SET management_state='history_only' WHERE id=?1",
                [history_only.id],
            )
            .unwrap();

        let mut socket = v2_connect(&server, &admin).await;
        send_json(
            &mut socket,
            json!({"type": "subscribe", "subscription_id": "tok-1"}),
        )
        .await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["type"], "error");
        assert_eq!(frame["scope"], "device");
        assert_eq!(frame["code"], "invalid_device_id");
        assert_eq!(frame["status"], 400);
        assert!(frame.get("device_id").is_none());

        send_json(
            &mut socket,
            json!({
                "type": "subscribe",
                "device_id": uuid::Uuid::new_v4().to_string(),
                "subscription_id": "tok-2"
            }),
        )
        .await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["code"], "unknown_device");
        assert_eq!(frame["status"], 404);

        send_json(
            &mut socket,
            json!({"type": "subscribe", "device_id": deleted_id, "subscription_id": "tok-3"}),
        )
        .await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["code"], "device_deleted");
        assert_eq!(frame["status"], 410);

        send_json(
            &mut socket,
            json!({
                "type": "subscribe",
                "device_id": history_only.internal_uuid,
                "subscription_id": "tok-4"
            }),
        )
        .await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["code"], "not_managed");
        assert_eq!(frame["status"], 409);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v2_rejected_subscriptions_do_not_allocate_coordinator_slots() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;

        let deleted = register(&client, &server, &admin, "192.0.2.103").await;
        let deleted_id = deleted["device_id"].as_str().unwrap().to_string();
        let response = mutation(
            &client,
            &server,
            &admin,
            reqwest::Method::DELETE,
            &format!("/api/managed-devices/{deleted_id}"),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        let history_only = server
            .state
            .traffic_db
            .create_test_router(None, "192.0.2.104", 1_000)
            .unwrap();
        server
            .state
            .traffic_db
            .test_connection()
            .execute(
                "UPDATE routers SET management_state='history_only' WHERE id=?1",
                [history_only.id],
            )
            .unwrap();

        let slots_before = server.state.device_coordinator.device_slot_count();
        let mut socket = v2_connect(&server, &admin).await;

        for index in 0..100 {
            send_json(
                &mut socket,
                json!({
                    "type": "subscribe",
                    "device_id": uuid::Uuid::new_v4().to_string(),
                    "subscription_id": format!("unknown-{index}")
                }),
            )
            .await;
            let frame = next_json(&mut socket).await;
            assert_eq!(frame["code"], "unknown_device");
            assert_eq!(frame["status"], 404);
        }

        send_json(
            &mut socket,
            json!({"type": "subscribe", "device_id": deleted_id, "subscription_id": "deleted-1"}),
        )
        .await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["code"], "device_deleted");
        assert_eq!(frame["status"], 410);

        send_json(
            &mut socket,
            json!({
                "type": "subscribe",
                "device_id": history_only.internal_uuid,
                "subscription_id": "history-1"
            }),
        )
        .await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["code"], "not_managed");
        assert_eq!(frame["status"], 409);

        assert_eq!(
            server.state.device_coordinator.device_slot_count(),
            slots_before,
            "rejected subscriptions must not retain coordinator lifecycle slots"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v2_subscribe_replace_and_reconnect_require_fresh_tokens() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        let a = register(&client, &server, &admin, "192.0.2.110").await;
        let b = register(&client, &server, &admin, "192.0.2.111").await;
        let a_id = a["device_id"].as_str().unwrap().to_string();
        let b_id = b["device_id"].as_str().unwrap().to_string();
        publish_snapshot(&server, &a_id, "a-state").await;
        publish_snapshot(&server, &b_id, "b-state").await;

        let mut socket = v2_connect(&server, &admin).await;
        assert_quiet(&mut socket).await;

        send_json(
            &mut socket,
            json!({"type": "subscribe", "device_id": a_id, "subscription_id": "a1"}),
        )
        .await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["type"], "snapshot");
        assert_eq!(frame["device_id"], a_id.as_str());
        assert_eq!(frame["subscription_id"], "a1");
        assert_eq!(frame["data"]["system"]["model"], "a-state");

        send_json(
            &mut socket,
            json!({"type": "subscribe", "device_id": b_id, "subscription_id": "b1"}),
        )
        .await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["device_id"], b_id.as_str());
        assert_eq!(frame["subscription_id"], "b1");
        assert_eq!(frame["data"]["system"]["model"], "b-state");

        send_json(
            &mut socket,
            json!({"type": "subscribe", "device_id": a_id, "subscription_id": "a2"}),
        )
        .await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["device_id"], a_id.as_str());
        assert_eq!(frame["subscription_id"], "a2");
        assert_eq!(frame["data"]["system"]["model"], "a-state");

        // A live token cannot be reused, and the rejection keeps the subscription.
        send_json(
            &mut socket,
            json!({"type": "subscribe", "device_id": a_id, "subscription_id": "a2"}),
        )
        .await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["type"], "error");
        assert_eq!(frame["code"], "subscription_id_reused");
        assert_eq!(frame["status"], 409);

        // A reconnect starts a new session with no subscriptions.
        socket.close(None).await.unwrap();
        let mut socket = v2_connect(&server, &admin).await;
        assert_quiet(&mut socket).await;
        send_json(
            &mut socket,
            json!({"type": "subscribe", "device_id": a_id, "subscription_id": "a3"}),
        )
        .await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["subscription_id"], "a3");
        assert_eq!(frame["type"], "snapshot");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v2_device_and_service_streams_are_independent() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        // A router without a runtime keeps both sequence series deterministic.
        let raw = server
            .state
            .traffic_db
            .create_test_router(None, "192.0.2.120", 1_000)
            .unwrap();
        let device_id = raw.internal_uuid.clone();
        publish_snapshot(&server, &device_id, "a-state").await;

        let mut socket = v2_connect(&server, &admin).await;
        send_json(
            &mut socket,
            json!({"type": "subscribe_service", "subscription_id": "svc-1"}),
        )
        .await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["type"], "service_snapshot");
        assert_eq!(frame["sequence"], 0);

        send_json(
            &mut socket,
            json!({"type": "subscribe", "device_id": device_id, "subscription_id": "a1"}),
        )
        .await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["type"], "snapshot");
        assert_eq!(frame["sequence"], 1);

        server
            .state
            .device_coordinator
            .service_realtime()
            .publish(crate::ws::protocol_v2::ServiceRealtimeSnapshot::empty());
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["type"], "service_update");
        assert_eq!(frame["service"], "probes");
        assert_eq!(frame["sequence"], 1);
        assert!(frame.get("device_id").is_none());

        publish_update(&server, &device_id, "a-2").await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["type"], "update");
        assert_eq!(frame["device_id"], device_id.as_str());
        assert_eq!(frame["subscription_id"], "a1");
        assert_eq!(frame["sequence"], 2);

        // The two cursors advance independently.
        server
            .state
            .device_coordinator
            .service_realtime()
            .publish(crate::ws::protocol_v2::ServiceRealtimeSnapshot::empty());
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["type"], "service_update");
        assert_eq!(frame["sequence"], 2);
        assert!(frame.get("device_id").is_none());

        publish_update(&server, &device_id, "a-3").await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["type"], "update");
        assert_eq!(frame["sequence"], 3);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v2_deletion_evicts_the_subscription_and_preserves_b() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        let a = register(&client, &server, &admin, "192.0.2.130").await;
        let b = register(&client, &server, &admin, "192.0.2.131").await;
        let a_id = a["device_id"].as_str().unwrap().to_string();
        let b_id = b["device_id"].as_str().unwrap().to_string();
        publish_snapshot(&server, &a_id, "a-state").await;
        publish_snapshot(&server, &b_id, "b-state").await;

        let mut socket_a = v2_connect(&server, &admin).await;
        send_json(
            &mut socket_a,
            json!({"type": "subscribe", "device_id": a_id, "subscription_id": "a1"}),
        )
        .await;
        assert_eq!(next_json(&mut socket_a).await["type"], "snapshot");

        let mut socket_b = v2_connect(&server, &admin).await;
        send_json(
            &mut socket_b,
            json!({"type": "subscribe", "device_id": b_id, "subscription_id": "b1"}),
        )
        .await;
        assert_eq!(next_json(&mut socket_b).await["type"], "snapshot");

        let response = mutation(
            &client,
            &server,
            &admin,
            reqwest::Method::DELETE,
            &format!("/api/managed-devices/{a_id}"),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        let deleted = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let frame = next_json(&mut socket_a).await;
                if frame["type"] == "device_deleted" {
                    return frame;
                }
            }
        })
        .await
        .expect("A must be told it was deleted");
        assert_eq!(deleted["device_id"], a_id.as_str());
        assert_eq!(deleted["subscription_id"], "a1");
        assert_quiet(&mut socket_a).await;

        publish_update(&server, &b_id, "b-2").await;
        let frame = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let frame = next_json(&mut socket_b).await;
                if frame["type"] == "update" {
                    return frame;
                }
            }
        })
        .await
        .expect("B keeps receiving its own frames");
        assert_eq!(frame["device_id"], b_id.as_str());
        assert_eq!(frame["subscription_id"], "b1");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn terminal_override_publishes_only_the_scoped_device_snapshot() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        let a = register(&client, &server, &admin, "192.0.2.120").await;
        let b = register(&client, &server, &admin, "192.0.2.121").await;
        let a_id = a["device_id"].as_str().unwrap().to_string();
        let b_id = b["device_id"].as_str().unwrap().to_string();
        publish_snapshot(&server, &a_id, "a-state").await;
        publish_snapshot(&server, &b_id, "b-state").await;

        // One socket per device, each subscribed only to its own device.
        let mut socket_a = v2_connect(&server, &admin).await;
        send_json(
            &mut socket_a,
            json!({"type": "subscribe", "device_id": a_id, "subscription_id": "a1"}),
        )
        .await;
        assert_eq!(next_json(&mut socket_a).await["type"], "snapshot");
        let mut socket_b = v2_connect(&server, &admin).await;
        send_json(
            &mut socket_b,
            json!({"type": "subscribe", "device_id": b_id, "subscription_id": "b1"}),
        )
        .await;
        assert_eq!(next_json(&mut socket_b).await["type"], "snapshot");

        let (status, body) = put_override(
            &client,
            &server,
            &admin,
            &format!("/api/devices/aa:bb:cc:dd:ee:ff?device_id={a_id}"),
            json!({"custom_name": "A-name"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let frame = next_json(&mut socket_a).await;
        assert_eq!(frame["type"], "snapshot");
        assert_eq!(frame["device_id"], a_id.as_str());
        assert_eq!(frame["subscription_id"], "a1");
        assert_quiet(&mut socket_b).await;

        let (status, body) = put_override(
            &client,
            &server,
            &admin,
            &format!("/api/devices/aa:bb:cc:dd:ee:ff?device_id={b_id}"),
            json!({"custom_name": "B-name"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let frame = next_json(&mut socket_b).await;
        assert_eq!(frame["type"], "snapshot");
        assert_eq!(frame["device_id"], b_id.as_str());
        assert_eq!(frame["subscription_id"], "b1");
        assert_quiet(&mut socket_a).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v2_revoked_session_closes_the_socket() {
        let _override = crate::ws::session_v2::revalidate_override::Guard::set(20);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;

        let mut socket = v2_connect(&server, &admin).await;
        send_json(
            &mut socket,
            json!({"type": "subscribe_service", "subscription_id": "svc-1"}),
        )
        .await;
        assert_eq!(next_json(&mut socket).await["type"], "service_snapshot");

        let session_id = server
            .state
            .traffic_db
            .list_sessions()
            .unwrap()
            .into_iter()
            .find(|session| session.revoked_at.is_none())
            .expect("active session")
            .id;
        assert!(server
            .state
            .traffic_db
            .revoke_session(&session_id, chrono::Utc::now().timestamp())
            .unwrap());

        let frame = tokio::time::timeout(Duration::from_secs(5), next_ws_frame(&mut socket))
            .await
            .expect("revoked session must close the socket");
        match frame {
            WsMessage::Close(Some(frame)) => assert_eq!(u16::from(frame.code), 1008),
            other => panic!("expected close 1008, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v2_connection_and_frame_limits_are_preserved() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;

        let mut sockets = Vec::new();
        for _ in 0..MAX_CONNECTIONS_PER_SESSION {
            sockets.push(v2_connect(&server, &admin).await);
        }
        let rejected =
            connect_async(v2_request(&server.base_url, Some(&admin), PUBLIC_ORIGIN)).await;
        assert_eq!(ws_error_status(rejected), Some(429));

        sockets.pop();
        let mut admitted = None;
        for _ in 0..100 {
            if let Ok((socket, _)) =
                connect_async(v2_request(&server.base_url, Some(&admin), PUBLIC_ORIGIN)).await
            {
                admitted = Some(socket);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mut admitted = admitted.expect("a released permit admits a new connection");

        // A frame over the 4 KiB bound closes only that connection.
        let mut oversized = sockets.pop().expect("an open socket");
        oversized
            .send(WsMessage::Text("a".repeat(5 * 1024).into()))
            .await
            .unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(5), oversized.next())
            .await
            .expect("an oversized frame must end the connection, not hang");
        match outcome {
            Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => {}
            Some(Ok(other)) => {
                panic!("oversized frame must not be delivered as a message: {other:?}")
            }
        }

        send_json(
            &mut admitted,
            json!({"type": "subscribe_service", "subscription_id": "svc-1"}),
        )
        .await;
        assert_eq!(next_json(&mut admitted).await["type"], "service_snapshot");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v2_oversized_and_invalid_client_messages_are_bounded() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;

        let mut socket = v2_connect(&server, &admin).await;
        socket
            .send(WsMessage::Text("not-json".into()))
            .await
            .unwrap();
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["type"], "error");
        assert_eq!(frame["scope"], "protocol");
        assert_eq!(frame["code"], "invalid_command");
        assert_eq!(frame["status"], 400);
        assert!(frame.get("device_id").is_none());

        send_json(&mut socket, json!({"type": "unknown_command"})).await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["code"], "invalid_command");
        assert_eq!(frame["status"], 400);

        // The socket stays usable after a malformed command.
        send_json(&mut socket, json!({"type": "unsubscribe"})).await;
        let frame = next_json(&mut socket).await;
        assert_eq!(frame["type"], "unsubscribed");
        assert_eq!(frame["scope"], "device");
        assert!(frame.get("subscription_id").is_none());

        socket
            .send(WsMessage::Binary(vec![1, 2, 3].into()))
            .await
            .unwrap();
        match next_ws_frame(&mut socket).await {
            WsMessage::Close(Some(frame)) => assert_eq!(u16::from(frame.code), 1008),
            other => panic!("binary client messages must close the socket: {other:?}"),
        }
    }

    async fn response_json(response: reqwest::Response) -> (StatusCode, serde_json::Value) {
        let status = response.status();
        let text = response.text().await.unwrap();
        let value = if text.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_str(&text).expect("JSON response body")
        };
        (status, value)
    }

    async fn send_api_json(
        client: &reqwest::Client,
        server: &TestSetupServer,
        session: &TestSession,
        method: reqwest::Method,
        path: &str,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let response = mutation(client, server, session, method, path)
            .json(&body)
            .send()
            .await
            .unwrap();
        response_json(response).await
    }

    async fn send_without_body(
        client: &reqwest::Client,
        server: &TestSetupServer,
        session: &TestSession,
        method: reqwest::Method,
        path: &str,
    ) -> (StatusCode, serde_json::Value) {
        let response = mutation(client, server, session, method, path)
            .send()
            .await
            .unwrap();
        response_json(response).await
    }

    fn workspace_id_by_name(server: &TestSetupServer, name: &str) -> String {
        server
            .state
            .traffic_db
            .list_workspaces()
            .unwrap()
            .into_iter()
            .find(|workspace| workspace.name == name)
            .unwrap_or_else(|| panic!("workspace {name} must exist"))
            .workspace_id
    }

    async fn create_workspace(
        client: &reqwest::Client,
        server: &TestSetupServer,
        session: &TestSession,
        name: &str,
    ) -> serde_json::Value {
        let (status, body) = send_api_json(
            client,
            server,
            session,
            reqwest::Method::POST,
            "/api/workspaces",
            json!({"name": name}),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn workspace_crud_enforces_names_revisions_and_bounds() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;

        // The v9 baseline exposes exactly one workspace; listing never selects one.
        let (status, list) = get_json(&client, &server, &admin, "/api/workspaces").await;
        assert_eq!(status, StatusCode::OK);
        let list = list.as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["name"], "Default");
        assert_eq!(list[0]["revision"], 0);
        assert_eq!(list[0]["device_count"], 0);
        assert_eq!(list[0]["asset_count"], 0);
        assert!(list[0]["description"].is_null());
        assert!(list[0]["workspace_id"].as_str().unwrap().len() >= 32);
        assert!(list[0]["created_at_ms"].is_number());

        let (status, created) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::POST,
            "/api/workspaces",
            json!({"name": "  Branch  ", "description": "lab"}),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_eq!(created["name"], "Branch");
        assert_eq!(created["description"], "lab");
        assert_eq!(created["revision"], 0);
        assert_eq!(created["device_count"], 0);
        let branch_id = created["workspace_id"].as_str().unwrap().to_string();

        // Duplicate names conflict case-insensitively.
        let (status, body) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::POST,
            "/api/workspaces",
            json!({"name": "branch"}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "workspace_name_conflict");

        for invalid in [
            json!({"name": "   "}),
            json!({"name": "x".repeat(65)}),
            json!({"name": "Long", "description": "y".repeat(501)}),
        ] {
            let (status, body) = send_api_json(
                &client,
                &server,
                &admin,
                reqwest::Method::POST,
                "/api/workspaces",
                invalid.clone(),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{invalid}");
            assert_eq!(body["error"]["code"], "invalid_data");
        }

        // Server-generated identities are not accepted in request bodies.
        let (status, body) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::POST,
            "/api/workspaces",
            json!({"name": "Injected", "workspace_id": "chosen"}),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["error"]["code"], "invalid_json");

        let branch_path = format!("/api/workspaces/{branch_id}");
        let (status, updated) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &branch_path,
            json!({"name": "Branch office", "expected_revision": 0}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(updated["revision"], 1);
        assert_eq!(updated["description"], "lab");

        // An explicit null clears the description and keeps other metadata.
        let (status, cleared) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &branch_path,
            json!({"description": null, "expected_revision": 1}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{cleared}");
        assert!(cleared["description"].is_null());
        assert_eq!(cleared["name"], "Branch office");
        assert_eq!(cleared["revision"], 2);

        let (status, body) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &branch_path,
            json!({"name": "Stale", "expected_revision": 1}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "revision_conflict");

        // `name` is required on create, so an explicit null is invalid.
        let (status, body) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &branch_path,
            json!({"name": null, "expected_revision": 2}),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["error"]["code"], "invalid_data");

        let (status, _) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &format!("/api/workspaces/{UNKNOWN_WORKSPACE}"),
            json!({"name": "Ghost", "expected_revision": 0}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, detail) = get_json(&client, &server, &admin, &branch_path).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(detail["name"], "Branch office");
        assert_eq!(detail["revision"], 2);

        let (status, _) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{UNKNOWN_WORKSPACE}"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Listing is deterministic and case-insensitively ordered.
        let (_, list) = get_json(&client, &server, &admin, "/api/workspaces").await;
        let names = list
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["name"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["Branch office", "Default"]);

        let delete_path = format!("{branch_path}?expected_revision=99");
        let (status, body) = send_without_body(
            &client,
            &server,
            &admin,
            reqwest::Method::DELETE,
            &delete_path,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "revision_conflict");

        let (status, body) = send_without_body(
            &client,
            &server,
            &admin,
            reqwest::Method::DELETE,
            &branch_path,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "invalid_query");

        let delete_path = format!("{branch_path}?expected_revision=2");
        let (status, _) = send_without_body(
            &client,
            &server,
            &admin,
            reqwest::Method::DELETE,
            &delete_path,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = get_json(&client, &server, &admin, &branch_path).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn workspace_creation_admits_at_most_the_documented_limit() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;

        // The v9 Default workspace counts toward the admission limit.
        for index in 0..63 {
            create_workspace(&client, &server, &admin, &format!("Workspace {index}")).await;
        }
        let (status, body) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::POST,
            "/api/workspaces",
            json!({"name": "Overflow"}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "workspace_limit_reached");

        let (_, list) = get_json(&client, &server, &admin, "/api/workspaces").await;
        assert_eq!(list.as_array().unwrap().len(), 64);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn workspace_deletion_requires_an_empty_workspace() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;

        let default_id = workspace_id_by_name(&server, "Default");
        register(&client, &server, &admin, "192.0.2.90").await;

        let (status, body) = send_without_body(
            &client,
            &server,
            &admin,
            reqwest::Method::DELETE,
            &format!("/api/workspaces/{default_id}?expected_revision=0"),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "workspace_not_empty");
        assert!(
            body["error"]["message"].as_str().unwrap().contains('1'),
            "{body}"
        );
        // Rejection changed nothing: the workspace and its default marker stay.
        assert!(server
            .state
            .traffic_db
            .default_workspace()
            .unwrap()
            .is_some());

        let spare = create_workspace(&client, &server, &admin, "Spare").await;
        let spare_id = spare["workspace_id"].as_str().unwrap();
        let (status, _) = send_without_body(
            &client,
            &server,
            &admin,
            reqwest::Method::DELETE,
            &format!("/api/workspaces/{spare_id}?expected_revision=0"),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        // Deleting an empty workspace leaves the managed device untouched.
        let (status, devices) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{default_id}/devices"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(devices["total"], 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn workspace_device_directory_is_scoped_bounded_and_paged() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;

        let default_id = workspace_id_by_name(&server, "Default");
        let branch = create_workspace(&client, &server, &admin, "Branch").await;
        let branch_id = branch["workspace_id"].as_str().unwrap().to_string();

        let mut device_ids = Vec::new();
        for host in ["192.0.2.101", "192.0.2.102", "192.0.2.103"] {
            let detail = register(&client, &server, &admin, host).await;
            device_ids.push(detail["device_id"].as_str().unwrap().to_string());
        }

        let (status, page) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{default_id}/devices"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page["total"], 3);
        assert_eq!(page["page"]["limit"], 200);
        // The list projection reports the same membership counts.
        let (_, list) = get_json(&client, &server, &admin, "/api/workspaces").await;
        let summaries = list.as_array().unwrap();
        let default_summary = summaries
            .iter()
            .find(|entry| entry["workspace_id"] == default_id.as_str())
            .unwrap();
        let branch_summary = summaries
            .iter()
            .find(|entry| entry["workspace_id"] == branch_id.as_str())
            .unwrap();
        assert_eq!(default_summary["device_count"], 3);
        assert_eq!(default_summary["asset_count"], 3);
        assert_eq!(branch_summary["device_count"], 0);
        assert_eq!(branch_summary["asset_count"], 0);
        assert_eq!(page["page"]["has_more"], false);
        assert!(page["page"]["cursor"].is_null());
        assert!(page["page"]["next_cursor"].is_null());
        let mut expected = device_ids.clone();
        expected.sort();
        let devices = page["devices"].as_array().unwrap();
        assert_eq!(devices.len(), 3);
        // Pages are ordered by the public device id, not registration order.
        assert_eq!(
            devices
                .iter()
                .map(|device| device["device_id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected.iter().map(String::as_str).collect::<Vec<_>>()
        );
        assert_eq!(devices[0]["workspace_id"], default_id.as_str());
        assert!(devices[0]["asset_id"].is_string());
        assert!(devices[0]["added_at_ms"].is_number());
        assert_eq!(devices[0]["lifecycle"], "managed");
        assert_eq!(devices[0]["config_revision"], 0);

        // A workspace is never inferred from another workspace's membership.
        let (status, empty) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{branch_id}/devices"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(empty["total"], 0);
        assert!(empty["devices"].as_array().unwrap().is_empty());

        let (status, _) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{UNKNOWN_WORKSPACE}/devices"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, first) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{default_id}/devices?limit=2"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let first_ids = first["devices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|device| device["device_id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert_eq!(first_ids, expected[..2].to_vec());
        assert_eq!(first["total"], 3);
        assert_eq!(first["page"]["has_more"], true);
        let cursor = first["page"]["next_cursor"].as_str().unwrap().to_string();
        assert!(cursor.starts_with("wm1:"));
        assert!(first["page"]["cursor"].is_null());

        let (status, second) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{default_id}/devices?limit=2&cursor={cursor}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let remaining = second["devices"].as_array().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0]["device_id"], expected[2].as_str());
        assert_eq!(second["page"]["has_more"], false);
        assert!(second["page"]["next_cursor"].is_null());
        assert_eq!(second["page"]["cursor"], cursor.as_str());

        for (query, expected_status) in [
            ("?limit=0", StatusCode::UNPROCESSABLE_ENTITY),
            ("?limit=501", StatusCode::UNPROCESSABLE_ENTITY),
            ("?limit=abc", StatusCode::BAD_REQUEST),
            ("?cursor=bogus", StatusCode::UNPROCESSABLE_ENTITY),
            ("?cursor=wm1:", StatusCode::UNPROCESSABLE_ENTITY),
            ("?cursor=wm1:!!", StatusCode::UNPROCESSABLE_ENTITY),
            // The pre-release router-id cursor scheme is rejected, not
            // reinterpreted as a device id.
            ("?cursor=wd1:1f", StatusCode::UNPROCESSABLE_ENTITY),
        ] {
            let (status, _) = get_json(
                &client,
                &server,
                &admin,
                &format!("/api/workspaces/{default_id}/devices{query}"),
            )
            .await;
            assert_eq!(status, expected_status, "{query}");
        }
    }

    fn page_device_ids(body: &serde_json::Value) -> Vec<String> {
        body["devices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|device| device["device_id"].as_str().unwrap().to_string())
            .collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn workspace_member_paging_orders_by_public_id_across_cursors() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        let default_id = workspace_id_by_name(&server, "Default");
        let branch = create_workspace(&client, &server, &admin, "Branch").await;
        let branch_id = branch["workspace_id"].as_str().unwrap().to_string();

        let mut ids = Vec::new();
        for host in ["192.0.2.150", "192.0.2.151", "192.0.2.152", "192.0.2.153"] {
            let detail = register(&client, &server, &admin, host).await;
            ids.push(detail["device_id"].as_str().unwrap().to_string());
        }
        ids.sort();

        let (status, first) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{default_id}/devices?limit=2"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page_device_ids(&first), ids[..2].to_vec());
        assert_eq!(first["page"]["has_more"], true);
        let cursor = first["page"]["next_cursor"].as_str().unwrap().to_string();

        // One member below and one above the cursor key move to Branch.
        for device_id in [&ids[0], &ids[3]] {
            let (status, _) = send_api_json(
                &client,
                &server,
                &admin,
                reqwest::Method::PUT,
                &format!("/api/workspaces/{branch_id}/devices/{device_id}"),
                json!({}),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }

        // The Default cursor continues at that public key inside Branch and
        // never leaks Default's entries; the entry below the key is skipped.
        let (status, scoped) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{branch_id}/devices?cursor={cursor}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page_device_ids(&scoped), vec![ids[3].clone()]);
        assert_eq!(scoped["page"]["cursor"], cursor.as_str());
        assert_eq!(scoped["page"]["has_more"], false);

        // A cursor from Default is valid but not tied to that workspace.
        let (status, branch_page) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{branch_id}/devices"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            page_device_ids(&branch_page),
            vec![ids[0].clone(), ids[3].clone()]
        );
        assert_eq!(branch_page["total"], 2);

        // Continuing Default now skips the member that moved away.
        let (status, second) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{default_id}/devices?limit=2&cursor={cursor}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page_device_ids(&second), vec![ids[2].clone()]);
        assert_eq!(second["page"]["has_more"], false);

        // Empty workspaces are complete empty pages.
        let empty = create_workspace(&client, &server, &admin, "Empty").await;
        let empty_id = empty["workspace_id"].as_str().unwrap();
        let (status, page) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{empty_id}/devices"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page["total"], 0);
        assert!(page["devices"].as_array().unwrap().is_empty());
        assert_eq!(page["page"]["has_more"], false);
        assert!(page["page"]["next_cursor"].is_null());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_movement_across_a_cursor_boundary_does_not_repeat_entries() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        let default_id = workspace_id_by_name(&server, "Default");
        let branch = create_workspace(&client, &server, &admin, "Branch").await;
        let branch_id = branch["workspace_id"].as_str().unwrap().to_string();

        let mut ids = Vec::new();
        for host in [
            "192.0.2.160",
            "192.0.2.161",
            "192.0.2.162",
            "192.0.2.163",
            "192.0.2.164",
        ] {
            let detail = register(&client, &server, &admin, host).await;
            ids.push(detail["device_id"].as_str().unwrap().to_string());
        }
        ids.sort();

        let (_, first) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{default_id}/devices?limit=2"),
        )
        .await;
        let seen = page_device_ids(&first);
        assert_eq!(seen, ids[..2].to_vec());
        let cursor = first["page"]["next_cursor"].as_str().unwrap().to_string();

        // Move a member that sorts after the cursor while page two is fetched.
        // Both interleavings are legal: the moved member may or may not be
        // observed, but it must never be duplicated.
        let move_path = format!("/api/workspaces/{branch_id}/devices/{}", ids[4]);
        let page_path = format!("/api/workspaces/{default_id}/devices?limit=2&cursor={cursor}");
        let moved = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &move_path,
            json!({}),
        );
        let page = get_json(&client, &server, &admin, &page_path);
        let (moved, page) = tokio::join!(moved, page);
        assert_eq!(moved.0, StatusCode::OK);
        assert_eq!(page.0, StatusCode::OK);

        let mut traversal = seen;
        traversal.extend(page_device_ids(&page.1));
        let mut unique = traversal.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), traversal.len(), "no entry may repeat");
        let mut sorted = traversal.clone();
        sorted.sort();
        assert_eq!(traversal, sorted, "each page is ordered by public id");

        // Repeat the traversal after the movement settles: entries that left
        // the workspace are never returned again.
        let mut settled = Vec::new();
        let mut cursor = None::<String>;
        let mut total_pages = 0;
        loop {
            let path = match &cursor {
                Some(cursor) => {
                    format!("/api/workspaces/{default_id}/devices?limit=2&cursor={cursor}")
                }
                None => format!("/api/workspaces/{default_id}/devices?limit=2"),
            };
            let (status, page) = get_json(&client, &server, &admin, &path).await;
            assert_eq!(status, StatusCode::OK);
            settled.extend(page_device_ids(&page));
            total_pages += 1;
            assert!(total_pages <= 5, "pagination must terminate");
            match page["page"]["next_cursor"].as_str() {
                Some(next) => cursor = Some(next.to_string()),
                None => break,
            }
        }
        assert_eq!(settled, ids[..4].to_vec());
        assert_eq!(
            server
                .state
                .traffic_db
                .workspace_for_device(&ids[4])
                .unwrap()
                .unwrap()
                .workspace_id,
            branch_id
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn workspace_path_ids_require_uuid_syntax() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        let default_id = workspace_id_by_name(&server, "Default");
        let detail = register(&client, &server, &admin, "192.0.2.170").await;
        let device_id = detail["device_id"].as_str().unwrap().to_string();

        let malformed = vec![
            "not-a-uuid".to_string(),
            "a".repeat(64),
            "x".repeat(4096),
            "%FF".to_string(),
        ];
        for raw in &malformed {
            for (method, path, body) in [
                (reqwest::Method::GET, format!("/api/workspaces/{raw}"), None),
                (
                    reqwest::Method::GET,
                    format!("/api/workspaces/{raw}/devices"),
                    None,
                ),
                (
                    reqwest::Method::PUT,
                    format!("/api/workspaces/{raw}"),
                    Some(json!({"expected_revision": 0})),
                ),
                (
                    reqwest::Method::DELETE,
                    format!("/api/workspaces/{raw}?expected_revision=0"),
                    None,
                ),
                (
                    reqwest::Method::PUT,
                    format!("/api/workspaces/{raw}/devices/{device_id}"),
                    Some(json!({})),
                ),
            ] {
                let request = mutation(&client, &server, &admin, method, &path);
                let response = match body {
                    Some(body) => request.json(&body).send().await.unwrap(),
                    None => request.send().await.unwrap(),
                };
                let (status, body) = response_json(response).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
                assert_eq!(body["error"]["code"], "invalid_path", "{path}");
                let message = body["error"]["message"].as_str().unwrap();
                assert!(!message.contains(raw.as_str()), "the id must not echo");
            }
        }

        // Syntactically valid but unknown identifiers stay 404.
        let unknown = "11111111-1111-4111-8111-111111111111";
        for path in [
            format!("/api/workspaces/{unknown}"),
            format!("/api/workspaces/{unknown}/devices"),
        ] {
            let (status, body) = get_json(&client, &server, &admin, &path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
            assert_eq!(body["error"]["code"], "not_found");
        }
        for (method, path, body) in [
            (
                reqwest::Method::PUT,
                format!("/api/workspaces/{unknown}"),
                Some(json!({"expected_revision": 0})),
            ),
            (
                reqwest::Method::DELETE,
                format!("/api/workspaces/{unknown}?expected_revision=0"),
                None,
            ),
            (
                reqwest::Method::PUT,
                format!("/api/workspaces/{unknown}/devices/{device_id}"),
                Some(json!({})),
            ),
        ] {
            let request = mutation(&client, &server, &admin, method, &path);
            let response = match body {
                Some(body) => request.json(&body).send().await.unwrap(),
                None => request.send().await.unwrap(),
            };
            let (status, body) = response_json(response).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
            assert_eq!(body["error"]["code"], "not_found", "{path}");
        }

        // Device identifiers keep their legacy, non-UUID form: an unknown
        // device under a valid workspace is 404, not 400.
        let (status, body) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &format!("/api/workspaces/{default_id}/devices/legacy:device/001"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], "not_found");

        // An empty segment is not a routable workspace id; the collection path
        // never coerces a trailing empty segment into an identifier.
        let (status, body) = {
            let response = authed(
                &client,
                &server,
                &admin,
                reqwest::Method::GET,
                "/api/workspaces/",
            )
            .send()
            .await
            .unwrap();
            response_json(response).await
        };
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], "not_found");

        // Authentication is still decided before path validation.
        let response = client
            .get(format!("{}/api/workspaces/not-a-uuid", server.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn device_movement_is_idempotent_and_preserves_identity_and_runtime() {
        use tokio::sync::Semaphore;

        // A parked connector keeps readiness deterministic across the move.
        let gate = Arc::new(Semaphore::new(0));
        let connector: crate::poller::worker::BackendConnector = {
            let gate = gate.clone();
            Arc::new(move |_config| {
                let gate = gate.clone();
                Box::pin(async move {
                    let _permit = gate.acquire().await;
                    Err(crate::error::AppError::RouterUnreachable)
                })
            })
        };
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(connector).await;
        let admin = setup_admin(&client, &server, &token).await;

        let default_id = workspace_id_by_name(&server, "Default");
        let branch = create_workspace(&client, &server, &admin, "Branch").await;
        let branch_id = branch["workspace_id"].as_str().unwrap().to_string();
        let other = create_workspace(&client, &server, &admin, "Other").await;
        let other_id = other["workspace_id"].as_str().unwrap().to_string();

        let detail = register(&client, &server, &admin, "192.0.2.110").await;
        let device_id = detail["device_id"].as_str().unwrap().to_string();
        let config_path = format!("/api/managed-devices/{device_id}/config");
        let (_, before_config) = get_json(&client, &server, &admin, &config_path).await;
        let before_router_id = server
            .state
            .traffic_db
            .find_managed_device(&device_id)
            .unwrap()
            .unwrap()
            .router_id;
        let before_generation = server
            .state
            .traffic_db
            .managed_device_runtime(&device_id)
            .unwrap()
            .unwrap()
            .runtime_generation;
        let before_readiness = server
            .state
            .device_coordinator
            .readiness_for(&device_id)
            .expect("a managed device has readiness");
        assert_eq!(
            before_readiness.state,
            crate::poller::PollReadinessState::Starting
        );

        let move_path = format!("/api/workspaces/{branch_id}/devices/{device_id}");
        let (status, moved) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &move_path,
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{moved}");
        assert_eq!(moved["workspace_id"], branch_id.as_str());
        assert_eq!(moved["device_id"], device_id.as_str());

        // Same-target movement stays idempotent.
        let (status, _) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &move_path,
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (_, source) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{default_id}/devices"),
        )
        .await;
        assert_eq!(source["total"], 0);
        let (_, target) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{branch_id}/devices"),
        )
        .await;
        assert_eq!(target["total"], 1);
        assert_eq!(target["devices"][0]["device_id"], device_id.as_str());
        assert_eq!(target["devices"][0]["workspace_id"], branch_id.as_str());

        // Identity, configuration, credential, generation and readiness survive.
        let (status, after) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/managed-devices/{device_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(after["workspace_id"], branch_id.as_str());
        assert_eq!(after["lifecycle"], "managed");
        assert_eq!(after["config_revision"], before_config["revision"]);
        let (_, after_config) = get_json(&client, &server, &admin, &config_path).await;
        assert_eq!(after_config["revision"], before_config["revision"]);
        assert_eq!(after_config["router_host"], before_config["router_host"]);
        assert_eq!(after_config["password_set"], true);
        // The worker keeps its readiness entry and has not been recreated.
        assert_eq!(after["readiness"], detail["readiness"]);
        let after_readiness = server
            .state
            .device_coordinator
            .readiness_for(&device_id)
            .expect("the moved device keeps its worker readiness");
        assert_eq!(after_readiness, before_readiness);
        let after_row = server
            .state
            .traffic_db
            .find_managed_device(&device_id)
            .unwrap()
            .unwrap();
        assert_eq!(after_row.router_id, before_router_id);
        assert_eq!(after_row.workspace_id.as_deref(), Some(branch_id.as_str()));
        assert_eq!(
            server
                .state
                .traffic_db
                .managed_device_runtime(&device_id)
                .unwrap()
                .unwrap()
                .runtime_generation,
            before_generation
        );
        let slot = crate::secrets::device_password_slot(&device_id);
        let secrets: i64 = server
            .state
            .traffic_db
            .test_connection()
            .query_row(
                "SELECT count(*) FROM encrypted_secrets WHERE name=?1",
                [&slot],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(secrets, 1);
        let samples: i64 = server
            .state
            .traffic_db
            .test_connection()
            .query_row(
                "SELECT count(*) FROM traffic_samples WHERE router_id=?1",
                [before_router_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(samples, 0);

        // Unknown targets, unknown devices and smuggled fields are rejected.
        let (status, _) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &format!("/api/workspaces/{UNKNOWN_WORKSPACE}/devices/{device_id}"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &format!("/api/workspaces/{branch_id}/devices/unknown-device"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &move_path,
            json!({"workspace_id": other_id}),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        // The rejected request left the membership in the target workspace.
        assert_eq!(
            server
                .state
                .traffic_db
                .workspace_for_device(&device_id)
                .unwrap()
                .unwrap()
                .workspace_id,
            branch_id
        );

        // Concurrent moves serialize: both succeed and exactly one scope owns it.
        let branch_move_path = format!("/api/workspaces/{branch_id}/devices/{device_id}");
        let other_move_path = format!("/api/workspaces/{other_id}/devices/{device_id}");
        let first = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &branch_move_path,
            json!({}),
        );
        let second = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &other_move_path,
            json!({}),
        );
        let (first, second) = tokio::join!(first, second);
        assert_eq!(first.0, StatusCode::OK);
        assert_eq!(second.0, StatusCode::OK);
        let (_, branch_page) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{branch_id}/devices"),
        )
        .await;
        let (_, other_page) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{other_id}/devices"),
        )
        .await;
        assert_eq!(
            branch_page["total"].as_u64().unwrap() + other_page["total"].as_u64().unwrap(),
            1
        );
        let owned: i64 = server
            .state
            .traffic_db
            .test_connection()
            .query_row(
                "SELECT count(*) FROM workspace_devices WHERE router_id=?1",
                [before_router_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(owned, 1);

        gate.add_permits(1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn registration_workspace_selection_is_explicit_or_fails_closed() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        let default_id = workspace_id_by_name(&server, "Default");

        let mut explicit = registration_body("192.0.2.120");
        explicit["workspace_id"] = json!(default_id);
        let (status, detail) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::POST,
            "/api/managed-devices",
            explicit,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{detail}");
        assert_eq!(detail["workspace_id"], default_id.as_str());

        // An unknown or blank explicit id never falls back and writes nothing.
        for invalid in ["missing-workspace", "   "] {
            let mut body = registration_body("192.0.2.121");
            body["workspace_id"] = json!(invalid);
            let (status, body) = send_api_json(
                &client,
                &server,
                &admin,
                reqwest::Method::POST,
                "/api/managed-devices",
                body,
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{invalid}");
            assert_eq!(body["error"]["code"], "invalid_data");
        }
        let (_, list) = get_json(&client, &server, &admin, "/api/managed-devices").await;
        assert_eq!(list.as_array().unwrap().len(), 1);

        // An explicit null behaves like omission and binds the designated default.
        let mut null_scope = registration_body("192.0.2.122");
        null_scope["workspace_id"] = serde_json::Value::Null;
        let (status, detail) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::POST,
            "/api/managed-devices",
            null_scope,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(detail["workspace_id"], default_id.as_str());

        // A valid designated default still wins over the sole-workspace rule.
        create_workspace(&client, &server, &admin, "Branch").await;
        let (status, detail) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::POST,
            "/api/managed-devices",
            registration_body("192.0.2.123"),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(detail["workspace_id"], default_id.as_str());

        // Zero workspaces fail closed; a sole workspace is unambiguous.
        let (second_server, second_token) =
            start_setup_server_with_connector(offline_connector()).await;
        let second_admin = setup_admin(&client, &second_server, &second_token).await;
        let second_default = workspace_id_by_name(&second_server, "Default");
        let (status, _) = send_without_body(
            &client,
            &second_server,
            &second_admin,
            reqwest::Method::DELETE,
            &format!("/api/workspaces/{second_default}?expected_revision=0"),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(second_server
            .state
            .traffic_db
            .default_workspace()
            .unwrap()
            .is_none());
        let (status, list) =
            get_json(&client, &second_server, &second_admin, "/api/workspaces").await;
        assert_eq!(status, StatusCode::OK);
        assert!(list.as_array().unwrap().is_empty());

        let (status, body) = send_api_json(
            &client,
            &second_server,
            &second_admin,
            reqwest::Method::POST,
            "/api/managed-devices",
            registration_body("192.0.2.124"),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "workspace_required");

        let only = create_workspace(&client, &second_server, &second_admin, "Only").await;
        let only_id = only["workspace_id"].as_str().unwrap().to_string();
        let (status, detail) = send_api_json(
            &client,
            &second_server,
            &second_admin,
            reqwest::Method::POST,
            "/api/managed-devices",
            registration_body("192.0.2.125"),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(detail["workspace_id"], only_id.as_str());

        // Several workspaces without a default require an explicit selection.
        let second = create_workspace(&client, &second_server, &second_admin, "Second").await;
        let second_id = second["workspace_id"].as_str().unwrap().to_string();
        let (status, body) = send_api_json(
            &client,
            &second_server,
            &second_admin,
            reqwest::Method::POST,
            "/api/managed-devices",
            registration_body("192.0.2.126"),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["error"]["code"], "invalid_data");

        let mut scoped = registration_body("192.0.2.127");
        scoped["workspace_id"] = json!(second_id);
        let (status, detail) = send_api_json(
            &client,
            &second_server,
            &second_admin,
            reqwest::Method::POST,
            "/api/managed-devices",
            scoped,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{detail}");
        assert_eq!(detail["workspace_id"], second_id.as_str());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn workspace_routes_require_a_session_admin_role_origin_and_csrf() {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let default_id = workspace_id_by_name(&server, "Default");
        let paths = [
            (reqwest::Method::GET, "/api/workspaces".to_string()),
            (
                reqwest::Method::GET,
                format!("/api/workspaces/{default_id}"),
            ),
            (
                reqwest::Method::GET,
                format!("/api/workspaces/{default_id}/devices"),
            ),
            (reqwest::Method::POST, "/api/workspaces".to_string()),
            (
                reqwest::Method::PUT,
                format!("/api/workspaces/{default_id}"),
            ),
            (
                reqwest::Method::DELETE,
                format!("/api/workspaces/{default_id}?expected_revision=0"),
            ),
            (
                reqwest::Method::PUT,
                format!("/api/workspaces/{default_id}/devices/unknown-device"),
            ),
        ];
        for (method, path) in paths {
            let response = client
                .request(method, format!("{}{path}", server.base_url))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        }

        let admin = setup_admin(&client, &server, &token).await;
        let detail = register(&client, &server, &admin, "192.0.2.130").await;
        let device_id = detail["device_id"].as_str().unwrap();

        let missing_csrf = authed(
            &client,
            &server,
            &admin,
            reqwest::Method::POST,
            "/api/workspaces",
        )
        .json(&json!({"name": "NoCSRF"}))
        .send()
        .await
        .unwrap();
        assert_eq!(missing_csrf.status(), StatusCode::FORBIDDEN);

        let foreign_origin = client
            .post(format!("{}/api/workspaces", server.base_url))
            .header(header::COOKIE, &admin.cookie)
            .header(header::ORIGIN, "https://evil.example")
            .header("x-csrf-token", &admin.csrf)
            .json(&json!({"name": "Evil"}))
            .send()
            .await
            .unwrap();
        assert_eq!(foreign_origin.status(), StatusCode::FORBIDDEN);

        let viewer = viewer_session(&client, &server, &admin).await;
        let (status, list) = get_json(&client, &server, &viewer, "/api/workspaces").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list.as_array().unwrap().len(), 1);
        let (status, _) = get_json(
            &client,
            &server,
            &viewer,
            &format!("/api/workspaces/{default_id}/devices"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        for (method, path, body) in [
            (
                reqwest::Method::POST,
                "/api/workspaces".to_string(),
                Some(json!({"name": "Viewer"})),
            ),
            (
                reqwest::Method::PUT,
                format!("/api/workspaces/{default_id}"),
                Some(json!({"name": "Viewer", "expected_revision": 0})),
            ),
            (
                reqwest::Method::DELETE,
                format!("/api/workspaces/{default_id}?expected_revision=0"),
                None,
            ),
            (
                reqwest::Method::PUT,
                format!("/api/workspaces/{default_id}/devices/{device_id}"),
                Some(json!({})),
            ),
        ] {
            let request = mutation(&client, &server, &viewer, method, &path);
            let response = match body {
                Some(body) => request.json(&body).send().await.unwrap(),
                None => request.send().await.unwrap(),
            };
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
        }

        // Malformed bodies and paths stay in the shared error envelope.
        let (status, body) = {
            let response = mutation(
                &client,
                &server,
                &admin,
                reqwest::Method::POST,
                "/api/workspaces",
            )
            .header(header::CONTENT_TYPE, "application/json")
            .body("{not json")
            .send()
            .await
            .unwrap();
            response_json(response).await
        };
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "invalid_json");

        // Denied mutations changed neither membership nor workspace metadata.
        assert_eq!(
            server
                .state
                .traffic_db
                .workspace_for_device(device_id)
                .unwrap()
                .unwrap()
                .workspace_id,
            default_id
        );
        assert_eq!(
            server
                .state
                .traffic_db
                .get_workspace(&default_id)
                .unwrap()
                .unwrap()
                .revision,
            0
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn tombstoned_devices_leave_no_membership_scope() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (server, token) = start_setup_server_with_connector(offline_connector()).await;
        let admin = setup_admin(&client, &server, &token).await;
        let default_id = workspace_id_by_name(&server, "Default");

        let detail = register(&client, &server, &admin, "192.0.2.140").await;
        let device_id = detail["device_id"].as_str().unwrap().to_string();
        let (status, _) = send_without_body(
            &client,
            &server,
            &admin,
            reqwest::Method::DELETE,
            &format!("/api/managed-devices/{device_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let (status, _) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &format!("/api/workspaces/{default_id}/devices/{device_id}"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::GONE);

        let (status, page) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{default_id}/devices"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page["total"], 0);
        assert!(page["devices"].as_array().unwrap().is_empty());

        let (_, deleted) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/managed-devices/{device_id}"),
        )
        .await;
        assert_eq!(deleted["lifecycle"], "deleted");
        assert!(deleted["workspace_id"].is_null());
        assert!(deleted["asset_id"].is_null());
    }

    #[path = "topology_api_tests.rs"]
    mod topology_api;
}
