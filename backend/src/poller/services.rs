use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{stream, StreamExt};
use tokio::sync::{broadcast, watch, RwLock};
use tokio::task::JoinSet;
use tracing::{debug, error, info, warn};

use crate::config_store::ServiceConfig;
use crate::db::TrafficDb;
use crate::ws::protocol::{IspStability, LatencyProbe, StabilitySegment};
use crate::ws::protocol_v2::ServiceRealtimeSnapshot;

/// Parameters for multi-ping probing.
const PING_COUNT: usize = 3;
const PING_GAP_MS: u64 = 200;
const PING_TIMEOUT_SECS: u64 = 2;
pub(crate) const MAX_PROBE_TARGETS: usize = 32;
const MAX_CONCURRENT_PROBES: usize = 4;
pub(crate) const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(180);

pub(crate) type ProbeTarget = (String, String, String);

/// Bounded fan-out buffer for the one host-level service stream.
pub(crate) const SERVICE_EVENT_BUFFER: usize = 64;

/// One service stream frame. The sequence is per service stream, never shared
/// with any device stream.
#[derive(Debug, Clone)]
pub(crate) struct ServiceEvent {
    pub(crate) sequence: u64,
    pub(crate) data: Arc<ServiceRealtimeSnapshot>,
}

pub(crate) struct ServiceBaseline {
    pub(crate) sequence: u64,
    pub(crate) snapshot: Option<Arc<ServiceRealtimeSnapshot>>,
}

struct ServiceRealtimeState {
    sequence: u64,
    snapshot: Option<Arc<ServiceRealtimeSnapshot>>,
    sender: broadcast::Sender<Arc<ServiceEvent>>,
}

/// The single global realtime baseline for host-level service results. It is
/// deliberately independent of the per-device snapshot hub, so probe data is
/// never injected into a device payload.
pub(crate) struct ServiceRealtime {
    state: std::sync::Mutex<ServiceRealtimeState>,
}

impl ServiceRealtime {
    pub(crate) fn new() -> Arc<Self> {
        let (sender, _) = broadcast::channel(SERVICE_EVENT_BUFFER);
        Arc::new(Self {
            state: std::sync::Mutex::new(ServiceRealtimeState {
                sequence: 0,
                snapshot: None,
                sender,
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ServiceRealtimeState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Register a receiver and capture the baseline under the same lock, so a
    /// subscriber can never miss or duplicate a publication boundary.
    pub(crate) fn subscribe(&self) -> (ServiceBaseline, broadcast::Receiver<Arc<ServiceEvent>>) {
        let state = self.lock();
        let baseline = ServiceBaseline {
            sequence: state.sequence,
            snapshot: state.snapshot.clone(),
        };
        (baseline, state.sender.subscribe())
    }

    pub(crate) fn baseline(&self) -> ServiceBaseline {
        let state = self.lock();
        ServiceBaseline {
            sequence: state.sequence,
            snapshot: state.snapshot.clone(),
        }
    }

    pub(crate) fn publish(&self, snapshot: ServiceRealtimeSnapshot) -> u64 {
        let mut state = self.lock();
        state.sequence = state.sequence.saturating_add(1);
        let sequence = state.sequence;
        let data = Arc::new(snapshot);
        state.snapshot = Some(data.clone());
        let _ = state.sender.send(Arc::new(ServiceEvent { sequence, data }));
        sequence
    }
}

/// Per-cycle network quality assessment derived from all probe results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeQuality {
    /// All or majority of targets reachable with acceptable latency.
    Good,
    /// A significant fraction of targets show poor latency or are unreachable,
    /// but the network is still functional.
    Degraded,
    /// Majority of targets unreachable - likely a link-down or ISP outage.
    Down,
}

#[derive(Debug, Clone)]
pub(crate) struct ProbeSnapshot {
    pub results: Vec<LatencyProbe>,
    pub stability: IspStability,
}

#[derive(Debug)]
struct ProbeRuntimeState {
    results: Vec<LatencyProbe>,
    stability: IspStability,
    stability_history: Vec<ProbeQuality>,
    probe_interval_secs: u64,
    cycles: u64,
}

impl Default for ProbeRuntimeState {
    fn default() -> Self {
        Self {
            results: Vec::new(),
            stability: empty_stability(),
            stability_history: Vec::new(),
            probe_interval_secs: 60,
            cycles: 0,
        }
    }
}

/// Shared, read-only view of the single backend-host ICMP scheduler.
#[derive(Clone)]
pub struct ProbeServiceHandle {
    state: Arc<RwLock<ProbeRuntimeState>>,
}

impl ProbeServiceHandle {
    pub(crate) fn new() -> Self {
        Self {
            state: Arc::new(RwLock::new(ProbeRuntimeState::default())),
        }
    }

    pub(crate) async fn snapshot(&self) -> ProbeSnapshot {
        let state = self.state.read().await;
        ProbeSnapshot {
            results: state.results.clone(),
            stability: state.stability.clone(),
        }
    }

    #[cfg(test)]
    pub async fn cycles(&self) -> u64 {
        self.state.read().await.cycles
    }
}

pub(crate) type ProbeRunner = Arc<
    dyn Fn(Vec<ProbeTarget>, f64, f64) -> Pin<Box<dyn Future<Output = Vec<LatencyProbe>> + Send>>
        + Send
        + Sync,
>;

pub(crate) fn default_probe_runner() -> ProbeRunner {
    Arc::new(|targets, good_ms, poor_ms| {
        Box::pin(async move { run_icmp_probes(&targets, good_ms, poor_ms).await })
    })
}

/// One host-level ICMP scheduler. It is independent of device workers and runs
/// with zero, one or many devices.
pub(crate) struct ProbeService {
    config: Arc<RwLock<ServiceConfig>>,
    targets: Arc<RwLock<Vec<ProbeTarget>>>,
    state: ProbeServiceHandle,
    realtime: Arc<ServiceRealtime>,
    runner: ProbeRunner,
    interval_override: Option<Duration>,
    shutdown_rx: watch::Receiver<bool>,
}

impl ProbeService {
    pub(crate) fn new(
        config: Arc<RwLock<ServiceConfig>>,
        targets: Arc<RwLock<Vec<ProbeTarget>>>,
        state: ProbeServiceHandle,
        realtime: Arc<ServiceRealtime>,
        runner: ProbeRunner,
        interval_override: Option<Duration>,
        shutdown_rx: watch::Receiver<bool>,
    ) -> Self {
        Self {
            config,
            targets,
            state,
            realtime,
            runner,
            interval_override,
            shutdown_rx,
        }
    }

    pub(crate) async fn run(mut self) {
        let mut next_probe = tokio::time::Instant::now();
        let mut tasks = JoinSet::new();
        if *self.shutdown_rx.borrow() {
            return;
        }

        loop {
            tokio::select! {
                biased;
                changed = self.shutdown_rx.changed() => {
                    if changed.is_err() || *self.shutdown_rx.borrow() {
                        break;
                    }
                }
                result = tasks.join_next(), if !tasks.is_empty() => {
                    match result {
                        Some(Ok(results)) => {
                            self.record_probe_results(results).await;
                        }
                        Some(Err(error)) if error.is_cancelled() => {
                            debug!("Probe batch was cancelled");
                        }
                        Some(Err(error)) => {
                            error!("Probe batch task failed: {error}");
                        }
                        None => {}
                    }
                }
                _ = tokio::time::sleep_until(next_probe) => {
                    if !tasks.is_empty() {
                        debug!("Probe batch still running; skipped overlapping cycle");
                        next_probe = tokio::time::Instant::now() + self.probe_interval().await;
                        continue;
                    }
                    let (targets, configured_targets) = {
                        let targets = self.targets.read().await;
                        (
                            targets.iter().take(MAX_PROBE_TARGETS).cloned().collect(),
                            targets.len(),
                        )
                    };
                    let (good_ms, poor_ms) = {
                        let cfg = self.config.read().await;
                        (cfg.latency_good_ms as f64, cfg.latency_poor_ms as f64)
                    };
                    let interval = self.probe_interval().await;
                    if configured_targets > MAX_PROBE_TARGETS {
                        warn!(
                            configured = configured_targets,
                            limit = MAX_PROBE_TARGETS,
                            "Probe target limit exceeded; probing only the first targets"
                        );
                    }
                    {
                        let mut state = self.state.state.write().await;
                        state.probe_interval_secs = interval.as_secs().max(1);
                        state.cycles = state.cycles.saturating_add(1);
                    }
                    let runner = self.runner.clone();
                    tasks.spawn(async move { runner(targets, good_ms, poor_ms).await });
                    debug!("Started latency probe batch");
                    next_probe = tokio::time::Instant::now() + interval;
                }
            }
        }

        shutdown_probe_tasks(&mut tasks).await;
    }

    async fn probe_interval(&self) -> Duration {
        match self.interval_override {
            Some(interval) => interval,
            None => Duration::from_secs(self.config.read().await.probe_interval_secs.max(1)),
        }
    }

    async fn record_probe_results(&self, results: Vec<LatencyProbe>) {
        let quality = classify_probe_quality(&results);
        let realtime = {
            let mut state = self.state.state.write().await;
            state.stability_history.push(quality);
            let interval = state.probe_interval_secs.max(1);
            let max_entries = (30 * 60 / interval as usize).clamp(10, 120);
            while state.stability_history.len() > max_entries {
                state.stability_history.remove(0);
            }

            let ok = results.iter().filter(|r| r.latency_ms.is_some()).count();
            let total = results.len();
            debug!(
                "Probe complete: {}/{} reachable, quality={:?}",
                ok, total, quality
            );

            state.results = results;
            state.stability = build_stability(&state.stability_history, interval);
            ServiceRealtimeSnapshot {
                latency_probes: state.results.clone(),
                stability: state.stability.clone(),
                timestamp: chrono::Utc::now().to_rfc3339(),
            }
        };
        // Published outside the probe state lock: subscribers never wait for the
        // scheduler and the scheduler never waits for a subscriber.
        self.realtime.publish(realtime);
    }
}

/// One wall-clock whole-database maintenance scheduler. It owns rollup and
/// retention for every device and is never multiplied by device count.
pub(crate) struct MaintenanceService {
    traffic_db: Arc<TrafficDb>,
    config: Arc<RwLock<ServiceConfig>>,
    state: MaintenanceServiceHandle,
    interval: Duration,
    shutdown_rx: watch::Receiver<bool>,
}

#[derive(Debug, Default)]
struct MaintenanceRuntimeState {
    cycles: u64,
    last_error: Option<String>,
}

#[derive(Clone, Default)]
pub struct MaintenanceServiceHandle {
    state: Arc<std::sync::Mutex<MaintenanceRuntimeState>>,
}

impl MaintenanceServiceHandle {
    #[cfg(test)]
    pub fn cycles(&self) -> u64 {
        self.lock().cycles
    }

    pub(crate) fn last_error(&self) -> Option<String> {
        self.lock().last_error.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MaintenanceRuntimeState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl MaintenanceService {
    pub(crate) fn new(
        traffic_db: Arc<TrafficDb>,
        config: Arc<RwLock<ServiceConfig>>,
        state: MaintenanceServiceHandle,
        interval: Duration,
        shutdown_rx: watch::Receiver<bool>,
    ) -> Self {
        Self {
            traffic_db,
            config,
            state,
            interval,
            shutdown_rx,
        }
    }

    pub(crate) async fn run(mut self) {
        let mut ticker = tokio::time::interval(self.interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        if *self.shutdown_rx.borrow() {
            return;
        }

        loop {
            tokio::select! {
                biased;
                changed = self.shutdown_rx.changed() => {
                    if changed.is_err() || *self.shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    self.run_cycle().await;
                }
            }
        }
    }

    async fn run_cycle(&self) {
        let (raw_days, total_days) = {
            let cfg = self.config.read().await;
            (
                cfg.db_raw_retention_days as i64,
                cfg.db_total_retention_days as i64,
            )
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        let raw_cutoff = now_ms.saturating_sub(raw_days.saturating_mul(86_400_000));
        let total_cutoff = now_ms.saturating_sub(total_days.saturating_mul(86_400_000));
        let mut errors = Vec::new();
        match self.traffic_db.rollup_exact_samples(raw_cutoff, 60_000) {
            Ok(deleted) if deleted > 0 => {
                info!(
                    deleted,
                    "Rolled exact traffic samples into one-minute buckets"
                );
            }
            Ok(_) => {}
            Err(error) => errors.push(format!("traffic rollup failed: {error}")),
        }
        if let Err(error) = self.traffic_db.prune_exact_history(total_cutoff) {
            errors.push(format!("traffic retention failed: {error}"));
        }

        let mut state = self.state.lock();
        state.cycles = state.cycles.saturating_add(1);
        state.last_error = (!errors.is_empty()).then(|| errors.join("; "));
        if let Some(error) = &state.last_error {
            warn!(%error, "Global database maintenance failed");
        }
    }
}

fn empty_stability() -> IspStability {
    IspStability {
        online_rate: 100.0,
        segments: vec![StabilitySegment {
            color: "#22c55e".into(),
            value: 30.0,
            label: Some("100%".into()),
        }],
        window_minutes: 30,
    }
}

fn build_stability(history: &[ProbeQuality], probe_interval_secs: u64) -> IspStability {
    let total = history.len() as f64;
    if total == 0.0 {
        return empty_stability();
    }

    let good = history
        .iter()
        .filter(|s| matches!(s, ProbeQuality::Good))
        .count() as f64;
    let degraded = history
        .iter()
        .filter(|s| matches!(s, ProbeQuality::Degraded))
        .count() as f64;
    let down = history
        .iter()
        .filter(|s| matches!(s, ProbeQuality::Down))
        .count() as f64;

    let online_rate = ((good + degraded) / total) * 100.0;
    let window_minutes = ((history.len() as u64 * probe_interval_secs) / 60).max(1) as u32;

    IspStability {
        online_rate,
        segments: vec![
            StabilitySegment {
                color: "#22c55e".into(),
                value: good,
                label: Some(format!("{:.1}%", online_rate)),
            },
            StabilitySegment {
                color: "#f59e0b".into(),
                value: degraded,
                label: if degraded > 0.0 {
                    Some(format!("{:.0}", degraded))
                } else {
                    None
                },
            },
            StabilitySegment {
                color: "#6b7280".into(),
                value: down,
                label: None,
            },
        ],
        window_minutes,
    }
}

async fn shutdown_probe_tasks(tasks: &mut JoinSet<Vec<LatencyProbe>>) {
    tasks.abort_all();
    while let Some(result) = tasks.join_next().await {
        if let Err(error) = result {
            if !error.is_cancelled() {
                error!("Probe batch failed during shutdown: {error}");
            }
        }
    }
}

async fn run_icmp_probes(
    targets: &[ProbeTarget],
    latency_good_ms: f64,
    latency_poor_ms: f64,
) -> Vec<LatencyProbe> {
    run_probe_futures(
        targets,
        latency_good_ms,
        latency_poor_ms,
        |name, host, category, good_ms, poor_ms| async move {
            probe_one(&name, &host, &category, good_ms, poor_ms).await
        },
    )
    .await
}

async fn run_probe_futures<F, Fut>(
    targets: &[ProbeTarget],
    latency_good_ms: f64,
    latency_poor_ms: f64,
    probe: F,
) -> Vec<LatencyProbe>
where
    F: Fn(String, String, String, f64, f64) -> Fut + Clone,
    Fut: Future<Output = LatencyProbe>,
{
    let mut results = stream::iter(targets.iter().take(MAX_PROBE_TARGETS).cloned().enumerate())
        .map(move |(index, (name, host, category))| {
            let probe = probe.clone();
            async move {
                (
                    index,
                    probe(name, host, category, latency_good_ms, latency_poor_ms).await,
                )
            }
        })
        .buffer_unordered(MAX_CONCURRENT_PROBES)
        .collect::<Vec<_>>()
        .await;
    results.sort_unstable_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

/// Send N ICMP pings to a host, collecting individual RTTs.
async fn send_n_pings(pinger: &mut surge_ping::Pinger, host: &str) -> Vec<f64> {
    let mut latencies = Vec::with_capacity(PING_COUNT);
    for seq in 0..PING_COUNT {
        if seq > 0 {
            tokio::time::sleep(Duration::from_millis(PING_GAP_MS)).await;
        }

        let result = tokio::time::timeout(
            Duration::from_secs(PING_TIMEOUT_SECS),
            pinger.ping(surge_ping::PingSequence(seq as u16), &[0u8; 56]),
        )
        .await;

        match result {
            Ok(Ok((_packet, rtt))) => {
                latencies.push(rtt.as_secs_f64() * 1000.0);
            }
            Ok(Err(ref e)) => {
                debug!("Ping #{seq} to {host} failed: {e}");
            }
            Err(_) => {
                debug!("Ping #{seq} to {host} timed out");
            }
        }
    }
    latencies
}

/// Ping a single target: resolve hostname -> send N ICMP pings -> majority vote.
async fn probe_one(
    name: &str,
    host: &str,
    category: &str,
    latency_good_ms: f64,
    latency_poor_ms: f64,
) -> LatencyProbe {
    let down = || LatencyProbe {
        target: name.to_string(),
        host: host.to_string(),
        latency_ms: None,
        status: "down".to_string(),
        category: category.to_string(),
    };

    let unknown = || LatencyProbe {
        target: name.to_string(),
        host: host.to_string(),
        latency_ms: None,
        status: "unknown".to_string(),
        category: category.to_string(),
    };

    let ip = match resolve_host(host).await {
        Some(ip) => ip,
        None => return down(),
    };

    let config = match ip {
        IpAddr::V4(_) => surge_ping::Config::new(),
        IpAddr::V6(_) => surge_ping::Config::builder()
            .kind(surge_ping::ICMP::V6)
            .build(),
    };
    let client = match surge_ping::Client::new(&config) {
        Ok(c) => c,
        Err(e) => {
            debug!("ICMP client failed for {host}: {e}");
            return unknown();
        }
    };

    let mut pinger = client.pinger(ip, surge_ping::PingIdentifier(0)).await;

    let latencies = send_n_pings(&mut pinger, host).await;
    let success = latencies.len();

    if success > PING_COUNT / 2 {
        let avg_ms = latencies.iter().sum::<f64>() / success as f64;
        LatencyProbe {
            target: name.to_string(),
            host: host.to_string(),
            latency_ms: Some(avg_ms),
            status: classify_latency(avg_ms, latency_good_ms, latency_poor_ms),
            category: category.to_string(),
        }
    } else if success > 0 {
        debug!(
            "{name} ({host}): only {}/{} pings succeeded, marking down",
            success, PING_COUNT,
        );
        down()
    } else {
        down()
    }
}

/// Classify the overall network quality from this round's probe results.
fn classify_probe_quality(results: &[LatencyProbe]) -> ProbeQuality {
    let total = results.len();
    if total == 0 {
        return ProbeQuality::Good;
    }

    let reachable = results.iter().filter(|r| r.latency_ms.is_some()).count();
    let down_count = total - reachable;
    let poor_count = results.iter().filter(|r| r.status == "poor").count();
    let problem_count = poor_count + down_count;

    if reachable == 0 || down_count > total / 2 {
        return ProbeQuality::Down;
    }

    if problem_count > total / 3 {
        return ProbeQuality::Degraded;
    }

    ProbeQuality::Good
}

async fn resolve_host(host: &str) -> Option<IpAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some(ip);
    }

    let result = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::net::lookup_host(format!("{}:0", host)),
    )
    .await;

    match result {
        Ok(Ok(addrs)) => {
            let mut v6 = None;
            for a in addrs {
                match a.ip() {
                    IpAddr::V4(_) => return Some(a.ip()),
                    IpAddr::V6(_) if v6.is_none() => v6 = Some(a.ip()),
                    _ => {}
                }
            }
            v6
        }
        _ => {
            debug!("DNS lookup failed for: {}", host);
            None
        }
    }
}

fn classify_latency(ms: f64, good_ms: f64, poor_ms: f64) -> String {
    if ms < good_ms {
        "good".to_string()
    } else if ms < poor_ms {
        "moderate".to_string()
    } else {
        "poor".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn probe_futures_bound_concurrency_and_target_count() {
        let targets = (0..(MAX_PROBE_TARGETS + 8))
            .map(|index| {
                (
                    format!("target-{index}"),
                    format!("192.0.2.{index}"),
                    "test".to_string(),
                )
            })
            .collect::<Vec<_>>();
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(AtomicUsize::new(0));
        let results = run_probe_futures(&targets, 20.0, 100.0, {
            let active = active.clone();
            let peak = peak.clone();
            let started = started.clone();
            move |name, host, category, _, _| {
                let active = active.clone();
                let peak = peak.clone();
                let started = started.clone();
                async move {
                    started.fetch_add(1, Ordering::SeqCst);
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(current, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                    LatencyProbe {
                        target: name,
                        host,
                        latency_ms: Some(1.0),
                        status: "good".to_string(),
                        category,
                    }
                }
            }
        })
        .await;

        assert_eq!(results.len(), MAX_PROBE_TARGETS);
        assert_eq!(started.load(Ordering::SeqCst), MAX_PROBE_TARGETS);
        assert!(peak.load(Ordering::SeqCst) <= MAX_CONCURRENT_PROBES);
        assert!(peak.load(Ordering::SeqCst) > 1);
        assert_eq!(results[0].target, "target-0");
        assert_eq!(
            results.last().unwrap().target,
            format!("target-{}", MAX_PROBE_TARGETS - 1)
        );
    }

    #[tokio::test]
    async fn probe_supervisor_shutdown_awaits_batch_cleanup() {
        struct DropSignal(Option<tokio::sync::oneshot::Sender<()>>);

        impl Drop for DropSignal {
            fn drop(&mut self) {
                if let Some(signal) = self.0.take() {
                    let _ = signal.send(());
                }
            }
        }

        let mut tasks = JoinSet::new();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
        tasks.spawn(async move {
            let _drop_signal = DropSignal(Some(dropped_tx));
            let _ = started_tx.send(());
            std::future::pending::<Vec<LatencyProbe>>().await
        });
        started_rx.await.unwrap();

        shutdown_probe_tasks(&mut tasks).await;
        tokio::time::timeout(Duration::from_secs(1), dropped_rx)
            .await
            .unwrap()
            .unwrap();
        assert!(tasks.is_empty());
    }

    fn test_service_config() -> ServiceConfig {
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

    fn probe(target: &str, latency_ms: f64) -> LatencyProbe {
        LatencyProbe {
            target: target.into(),
            host: "192.0.2.1".into(),
            latency_ms: Some(latency_ms),
            status: "good".into(),
            category: "test".into(),
        }
    }

    fn device_snapshot() -> Arc<crate::ws::protocol::DashboardSnapshot> {
        let value = serde_json::json!({
            "system": {
                "model": "dev", "version": "", "uptime": "", "uptime_seconds": 0,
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

    #[tokio::test]
    async fn probe_results_publish_a_service_stream_snapshot() {
        let realtime = ServiceRealtime::new();
        let state = ProbeServiceHandle::new();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let service = ProbeService::new(
            Arc::new(RwLock::new(test_service_config())),
            Arc::new(RwLock::new(Vec::new())),
            state,
            realtime.clone(),
            default_probe_runner(),
            None,
            shutdown_rx,
        );

        let (baseline, mut receiver) = realtime.subscribe();
        assert_eq!(baseline.sequence, 0);
        assert!(baseline.snapshot.is_none());

        service.record_probe_results(vec![probe("dns", 5.0)]).await;
        let event = receiver.recv().await.unwrap();
        assert_eq!(event.sequence, 1);
        assert_eq!(event.data.latency_probes.len(), 1);
        assert_eq!(event.data.latency_probes[0].target, "dns");
        assert_eq!(event.data.stability.online_rate, 100.0);
        assert!(!event.data.timestamp.is_empty());

        service
            .record_probe_results(vec![probe("dns", 5.0), probe("cdn", 40.0)])
            .await;
        let event = receiver.recv().await.unwrap();
        assert_eq!(event.sequence, 2);
        assert_eq!(event.data.latency_probes.len(), 2);
        drop(shutdown_tx);
    }

    #[tokio::test]
    async fn service_stream_lag_recovers_from_its_own_baseline() {
        let realtime = ServiceRealtime::new();
        let (baseline, mut receiver) = realtime.subscribe();
        assert_eq!(baseline.sequence, 0);

        for _ in 0..SERVICE_EVENT_BUFFER + 4 {
            realtime.publish(ServiceRealtimeSnapshot::empty());
        }

        match receiver.recv().await {
            Err(broadcast::error::RecvError::Lagged(count)) => assert!(count > 0),
            other => panic!("expected a lag report, got {other:?}"),
        }

        let baseline = realtime.baseline();
        assert_eq!(baseline.sequence, (SERVICE_EVENT_BUFFER + 4) as u64);
        assert!(baseline.snapshot.is_some());
        // A fresh subscriber registers after the lag and sees the same cursor.
        let (fresh, _) = realtime.subscribe();
        assert_eq!(fresh.sequence, baseline.sequence);
    }

    #[tokio::test]
    async fn service_publication_does_not_touch_device_snapshots() {
        let cache = crate::poller::snapshot_cache::SnapshotCache::new();
        let realtime = ServiceRealtime::new();

        realtime.publish(ServiceRealtimeSnapshot::empty());
        assert!(matches!(
            cache.recover("dev-a").await,
            crate::poller::snapshot_cache::DeviceRecovery::Unknown
        ));

        let (_, mut service_receiver) = realtime.subscribe();
        assert!(
            cache
                .publish(
                    "dev-a",
                    0,
                    device_snapshot(),
                    Some(crate::poller::snapshot_cache::PublishedChange::Snapshot),
                )
                .await
        );
        assert!(
            service_receiver.try_recv().is_err(),
            "a device publication never enters the service stream"
        );
        assert_eq!(realtime.baseline().sequence, 1);
        let crate::poller::snapshot_cache::DeviceRecovery::Active(baseline) =
            cache.recover("dev-a").await
        else {
            panic!("the device publication must cache its snapshot");
        };
        assert!(baseline.snapshot.is_some());
    }
}
