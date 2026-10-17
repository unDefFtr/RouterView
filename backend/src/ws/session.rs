use axum::extract::ws::{CloseFrame, Message, WebSocket};
use futures_util::StreamExt;
use std::sync::Arc;
use tokio::sync::{broadcast, watch};
use tracing::{debug, warn};

use crate::poller::snapshot_cache::SnapshotCache;
use crate::state::AppState;
use crate::ws::protocol::{DashboardSnapshot, ServerMessage};
use crate::ws::transport::{
    is_client_data_message, send_close, send_while_running, shutdown_close_frame,
    wait_for_session_shutdown,
};
use crate::{auth, auth::SessionContext};

pub(crate) const SESSION_REVALIDATE_SECS: u64 = 30;

enum SnapshotRead {
    Ready(Option<Arc<DashboardSnapshot>>),
    Shutdown,
}

/// Run a single legacy WebSocket client session.
///
/// Subscribes to the legacy broadcast channel and streams messages to the client.
/// The session ends when the client disconnects or the broadcast channel is closed.
pub async fn run_session(socket: WebSocket, state: Arc<AppState>, auth_session: SessionContext) {
    let (mut sender, mut receiver) = socket.split();
    let mut shutdown_rx = state.shutdown_tx.subscribe();

    if *shutdown_rx.borrow() {
        send_close(&mut sender, shutdown_close_frame()).await;
        return;
    }

    if !auth::revalidate_session(&state, &auth_session).unwrap_or(false) {
        send_close(
            &mut sender,
            CloseFrame {
                code: 1008,
                reason: "session expired".into(),
            },
        )
        .await;
        return;
    }

    // Subscribe to the broadcast channel
    let mut broadcast_rx = state.broadcast_tx.subscribe();
    let mut session_check =
        tokio::time::interval(std::time::Duration::from_secs(SESSION_REVALIDATE_SECS));
    session_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    session_check.tick().await;

    // ── Send cached snapshot immediately so the client has full state ──
    let initial_snapshot =
        match read_snapshot_or_shutdown(&state.last_snapshot, &mut shutdown_rx).await {
            SnapshotRead::Ready(snapshot) => snapshot,
            SnapshotRead::Shutdown => {
                send_close(&mut sender, shutdown_close_frame()).await;
                return;
            }
        };
    if let Some(snapshot) = initial_snapshot {
        let msg = ServerMessage::Snapshot {
            data: (*snapshot).clone(),
        };
        if let Ok(json) = serde_json::to_string(&msg) {
            debug!("Sent cached snapshot to new client ({} bytes)", json.len());
            if !send_while_running(&mut sender, Message::Text(json.into()), &mut shutdown_rx).await
            {
                return;
            }
        }
    } else {
        // No snapshot yet — at least tell the client the state
        let connected_msg = ServerMessage::ConnectionStatus {
            connected: false,
            last_poll: None,
        };
        if let Ok(json) = serde_json::to_string(&connected_msg) {
            if !send_while_running(&mut sender, Message::Text(json.into()), &mut shutdown_rx).await
            {
                return;
            }
        }
    }

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    send_close(&mut sender, shutdown_close_frame()).await;
                    break;
                }
            }

            _ = session_check.tick() => {
                if !auth::revalidate_session(&state, &auth_session).unwrap_or(false) {
                    send_close(
                        &mut sender,
                        CloseFrame {
                            code: 1008,
                            reason: "session expired or revoked".into(),
                        },
                    )
                    .await;
                    break;
                }
            }

            // Incoming broadcast messages from the poll engine
            result = broadcast_rx.recv() => {
                match result {
                    Ok(msg_arc) => {
                        let msg: &ServerMessage = &msg_arc;
                        match serde_json::to_string(msg) {
                            Ok(json) => {
                                if !send_while_running(
                                    &mut sender,
                                    Message::Text(json.into()),
                                    &mut shutdown_rx,
                                )
                                .await
                                {
                                    break;
                                }
                            }
                            Err(e) => {
                                warn!("Failed to serialize WS message: {e}");
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        debug!("WS client lagged by {} messages", n);
                        // Request a fresh snapshot via the cached one
                        let snapshot = match read_snapshot_or_shutdown(
                            &state.last_snapshot,
                            &mut shutdown_rx,
                        )
                        .await
                        {
                            SnapshotRead::Ready(snapshot) => snapshot,
                            SnapshotRead::Shutdown => {
                                send_close(&mut sender, shutdown_close_frame()).await;
                                break;
                            }
                        };
                        if let Some(snapshot) = snapshot {
                            let msg = ServerMessage::Snapshot {
                                data: (*snapshot).clone(),
                            };
                            if let Ok(json) = serde_json::to_string(&msg) {
                                if !send_while_running(
                                    &mut sender,
                                    Message::Text(json.into()),
                                    &mut shutdown_rx,
                                )
                                .await
                                {
                                    break;
                                }
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        debug!("Broadcast channel closed");
                        break;
                    }
                }
            }

            // Client messages / disconnection
            msg = receiver.next() => {
                match msg {
                    Some(Ok(Message::Close(_))) | None => {
                        debug!("Client sent close frame");
                        break;
                    }
                    Some(Ok(Message::Ping(data))) => {
                        // Respond to pings
                        if !send_while_running(
                            &mut sender,
                            Message::Pong(data),
                            &mut shutdown_rx,
                        )
                        .await
                        {
                            break;
                        }
                    }
                    Some(Ok(message)) if is_client_data_message(&message) => {
                        send_close(
                            &mut sender,
                            CloseFrame {
                                code: 1008,
                                reason: "client data messages are not supported".into(),
                            },
                        )
                        .await;
                        break;
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(_)) => {}
                    Some(Err(e)) => {
                        debug!("WebSocket error: {e}");
                        break;
                    }
                }
            }
        }
    }
}

/// Reuse the transport send-attempt policy for the initial snapshot read: a
/// shutdown during a lock wait must not be reported as an empty dashboard.
async fn read_snapshot_or_shutdown(
    snapshots: &SnapshotCache,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> SnapshotRead {
    if *shutdown_rx.borrow() {
        return SnapshotRead::Shutdown;
    }

    tokio::select! {
        biased;
        _ = wait_for_session_shutdown(shutdown_rx) => SnapshotRead::Shutdown,
        snapshot = snapshots.read_legacy() => SnapshotRead::Ready(snapshot),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn initial_snapshot_lock_wait_is_cancelled_by_shutdown() {
        let snapshots = SnapshotCache::new();
        let write_guard = snapshots.write_guard().await;
        let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
        let waiter = tokio::spawn({
            let snapshots = snapshots.clone();
            async move { read_snapshot_or_shutdown(&snapshots, &mut shutdown_rx).await }
        });
        tokio::task::yield_now().await;

        shutdown_tx.send_replace(true);
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(result, SnapshotRead::Shutdown));
        drop(write_guard);
    }
}
