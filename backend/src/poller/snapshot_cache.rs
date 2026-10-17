use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tokio::sync::RwLock;
#[cfg(test)]
use tokio::sync::RwLockWriteGuard;

use crate::ws::protocol::DashboardSnapshot;

/// One device's most recent published snapshot. `sequence` orders publications
/// across devices so the legacy single WebSocket stream keeps returning the most
/// recent dashboard while deletion and overrides stay scoped to their device.
/// `legacy` marks the single device allowed to publish to the unscoped stream.
pub(crate) struct CachedDeviceSnapshot {
    pub(crate) generation: i64,
    pub(crate) sequence: u64,
    pub(crate) snapshot: Arc<DashboardSnapshot>,
    pub(crate) legacy: bool,
}

/// Per-device snapshot cache. A tombstone, override, or poll for one device can
/// never clear or clobber another device's cached dashboard.
pub struct SnapshotCache {
    entries: RwLock<HashMap<String, CachedDeviceSnapshot>>,
    next_sequence: AtomicU64,
}

impl SnapshotCache {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            entries: RwLock::new(HashMap::new()),
            next_sequence: AtomicU64::new(0),
        })
    }

    /// Most recently published legacy-publisher snapshot. Devices that are not
    /// designated for the unscoped stream never contribute.
    pub(crate) async fn read_legacy(&self) -> Option<Arc<DashboardSnapshot>> {
        self.entries
            .read()
            .await
            .values()
            .filter(|entry| entry.legacy)
            .max_by_key(|entry| entry.sequence)
            .map(|entry| entry.snapshot.clone())
    }

    /// Replace only this device's entry. A result computed for an older durable
    /// generation than the cached one is discarded.
    pub(crate) async fn publish(
        &self,
        device_id: &str,
        generation: i64,
        snapshot: Arc<DashboardSnapshot>,
        legacy: bool,
    ) {
        let mut entries = self.entries.write().await;
        if entries
            .get(device_id)
            .is_some_and(|entry| entry.generation > generation)
        {
            return;
        }
        let sequence = self.next_sequence.fetch_add(1, Ordering::SeqCst) + 1;
        entries.insert(
            device_id.to_string(),
            CachedDeviceSnapshot {
                generation,
                sequence,
                snapshot,
                legacy,
            },
        );
    }

    pub(crate) async fn clear_device(&self, device_id: &str) {
        self.entries.write().await.remove(device_id);
    }

    /// Re-apply a device-local change to its cached snapshot. Returns whether the
    /// device had a cached snapshot to update.
    pub(crate) async fn update_device<F>(&self, device_id: &str, update: F) -> bool
    where
        F: FnOnce(&mut DashboardSnapshot),
    {
        let mut entries = self.entries.write().await;
        let Some(entry) = entries.get_mut(device_id) else {
            return false;
        };
        let mut snapshot = (*entry.snapshot).clone();
        update(&mut snapshot);
        let sequence = self.next_sequence.fetch_add(1, Ordering::SeqCst) + 1;
        entry.sequence = sequence;
        entry.snapshot = Arc::new(snapshot);
        true
    }

    #[cfg(test)]
    pub(crate) async fn write_guard(
        &self,
    ) -> RwLockWriteGuard<'_, HashMap<String, CachedDeviceSnapshot>> {
        self.entries.write().await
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

    #[tokio::test]
    async fn per_device_entries_never_clobber_each_other() {
        let cache = SnapshotCache::new();
        cache.publish("a", 0, snapshot("a"), true).await;
        cache.publish("b", 0, snapshot("b"), false).await;
        assert_eq!(model(&cache.read_legacy().await.unwrap()), "a");

        cache.clear_device("a").await;
        assert!(cache.read_legacy().await.is_none());
        cache.clear_device("b").await;
        assert!(cache.read_legacy().await.is_none());
    }

    #[tokio::test]
    async fn non_legacy_devices_never_reach_the_legacy_snapshot() {
        let cache = SnapshotCache::new();
        cache.publish("b", 0, snapshot("b"), false).await;
        assert!(cache.read_legacy().await.is_none());

        // The legacy device's newer entry still wins over a later non-legacy one.
        cache.publish("a", 0, snapshot("a"), true).await;
        cache.publish("b", 0, snapshot("b-later"), false).await;
        assert_eq!(model(&cache.read_legacy().await.unwrap()), "a");
    }

    #[tokio::test]
    async fn lower_generation_publication_is_discarded() {
        let cache = SnapshotCache::new();
        cache.publish("a", 2, snapshot("current"), true).await;
        cache.publish("a", 1, snapshot("stale"), true).await;
        assert_eq!(model(&cache.read_legacy().await.unwrap()), "current");

        cache.publish("a", 3, snapshot("newer"), true).await;
        assert_eq!(model(&cache.read_legacy().await.unwrap()), "newer");
    }

    #[tokio::test]
    async fn update_only_touches_the_matching_device() {
        let cache = SnapshotCache::new();
        cache.publish("a", 0, snapshot("a"), true).await;
        cache.publish("b", 0, snapshot("b"), false).await;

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
        let entries = cache.write_guard().await;
        let entries: StdHashMap<_, _> = entries
            .iter()
            .map(|(device_id, entry)| (device_id.as_str(), model(&entry.snapshot)))
            .collect();
        assert_eq!(entries.get("a"), Some(&"a-updated"));
        assert_eq!(entries.get("b"), Some(&"b"));
    }
}
