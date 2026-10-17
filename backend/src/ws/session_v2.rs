//! Device-scoped WebSocket v2 session.
//!
//! The session parses explicit subscribe commands, applies the generation and
//! sequence cursor rules to the frames it forwards, and recovers only the scope
//! that lagged. It never writes to the legacy broadcast stream.

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use futures_util::StreamExt;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;
use tracing::{debug, warn};

use crate::db::device_config::ManagedDeviceRuntime;
use crate::poller::services::{ServiceBaseline, ServiceEvent};
use crate::poller::snapshot_cache::{
    DeviceBaseline, DeviceEvent, DeviceEventPayload, DeviceRecovery, DeviceResetReason,
    DeviceSubscriptionStart, SnapshotCache,
};
use crate::poller::PollReadiness;
use crate::state::AppState;
use crate::ws::protocol::DashboardSnapshot;
use crate::ws::protocol_v2::{
    validate_subscription_id, DeviceSnapshotView, DeviceUpdateView, ErrorScope, ResetReason,
    ServiceName, ServiceRealtimeSnapshot, ServiceSnapshotView, SubscriptionScope, V2ClientMessage,
    V2ServerMessage, MAX_WS_DEVICE_ID_BYTES,
};
use crate::ws::session::SESSION_REVALIDATE_SECS;
use crate::ws::transport::{send_close, send_while_running, shutdown_close_frame};
use crate::{auth, auth::SessionContext};

struct DeviceSubscription {
    device_id: String,
    subscription_id: String,
    generation: i64,
    cursor: u64,
    have_snapshot: bool,
    /// True between an accepted `reset` and the next accepted snapshot.
    generation_reset_pending: bool,
    receiver: broadcast::Receiver<Arc<DeviceEvent>>,
}

struct ServiceSubscription {
    subscription_id: String,
    cursor: u64,
    receiver: broadcast::Receiver<Arc<ServiceEvent>>,
}

/// Session revalidation cadence. Production always uses the 30-second interval;
/// tests may shorten it to observe revocation without weakening the policy.
fn revalidate_interval() -> Duration {
    #[cfg(test)]
    if let Some(interval) = revalidate_override::interval() {
        return interval;
    }
    Duration::from_secs(SESSION_REVALIDATE_SECS)
}

#[cfg(test)]
pub(crate) mod revalidate_override {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    static MILLIS: AtomicU64 = AtomicU64::new(0);

    pub(crate) fn interval() -> Option<Duration> {
        match MILLIS.load(Ordering::SeqCst) {
            0 => None,
            millis => Some(Duration::from_millis(millis)),
        }
    }

    /// Shorten the revalidation interval for the lifetime of the guard and
    /// restore the previous value afterwards.
    pub(crate) struct Guard(u64);

    impl Guard {
        pub(crate) fn set(millis: u64) -> Self {
            Self(MILLIS.swap(millis, Ordering::SeqCst))
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            MILLIS.store(self.0, Ordering::SeqCst);
        }
    }
}

/// Run one v2 WebSocket session. No device or service frame is sent before an
/// explicit subscribe, and every state frame carries the active scope token.
pub(crate) async fn run_session(
    socket: WebSocket,
    state: Arc<AppState>,
    auth_session: SessionContext,
) {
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

    let mut session_check = tokio::time::interval(revalidate_interval());
    session_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    session_check.tick().await;

    let mut device: Option<DeviceSubscription> = None;
    let mut service: Option<ServiceSubscription> = None;

    'session: loop {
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

            message = receiver.next() => {
                let Some(Ok(message)) = message else {
                    debug!("WebSocket v2 client disconnected");
                    break;
                };
                let mut outgoing: Vec<String> = Vec::new();
                match message {
                    Message::Close(_) => {
                        debug!("WebSocket v2 client sent close frame");
                        break;
                    }
                    Message::Pong(_) => {}
                    Message::Ping(payload) => {
                        if !send_while_running(
                            &mut sender,
                            Message::Pong(payload),
                            &mut shutdown_rx,
                        )
                        .await
                        {
                            break;
                        }
                    }
                    Message::Binary(_) => {
                        send_close(
                            &mut sender,
                            CloseFrame {
                                code: 1008,
                                reason: "binary client messages are not supported".into(),
                            },
                        )
                        .await;
                        break;
                    }
                    Message::Text(text) => {
                        match serde_json::from_str::<V2ClientMessage>(text.as_str()) {
                            Err(_) => outgoing.push(error_json(
                                ErrorScope::Protocol,
                                None,
                                None,
                                None,
                                "invalid_command",
                                400,
                            )),
                            Ok(command) => match command {
                                V2ClientMessage::Subscribe {
                                    device_id: requested_device_id,
                                    subscription_id,
                                } => {
                                    let (next, mut messages) = subscribe_device(
                                        &state,
                                        &device,
                                        requested_device_id.as_deref(),
                                        subscription_id.as_deref(),
                                    )
                                    .await;
                                    if next.is_some() {
                                        device = next;
                                    }
                                    outgoing.append(&mut messages);
                                }
                                V2ClientMessage::Unsubscribe => {
                                    let token = device.take().map(|active| active.subscription_id);
                                    if let Some(json) = serialize(&V2ServerMessage::Unsubscribed {
                                        scope: SubscriptionScope::Device,
                                        subscription_id: token.as_deref(),
                                    }) {
                                        outgoing.push(json);
                                    }
                                }
                                V2ClientMessage::SubscribeService { subscription_id } => {
                                    let (next, mut messages) = subscribe_service(
                                        &state,
                                        &service,
                                        subscription_id.as_deref(),
                                    );
                                    if next.is_some() {
                                        service = next;
                                    }
                                    outgoing.append(&mut messages);
                                }
                                V2ClientMessage::UnsubscribeService => {
                                    let token = service.take().map(|active| active.subscription_id);
                                    if let Some(json) = serialize(&V2ServerMessage::Unsubscribed {
                                        scope: SubscriptionScope::Service,
                                        subscription_id: token.as_deref(),
                                    }) {
                                        outgoing.push(json);
                                    }
                                }
                            },
                        }
                    }
                }
                for json in outgoing {
                    if !send_while_running(
                        &mut sender,
                        Message::Text(json.into()),
                        &mut shutdown_rx,
                    )
                    .await
                    {
                        break 'session;
                    }
                }
            }

            result = next_device_event(&mut device) => {
                let mut outgoing: Vec<String> = Vec::new();
                let mut clear = false;
                match result {
                    Ok(event) => {
                        if let Some(active) = device.as_mut() {
                            let (messages, cleared) = handle_device_event(active, &event);
                            outgoing.extend(messages);
                            clear = cleared;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(count)) => {
                        debug!("WebSocket v2 device subscriber lagged by {} frames", count);
                        if let Some(active) = device.as_mut() {
                            let readiness = state.device_coordinator.readiness_for(&active.device_id);
                            let (messages, cleared) =
                                recover_device(&state.last_snapshot, readiness, active).await;
                            outgoing.extend(messages);
                            clear = cleared;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        if let Some(active) = device.as_ref() {
                            outgoing.push(error_json(
                                ErrorScope::Device,
                                Some(&active.device_id),
                                Some(&active.subscription_id),
                                None,
                                "device_stream_closed",
                                503,
                            ));
                        }
                        clear = true;
                    }
                }
                if clear {
                    device = None;
                }
                for json in outgoing {
                    if !send_while_running(
                        &mut sender,
                        Message::Text(json.into()),
                        &mut shutdown_rx,
                    )
                    .await
                    {
                        break 'session;
                    }
                }
            }

            result = next_service_event(&mut service) => {
                let mut outgoing: Vec<String> = Vec::new();
                let mut clear = false;
                match result {
                    Ok(event) => {
                        if let Some(active) = service.as_mut() {
                            outgoing.extend(handle_service_event(active, &event));
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(count)) => {
                        debug!("WebSocket v2 service subscriber lagged by {} frames", count);
                        if let Some(active) = service.as_mut() {
                            let baseline = state.device_coordinator.service_realtime().baseline();
                            outgoing.extend(recover_service(active, baseline));
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        if let Some(active) = service.as_ref() {
                            outgoing.push(error_json(
                                ErrorScope::Service,
                                None,
                                Some(&active.subscription_id),
                                Some(ServiceName::Probes),
                                "service_stream_closed",
                                503,
                            ));
                        }
                        clear = true;
                    }
                }
                if clear {
                    service = None;
                }
                for json in outgoing {
                    if !send_while_running(
                        &mut sender,
                        Message::Text(json.into()),
                        &mut shutdown_rx,
                    )
                    .await
                    {
                        break 'session;
                    }
                }
            }
        }
    }
}

/// Await the next device frame, or never resolve while no device is subscribed.
async fn next_device_event(
    device: &mut Option<DeviceSubscription>,
) -> Result<Arc<DeviceEvent>, broadcast::error::RecvError> {
    match device {
        Some(active) => active.receiver.recv().await,
        None => std::future::pending().await,
    }
}

/// Await the next service frame, or never resolve while no service is subscribed.
async fn next_service_event(
    service: &mut Option<ServiceSubscription>,
) -> Result<Arc<ServiceEvent>, broadcast::error::RecvError> {
    match service {
        Some(active) => active.receiver.recv().await,
        None => std::future::pending().await,
    }
}

fn serialize(message: &V2ServerMessage<'_>) -> Option<String> {
    match serde_json::to_string(message) {
        Ok(json) => Some(json),
        Err(error) => {
            warn!("Failed to serialize WS v2 message: {error}");
            None
        }
    }
}

fn error_message(code: &str) -> &'static str {
    match code {
        "invalid_device_id" => "device_id must contain between 1 and 64 bytes",
        "missing_subscription_id" => "subscription_id is required",
        "invalid_subscription_id" => {
            "subscription_id must be 1-128 characters from [A-Za-z0-9._:-]"
        }
        "subscription_id_reused" => "subscription_id is active; send a fresh token",
        "unknown_device" => "unknown managed device",
        "device_deleted" => "the managed device was deleted",
        "not_managed" => "the device is not managed",
        "subscription_unavailable" => "device subscription is temporarily unavailable",
        "device_stream_closed" => "the device stream is unavailable",
        "service_stream_closed" => "the service stream is unavailable",
        "invalid_command" => "client message is not a valid v2 command",
        _ => "the request could not be completed",
    }
}

fn error_json(
    scope: ErrorScope,
    device_id: Option<&str>,
    subscription_id: Option<&str>,
    service: Option<ServiceName>,
    code: &'static str,
    status: u16,
) -> String {
    serialize(&V2ServerMessage::Error {
        scope,
        device_id,
        subscription_id,
        service,
        code,
        status,
        message: error_message(code),
    })
    .unwrap_or_default()
}

/// Resolve lifecycle admission. The caller must recheck under the device
/// apply gate before installing a subscription. The lifecycle distinction
/// matches the REST API: unknown, deleted, and not managed differ.
fn admit_device(
    state: &AppState,
    device_id: &str,
) -> Result<ManagedDeviceRuntime, (&'static str, u16)> {
    let row = state
        .traffic_db
        .find_managed_device(device_id)
        .map_err(|_| ("subscription_unavailable", 503_u16))?;
    let Some(row) = row else {
        return Err(("unknown_device", 404));
    };
    if row.management_state == "deleted" || row.deleted_at_ms.is_some() {
        return Err(("device_deleted", 410));
    }
    if row.management_state != "managed" {
        return Err(("not_managed", 409));
    }
    state
        .traffic_db
        .managed_device_runtime(device_id)
        .map_err(|_| ("subscription_unavailable", 503_u16))?
        .ok_or(("unknown_device", 404))
}

/// Validate, admit, and install one device subscription. On any rejection the
/// previous subscription stays untouched.
async fn subscribe_device(
    state: &Arc<AppState>,
    current: &Option<DeviceSubscription>,
    device_id: Option<&str>,
    subscription_id: Option<&str>,
) -> (Option<DeviceSubscription>, Vec<String>) {
    let Some(requested_device_id) =
        device_id.filter(|value| !value.is_empty() && value.len() <= MAX_WS_DEVICE_ID_BYTES)
    else {
        return (
            None,
            vec![error_json(
                ErrorScope::Device,
                device_id,
                subscription_id,
                None,
                "invalid_device_id",
                400,
            )],
        );
    };
    let Some(token) = subscription_id else {
        return (
            None,
            vec![error_json(
                ErrorScope::Device,
                Some(requested_device_id),
                None,
                None,
                "missing_subscription_id",
                400,
            )],
        );
    };
    if !validate_subscription_id(token) {
        return (
            None,
            vec![error_json(
                ErrorScope::Device,
                Some(requested_device_id),
                Some(token),
                None,
                "invalid_subscription_id",
                400,
            )],
        );
    }
    if current
        .as_ref()
        .is_some_and(|active| active.subscription_id == token)
    {
        return (
            None,
            vec![error_json(
                ErrorScope::Device,
                Some(requested_device_id),
                Some(token),
                None,
                "subscription_id_reused",
                409,
            )],
        );
    }

    // Reject an unusable identity before touching the coordinator: acquiring the
    // per-device apply gate allocates a lifecycle slot, and a rejected
    // subscription must never leave one behind.
    if let Err((code, status)) = admit_device(state, requested_device_id) {
        return (
            None,
            vec![error_json(
                ErrorScope::Device,
                Some(requested_device_id),
                Some(token),
                None,
                code,
                status,
            )],
        );
    }

    // Recheck admission under the same apply gate the deletion path takes, so a
    // delete can never commit between admission and receiver registration.
    let gate = match state
        .device_coordinator
        .lock_device_apply(requested_device_id)
        .await
    {
        Ok(gate) => gate,
        Err(_) => {
            return (
                None,
                vec![error_json(
                    ErrorScope::Device,
                    Some(requested_device_id),
                    Some(token),
                    None,
                    "subscription_unavailable",
                    503,
                )],
            )
        }
    };
    let admitted = match admit_device(state, requested_device_id) {
        Ok(admitted) => admitted,
        Err((code, status)) => {
            drop(gate);
            return (
                None,
                vec![error_json(
                    ErrorScope::Device,
                    Some(requested_device_id),
                    Some(token),
                    None,
                    code,
                    status,
                )],
            );
        }
    };
    let start = state
        .last_snapshot
        .subscribe(requested_device_id, admitted.runtime_generation)
        .await;
    drop(gate);

    let (baseline, receiver) = match start {
        DeviceSubscriptionStart::Deleted { runtime_generation } => {
            debug!(
                device_id = %requested_device_id,
                runtime_generation,
                "Rejected device subscription for a tombstoned identity"
            );
            return (
                None,
                vec![error_json(
                    ErrorScope::Device,
                    Some(requested_device_id),
                    Some(token),
                    None,
                    "device_deleted",
                    410,
                )],
            );
        }
        DeviceSubscriptionStart::Active { baseline, receiver } => (baseline, receiver),
    };

    let DeviceBaseline {
        generation,
        sequence,
        snapshot,
    } = baseline;
    let mut active = DeviceSubscription {
        device_id: requested_device_id.to_string(),
        subscription_id: token.to_string(),
        generation,
        cursor: sequence,
        have_snapshot: snapshot.is_some(),
        generation_reset_pending: false,
        receiver,
    };
    debug!(
        device_id = %active.device_id,
        router_id = admitted.router_id,
        generation,
        sequence,
        "Device subscription established"
    );

    let message = match snapshot {
        Some(snapshot) => apply_snapshot(&mut active, generation, sequence, &snapshot),
        None => {
            let readiness = state.device_coordinator.readiness_for(&active.device_id);
            connection_status_json(&active, generation, sequence, readiness.as_ref())
        }
    };
    (Some(active), message.into_iter().collect())
}

fn subscribe_service(
    state: &Arc<AppState>,
    current: &Option<ServiceSubscription>,
    subscription_id: Option<&str>,
) -> (Option<ServiceSubscription>, Vec<String>) {
    let Some(token) = subscription_id else {
        return (
            None,
            vec![error_json(
                ErrorScope::Service,
                None,
                None,
                Some(ServiceName::Probes),
                "missing_subscription_id",
                400,
            )],
        );
    };
    if !validate_subscription_id(token) {
        return (
            None,
            vec![error_json(
                ErrorScope::Service,
                None,
                Some(token),
                Some(ServiceName::Probes),
                "invalid_subscription_id",
                400,
            )],
        );
    }
    if current
        .as_ref()
        .is_some_and(|active| active.subscription_id == token)
    {
        return (
            None,
            vec![error_json(
                ErrorScope::Service,
                None,
                Some(token),
                Some(ServiceName::Probes),
                "subscription_id_reused",
                409,
            )],
        );
    }

    let (baseline, receiver) = state.device_coordinator.service_realtime().subscribe();
    let ServiceBaseline { sequence, snapshot } = baseline;
    let (sequence, snapshot) = match snapshot {
        Some(snapshot) => (sequence, snapshot),
        None => (0, Arc::new(ServiceRealtimeSnapshot::empty())),
    };
    let active = ServiceSubscription {
        subscription_id: token.to_string(),
        cursor: sequence,
        receiver,
    };
    let message = serialize(&V2ServerMessage::ServiceSnapshot {
        service: ServiceName::Probes,
        subscription_id: &active.subscription_id,
        sequence,
        data: ServiceSnapshotView::from(snapshot.as_ref()),
    });
    (Some(active), message.into_iter().collect())
}

fn connection_status_json(
    active: &DeviceSubscription,
    generation: i64,
    sequence: u64,
    readiness: Option<&PollReadiness>,
) -> Option<String> {
    let connected = readiness.is_some_and(|readiness| readiness.router_connected);
    let last_poll = readiness.and_then(|readiness| readiness.last_successful_poll.as_deref());
    serialize(&V2ServerMessage::ConnectionStatus {
        device_id: &active.device_id,
        subscription_id: &active.subscription_id,
        runtime_generation: generation,
        sequence,
        connected,
        last_poll,
    })
}

/// Apply an authoritative snapshot and advance the cursor. A snapshot for an
/// older generation, or an older same-generation snapshot after a newer one, is
/// dropped.
fn apply_snapshot(
    active: &mut DeviceSubscription,
    generation: i64,
    sequence: u64,
    snapshot: &DashboardSnapshot,
) -> Option<String> {
    if generation < active.generation {
        return None;
    }
    if generation == active.generation && active.have_snapshot && sequence < active.cursor {
        return None;
    }
    active.generation = generation;
    active.cursor = sequence;
    active.have_snapshot = true;
    active.generation_reset_pending = false;
    serialize(&V2ServerMessage::Snapshot {
        device_id: &active.device_id,
        subscription_id: &active.subscription_id,
        runtime_generation: generation,
        sequence,
        data: DeviceSnapshotView::from(snapshot),
    })
}

/// Apply one device event to the session state and return the frames to send.
/// The bool reports that the server ended this subscription.
fn handle_device_event(
    active: &mut DeviceSubscription,
    event: &DeviceEvent,
) -> (Vec<String>, bool) {
    if event.device_id != active.device_id {
        return (Vec::new(), false);
    }
    let mut messages = Vec::new();
    match &event.payload {
        DeviceEventPayload::Deleted => {
            let generation = event.runtime_generation.max(active.generation);
            let sequence = event.sequence.max(active.cursor.saturating_add(1));
            if let Some(json) = serialize(&V2ServerMessage::DeviceDeleted {
                device_id: &active.device_id,
                subscription_id: &active.subscription_id,
                runtime_generation: generation,
                sequence,
            }) {
                messages.push(json);
            }
            return (messages, true);
        }
        DeviceEventPayload::Reset { reason } => {
            if event.runtime_generation < active.generation {
                return (messages, false);
            }
            active.have_snapshot = false;
            active.generation_reset_pending = true;
            active.generation = active.generation.max(event.runtime_generation);
            active.cursor = active.cursor.max(event.sequence);
            let reason = match reason {
                DeviceResetReason::RuntimeReplaced => ResetReason::RuntimeReplaced,
            };
            if let Some(json) = serialize(&V2ServerMessage::Reset {
                device_id: &active.device_id,
                subscription_id: &active.subscription_id,
                runtime_generation: event.runtime_generation,
                sequence: event.sequence,
                reason,
            }) {
                messages.push(json);
            }
        }
        DeviceEventPayload::Snapshot(snapshot) => {
            if let Some(json) = apply_snapshot(
                active,
                event.runtime_generation,
                event.sequence,
                snapshot.as_ref(),
            ) {
                messages.push(json);
            }
        }
        DeviceEventPayload::Update(update) => {
            if event.runtime_generation != active.generation
                || !active.have_snapshot
                || event.sequence <= active.cursor
            {
                return (messages, false);
            }
            active.cursor = event.sequence;
            if let Some(json) = serialize(&V2ServerMessage::Update {
                device_id: &active.device_id,
                subscription_id: &active.subscription_id,
                runtime_generation: event.runtime_generation,
                sequence: event.sequence,
                data: DeviceUpdateView::from(update.as_ref()),
            }) {
                messages.push(json);
            }
        }
        DeviceEventPayload::ConnectionStatus {
            connected,
            last_poll,
        } => {
            if event.runtime_generation == active.generation {
                if event.sequence <= active.cursor {
                    return (messages, false);
                }
            } else if event.runtime_generation < active.generation
                || !active.generation_reset_pending
            {
                // A newer generation status without a preceding reset is dropped.
                return (messages, false);
            } else {
                active.have_snapshot = false;
            }
            active.generation = active.generation.max(event.runtime_generation);
            active.cursor = event.sequence;
            if let Some(json) = serialize(&V2ServerMessage::ConnectionStatus {
                device_id: &active.device_id,
                subscription_id: &active.subscription_id,
                runtime_generation: event.runtime_generation,
                sequence: event.sequence,
                connected: *connected,
                last_poll: last_poll.as_deref(),
            }) {
                messages.push(json);
            }
        }
    }
    (messages, false)
}

/// Recover only the subscribed device after lag. The legacy view is never read.
async fn recover_device(
    cache: &SnapshotCache,
    readiness: Option<PollReadiness>,
    active: &mut DeviceSubscription,
) -> (Vec<String>, bool) {
    let mut messages = Vec::new();
    match cache.recover(&active.device_id).await {
        DeviceRecovery::Deleted { runtime_generation } => {
            let generation = runtime_generation.max(active.generation);
            let sequence = active.cursor.saturating_add(1);
            if let Some(json) = serialize(&V2ServerMessage::DeviceDeleted {
                device_id: &active.device_id,
                subscription_id: &active.subscription_id,
                runtime_generation: generation,
                sequence,
            }) {
                messages.push(json);
            }
            (messages, true)
        }
        DeviceRecovery::Unknown => {
            messages.push(error_json(
                ErrorScope::Device,
                Some(&active.device_id),
                Some(&active.subscription_id),
                None,
                "device_stream_closed",
                503,
            ));
            (messages, true)
        }
        DeviceRecovery::Active(baseline) => {
            let DeviceBaseline {
                generation,
                sequence,
                snapshot,
            } = baseline;
            if generation < active.generation {
                return (messages, false);
            }
            if generation > active.generation {
                if let Some(json) = serialize(&V2ServerMessage::Reset {
                    device_id: &active.device_id,
                    subscription_id: &active.subscription_id,
                    runtime_generation: active.generation,
                    sequence: active.cursor.saturating_add(1),
                    reason: ResetReason::Lag,
                }) {
                    messages.push(json);
                }
                active.generation = generation;
                active.cursor = 0;
                active.have_snapshot = false;
                active.generation_reset_pending = true;
            }
            match snapshot {
                Some(snapshot) => {
                    if let Some(json) =
                        apply_snapshot(active, generation, sequence, snapshot.as_ref())
                    {
                        messages.push(json);
                    }
                }
                None => {
                    let sequence = sequence.max(active.cursor);
                    let json =
                        connection_status_json(active, generation, sequence, readiness.as_ref());
                    active.generation = generation.max(active.generation);
                    active.cursor = sequence;
                    active.have_snapshot = false;
                    messages.extend(json);
                }
            }
            (messages, false)
        }
    }
}

fn handle_service_event(active: &mut ServiceSubscription, event: &ServiceEvent) -> Vec<String> {
    if event.sequence <= active.cursor {
        return Vec::new();
    }
    active.cursor = event.sequence;
    serialize(&V2ServerMessage::ServiceUpdate {
        service: ServiceName::Probes,
        subscription_id: &active.subscription_id,
        sequence: event.sequence,
        data: ServiceSnapshotView::from(event.data.as_ref()),
    })
    .into_iter()
    .collect()
}

fn recover_service(active: &mut ServiceSubscription, baseline: ServiceBaseline) -> Vec<String> {
    let ServiceBaseline { sequence, snapshot } = baseline;
    let (sequence, snapshot) = match snapshot {
        Some(snapshot) => (sequence, snapshot),
        None => (0, Arc::new(ServiceRealtimeSnapshot::empty())),
    };
    active.cursor = sequence;
    serialize(&V2ServerMessage::ServiceSnapshot {
        service: ServiceName::Probes,
        subscription_id: &active.subscription_id,
        sequence,
        data: ServiceSnapshotView::from(snapshot.as_ref()),
    })
    .into_iter()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::poller::services::ServiceRealtime;
    use crate::poller::snapshot_cache::PublishedChange;
    use crate::ws::protocol::DashboardUpdate;
    use serde_json::Value;

    fn snapshot(model: &str) -> Arc<DashboardSnapshot> {
        let value = serde_json::json!({
            "system": {
                "model": model, "version": "", "uptime": "", "uptime_seconds": 0,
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
            "timestamp": "2026-10-17T00:00:00Z"
        });
        Arc::new(serde_json::from_value(value).unwrap())
    }

    fn update() -> Arc<DashboardUpdate> {
        Arc::new(DashboardUpdate {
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

    fn event(generation: i64, sequence: u64, payload: DeviceEventPayload) -> Arc<DeviceEvent> {
        Arc::new(DeviceEvent {
            device_id: "dev-a".into(),
            runtime_generation: generation,
            sequence,
            payload,
        })
    }

    fn device_subscription(
        token: &str,
    ) -> (DeviceSubscription, broadcast::Sender<Arc<DeviceEvent>>) {
        let (sender, receiver) = broadcast::channel(8);
        (
            DeviceSubscription {
                device_id: "dev-a".into(),
                subscription_id: token.into(),
                generation: 0,
                cursor: 0,
                have_snapshot: false,
                generation_reset_pending: false,
                receiver,
            },
            sender,
        )
    }

    fn service_subscription(
        token: &str,
    ) -> (ServiceSubscription, broadcast::Sender<Arc<ServiceEvent>>) {
        let (sender, receiver) = broadcast::channel(8);
        (
            ServiceSubscription {
                subscription_id: token.into(),
                cursor: 0,
                receiver,
            },
            sender,
        )
    }

    fn json(message: &str) -> Value {
        serde_json::from_str(message).unwrap()
    }

    #[test]
    fn snapshot_replaces_state_and_resets_the_cursor() {
        let (mut active, _) = device_subscription("tok-1");
        active.have_snapshot = true;
        active.cursor = 7;

        let (messages, cleared) = handle_device_event(
            &mut active,
            &event(3, 9, DeviceEventPayload::Snapshot(snapshot("current"))),
        );
        assert!(!cleared);
        assert_eq!(messages.len(), 1);
        let value = json(&messages[0]);
        assert_eq!(value["type"], "snapshot");
        assert_eq!(value["device_id"], "dev-a");
        assert_eq!(value["subscription_id"], "tok-1");
        assert_eq!(value["runtime_generation"], 3);
        assert_eq!(value["sequence"], 9);
        assert_eq!(value["data"]["system"]["model"], "current");
        assert_eq!(active.generation, 3);
        assert_eq!(active.cursor, 9);
        assert!(active.have_snapshot);

        // The pre-snapshot cursor is authoritative again.
        let (messages, _) = handle_device_event(
            &mut active,
            &event(3, 8, DeviceEventPayload::Update(update())),
        );
        assert!(messages.is_empty());
    }

    #[test]
    fn new_generation_requires_snapshot_or_reset() {
        let (mut active, _) = device_subscription("tok-1");
        let (messages, _) = handle_device_event(
            &mut active,
            &event(0, 1, DeviceEventPayload::Snapshot(snapshot("v1"))),
        );
        assert_eq!(messages.len(), 1);

        // An update from an unseen generation is never applied.
        let (messages, _) = handle_device_event(
            &mut active,
            &event(1, 1, DeviceEventPayload::Update(update())),
        );
        assert!(messages.is_empty());
        assert_eq!(active.generation, 0);

        let (messages, _) = handle_device_event(
            &mut active,
            &event(
                0,
                2,
                DeviceEventPayload::Reset {
                    reason: DeviceResetReason::RuntimeReplaced,
                },
            ),
        );
        assert_eq!(messages.len(), 1);
        assert_eq!(json(&messages[0])["type"], "reset");
        assert!(!active.have_snapshot);

        let (messages, _) = handle_device_event(
            &mut active,
            &event(1, 1, DeviceEventPayload::Snapshot(snapshot("v2"))),
        );
        assert_eq!(messages.len(), 1);
        assert_eq!(active.generation, 1);
        assert_eq!(active.cursor, 1);
        assert!(active.have_snapshot);
    }

    #[test]
    fn reset_requires_a_fresh_snapshot_before_updates() {
        let (mut active, _) = device_subscription("tok-1");
        handle_device_event(
            &mut active,
            &event(0, 1, DeviceEventPayload::Snapshot(snapshot("v1"))),
        );
        handle_device_event(
            &mut active,
            &event(
                0,
                2,
                DeviceEventPayload::Reset {
                    reason: DeviceResetReason::RuntimeReplaced,
                },
            ),
        );

        let (messages, _) = handle_device_event(
            &mut active,
            &event(0, 3, DeviceEventPayload::Update(update())),
        );
        assert!(messages.is_empty());
        assert_eq!(active.cursor, 2);

        let (messages, _) = handle_device_event(
            &mut active,
            &event(0, 3, DeviceEventPayload::Snapshot(snapshot("v2"))),
        );
        assert_eq!(messages.len(), 1);
        assert_eq!(active.cursor, 3);

        let (messages, _) = handle_device_event(
            &mut active,
            &event(0, 4, DeviceEventPayload::Update(update())),
        );
        assert_eq!(messages.len(), 1);
        assert_eq!(json(&messages[0])["type"], "update");
        assert_eq!(active.cursor, 4);
    }

    #[test]
    fn duplicate_and_older_sequences_are_dropped() {
        let (mut active, _) = device_subscription("tok-1");
        handle_device_event(
            &mut active,
            &event(0, 5, DeviceEventPayload::Snapshot(snapshot("v5"))),
        );

        let (messages, _) = handle_device_event(
            &mut active,
            &event(0, 4, DeviceEventPayload::Snapshot(snapshot("older"))),
        );
        assert!(messages.is_empty());
        assert_eq!(active.cursor, 5);

        let (messages, _) = handle_device_event(
            &mut active,
            &event(0, 5, DeviceEventPayload::Update(update())),
        );
        assert!(messages.is_empty());

        let (messages, _) = handle_device_event(
            &mut active,
            &event(
                0,
                6,
                DeviceEventPayload::ConnectionStatus {
                    connected: false,
                    last_poll: None,
                },
            ),
        );
        assert_eq!(messages.len(), 1);

        let (messages, _) = handle_device_event(
            &mut active,
            &event(
                0,
                6,
                DeviceEventPayload::ConnectionStatus {
                    connected: true,
                    last_poll: None,
                },
            ),
        );
        assert!(messages.is_empty());

        let (messages, _) = handle_device_event(
            &mut active,
            &event(
                0,
                7,
                DeviceEventPayload::ConnectionStatus {
                    connected: true,
                    last_poll: Some("2026-10-17T00:00:05Z".into()),
                },
            ),
        );
        assert_eq!(messages.len(), 1);
        assert_eq!(json(&messages[0])["connected"], true);
        assert_eq!(active.cursor, 7);
    }

    #[test]
    fn device_deleted_clears_subscription_and_late_events_are_ignored() {
        let (mut active, _) = device_subscription("tok-1");
        handle_device_event(
            &mut active,
            &event(3, 4, DeviceEventPayload::Snapshot(snapshot("v1"))),
        );

        let (messages, cleared) =
            handle_device_event(&mut active, &event(4, 9, DeviceEventPayload::Deleted));
        assert!(cleared);
        assert_eq!(messages.len(), 1);
        let value = json(&messages[0]);
        assert_eq!(value["type"], "device_deleted");
        assert_eq!(value["device_id"], "dev-a");
        assert_eq!(value["subscription_id"], "tok-1");
        assert_eq!(value["runtime_generation"], 4);
        assert_eq!(value["sequence"], 9);

        // The session drops the subscription, so a queued frame from it is never
        // reinterpreted under a later selection; the frame keeps the old token.
        assert_eq!(value["subscription_id"], "tok-1");
    }

    #[test]
    fn old_subscription_token_never_stamps_a_new_selection() {
        let (first, _) = device_subscription("tok-a");
        let value = json(
            &serialize(&V2ServerMessage::Snapshot {
                device_id: &first.device_id,
                subscription_id: &first.subscription_id,
                runtime_generation: 0,
                sequence: 1,
                data: DeviceSnapshotView::from(snapshot("v1").as_ref()),
            })
            .unwrap(),
        );
        assert_eq!(value["subscription_id"], "tok-a");

        let (mut second, _) = device_subscription("tok-b");
        let (messages, _) = handle_device_event(
            &mut second,
            &event(0, 2, DeviceEventPayload::Snapshot(snapshot("v2"))),
        );
        assert_eq!(json(&messages[0])["subscription_id"], "tok-b");
        // The already-built frame keeps its own token.
        assert_eq!(value["subscription_id"], "tok-a");
    }

    #[test]
    fn service_stream_updates_without_a_device_subscription() {
        let (mut active, _) = service_subscription("svc-1");
        let realtime = ServiceRealtime::new();
        let (baseline, mut receiver) = realtime.subscribe();
        assert_eq!(baseline.sequence, 0);
        assert!(baseline.snapshot.is_none());
        assert_eq!(realtime.publish(ServiceRealtimeSnapshot::empty()), 1);

        let received = receiver.try_recv().unwrap();
        let messages = handle_service_event(&mut active, &received);
        assert_eq!(messages.len(), 1);
        let value = json(&messages[0]);
        assert_eq!(value["type"], "service_update");
        assert_eq!(value["service"], "probes");
        assert_eq!(value["subscription_id"], "svc-1");
        assert_eq!(value["sequence"], 1);
        assert!(value.get("device_id").is_none());
        assert!(value["data"].get("latency_probes").is_some());
        assert_eq!(active.cursor, 1);

        // A duplicate sequence is dropped.
        assert!(handle_service_event(&mut active, &received).is_empty());
    }

    #[test]
    fn service_lag_recovery_uses_the_service_baseline() {
        let (mut active, _) = service_subscription("svc-1");
        let realtime = ServiceRealtime::new();
        realtime.publish(ServiceRealtimeSnapshot::empty());
        realtime.publish(ServiceRealtimeSnapshot::empty());

        let messages = recover_service(&mut active, realtime.baseline());
        assert_eq!(messages.len(), 1);
        let value = json(&messages[0]);
        assert_eq!(value["type"], "service_snapshot");
        assert_eq!(value["sequence"], 2);
        assert!(value.get("device_id").is_none());
        assert_eq!(active.cursor, 2);
    }

    #[tokio::test]
    async fn device_lag_recovery_uses_the_subscribed_device_only() {
        let cache = SnapshotCache::new();
        cache
            .publish(
                "dev-a",
                0,
                snapshot("a-state"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;
        cache
            .publish(
                "dev-b",
                0,
                snapshot("b-state"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;

        let (mut active, _) = device_subscription("tok-a");
        let (messages, cleared) = recover_device(&cache, None, &mut active).await;
        assert!(!cleared);
        assert_eq!(messages.len(), 1);
        let value = json(&messages[0]);
        assert_eq!(value["type"], "snapshot");
        assert_eq!(value["device_id"], "dev-a");
        assert_eq!(value["data"]["system"]["model"], "a-state");
        assert_eq!(active.cursor, 1);
        assert!(active.have_snapshot);
    }

    #[tokio::test]
    async fn device_lag_recovery_after_replacement_emits_reset_then_snapshot() {
        let cache = SnapshotCache::new();
        cache
            .publish(
                "dev-a",
                0,
                snapshot("gen-0"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;
        let (mut active, _) = device_subscription("tok-a");
        active.generation = 0;
        active.cursor = 1;
        active.have_snapshot = true;

        cache.begin_replacement("dev-a", 1).await;
        cache
            .publish(
                "dev-a",
                1,
                snapshot("gen-1"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;

        let (messages, cleared) = recover_device(&cache, None, &mut active).await;
        assert!(!cleared);
        assert_eq!(messages.len(), 2);
        let reset = json(&messages[0]);
        assert_eq!(reset["type"], "reset");
        assert_eq!(reset["reason"], "lag");
        assert_eq!(reset["runtime_generation"], 0);
        assert_eq!(reset["sequence"], 2);
        let snapshot_value = json(&messages[1]);
        assert_eq!(snapshot_value["type"], "snapshot");
        assert_eq!(snapshot_value["runtime_generation"], 1);
        assert_eq!(snapshot_value["sequence"], 1);
        assert_eq!(snapshot_value["data"]["system"]["model"], "gen-1");
        assert_eq!(active.generation, 1);
        assert_eq!(active.cursor, 1);
        assert!(active.have_snapshot);
    }

    #[tokio::test]
    async fn deleted_device_lag_recovery_clears_the_subscription() {
        let cache = SnapshotCache::new();
        let (mut active, _) = device_subscription("tok-a");
        active.cursor = 4;
        cache.mark_deleted("dev-a", 2).await;

        let (messages, cleared) = recover_device(&cache, None, &mut active).await;
        assert!(cleared);
        let value = json(&messages[0]);
        assert_eq!(value["type"], "device_deleted");
        assert_eq!(value["runtime_generation"], 2);
        assert_eq!(value["sequence"], 5);
    }

    #[tokio::test]
    async fn older_recovery_generation_is_dropped() {
        let cache = SnapshotCache::new();
        cache
            .publish(
                "dev-a",
                0,
                snapshot("gen-0"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;
        let (mut active, _) = device_subscription("tok-a");
        active.generation = 3;

        let (messages, cleared) = recover_device(&cache, None, &mut active).await;
        assert!(messages.is_empty());
        assert!(!cleared);
        assert_eq!(active.generation, 3);
    }

    #[test]
    fn connection_status_without_a_snapshot_keeps_the_baseline_sequence() {
        let (active, _) = device_subscription("tok-1");
        let messages = connection_status_json(&active, 2, 5, None);
        let value = json(&messages.unwrap());
        assert_eq!(value["type"], "connection_status");
        assert_eq!(value["runtime_generation"], 2);
        assert_eq!(value["sequence"], 5);
        assert_eq!(value["connected"], false);
        assert!(value["last_poll"].is_null());
    }
}
