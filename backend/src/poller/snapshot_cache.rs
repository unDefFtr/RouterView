use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[cfg(test)]
use tokio::sync::RwLockWriteGuard;
use tokio::sync::{broadcast, RwLock};

use crate::ws::protocol::{DashboardSnapshot, DashboardUpdate};

/// Bounded fan-out buffer per device. A subscriber that falls further behind is
/// told it lagged and recovers from the cache instead of replaying old frames.
pub(crate) const DEVICE_EVENT_BUFFER: usize = 64;

/// What one successful publication should emit to device subscribers. A cache
/// update with `None` publishes nothing but still refreshes the cached snapshot.
#[derive(Debug, Clone)]
pub(crate) enum PublishedChange {
    Snapshot,
    Update(Arc<DashboardUpdate>),
}

/// Cache-level reason a generation ended. Lag is synthesized by the session
/// from a recovery baseline, so the cache only ever ends a generation on
/// replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeviceResetReason {
    RuntimeReplaced,
}

#[derive(Debug, Clone)]
pub(crate) enum DeviceEventPayload {
    Snapshot(Arc<DashboardSnapshot>),
    Update(Arc<DashboardUpdate>),
    ConnectionStatus {
        connected: bool,
        last_poll: Option<String>,
    },
    Reset {
        reason: DeviceResetReason,
    },
    Deleted,
}

/// One device-scoped stream frame. Every frame carries the generation and the
/// per-device/per-generation sequence the client uses for its cursor rules.
#[derive(Debug, Clone)]
pub(crate) struct DeviceEvent {
    pub(crate) device_id: String,
    pub(crate) runtime_generation: i64,
    pub(crate) sequence: u64,
    pub(crate) payload: DeviceEventPayload,
}

/// One device's most recent published snapshot. `sequence` orders publications
/// across devices so the legacy single WebSocket stream keeps returning the most
/// recent dashboard while deletion and overrides stay scoped to their device.
/// `stream_sequence` is the device-scoped, per-generation state-frame counter.
/// `legacy` marks the single device allowed to publish to the unscoped stream.
pub(crate) struct CachedDeviceSnapshot {
    pub(crate) generation: i64,
    pub(crate) sequence: u64,
    pub(crate) stream_sequence: u64,
    pub(crate) snapshot: Option<Arc<DashboardSnapshot>>,
    pub(crate) legacy: bool,
    events: broadcast::Sender<Arc<DeviceEvent>>,
}

/// Cached entries plus the deletion tombstones. One lock guards both so a
/// baseline, a publication, a replacement, and a deletion cannot interleave.
pub(crate) struct CacheState {
    pub(crate) entries: HashMap<String, CachedDeviceSnapshot>,
    /// device_id -> deleted runtime generation. IDs are never reused.
    tombstones: HashMap<String, i64>,
}

/// Per-device snapshot cache and device realtime hub. A tombstone, override, or
/// poll for one device can never clear or clobber another device's state.
pub struct SnapshotCache {
    state: RwLock<CacheState>,
    next_sequence: AtomicU64,
}

/// Atomic subscription baseline: the generation, the emitted sequence, and the
/// cached snapshot observed under the same write lock as receiver registration.
#[derive(Debug)]
pub(crate) struct DeviceBaseline {
    pub(crate) generation: i64,
    pub(crate) sequence: u64,
    pub(crate) snapshot: Option<Arc<DashboardSnapshot>>,
}

#[derive(Debug)]
pub(crate) enum DeviceSubscriptionStart {
    Active {
        baseline: DeviceBaseline,
        receiver: broadcast::Receiver<Arc<DeviceEvent>>,
    },
    Deleted {
        runtime_generation: i64,
    },
}

#[derive(Debug)]
pub(crate) enum DeviceRecovery {
    Active(DeviceBaseline),
    Deleted { runtime_generation: i64 },
    Unknown,
}

fn baseline_of(entry: &CachedDeviceSnapshot) -> DeviceBaseline {
    DeviceBaseline {
        generation: entry.generation,
        sequence: entry.stream_sequence,
        snapshot: entry.snapshot.clone(),
    }
}

fn new_entry(generation: i64, legacy: bool) -> CachedDeviceSnapshot {
    let (events, _) = broadcast::channel(DEVICE_EVENT_BUFFER);
    CachedDeviceSnapshot {
        generation,
        sequence: 0,
        stream_sequence: 0,
        snapshot: None,
        legacy,
        events,
    }
}

/// Emit the reset that ends `entry`'s current generation. The sequence is the
/// next number in the ending generation's series, so a client that applied the
/// previous frame sees a strictly increasing cursor.
fn send_reset(entry: &CachedDeviceSnapshot, device_id: &str, reason: DeviceResetReason) {
    let _ = entry.events.send(Arc::new(DeviceEvent {
        device_id: device_id.to_string(),
        runtime_generation: entry.generation,
        sequence: entry.stream_sequence + 1,
        payload: DeviceEventPayload::Reset { reason },
    }));
}

impl SnapshotCache {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: RwLock::new(CacheState {
                entries: HashMap::new(),
                tombstones: HashMap::new(),
            }),
            next_sequence: AtomicU64::new(0),
        })
    }

    /// Most recently published legacy-publisher snapshot. Devices that are not
    /// designated for the unscoped stream never contribute.
    pub(crate) async fn read_legacy(&self) -> Option<Arc<DashboardSnapshot>> {
        self.state
            .read()
            .await
            .entries
            .values()
            .filter(|entry| entry.legacy)
            .filter_map(|entry| entry.snapshot.as_ref().map(|s| (entry.sequence, s.clone())))
            .max_by_key(|(sequence, _)| *sequence)
            .map(|(_, snapshot)| snapshot)
    }

    /// Register a device subscription and capture its baseline atomically.
    ///
    /// A tombstoned identity is rejected. A missing entry is created at the
    /// subscriber's expected generation with no snapshot. An entry older than
    /// the expected generation first ends the old generation with a reset.
    pub(crate) async fn subscribe(
        &self,
        device_id: &str,
        expected_generation: i64,
    ) -> DeviceSubscriptionStart {
        let mut state = self.state.write().await;
        if let Some(&runtime_generation) = state.tombstones.get(device_id) {
            return DeviceSubscriptionStart::Deleted { runtime_generation };
        }
        let entry = state
            .entries
            .entry(device_id.to_string())
            .or_insert_with(|| new_entry(expected_generation, false));
        if entry.generation < expected_generation {
            send_reset(entry, device_id, DeviceResetReason::RuntimeReplaced);
            entry.generation = expected_generation;
            entry.stream_sequence = 0;
            entry.snapshot = None;
        }
        let baseline = baseline_of(entry);
        let receiver = entry.events.subscribe();
        DeviceSubscriptionStart::Active { baseline, receiver }
    }

    /// Read the current cache entry for lag recovery. Never consults the legacy
    /// view: recovery is scoped to the device the client subscribed to.
    pub(crate) async fn recover(&self, device_id: &str) -> DeviceRecovery {
        let state = self.state.read().await;
        if let Some(&runtime_generation) = state.tombstones.get(device_id) {
            return DeviceRecovery::Deleted { runtime_generation };
        }
        match state.entries.get(device_id) {
            Some(entry) => DeviceRecovery::Active(baseline_of(entry)),
            None => DeviceRecovery::Unknown,
        }
    }

    /// Replace only this device's entry and emit the requested state frame.
    ///
    /// A tombstoned or older-generation result is discarded. A newer generation
    /// ends the previous one with a reset and always forces a full snapshot. A
    /// device without a cached snapshot always publishes a snapshot, so a client
    /// never receives an update it cannot apply.
    pub(crate) async fn publish(
        &self,
        device_id: &str,
        generation: i64,
        snapshot: Arc<DashboardSnapshot>,
        legacy: bool,
        change: Option<PublishedChange>,
    ) -> bool {
        let mut state = self.state.write().await;
        if state.tombstones.contains_key(device_id) {
            return false;
        }
        let entry = state
            .entries
            .entry(device_id.to_string())
            .or_insert_with(|| new_entry(generation, false));
        if generation < entry.generation {
            return false;
        }
        if generation > entry.generation {
            send_reset(entry, device_id, DeviceResetReason::RuntimeReplaced);
            entry.generation = generation;
            entry.stream_sequence = 0;
            entry.snapshot = None;
        }
        let had_snapshot = entry.snapshot.is_some();
        entry.snapshot = Some(snapshot.clone());
        entry.legacy = legacy;
        entry.sequence = self.next_sequence.fetch_add(1, Ordering::SeqCst) + 1;
        let change = if had_snapshot {
            change
        } else {
            Some(PublishedChange::Snapshot)
        };
        let Some(change) = change else {
            return false;
        };
        entry.stream_sequence = entry.stream_sequence.saturating_add(1);
        let payload = match change {
            PublishedChange::Snapshot => DeviceEventPayload::Snapshot(snapshot),
            PublishedChange::Update(update) => DeviceEventPayload::Update(update),
        };
        let _ = entry.events.send(Arc::new(DeviceEvent {
            device_id: device_id.to_string(),
            runtime_generation: entry.generation,
            sequence: entry.stream_sequence,
            payload,
        }));
        true
    }

    /// Emit a connection status frame for this device generation. It never
    /// changes the cached snapshot or the legacy ordering.
    pub(crate) async fn publish_connection_status(
        &self,
        device_id: &str,
        generation: i64,
        connected: bool,
        last_poll: Option<String>,
    ) -> bool {
        let mut state = self.state.write().await;
        if state.tombstones.contains_key(device_id) {
            return false;
        }
        let entry = state
            .entries
            .entry(device_id.to_string())
            .or_insert_with(|| new_entry(generation, false));
        if generation < entry.generation {
            return false;
        }
        if generation > entry.generation {
            send_reset(entry, device_id, DeviceResetReason::RuntimeReplaced);
            entry.generation = generation;
            entry.stream_sequence = 0;
            entry.snapshot = None;
        }
        entry.stream_sequence = entry.stream_sequence.saturating_add(1);
        let _ = entry.events.send(Arc::new(DeviceEvent {
            device_id: device_id.to_string(),
            runtime_generation: entry.generation,
            sequence: entry.stream_sequence,
            payload: DeviceEventPayload::ConnectionStatus {
                connected,
                last_poll,
            },
        }));
        true
    }

    /// Fence a replaced runtime: end the current generation with a reset and
    /// clear the cached snapshot, before the replacement worker can publish.
    ///
    /// An equal-generation replacement keeps the incremented sequence so later
    /// frames of that generation stay monotonic. Returns whether an entry
    /// existed.
    pub(crate) async fn begin_replacement(&self, device_id: &str, new_generation: i64) -> bool {
        let mut state = self.state.write().await;
        if state.tombstones.contains_key(device_id) {
            return false;
        }
        let Some(entry) = state.entries.get_mut(device_id) else {
            state
                .entries
                .insert(device_id.to_string(), new_entry(new_generation, false));
            return false;
        };
        if new_generation < entry.generation {
            return false;
        }
        send_reset(entry, device_id, DeviceResetReason::RuntimeReplaced);
        entry.snapshot = None;
        if new_generation > entry.generation {
            entry.generation = new_generation;
            entry.stream_sequence = 0;
        } else {
            entry.stream_sequence = entry.stream_sequence.saturating_add(1);
        }
        true
    }

    /// Tombstone one device and evict its entry, ending the stream with
    /// `Deleted`. A late worker publication for the identity is discarded.
    pub(crate) async fn mark_deleted(&self, device_id: &str, generation: i64) -> Option<i64> {
        let mut state = self.state.write().await;
        let tombstone = state
            .tombstones
            .entry(device_id.to_string())
            .and_modify(|existing| *existing = (*existing).max(generation))
            .or_insert(generation);
        let tombstone = *tombstone;
        if let Some(entry) = state.entries.remove(device_id) {
            let _ = entry.events.send(Arc::new(DeviceEvent {
                device_id: device_id.to_string(),
                runtime_generation: entry.generation.max(generation),
                sequence: entry.stream_sequence.saturating_add(1),
                payload: DeviceEventPayload::Deleted,
            }));
        }
        Some(tombstone)
    }

    /// Re-apply a device-local change to its cached snapshot. Returns whether the
    /// device had a cached snapshot to update. A successful change is published
    /// as a full device-scoped snapshot, because an override is not a poll
    /// differential.
    pub(crate) async fn update_device<F>(&self, device_id: &str, update: F) -> bool
    where
        F: FnOnce(&mut DashboardSnapshot),
    {
        let mut state = self.state.write().await;
        if state.tombstones.contains_key(device_id) {
            return false;
        }
        let Some(entry) = state.entries.get_mut(device_id) else {
            return false;
        };
        let Some(current) = entry.snapshot.as_ref() else {
            return false;
        };
        let mut snapshot = (**current).clone();
        update(&mut snapshot);
        let snapshot = Arc::new(snapshot);
        entry.sequence = self.next_sequence.fetch_add(1, Ordering::SeqCst) + 1;
        entry.snapshot = Some(snapshot.clone());
        entry.stream_sequence = entry.stream_sequence.saturating_add(1);
        let _ = entry.events.send(Arc::new(DeviceEvent {
            device_id: device_id.to_string(),
            runtime_generation: entry.generation,
            sequence: entry.stream_sequence,
            payload: DeviceEventPayload::Snapshot(snapshot),
        }));
        true
    }

    #[cfg(test)]
    pub(crate) async fn write_guard(&self) -> RwLockWriteGuard<'_, CacheState> {
        self.state.write().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ws::protocol::*;
    use std::collections::HashMap as StdHashMap;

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
            "timestamp": ""
        });
        Arc::new(serde_json::from_value(value).unwrap())
    }

    fn model(snapshot: &DashboardSnapshot) -> &str {
        &snapshot.system.model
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

    fn active(
        start: DeviceSubscriptionStart,
    ) -> (DeviceBaseline, broadcast::Receiver<Arc<DeviceEvent>>) {
        match start {
            DeviceSubscriptionStart::Active { baseline, receiver } => (baseline, receiver),
            DeviceSubscriptionStart::Deleted { .. } => panic!("device is tombstoned"),
        }
    }

    async fn next_event(receiver: &mut broadcast::Receiver<Arc<DeviceEvent>>) -> Arc<DeviceEvent> {
        receiver.recv().await.expect("stream is open")
    }

    #[tokio::test]
    async fn per_device_entries_never_clobber_each_other() {
        let cache = SnapshotCache::new();
        cache
            .publish("a", 0, snapshot("a"), true, Some(PublishedChange::Snapshot))
            .await;
        cache
            .publish(
                "b",
                0,
                snapshot("b"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;
        assert_eq!(model(&cache.read_legacy().await.unwrap()), "a");

        cache.mark_deleted("a", 0).await;
        assert!(cache.read_legacy().await.is_none());
        assert!(matches!(
            cache.recover("b").await,
            DeviceRecovery::Active(DeviceBaseline { generation: 0, .. })
        ));
    }

    #[tokio::test]
    async fn non_legacy_devices_never_reach_the_legacy_snapshot() {
        let cache = SnapshotCache::new();
        cache
            .publish(
                "b",
                0,
                snapshot("b"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;
        assert!(cache.read_legacy().await.is_none());

        // The legacy device's newer entry still wins over a later non-legacy one.
        cache
            .publish("a", 0, snapshot("a"), true, Some(PublishedChange::Snapshot))
            .await;
        cache
            .publish(
                "b",
                0,
                snapshot("b-later"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;
        assert_eq!(model(&cache.read_legacy().await.unwrap()), "a");
    }

    #[tokio::test]
    async fn legacy_view_still_uses_only_the_designated_snapshot() {
        let cache = SnapshotCache::new();
        cache
            .publish(
                "a",
                0,
                snapshot("a-first"),
                true,
                Some(PublishedChange::Snapshot),
            )
            .await;
        cache
            .publish(
                "other",
                0,
                snapshot("other"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;
        cache
            .publish(
                "a",
                0,
                snapshot("a-second"),
                true,
                Some(PublishedChange::Snapshot),
            )
            .await;

        // Global ordering: the newest legacy publication wins.
        assert_eq!(model(&cache.read_legacy().await.unwrap()), "a-second");
    }

    #[tokio::test]
    async fn lower_generation_publication_is_discarded() {
        let cache = SnapshotCache::new();
        cache
            .publish(
                "a",
                2,
                snapshot("current"),
                true,
                Some(PublishedChange::Snapshot),
            )
            .await;
        assert!(
            !cache
                .publish(
                    "a",
                    1,
                    snapshot("stale"),
                    true,
                    Some(PublishedChange::Snapshot)
                )
                .await
        );
        assert_eq!(model(&cache.read_legacy().await.unwrap()), "current");

        cache
            .publish(
                "a",
                3,
                snapshot("newer"),
                true,
                Some(PublishedChange::Snapshot),
            )
            .await;
        assert_eq!(model(&cache.read_legacy().await.unwrap()), "newer");
    }

    #[tokio::test]
    async fn update_only_touches_the_matching_device() {
        let cache = SnapshotCache::new();
        cache
            .publish("a", 0, snapshot("a"), true, Some(PublishedChange::Snapshot))
            .await;
        cache
            .publish(
                "b",
                0,
                snapshot("b"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;

        assert!(
            !cache
                .update_device("missing", |snapshot| {
                    snapshot.system.model = "absent".into();
                })
                .await
        );
        assert!(
            cache
                .update_device("a", |snapshot| {
                    snapshot.system.model = "a-updated".into();
                })
                .await
        );

        assert_eq!(model(&cache.read_legacy().await.unwrap()), "a-updated");
        let state = cache.write_guard().await;
        let entries: StdHashMap<_, _> = state
            .entries
            .iter()
            .map(|(device_id, entry)| (device_id.as_str(), model(entry.snapshot.as_ref().unwrap())))
            .collect();
        assert_eq!(entries.get("a"), Some(&"a-updated"));
        assert_eq!(entries.get("b"), Some(&"b"));
    }

    #[tokio::test]
    async fn baseline_is_consistent_while_a_publication_is_in_flight() {
        let cache = SnapshotCache::new();
        let publisher = tokio::spawn({
            let cache = cache.clone();
            async move {
                for index in 1..=200_u64 {
                    cache
                        .publish(
                            "a",
                            0,
                            snapshot(&format!("v{index}")),
                            false,
                            Some(PublishedChange::Snapshot),
                        )
                        .await;
                    tokio::task::yield_now().await;
                }
            }
        });

        for _ in 0..200 {
            let (baseline, mut receiver) = active(cache.subscribe("a", 0).await);
            if let Some(snapshot) = &baseline.snapshot {
                assert!(model(snapshot).starts_with('v'));
            }
            loop {
                match receiver.try_recv() {
                    Ok(event) => {
                        assert!(event.sequence > baseline.sequence);
                        assert_eq!(event.runtime_generation, baseline.generation);
                    }
                    Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                    Err(broadcast::error::TryRecvError::Empty) => break,
                    Err(broadcast::error::TryRecvError::Closed) => break,
                }
            }
            tokio::task::yield_now().await;
        }
        publisher.await.unwrap();
    }

    #[tokio::test]
    async fn queued_delta_before_a_recovery_snapshot_does_not_regress_the_cursor() {
        let cache = SnapshotCache::new();
        let (_, mut receiver) = active(cache.subscribe("a", 0).await);
        cache
            .publish(
                "a",
                0,
                snapshot("v1"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;
        assert!(
            cache
                .publish(
                    "a",
                    0,
                    snapshot("v2"),
                    false,
                    Some(PublishedChange::Update(update())),
                )
                .await
        );

        let DeviceRecovery::Active(baseline) = cache.recover("a").await else {
            panic!("device must stay active");
        };
        assert_eq!(baseline.sequence, 2);

        // The queued delta carries the same sequence as the recovery baseline, so
        // a client whose cursor reached the baseline drops it.
        let mut queued = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            queued.push(event);
        }
        let delta = queued
            .iter()
            .find(|event| matches!(event.payload, DeviceEventPayload::Update(_)))
            .expect("the delta was emitted");
        assert!(delta.sequence <= baseline.sequence);

        // A receiver registered after the baseline sees no frame at or below it.
        let (_, mut late) = active(cache.subscribe("a", 0).await);
        assert!(late.try_recv().is_err());
    }

    #[tokio::test]
    async fn generation_replacement_emits_reset_and_restarts_sequence() {
        let cache = SnapshotCache::new();
        let (baseline, mut receiver) = active(cache.subscribe("a", 0).await);
        assert_eq!(baseline.generation, 0);
        assert_eq!(baseline.sequence, 0);
        assert!(baseline.snapshot.is_none());

        cache
            .publish(
                "a",
                0,
                snapshot("v1"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;
        let event = next_event(&mut receiver).await;
        assert!(matches!(event.payload, DeviceEventPayload::Snapshot(_)));
        assert_eq!(event.sequence, 1);

        assert!(cache.begin_replacement("a", 1).await);
        let reset = next_event(&mut receiver).await;
        assert_eq!(reset.runtime_generation, 0);
        assert_eq!(reset.sequence, 2);
        assert!(matches!(
            reset.payload,
            DeviceEventPayload::Reset {
                reason: DeviceResetReason::RuntimeReplaced
            }
        ));

        let (baseline, _) = active(cache.subscribe("a", 1).await);
        assert_eq!(baseline.generation, 1);
        assert_eq!(baseline.sequence, 0);
        assert!(baseline.snapshot.is_none());

        let mut fresh = active(cache.subscribe("a", 1).await).1;
        cache
            .publish(
                "a",
                1,
                snapshot("v1"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;
        let event = next_event(&mut fresh).await;
        assert_eq!(event.runtime_generation, 1);
        assert_eq!(event.sequence, 1);
        assert!(matches!(event.payload, DeviceEventPayload::Snapshot(_)));
    }

    #[tokio::test]
    async fn equal_generation_replacement_keeps_the_sequence_monotonic() {
        let cache = SnapshotCache::new();
        let (_, mut receiver) = active(cache.subscribe("a", 2).await);
        cache
            .publish(
                "a",
                2,
                snapshot("v1"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;
        assert_eq!(next_event(&mut receiver).await.sequence, 1);

        assert!(cache.begin_replacement("a", 2).await);
        let reset = next_event(&mut receiver).await;
        assert_eq!(reset.runtime_generation, 2);
        assert_eq!(reset.sequence, 2);

        cache
            .publish(
                "a",
                2,
                snapshot("v2"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;
        let snapshot = next_event(&mut receiver).await;
        assert_eq!(snapshot.runtime_generation, 2);
        assert_eq!(snapshot.sequence, 3);
    }

    #[tokio::test]
    async fn stale_generation_publication_cannot_recreate_a_replaced_snapshot() {
        let cache = SnapshotCache::new();
        cache
            .publish(
                "a",
                0,
                snapshot("v1"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;
        assert!(cache.begin_replacement("a", 1).await);

        assert!(
            !cache
                .publish(
                    "a",
                    0,
                    snapshot("stale"),
                    false,
                    Some(PublishedChange::Snapshot)
                )
                .await
        );
        let DeviceRecovery::Active(baseline) = cache.recover("a").await else {
            panic!("device must stay active");
        };
        assert_eq!(baseline.generation, 1);
        assert_eq!(baseline.sequence, 0);
        assert!(baseline.snapshot.is_none());
    }

    #[tokio::test]
    async fn deletion_after_queued_updates_emits_deleted_and_blocks_late_publish() {
        let cache = SnapshotCache::new();
        let (_, mut receiver) = active(cache.subscribe("a", 0).await);
        cache
            .publish(
                "a",
                0,
                snapshot("v1"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;
        cache
            .publish(
                "a",
                0,
                snapshot("v2"),
                false,
                Some(PublishedChange::Update(update())),
            )
            .await;
        assert_eq!(cache.mark_deleted("a", 1).await, Some(1));

        assert!(matches!(
            next_event(&mut receiver).await.payload,
            DeviceEventPayload::Snapshot(_)
        ));
        let update = next_event(&mut receiver).await;
        assert!(matches!(update.payload, DeviceEventPayload::Update(_)));
        assert_eq!(update.sequence, 2);
        let deleted = next_event(&mut receiver).await;
        assert!(matches!(deleted.payload, DeviceEventPayload::Deleted));
        assert_eq!(deleted.runtime_generation, 1);
        assert_eq!(deleted.sequence, 3);

        assert!(matches!(
            cache.recover("a").await,
            DeviceRecovery::Deleted {
                runtime_generation: 1
            }
        ));
        assert!(
            !cache
                .publish(
                    "a",
                    1,
                    snapshot("late"),
                    false,
                    Some(PublishedChange::Snapshot)
                )
                .await
        );
        assert!(cache.read_legacy().await.is_none());
    }

    #[tokio::test]
    async fn deleted_device_subscribe_is_rejected() {
        let cache = SnapshotCache::new();
        assert_eq!(cache.mark_deleted("gone", 3).await, Some(3));
        assert!(matches!(
            cache.subscribe("gone", 3).await,
            DeviceSubscriptionStart::Deleted {
                runtime_generation: 3
            }
        ));
        assert!(matches!(
            cache.recover("gone").await,
            DeviceRecovery::Deleted {
                runtime_generation: 3
            }
        ));
        assert!(matches!(
            cache.recover("other").await,
            DeviceRecovery::Unknown
        ));
    }

    #[tokio::test]
    async fn deleting_one_device_does_not_affect_another_subscription() {
        let cache = SnapshotCache::new();
        let (a_baseline, _a_receiver) = active(cache.subscribe("a", 0).await);
        assert!(a_baseline.snapshot.is_none());
        let (b_baseline, mut b_receiver) = active(cache.subscribe("b", 0).await);
        assert!(b_baseline.snapshot.is_none());

        cache
            .publish(
                "a",
                0,
                snapshot("a"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;
        cache
            .publish(
                "b",
                0,
                snapshot("b"),
                false,
                Some(PublishedChange::Snapshot),
            )
            .await;
        assert!(matches!(
            next_event(&mut b_receiver).await.payload,
            DeviceEventPayload::Snapshot(_)
        ));

        let DeviceRecovery::Active(b_baseline) = cache.recover("b").await else {
            panic!("b must stay active");
        };
        assert_eq!(model(b_baseline.snapshot.as_ref().unwrap()), "b");

        cache.mark_deleted("a", 1).await;
        let DeviceRecovery::Active(b_baseline) = cache.recover("b").await else {
            panic!("b must stay active");
        };
        assert_eq!(model(b_baseline.snapshot.as_ref().unwrap()), "b");

        cache
            .publish(
                "b",
                0,
                snapshot("b-later"),
                false,
                Some(PublishedChange::Update(update())),
            )
            .await;
        let event = next_event(&mut b_receiver).await;
        assert!(matches!(event.payload, DeviceEventPayload::Update(_)));
    }

    #[tokio::test]
    async fn bounded_device_stream_reports_lag_and_recovers_the_current_snapshot() {
        let cache = SnapshotCache::new();
        let (_, mut receiver) = active(cache.subscribe("a", 0).await);
        for index in 0..DEVICE_EVENT_BUFFER + 8 {
            cache
                .publish(
                    "a",
                    0,
                    snapshot(&format!("v{index}")),
                    false,
                    Some(PublishedChange::Update(update())),
                )
                .await;
        }

        match receiver.recv().await {
            Err(broadcast::error::RecvError::Lagged(count)) => {
                assert!(count > 0);
            }
            other => panic!("expected lag, got {other:?}"),
        }

        let DeviceRecovery::Active(baseline) = cache.recover("a").await else {
            panic!("device must stay active");
        };
        assert_eq!(
            model(baseline.snapshot.as_ref().unwrap()),
            &format!("v{}", DEVICE_EVENT_BUFFER + 7)
        );
        assert_eq!(baseline.sequence, (DEVICE_EVENT_BUFFER + 8) as u64);
        // Lag recovery is device-scoped; the legacy view is untouched.
        assert!(cache.read_legacy().await.is_none());
    }

    #[tokio::test]
    async fn connection_status_never_changes_the_cached_snapshot() {
        let cache = SnapshotCache::new();
        let (_, mut receiver) = active(cache.subscribe("a", 4).await);
        assert!(
            cache
                .publish_connection_status("a", 4, false, Some("2026-10-17T00:00:05Z".into()))
                .await
        );
        let event = next_event(&mut receiver).await;
        assert_eq!(event.runtime_generation, 4);
        assert_eq!(event.sequence, 1);
        match event.payload.clone() {
            DeviceEventPayload::ConnectionStatus {
                connected,
                last_poll,
            } => {
                assert!(!connected);
                assert_eq!(last_poll.as_deref(), Some("2026-10-17T00:00:05Z"));
            }
            other => panic!("unexpected payload: {other:?}"),
        }
        let DeviceRecovery::Active(baseline) = cache.recover("a").await else {
            panic!("device must stay active");
        };
        assert_eq!(baseline.sequence, 1);
        assert!(baseline.snapshot.is_none());
        assert!(cache.read_legacy().await.is_none());

        // A stale generation can never roll the entry back.
        assert!(!cache.publish_connection_status("a", 3, true, None).await);
    }
}
