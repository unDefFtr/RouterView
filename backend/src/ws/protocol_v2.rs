//! Device-scoped WebSocket v2 wire protocol.
//!
//! Frames are single JSON objects carried in WebSocket text frames. Client
//! commands select one device or the one host-level service stream; every server
//! state frame carries the subscription token and the generation/sequence the
//! client must use for its cursor rules.
//!
//! Server messages borrow from the shared snapshot/update/service payloads, so a
//! fan-out to many subscribers never clones a large payload.

use serde::{Deserialize, Serialize};

use crate::ws::protocol::{
    DashboardSnapshot, DashboardUpdate, GatewayInfo, InterfaceStatus, InterfaceSummary, IspInfo,
    IspStability, LatencyProbe, SystemInfo, TrafficPoint, TrafficSnapshot, WanEntry, WanIspInfo,
    WifiInfo,
};

pub(crate) const MAX_SUBSCRIPTION_ID_BYTES: usize = 128;
pub(crate) const MAX_WS_DEVICE_ID_BYTES: usize = 64;

/// A subscription token is a client-chosen, non-secret correlation id.
/// It is bounded and restricted to characters that need no escaping in logs.
pub(crate) fn validate_subscription_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_SUBSCRIPTION_ID_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}

/// One parsed client command. Missing fields stay `None` so the session can
/// answer with the precise admission error instead of a generic parse failure.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum V2ClientMessage {
    Subscribe {
        device_id: Option<String>,
        subscription_id: Option<String>,
    },
    Unsubscribe,
    SubscribeService {
        subscription_id: Option<String>,
    },
    UnsubscribeService,
}

/// Scope of an `unsubscribed` acknowledgement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SubscriptionScope {
    Device,
    Service,
}

/// Scope that produced an error frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ErrorScope {
    Protocol,
    Device,
    Service,
}

/// The one host-level realtime stream. Extending it is additive; it is never
/// multiplied per device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ServiceName {
    Probes,
}

/// Why the server ended a device generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ResetReason {
    RuntimeReplaced,
    Lag,
}

/// Owned service realtime payload. The probe publisher builds it once per cycle
/// and the session borrows it for every subscriber.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ServiceRealtimeSnapshot {
    pub latency_probes: Vec<LatencyProbe>,
    pub stability: IspStability,
    pub timestamp: String,
}

impl ServiceRealtimeSnapshot {
    pub(crate) fn empty() -> Self {
        Self {
            latency_probes: Vec::new(),
            stability: IspStability {
                online_rate: 100.0,
                segments: Vec::new(),
                window_minutes: 30,
            },
            timestamp: chrono::Utc::now().to_rfc3339(),
        }
    }
}

/// Borrow-only view of a dashboard snapshot with the device-scoped fields. The
/// host-level probe results and stability window are served by the service
/// stream, never embedded in a device payload.
#[derive(Debug, Serialize)]
pub(crate) struct DeviceSnapshotView<'a> {
    system: &'a SystemInfo,
    gateway: &'a GatewayInfo,
    interfaces: &'a InterfaceSummary,
    isp: &'a IspInfo,
    traffic: &'a TrafficSnapshot,
    wifi: &'a WifiInfo,
    interface_statuses: &'a [InterfaceStatus],
    timestamp: &'a str,
    wans: &'a [WanEntry],
    wans_isp: &'a [WanIspInfo],
    wan_traffic_points: &'a [TrafficPoint],
}

impl<'a> From<&'a DashboardSnapshot> for DeviceSnapshotView<'a> {
    fn from(snapshot: &'a DashboardSnapshot) -> Self {
        Self {
            system: &snapshot.system,
            gateway: &snapshot.gateway,
            interfaces: &snapshot.interfaces,
            isp: &snapshot.isp,
            traffic: &snapshot.traffic,
            wifi: &snapshot.wifi,
            interface_statuses: &snapshot.interface_statuses,
            timestamp: &snapshot.timestamp,
            wans: &snapshot.wans,
            wans_isp: &snapshot.wans_isp,
            wan_traffic_points: &snapshot.wan_traffic_points,
        }
    }
}

/// Borrow-only view of a differential update with the same field selection as
/// `DeviceSnapshotView`.
#[derive(Debug, Serialize)]
pub(crate) struct DeviceUpdateView<'a> {
    system: Option<&'a SystemInfo>,
    gateway: Option<&'a GatewayInfo>,
    interfaces: Option<&'a InterfaceSummary>,
    isp: Option<&'a IspInfo>,
    traffic: Option<&'a TrafficPoint>,
    wifi: Option<&'a WifiInfo>,
    interface_statuses: Option<&'a [InterfaceStatus]>,
    timestamp: &'a str,
    wans: Option<&'a [WanEntry]>,
    wans_isp: Option<&'a [WanIspInfo]>,
    wan_traffic_points: Option<&'a [TrafficPoint]>,
}

impl<'a> From<&'a DashboardUpdate> for DeviceUpdateView<'a> {
    fn from(update: &'a DashboardUpdate) -> Self {
        Self {
            system: update.system.as_ref(),
            gateway: update.gateway.as_ref(),
            interfaces: update.interfaces.as_ref(),
            isp: update.isp.as_ref(),
            traffic: update.traffic.as_ref(),
            wifi: update.wifi.as_ref(),
            interface_statuses: update.interface_statuses.as_deref(),
            timestamp: &update.timestamp,
            wans: update.wans.as_deref(),
            wans_isp: update.wans_isp.as_deref(),
            wan_traffic_points: update.wan_traffic_points.as_deref(),
        }
    }
}

/// Borrow-only view of the service realtime payload.
#[derive(Debug, Serialize)]
pub(crate) struct ServiceSnapshotView<'a> {
    latency_probes: &'a [LatencyProbe],
    stability: &'a IspStability,
    timestamp: &'a str,
}

impl<'a> From<&'a ServiceRealtimeSnapshot> for ServiceSnapshotView<'a> {
    fn from(snapshot: &'a ServiceRealtimeSnapshot) -> Self {
        Self {
            latency_probes: &snapshot.latency_probes,
            stability: &snapshot.stability,
            timestamp: &snapshot.timestamp,
        }
    }
}

/// Every server -> client frame of the v2 stream.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum V2ServerMessage<'a> {
    Snapshot {
        device_id: &'a str,
        subscription_id: &'a str,
        runtime_generation: i64,
        sequence: u64,
        data: DeviceSnapshotView<'a>,
    },
    Update {
        device_id: &'a str,
        subscription_id: &'a str,
        runtime_generation: i64,
        sequence: u64,
        data: DeviceUpdateView<'a>,
    },
    ConnectionStatus {
        device_id: &'a str,
        subscription_id: &'a str,
        runtime_generation: i64,
        sequence: u64,
        connected: bool,
        last_poll: Option<&'a str>,
    },
    DeviceDeleted {
        device_id: &'a str,
        subscription_id: &'a str,
        runtime_generation: i64,
        sequence: u64,
    },
    Reset {
        device_id: &'a str,
        subscription_id: &'a str,
        runtime_generation: i64,
        sequence: u64,
        reason: ResetReason,
    },
    ServiceSnapshot {
        service: ServiceName,
        subscription_id: &'a str,
        sequence: u64,
        data: ServiceSnapshotView<'a>,
    },
    ServiceUpdate {
        service: ServiceName,
        subscription_id: &'a str,
        sequence: u64,
        data: ServiceSnapshotView<'a>,
    },
    Unsubscribed {
        scope: SubscriptionScope,
        #[serde(skip_serializing_if = "Option::is_none")]
        subscription_id: Option<&'a str>,
    },
    Error {
        scope: ErrorScope,
        #[serde(skip_serializing_if = "Option::is_none")]
        device_id: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        subscription_id: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        service: Option<ServiceName>,
        code: &'a str,
        status: u16,
        message: &'a str,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> DashboardSnapshot {
        let value = serde_json::json!({
            "system": {
                "model": "RB5009", "version": "", "uptime": "", "uptime_seconds": 0,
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
            "latency_probes": [{
                "target": "dns", "host": "1.1.1.1", "latency_ms": 5.0,
                "status": "good", "category": "dns"
            }],
            "wifi": {
                "interface_count": 0, "client_count": 0, "packet_loss_pct": 0.0,
                "retransmit_pct": 0.0, "devices": []
            },
            "stability": { "online_rate": 100.0, "segments": [] },
            "interface_statuses": [],
            "timestamp": "2026-10-17T00:00:00Z"
        });
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn device_snapshot_message_has_identity_generation_and_sequence() {
        let snapshot = snapshot();
        let message = V2ServerMessage::Snapshot {
            device_id: "dev-a",
            subscription_id: "tok-1",
            runtime_generation: 3,
            sequence: 12,
            data: DeviceSnapshotView::from(&snapshot),
        };
        let value = serde_json::to_value(&message).unwrap();

        assert_eq!(value["type"], "snapshot");
        assert_eq!(value["device_id"], "dev-a");
        assert_eq!(value["subscription_id"], "tok-1");
        assert_eq!(value["runtime_generation"], 3);
        assert_eq!(value["sequence"], 12);
        assert_eq!(value["data"]["timestamp"], "2026-10-17T00:00:00Z");
        assert!(value["data"].get("latency_probes").is_none());
        assert!(value["data"].get("stability").is_none());
        assert_eq!(value["data"]["system"]["model"], "RB5009");
    }

    #[test]
    fn device_update_excludes_global_probe_fields() {
        let update = DashboardUpdate {
            system: Some(snapshot().system),
            gateway: None,
            interfaces: None,
            isp: None,
            traffic: None,
            latency_probes: Some(vec![LatencyProbe {
                target: "dns".into(),
                host: "1.1.1.1".into(),
                latency_ms: Some(5.0),
                status: "good".into(),
                category: "dns".into(),
            }]),
            wifi: None,
            stability: Some(IspStability {
                online_rate: 100.0,
                segments: Vec::new(),
                window_minutes: 30,
            }),
            interface_statuses: None,
            timestamp: "2026-10-17T00:00:05Z".into(),
            wans: None,
            wans_isp: None,
            wan_traffic_points: None,
        };
        let message = V2ServerMessage::Update {
            device_id: "dev-a",
            subscription_id: "tok-1",
            runtime_generation: 3,
            sequence: 13,
            data: DeviceUpdateView::from(&update),
        };
        let value = serde_json::to_value(&message).unwrap();

        assert_eq!(value["type"], "update");
        assert_eq!(value["data"]["timestamp"], "2026-10-17T00:00:05Z");
        assert_eq!(value["data"]["system"]["model"], "RB5009");
        assert!(value["data"]["gateway"].is_null());
        assert!(value["data"].get("latency_probes").is_none());
        assert!(value["data"].get("stability").is_none());
    }

    #[test]
    fn client_messages_distinguish_missing_fields() {
        let parsed: V2ClientMessage =
            serde_json::from_str(r#"{"type":"subscribe","subscription_id":"tok-1"}"#).unwrap();
        match parsed {
            V2ClientMessage::Subscribe {
                device_id,
                subscription_id,
            } => {
                assert!(device_id.is_none());
                assert_eq!(subscription_id.as_deref(), Some("tok-1"));
            }
            other => panic!("unexpected message: {other:?}"),
        }

        let parsed: V2ClientMessage = serde_json::from_str(r#"{"type":"subscribe"}"#).unwrap();
        match parsed {
            V2ClientMessage::Subscribe {
                device_id,
                subscription_id,
            } => {
                assert!(device_id.is_none());
                assert!(subscription_id.is_none());
            }
            other => panic!("unexpected message: {other:?}"),
        }

        assert!(serde_json::from_str::<V2ClientMessage>(r#"{"type":"unsubscribe"}"#).is_ok());
        assert!(serde_json::from_str::<V2ClientMessage>(r#"{"type":"subscribe_service"}"#).is_ok());
        assert!(
            serde_json::from_str::<V2ClientMessage>(r#"{"type":"unsubscribe_service"}"#).is_ok()
        );
        assert!(serde_json::from_str::<V2ClientMessage>(r#"{"type":"snapshot"}"#).is_err());
    }

    #[test]
    fn subscription_id_validation_is_bounded() {
        assert!(validate_subscription_id("a-1_.:"));
        assert!(validate_subscription_id("A"));
        assert!(!validate_subscription_id(""));
        assert!(!validate_subscription_id(
            &"a".repeat(MAX_SUBSCRIPTION_ID_BYTES + 1)
        ));
        assert!(validate_subscription_id(
            &"a".repeat(MAX_SUBSCRIPTION_ID_BYTES)
        ));
        assert!(!validate_subscription_id("has space"));
        assert!(!validate_subscription_id("caf\u{e9}"));
        assert!(!validate_subscription_id("slash/inside"));
    }

    #[test]
    fn service_messages_have_service_scope_and_no_device_id() {
        let snapshot = ServiceRealtimeSnapshot::empty();
        let value = serde_json::to_value(V2ServerMessage::ServiceSnapshot {
            service: ServiceName::Probes,
            subscription_id: "svc-1",
            sequence: 7,
            data: ServiceSnapshotView::from(&snapshot),
        })
        .unwrap();

        assert_eq!(value["type"], "service_snapshot");
        assert_eq!(value["service"], "probes");
        assert_eq!(value["subscription_id"], "svc-1");
        assert_eq!(value["sequence"], 7);
        assert!(value.get("device_id").is_none());
        assert!(value.get("runtime_generation").is_none());
        assert!(value["data"].get("latency_probes").is_some());

        let value = serde_json::to_value(V2ServerMessage::ServiceUpdate {
            service: ServiceName::Probes,
            subscription_id: "svc-1",
            sequence: 8,
            data: ServiceSnapshotView::from(&snapshot),
        })
        .unwrap();
        assert_eq!(value["type"], "service_update");
        assert!(value.get("device_id").is_none());
    }

    #[test]
    fn error_frames_omit_unknown_identity_fields() {
        let value = serde_json::to_value(V2ServerMessage::Error {
            scope: ErrorScope::Protocol,
            device_id: None,
            subscription_id: None,
            service: None,
            code: "invalid_command",
            status: 400,
            message: "client message is not a valid v2 command",
        })
        .unwrap();
        assert_eq!(value["type"], "error");
        assert_eq!(value["scope"], "protocol");
        assert!(value.get("device_id").is_none());
        assert!(value.get("subscription_id").is_none());
        assert!(value.get("service").is_none());

        let value = serde_json::to_value(V2ServerMessage::Error {
            scope: ErrorScope::Device,
            device_id: Some("dev-x"),
            subscription_id: Some("tok-x"),
            service: None,
            code: "unknown_device",
            status: 404,
            message: "unknown managed device",
        })
        .unwrap();
        assert_eq!(value["device_id"], "dev-x");
        assert_eq!(value["subscription_id"], "tok-x");
        assert_eq!(value["status"], 404);

        let value = serde_json::to_value(V2ServerMessage::Unsubscribed {
            scope: SubscriptionScope::Device,
            subscription_id: None,
        })
        .unwrap();
        assert_eq!(value["type"], "unsubscribed");
        assert_eq!(value["scope"], "device");
        assert!(value.get("subscription_id").is_none());
    }
}
