use axum::{
    extract::{ws::WebSocket, ConnectInfo, State, WebSocketUpgrade},
    http::HeaderMap,
    response::{IntoResponse, Response},
    Extension,
};
use std::{net::SocketAddr, sync::Arc};
use tracing::{debug, info};

use crate::auth::SessionContext;
use crate::error::AppError;
use crate::state::AppState;
use crate::ws::limits::WsConnectionPermit;
use crate::ws::session;
use crate::ws::session_v2;
use crate::ws::tracker::WsSessionGuard;

const MAX_CLIENT_FRAME_BYTES: usize = 4 * 1024;
const MAX_CLIENT_MESSAGE_BYTES: usize = 4 * 1024;

/// Which session implementation a completed upgrade runs.
#[derive(Clone, Copy)]
enum WsProtocol {
    /// Unscoped single-device compatibility stream.
    Legacy,
    /// Device-scoped subscription stream.
    V2,
}

impl WsProtocol {
    fn name(self) -> &'static str {
        match self {
            WsProtocol::Legacy => "/ws",
            WsProtocol::V2 => "/ws/v2",
        }
    }
}

/// Axum handler for legacy WebSocket upgrade requests.
///
/// Upgrades the connection and spawns a per-client session task.
pub async fn ws_upgrade(
    State(state): State<Arc<AppState>>,
    Extension(auth_session): Extension<SessionContext>,
    ConnectInfo(connection): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    upgrade(
        state,
        auth_session,
        connection,
        headers,
        ws,
        WsProtocol::Legacy,
    )
    .await
}

/// Axum handler for device-scoped WebSocket v2 upgrade requests. It shares the
/// connection permit, session tracker, and frame bounds with the legacy stream.
pub async fn ws_v2_upgrade(
    State(state): State<Arc<AppState>>,
    Extension(auth_session): Extension<SessionContext>,
    ConnectInfo(connection): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    upgrade(state, auth_session, connection, headers, ws, WsProtocol::V2).await
}

async fn upgrade(
    state: Arc<AppState>,
    auth_session: SessionContext,
    connection: SocketAddr,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
    protocol: WsProtocol,
) -> Result<Response, AppError> {
    debug!("WebSocket upgrade request received ({})", protocol.name());
    let source = state.auth_security.client_ip(connection.ip(), &headers)?;
    let permit = state
        .ws_connections
        .try_acquire(&auth_session.id, source)
        .map_err(|limit| {
            debug!(?limit, "WebSocket connection limit reached");
            AppError::RateLimited {
                retry_after_secs: 1,
            }
        })?;
    let session_guard =
        state
            .ws_sessions
            .try_register()
            .ok_or_else(|| AppError::InvalidRequest {
                status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
                code: "server_shutting_down",
                message: "Server is shutting down".to_string(),
            })?;
    Ok(ws
        .max_frame_size(MAX_CLIENT_FRAME_BYTES)
        .max_message_size(MAX_CLIENT_MESSAGE_BYTES)
        .on_upgrade(move |socket| {
            handle_ws_connection(socket, state, auth_session, permit, session_guard, protocol)
        })
        .into_response())
}

/// Called after the WebSocket upgrade is complete.
async fn handle_ws_connection(
    socket: WebSocket,
    state: Arc<AppState>,
    auth_session: SessionContext,
    permit: WsConnectionPermit,
    _session_guard: WsSessionGuard,
    protocol: WsProtocol,
) {
    let conn_count = state.ws_connections.total();
    info!(
        stream = protocol.name(),
        "WebSocket client connected (total: {conn_count})"
    );

    match protocol {
        WsProtocol::Legacy => session::run_session(socket, state.clone(), auth_session).await,
        WsProtocol::V2 => session_v2::run_session(socket, state.clone(), auth_session).await,
    }

    drop(permit);
    let conn_count = state.ws_connections.total();
    info!(
        stream = protocol.name(),
        "WebSocket client disconnected (total: {conn_count})"
    );
}
