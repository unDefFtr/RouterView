mod config;
mod config_store;
mod db;
mod error;
mod key_cli;
mod oidc;
mod oui;
mod platform_fs;
mod router;
mod state;

mod api;
mod auth;
mod backends;
mod poller;
mod secrets;
mod ws;

use std::future::{Future, IntoFuture};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt;
use tokio::sync::{broadcast, watch};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

use crate::config::Config;
use crate::config_store::ConfigStore;
use crate::state::AppState;

const WS_SESSION_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize tracing
    tracing_subscriber::registry()
        .with(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,routerview_backend=debug")),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    if key_cli::run_if_requested()? {
        return Ok(());
    }
    if run_admin_cli().await? {
        return Ok(());
    }
    if run_database_cli()? {
        return Ok(());
    }

    // Load configuration from environment
    let env_config = Config::from_env()?;
    let oidc = Arc::new(oidc::OidcManager::new(env_config.oidc.clone())?);

    // Open SQLite traffic history database
    let db_path = std::path::PathBuf::from(&env_config.db_path);
    let traffic_db = Arc::new(db::TrafficDb::open_for_bootstrap(&db_path)?);

    let secret_cipher = Arc::new(secrets::SecretCipher::from_file(
        &env_config.master_key_file,
    )?);

    // Complete the atomic legacy import before loading any device runtime state.
    let service_config = ConfigStore::load(&traffic_db, &env_config, &secret_cipher)?;
    let instance_id = traffic_db.instance_id()?;
    let legacy_device_id = traffic_db.legacy_device_id()?;
    let runtime_devices =
        traffic_db.list_managed_runtime_devices(true, &instance_id, &secret_cipher)?;
    traffic_db.revoke_oidc_sessions_with_other_policy(
        oidc.policy_fingerprint(),
        chrono::Utc::now().timestamp(),
    )?;
    let allow_insecure_router_http = service_config.allow_insecure_router_http;
    let config = Arc::new(tokio::sync::RwLock::new(service_config));

    {
        let cfg = config.read().await;
        tracing::info!(
            "Service probe interval: {}s, theme: {}, managed devices: {}",
            cfg.probe_interval_secs,
            cfg.theme,
            runtime_devices.len(),
        );
    }

    // ── Probe targets: load from DB, convert to engine format ──
    let probe_rows = traffic_db.get_all_probe_targets()?;
    tracing::info!("Loaded {} probe targets from DB", probe_rows.len());
    let probe_targets: Vec<(String, String, String)> = probe_rows
        .iter()
        .map(|r| (r.name.clone(), r.host.clone(), r.category.clone()))
        .collect();
    let probe_targets_arc: Arc<tokio::sync::RwLock<Vec<(String, String, String)>>> =
        Arc::new(tokio::sync::RwLock::new(probe_targets));

    // Create broadcast channel for WebSocket fan-out
    let (broadcast_tx, _) = broadcast::channel::<Arc<ws::protocol::ServerMessage>>(128);

    // Shared per-device snapshot cache — poll engine writes, new WS clients read
    let snapshot_cache = poller::snapshot_cache::SnapshotCache::new();

    // One independent worker per managed device with a configuration row. Only
    // the durable legacy publisher feeds the unscoped WebSocket stream.
    let initial_specs = runtime_devices
        .into_iter()
        .map(|device| {
            let legacy_publish = legacy_device_id.as_deref() == Some(device.device_id.as_str());
            poller::coordinator::DeviceRuntimeSpec::from_device_config(
                device.device_id,
                device.binding,
                &device.config,
                allow_insecure_router_http,
                legacy_publish,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let coordinator = poller::coordinator::DeviceCoordinator::new(
        config.clone(),
        broadcast_tx.clone(),
        snapshot_cache.clone(),
        traffic_db.clone(),
        probe_targets_arc.clone(),
        poller::coordinator::CoordinatorOptions::default(),
    );
    let coordinator_control = coordinator.control();
    for spec in initial_specs {
        if let Err(error) = coordinator_control.upsert_device(spec).await {
            tracing::warn!(%error, "Failed to start initial device worker");
        }
    }
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (setup_shutdown_tx, setup_shutdown_rx) = watch::channel(false);

    oidc.spawn_discovery(shutdown_tx.subscribe());

    // Build shared application state
    let app_state = Arc::new(AppState {
        config: config.clone(),
        broadcast_tx: broadcast_tx.clone(),
        ws_connections: Arc::new(ws::limits::WsConnectionLimiter::new(
            ws::limits::MAX_CONNECTIONS_GLOBAL,
            ws::limits::MAX_CONNECTIONS_PER_SESSION,
            ws::limits::MAX_CONNECTIONS_PER_SOURCE,
        )),
        ws_sessions: Arc::new(ws::tracker::WsSessionTracker::new()),
        last_snapshot: snapshot_cache.clone(),
        traffic_db: traffic_db.clone(),
        probe_targets: probe_targets_arc.clone(),
        secret_cipher,
        instance_id,
        public_origin: env_config.public_origin.clone(),
        auth_security: Arc::new(auth::AuthSecurity::new(
            env_config.trusted_proxy_cidrs.clone(),
        )?),
        oidc,
        setup_token_path: std::path::PathBuf::from(&env_config.setup_token_file),
        setup_token_lock: std::sync::Mutex::new(()),
        setup_shutdown_tx: setup_shutdown_tx.clone(),
        device_coordinator: coordinator_control.clone(),
        shutdown_tx: shutdown_tx.clone(),
        traffic_query_limit: Arc::new(tokio::sync::Semaphore::new(2)),
    });

    // Build the router
    let app = router::create_router(app_state.clone());

    let server_port = {
        let cfg = config.read().await;
        cfg.server_port
    };
    let addr = format!("0.0.0.0:{server_port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;

    let mut setup_server = None;
    if app_state.traffic_db.admin()?.is_none() {
        let setup_addr = format!("127.0.0.1:{}", env_config.setup_port);
        let setup_listener = tokio::net::TcpListener::bind(&setup_addr).await?;
        if auth::issue_setup_token(&app_state.traffic_db, &app_state.setup_token_path)?.is_some() {
            let setup_app = router::create_setup_router(app_state.clone());
            tracing::warn!(
                "Initial setup required. Loopback setup token was written to {} (valid 15 minutes)",
                app_state.setup_token_path.display()
            );
            tracing::info!(
                "Setup token control available at http://{setup_addr}/api/auth/setup-token"
            );
            setup_server = Some((setup_listener, setup_app));
        }
    } else {
        auth::issue_setup_token(&app_state.traffic_db, &app_state.setup_token_path)?;
    }

    let coordinator_supervisor = coordinator_control.clone();
    let mut coordinator_handle = tokio::spawn(async move {
        match AssertUnwindSafe(coordinator.run(Vec::new()))
            .catch_unwind()
            .await
        {
            Ok(()) if coordinator_supervisor.shutdown_requested() => Ok(()),
            Ok(()) => {
                let message = "device coordinator exited unexpectedly".to_string();
                coordinator_supervisor.report_unexpected_exit(message.clone());
                Err(message)
            }
            Err(_) => {
                let message = "device coordinator panicked".to_string();
                coordinator_supervisor.report_unexpected_exit(message.clone());
                Err(message)
            }
        }
    });

    let mut setup_handle = setup_server.map(|(listener, setup_app)| {
        let process_shutdown = shutdown_tx.subscribe();
        let setup_shutdown = setup_shutdown_rx;
        let failure_shutdown = shutdown_tx.clone();
        tokio::spawn(async move {
            let server = axum::serve(listener, setup_app)
                .with_graceful_shutdown(wait_for_either_shutdown(process_shutdown, setup_shutdown))
                .into_future();
            supervise_setup_server(server, failure_shutdown).await
        })
    });

    let mut setup_token_handle = if setup_handle.is_some() {
        let setup_state = app_state.clone();
        let mut process_shutdown = shutdown_tx.subscribe();
        let mut setup_shutdown = setup_shutdown_tx.subscribe();
        Some(tokio::spawn(async move {
            let mut cleanup_interval = tokio::time::interval(Duration::from_secs(5));
            cleanup_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                if *process_shutdown.borrow() || *setup_shutdown.borrow() {
                    break;
                }
                tokio::select! {
                    _ = cleanup_interval.tick() => {
                        if let Err(error) = auth::cleanup_expired_setup_token(
                            &setup_state,
                            chrono::Utc::now().timestamp(),
                        ) {
                            tracing::error!(%error, "failed to expire setup token");
                        }
                    }
                    changed = process_shutdown.changed() => {
                        if changed.is_err() || *process_shutdown.borrow() {
                            break;
                        }
                    }
                    changed = setup_shutdown.changed() => {
                        if changed.is_err() || *setup_shutdown.borrow() {
                            break;
                        }
                    }
                }
            }
        }))
    } else {
        None
    };

    let signal_shutdown = shutdown_tx.clone();
    let signal_coordinator = coordinator_control.clone();
    let mut signal_handle = tokio::spawn(async move {
        shutdown_signal().await;
        tracing::info!("Shutdown signal received");
        signal_coordinator.request_shutdown();
        signal_shutdown.send_replace(true);
    });

    tracing::info!("Server listening on http://{addr}");
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(wait_for_shutdown(shutdown_rx))
    .into_future();
    tokio::pin!(server);

    let mut coordinator_finished = false;
    let mut signal_finished = false;
    let mut supervision_error = None;
    let server_result = tokio::select! {
        result = &mut server => result,
        result = &mut coordinator_handle => {
            coordinator_finished = true;
            match result {
                Ok(Ok(())) if coordinator_control.shutdown_requested() => {}
                Ok(Ok(())) => supervision_error = Some("device coordinator task stopped unexpectedly".to_string()),
                Ok(Err(error)) => supervision_error = Some(error),
                Err(error) => {
                    coordinator_control.report_unexpected_exit(format!("device coordinator supervisor failed: {error}"));
                    supervision_error = Some(format!("device coordinator supervisor failed: {error}"));
                }
            }
            shutdown_tx.send_replace(true);
            coordinator_control.request_shutdown();
            match tokio::time::timeout(Duration::from_secs(30), server.as_mut()).await {
                Ok(result) => result,
                Err(_) => {
                    tracing::warn!("HTTP graceful shutdown exceeded 30 seconds");
                    Ok(())
                }
            }
        },
        result = &mut signal_handle => {
            signal_finished = true;
            if let Err(error) = result {
                supervision_error = Some(format!("shutdown signal task failed: {error}"));
            }
            shutdown_tx.send_replace(true);
            setup_shutdown_tx.send_replace(true);
            coordinator_control.request_shutdown();
            match tokio::time::timeout(Duration::from_secs(30), async {
                tokio::join!(server.as_mut(), &mut coordinator_handle)
            }).await {
                Ok((server_result, coordinator_result)) => {
                    coordinator_finished = true;
                    match coordinator_result {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            supervision_error.get_or_insert(error);
                        }
                        Err(error) => {
                            supervision_error
                                .get_or_insert_with(|| format!("device coordinator join failed: {error}"));
                        }
                    }
                    server_result
                }
                Err(_) => {
                    supervision_error
                        .get_or_insert_with(|| "graceful shutdown exceeded 30 seconds".to_string());
                    let _ = abort_and_wait(&mut coordinator_handle).await;
                    coordinator_finished = true;
                    Ok(())
                }
            }
        }
    };

    shutdown_tx.send_replace(true);
    setup_shutdown_tx.send_replace(true);
    coordinator_control.request_shutdown();
    if let Err(active) =
        shutdown_websocket_sessions(&app_state.ws_sessions, WS_SESSION_SHUTDOWN_TIMEOUT).await
    {
        let timeout_secs = WS_SESSION_SHUTDOWN_TIMEOUT.as_secs();
        tracing::error!(active, "WebSocket sessions did not stop before timeout");
        supervision_error.get_or_insert_with(|| {
            format!(
                "websocket shutdown exceeded {timeout_secs} seconds \
                 ({active} sessions still active)"
            )
        });
    }
    if !signal_finished {
        let _ = abort_and_wait(&mut signal_handle).await;
    }

    if !coordinator_finished {
        match tokio::time::timeout(Duration::from_secs(10), &mut coordinator_handle).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => {
                supervision_error.get_or_insert(error);
            }
            Ok(Err(error)) => {
                supervision_error
                    .get_or_insert_with(|| format!("device coordinator join failed: {error}"));
            }
            Err(_) => {
                tracing::error!("Device coordinator did not stop within 10 seconds; aborting task");
                let _ = abort_and_wait(&mut coordinator_handle).await;
                supervision_error.get_or_insert_with(|| {
                    "device coordinator shutdown exceeded 10 seconds".to_string()
                });
            }
        }
    }

    if let Some(handle) = setup_handle.as_mut() {
        match tokio::time::timeout(Duration::from_secs(5), &mut *handle).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => {
                supervision_error.get_or_insert(error);
            }
            Ok(Err(error)) => {
                supervision_error
                    .get_or_insert_with(|| format!("setup listener join failed: {error}"));
            }
            Err(_) => {
                let _ = abort_and_wait(handle).await;
                supervision_error
                    .get_or_insert_with(|| "setup listener shutdown timed out".to_string());
            }
        }
    }
    if let Some(handle) = setup_token_handle.as_mut() {
        match tokio::time::timeout(Duration::from_secs(5), &mut *handle).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                supervision_error
                    .get_or_insert_with(|| format!("setup token task failed: {error}"));
            }
            Err(_) => {
                let _ = abort_and_wait(handle).await;
                supervision_error
                    .get_or_insert_with(|| "setup token cleanup timed out".to_string());
            }
        }
    }
    if let Err(error) =
        auth::cleanup_current_setup_token(&app_state, chrono::Utc::now().timestamp())
    {
        tracing::error!(%error, "failed to clean up setup token during shutdown");
    }

    server_result?;
    if let Some(error) = supervision_error {
        return Err(std::io::Error::other(error).into());
    }

    Ok(())
}

async fn supervise_setup_server<F, E>(
    server: F,
    failure_shutdown: watch::Sender<bool>,
) -> Result<(), String>
where
    F: Future<Output = Result<(), E>>,
    E: std::fmt::Display,
{
    match AssertUnwindSafe(server).catch_unwind().await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => {
            let message = format!("setup listener failed: {error}");
            failure_shutdown.send_replace(true);
            Err(message)
        }
        Err(_) => {
            let message = "setup listener panicked".to_string();
            failure_shutdown.send_replace(true);
            Err(message)
        }
    }
}

async fn abort_and_wait<T>(
    handle: &mut tokio::task::JoinHandle<T>,
) -> Result<T, tokio::task::JoinError> {
    handle.abort();
    handle.await
}

async fn shutdown_websocket_sessions(
    tracker: &ws::tracker::WsSessionTracker,
    timeout: Duration,
) -> Result<(), usize> {
    tracker.stop_accepting();
    tokio::time::timeout(timeout, tracker.wait_for_empty())
        .await
        .map_err(|_| tracker.active())
}

async fn wait_for_shutdown(mut shutdown: watch::Receiver<bool>) {
    if *shutdown.borrow() {
        return;
    }
    while shutdown.changed().await.is_ok() {
        if *shutdown.borrow() {
            return;
        }
    }
}

async fn wait_for_either_shutdown(
    process_shutdown: watch::Receiver<bool>,
    setup_shutdown: watch::Receiver<bool>,
) {
    tokio::select! {
        _ = wait_for_shutdown(process_shutdown) => {}
        _ = wait_for_shutdown(setup_shutdown) => {}
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        match tokio::signal::ctrl_c().await {
            Ok(()) => {}
            Err(error) => {
                tracing::error!("failed to install Ctrl+C handler: {error}");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::error!("failed to install SIGTERM handler: {error}");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

async fn run_admin_cli() -> Result<bool, Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("admin") {
        return Ok(false);
    }

    let command = args.get(2).map(String::as_str).unwrap_or("");
    if command == "setup-token" {
        if args.get(3).is_some() {
            return Err("usage: routerview-backend admin setup-token".into());
        }
        let setup_port = setup_token_port_from_environment()?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| "failed to initialize the setup token client")?;
        let response = client
            .post(format!(
                "http://127.0.0.1:{setup_port}/api/auth/setup-token"
            ))
            .send()
            .await
            .map_err(|_| "failed to contact the running RouterView setup listener")?;
        if response.status() != reqwest::StatusCode::CREATED {
            return Err(format!(
                "setup token request failed with HTTP status {}",
                response.status()
            )
            .into());
        }
        let issued = response
            .json::<auth::SetupTokenResponse>()
            .await
            .map_err(|_| "setup listener returned an invalid response")?;
        let now = chrono::Utc::now().timestamp();
        if !setup_token_response_is_valid(&issued, now) {
            return Err("setup listener returned an invalid response".into());
        }
        println!("{}", issued.token);
        return Ok(true);
    }
    if !matches!(command, "setup" | "reset-password") {
        return Err(
            "usage: routerview-backend admin <setup|reset-password> [username]\n       routerview-backend admin setup-token"
                .into(),
        );
    }
    let username = args.get(3).map(String::as_str).unwrap_or("admin");
    let password = rpassword::prompt_password("Administrator password: ")?;
    let confirmation = rpassword::prompt_password("Confirm password: ")?;
    if password != confirmation {
        return Err("passwords do not match".into());
    }

    let env_config = Config::from_env()?;
    let db_path = std::path::PathBuf::from(&env_config.db_path);
    let database = db::TrafficDb::open_for_bootstrap(&db_path)?;
    let secret_cipher = secrets::SecretCipher::from_file(&env_config.master_key_file)?;
    ConfigStore::load(&database, &env_config, &secret_cipher)?;
    auth::create_admin_from_cli(&database, username, &password, command == "reset-password")?;
    if let Err(error) =
        auth::remove_setup_token_file(std::path::Path::new(&env_config.setup_token_file))
    {
        tracing::error!(%error, "administrator updated but setup token cleanup failed");
    }
    println!("Administrator credentials updated successfully.");
    Ok(true)
}

fn setup_token_port_from_environment() -> Result<u16, Box<dyn std::error::Error>> {
    setup_token_port_from_environment_with(
        || {
            let _ = dotenvy::dotenv();
        },
        |name| std::env::var(name),
    )
}

fn setup_token_port_from_environment_with(
    load_dotenv: impl FnOnce(),
    read_env: impl FnOnce(&str) -> Result<String, std::env::VarError>,
) -> Result<u16, Box<dyn std::error::Error>> {
    load_dotenv();
    read_env("SETUP_PORT")
        .unwrap_or_else(|_| "3002".to_string())
        .parse::<u16>()
        .map_err(|_| "SETUP_PORT must be a valid TCP port".into())
}

fn setup_token_response_is_valid(issued: &auth::SetupTokenResponse, now: i64) -> bool {
    issued.token.len() == 43
        && issued
            .token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        && issued.expires_at > now
        && issued.expires_at <= now + auth::SETUP_TOKEN_TTL_SECS as i64 + 30
}

fn run_database_cli() -> Result<bool, Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("db") {
        return Ok(false);
    }
    let command = args.get(2).map(String::as_str).unwrap_or("");
    let parsed = parse_database_cli_options(&args[3..])?;
    validate_database_cli_options(command, &parsed)?;
    let database_path = parsed
        .database_path
        .unwrap_or_else(|| std::path::PathBuf::from(env_or("DB_PATH", "traffic.db")));

    match command {
        "check" => {
            require_positionals(command, &parsed.positionals, 0)?;
            let report = db::check_database(&database_path)?;
            println!(
                "database={} user_version={} integrity={} foreign_key_violations={}",
                report.path.display(),
                report.user_version,
                report.integrity,
                report.foreign_key_violations
            );
            for (table, count) in report.table_counts {
                println!("table={table} rows={count}");
            }
        }
        "migrate" => {
            require_positionals(command, &parsed.positionals, 0)?;
            let env_config = Config::from_env()?;
            let cipher = secrets::SecretCipher::from_file(&env_config.master_key_file)?;
            let report = db::migrate_database(
                &database_path,
                parsed.backup_dir.as_deref(),
                &env_config,
                &cipher,
            )?;
            println!(
                "database={} migrated_from={} migrated_to={}",
                report.path.display(),
                report.from_version,
                report.to_version
            );
            if let Some(backup) = report.backup {
                print_backup(&backup);
            }
        }
        "backup" => {
            require_positionals(command, &parsed.positionals, 1)?;
            let backup = db::backup_database(
                &database_path,
                &std::path::PathBuf::from(&parsed.positionals[0]),
            )?;
            print_backup(&backup);
        }
        "restore" => {
            require_positionals(command, &parsed.positionals, 1)?;
            let _ = dotenvy::dotenv();
            let cipher = std::env::var_os("ROUTERVIEW_MASTER_KEY_FILE")
                .map(secrets::SecretCipher::from_file)
                .transpose()?;
            let report = db::restore_database(
                &database_path,
                &std::path::PathBuf::from(&parsed.positionals[0]),
                parsed.backup_dir.as_deref(),
                cipher.as_ref(),
            )?;
            println!(
                "database={} restored_from={}",
                report.path.display(),
                report.restored_from.display()
            );
            if let Some(backup) = &report.recovery_backup {
                println!("recovery_backup={}", backup.path.display());
                println!("recovery_backup_sha256={}", backup.sha256);
            }
            if let Some(quarantine) = &report.quarantine {
                println!("quarantine={}", quarantine.directory.display());
                println!("quarantine_manifest={}", quarantine.manifest_path.display());
                for (name, checksum) in &quarantine.file_checksums {
                    println!("quarantine_file={name} sha256={checksum}");
                }
            }
        }
        "export-legacy" => {
            require_positionals(command, &parsed.positionals, 1)?;
            let export = db::export_legacy(
                &database_path,
                &std::path::PathBuf::from(&parsed.positionals[0]),
                parsed.router.as_deref(),
            )?;
            println!("legacy_export={}", export.path.display());
            println!("legacy_export_sha256={}", export.sha256);
            println!("manifest={}", export.manifest_path.display());
        }
        _ => {
            return Err(
                "usage: routerview-backend db <check|migrate|backup|restore|export-legacy> \
                 [FILE] [--path DATABASE] [--backup-dir DIRECTORY] [--router DEVICE_ID]"
                    .into(),
            )
        }
    }
    Ok(true)
}

#[derive(Debug, Default)]
struct DatabaseCliOptions {
    database_path: Option<std::path::PathBuf>,
    backup_dir: Option<std::path::PathBuf>,
    router: Option<String>,
    positionals: Vec<String>,
}

fn parse_database_cli_options(
    args: &[String],
) -> Result<DatabaseCliOptions, Box<dyn std::error::Error>> {
    let mut parsed = DatabaseCliOptions::default();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--path" => {
                index += 1;
                let value = args.get(index).ok_or("--path requires a value")?;
                if parsed.database_path.replace(value.into()).is_some() {
                    return Err("--path may only be specified once".into());
                }
            }
            "--backup-dir" => {
                index += 1;
                let value = args.get(index).ok_or("--backup-dir requires a value")?;
                if parsed.backup_dir.replace(value.into()).is_some() {
                    return Err("--backup-dir may only be specified once".into());
                }
            }
            "--router" => {
                index += 1;
                let value = args.get(index).ok_or("--router requires a value")?;
                if value.is_empty() || value.len() > 64 {
                    return Err("--router must be 1..=64 bytes".into());
                }
                if parsed.router.replace(value.clone()).is_some() {
                    return Err("--router may only be specified once".into());
                }
            }
            value if value.starts_with('-') => {
                return Err(format!("unknown database option: {value}").into());
            }
            value => parsed.positionals.push(value.to_string()),
        }
        index += 1;
    }
    Ok(parsed)
}

fn validate_database_cli_options(
    command: &str,
    parsed: &DatabaseCliOptions,
) -> Result<(), Box<dyn std::error::Error>> {
    if parsed.router.is_some() && command != "export-legacy" {
        return Err("--router is only valid with db export-legacy".into());
    }
    Ok(())
}

fn require_positionals(
    command: &str,
    positionals: &[String],
    expected: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    if positionals.len() != expected {
        return Err(format!(
            "db {command} expects {expected} file argument(s), received {}",
            positionals.len()
        )
        .into());
    }
    Ok(())
}

fn print_backup(backup: &db::BackupArtifact) {
    println!("backup={}", backup.path.display());
    println!("sha256={}", backup.sha256);
    println!("manifest={}", backup.manifest_path.display());
    println!("user_version={}", backup.user_version);
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_cli_parses_export_router_option() {
        let accepted = parse_database_cli_options(&[
            "/tmp/out.db".to_string(),
            "--router".to_string(),
            "dev-b".to_string(),
        ])
        .unwrap();
        assert_eq!(accepted.positionals, vec!["/tmp/out.db".to_string()]);
        assert_eq!(accepted.router.as_deref(), Some("dev-b"));
        assert!(validate_database_cli_options("export-legacy", &accepted).is_ok());

        let missing = parse_database_cli_options(&["--router".to_string()]).unwrap_err();
        assert_eq!(missing.to_string(), "--router requires a value");
        let empty =
            parse_database_cli_options(&["--router".to_string(), String::new()]).unwrap_err();
        assert_eq!(empty.to_string(), "--router must be 1..=64 bytes");
        let oversized =
            parse_database_cli_options(&["--router".to_string(), "d".repeat(65)]).unwrap_err();
        assert_eq!(oversized.to_string(), "--router must be 1..=64 bytes");
        let duplicate = parse_database_cli_options(&[
            "--router".to_string(),
            "dev-a".to_string(),
            "--router".to_string(),
            "dev-b".to_string(),
        ])
        .unwrap_err();
        assert_eq!(duplicate.to_string(), "--router may only be specified once");

        let rejected = parse_database_cli_options(&[
            "out.db".to_string(),
            "--router".to_string(),
            "dev-b".to_string(),
        ])
        .unwrap();
        assert_eq!(
            validate_database_cli_options("backup", &rejected)
                .unwrap_err()
                .to_string(),
            "--router is only valid with db export-legacy"
        );
    }

    #[test]
    fn setup_token_cli_loads_dotenv_before_reading_setup_port() {
        let dotenv_loaded = std::cell::Cell::new(false);
        let port = setup_token_port_from_environment_with(
            || dotenv_loaded.set(true),
            |name| {
                assert_eq!(name, "SETUP_PORT");
                assert!(dotenv_loaded.get());
                Ok("4317".to_string())
            },
        )
        .unwrap();

        assert_eq!(port, 4317);
    }

    #[test]
    fn setup_token_cli_validates_structured_response_before_printing() {
        let now = 1_000;
        let valid = auth::SetupTokenResponse {
            token: "A".repeat(43),
            expires_at: now + auth::SETUP_TOKEN_TTL_SECS as i64,
        };
        assert!(setup_token_response_is_valid(&valid, now));

        let malformed = auth::SetupTokenResponse {
            token: format!("{}!", "A".repeat(42)),
            expires_at: valid.expires_at,
        };
        assert!(!setup_token_response_is_valid(&malformed, now));
        let stale = auth::SetupTokenResponse {
            token: "B".repeat(43),
            expires_at: now,
        };
        assert!(!setup_token_response_is_valid(&stale, now));
        let implausible = auth::SetupTokenResponse {
            token: "C".repeat(43),
            expires_at: now + auth::SETUP_TOKEN_TTL_SECS as i64 + 31,
        };
        assert!(!setup_token_response_is_valid(&implausible, now));
    }

    #[tokio::test]
    async fn setup_server_failure_and_panic_request_process_shutdown() {
        let (failure_tx, failure_rx) = watch::channel(false);
        let error = supervise_setup_server(
            async { Err(std::io::Error::other("listener error")) },
            failure_tx,
        )
        .await
        .unwrap_err();
        assert!(error.contains("listener error"));
        assert!(*failure_rx.borrow());

        let (panic_tx, panic_rx) = watch::channel(false);
        let error = supervise_setup_server(
            async {
                panic!("listener panic");
                #[allow(unreachable_code)]
                Ok::<(), std::io::Error>(())
            },
            panic_tx,
        )
        .await
        .unwrap_err();
        assert_eq!(error, "setup listener panicked");
        assert!(*panic_rx.borrow());
    }

    #[tokio::test]
    async fn process_and_setup_shutdown_watchers_return_promptly() {
        let (already_tx, already_rx) = watch::channel(false);
        already_tx.send_replace(true);
        tokio::time::timeout(Duration::from_secs(1), wait_for_shutdown(already_rx))
            .await
            .unwrap();

        let (_process_tx, process_rx) = watch::channel(false);
        let (setup_tx, setup_rx) = watch::channel(false);
        let waiter = tokio::spawn(wait_for_either_shutdown(process_rx, setup_rx));
        setup_tx.send_replace(true);
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn forced_abort_waits_for_task_cleanup() {
        struct CleanupSignal(Option<tokio::sync::oneshot::Sender<()>>);

        impl Drop for CleanupSignal {
            fn drop(&mut self) {
                if let Some(sender) = self.0.take() {
                    let _ = sender.send(());
                }
            }
        }

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (cleanup_tx, cleanup_rx) = tokio::sync::oneshot::channel();
        let mut handle = tokio::spawn(async move {
            let _cleanup = CleanupSignal(Some(cleanup_tx));
            let _ = started_tx.send(());
            std::future::pending::<()>().await;
        });
        started_rx.await.unwrap();

        let error = abort_and_wait(&mut handle).await.unwrap_err();
        assert!(error.is_cancelled());
        tokio::time::timeout(Duration::from_secs(1), cleanup_rx)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn supervisor_waits_for_upgraded_websocket_tasks() {
        let tracker = Arc::new(ws::tracker::WsSessionTracker::new());
        let session = tracker.try_register().unwrap();
        tracker.stop_accepting();
        let waiter = tokio::spawn({
            let tracker = tracker.clone();
            async move { shutdown_websocket_sessions(&tracker, Duration::from_secs(1)).await }
        });

        assert!(!waiter.is_finished());
        assert!(tracker.try_register().is_none());
        drop(session);
        assert_eq!(waiter.await.unwrap(), Ok(()));
    }
}
