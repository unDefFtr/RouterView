use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{Datelike, Timelike};
use futures_util::FutureExt;
use serde::Serialize;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tracing::{debug, error, info, warn};

use super::coordinator::DeviceRuntimeSpec;
use super::lifecycle::{BlockingJobTracker, DeviceLifecycle};
use super::services::ProbeServiceHandle;
use super::snapshot_cache::{PublishedChange, SnapshotCache};
use crate::backends::{
    InterfaceEntry, RouterBackend, RouterConnectionConfig, RouterData, RouterType,
};
use crate::db::{
    CounterCheckpointInput, DatabaseError, ManagedRouterBinding, TrafficDb, TrafficGapInput,
    TrafficQuality, TrafficQuery, TrafficSampleInput,
};
use crate::error::AppError;
use crate::ws::protocol::{DashboardSnapshot, DashboardUpdate, IspStability, TrafficPoint};

const MAX_RECONNECT_DELAY_SECS: u64 = 30;
const AGGREGATE_INTERFACE_KEY: &str = "__aggregate__";
const EXACT_TRAFFIC_SOURCE: &str = "routeros-counter";

#[derive(Debug, Clone)]
struct CounterBaseline {
    rx_counter: u64,
    tx_counter: u64,
    observed_at_ms: i64,
    monotonic: Instant,
    uptime_seconds: Option<u64>,
    boot_epoch_seconds: Option<i64>,
    reboot_marker: Option<String>,
    member_signature: Option<String>,
}

#[derive(Debug)]
struct CounterObservation<'a> {
    binding: ManagedRouterBinding,
    interface_id: i64,
    rx_counter: u64,
    tx_counter: u64,
    observed_at_ms: i64,
    monotonic: Instant,
    uptime_seconds: Option<u64>,
    member_signature: Option<&'a str>,
    forced_gap: Option<(&'a str, &'a str)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CounterPersistenceOutcome {
    Initialized,
    ExactSample,
    Gap,
}

struct ExactPersistenceResult {
    router_id: i64,
    aggregate_interface_id: i64,
    errors: Vec<String>,
}

/// Outcome of one poll cycle. `Fenced` and `Cancelled` both end the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TickOutcome {
    Continue,
    Cancelled,
    Fenced,
}

/// Why a blocking observation job produced no result to publish.
#[derive(Debug)]
enum ObservationFailure {
    /// The durable managed binding moved; the observation must be discarded.
    Fenced,
    /// Resolve or transform failed before the snapshot existed.
    Storage(String),
}

/// Everything one blocking observation job produced, applied only under the
/// per-device apply gate after the durable binding is rechecked.
struct PersistedObservation {
    snapshot: DashboardSnapshot,
    baselines: HashMap<i64, CounterBaseline>,
    prev_counters: HashMap<String, (u64, u64)>,
    prev_uptime_seconds: Option<u64>,
    last_successful_sample_at: Instant,
    storage_errors: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PollReadinessState {
    Starting,
    Ready,
    Degraded,
    Stopped,
}

/// Observable health of one device worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PollReadiness {
    pub state: PollReadinessState,
    pub router_connected: bool,
    pub consecutive_failures: u32,
    pub last_successful_poll: Option<String>,
    #[serde(skip)]
    pub last_successful_at: Option<Instant>,
    pub last_error: Option<String>,
}

impl PollReadiness {
    pub(crate) fn starting() -> Self {
        Self {
            state: PollReadinessState::Starting,
            router_connected: false,
            consecutive_failures: 0,
            last_successful_poll: None,
            last_successful_at: None,
            last_error: None,
        }
    }

    pub(crate) fn stopped(message: impl Into<String>) -> Self {
        let mut readiness = Self::starting();
        readiness.state = PollReadinessState::Stopped;
        readiness.last_error = Some(message.into());
        readiness
    }
}

#[derive(Debug)]
pub(crate) enum WorkerCommand {
    SetPollInterval(Duration),
    Stop,
}

/// One independent device runtime. It owns the Adapter instance, connection
/// version, reconnect/backoff state, polling timer, counter baselines, snapshot
/// diff cache, live traffic buffers and readiness.
pub(crate) struct DeviceWorker {
    spec: DeviceRuntimeSpec,
    connector: BackendConnector,
    traffic_db: Arc<TrafficDb>,
    snapshot_cache: Arc<SnapshotCache>,
    probe_state: ProbeServiceHandle,
    client: Option<Box<dyn RouterBackend>>,
    /// Previous poll's interface byte counters, keyed by interface name.
    prev_counters: HashMap<String, (u64, u64)>,
    /// Router uptime paired with `prev_counters` for reboot detection.
    prev_uptime_seconds: Option<u64>,
    /// Completion time of the previous successful sample.
    last_successful_sample_at: Option<Instant>,
    /// Per-interface durable counter baselines. Entries advance only after the
    /// corresponding sample/gap and checkpoint transaction succeeds.
    exact_counter_baselines: HashMap<i64, CounterBaseline>,
    /// Previous poll's full snapshot for diffing.
    prev_snapshot: Option<DashboardSnapshot>,
    /// Whether this is the first successful poll.
    first_poll: bool,
    /// Accumulated traffic history for snapshot initialization.
    traffic_history: Vec<TrafficPoint>,
    /// Per-WAN traffic history buffers, keyed by WAN interface name.
    wan_traffic_history: HashMap<String, Vec<TrafficPoint>>,
    /// Consecutive failed reconnect attempts.
    reconnect_failures: u32,
    /// Earliest time another reconnect may be attempted.
    reconnect_not_before: Instant,
    /// Consecutive fetch/poll failures exposed through readiness.
    consecutive_poll_failures: u32,
    /// Short result-application and publication gate shared with the coordinator.
    lifecycle: Arc<DeviceLifecycle>,
    /// Tracks this worker's blocking observation jobs for the drain boundary.
    job_tracker: Arc<BlockingJobTracker>,
    /// In-flight observation job. At most one job is awaited at a time; a job
    /// abandoned by a stop remains tracked by `job_tracker`.
    jobs: JoinSet<Result<PersistedObservation, ObservationFailure>>,
    readiness_tx: watch::Sender<PollReadiness>,
    command_rx: mpsc::UnboundedReceiver<WorkerCommand>,
    stop_rx: watch::Receiver<bool>,
}

impl DeviceWorker {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        spec: DeviceRuntimeSpec,
        connector: BackendConnector,
        traffic_db: Arc<TrafficDb>,
        snapshot_cache: Arc<SnapshotCache>,
        probe_state: ProbeServiceHandle,
        lifecycle: Arc<DeviceLifecycle>,
        job_tracker: Arc<BlockingJobTracker>,
        readiness_tx: watch::Sender<PollReadiness>,
        command_rx: mpsc::UnboundedReceiver<WorkerCommand>,
        stop_rx: watch::Receiver<bool>,
    ) -> Self {
        Self {
            spec,
            connector,
            traffic_db,
            snapshot_cache,
            probe_state,
            client: None,
            prev_counters: HashMap::new(),
            prev_uptime_seconds: None,
            last_successful_sample_at: None,
            exact_counter_baselines: HashMap::new(),
            prev_snapshot: None,
            first_poll: true,
            traffic_history: Vec::with_capacity(7200),
            wan_traffic_history: HashMap::new(),
            reconnect_failures: 0,
            reconnect_not_before: Instant::now(),
            consecutive_poll_failures: 0,
            lifecycle,
            job_tracker,
            jobs: JoinSet::new(),
            readiness_tx,
            command_rx,
            stop_rx,
        }
    }

    fn clear_counter_baseline(&mut self) {
        self.prev_counters.clear();
        self.prev_uptime_seconds = None;
        self.last_successful_sample_at = None;
    }

    fn schedule_reconnect(&mut self) {
        self.reconnect_failures = self.reconnect_failures.saturating_add(1);
        self.reconnect_not_before = Instant::now() + reconnect_delay(self.reconnect_failures);
    }

    fn ready(&mut self) -> PollReadiness {
        self.consecutive_poll_failures = 0;
        PollReadiness {
            state: PollReadinessState::Ready,
            router_connected: true,
            consecutive_failures: 0,
            last_successful_poll: Some(chrono::Utc::now().to_rfc3339()),
            last_successful_at: Some(Instant::now()),
            last_error: None,
        }
    }

    fn poll_failure(&mut self, message: String) -> PollReadiness {
        self.client = None;
        self.first_poll = true;
        self.clear_counter_baseline();
        self.schedule_reconnect();
        self.consecutive_poll_failures = self.consecutive_poll_failures.saturating_add(1);
        let previous = self.readiness_tx.borrow().clone();
        PollReadiness {
            state: PollReadinessState::Degraded,
            router_connected: false,
            consecutive_failures: self.consecutive_poll_failures,
            last_successful_poll: previous.last_successful_poll,
            last_successful_at: previous.last_successful_at,
            last_error: Some(message),
        }
    }

    fn storage_failure(&mut self, message: String) -> PollReadiness {
        self.consecutive_poll_failures = self.consecutive_poll_failures.saturating_add(1);
        let previous = self.readiness_tx.borrow().clone();
        PollReadiness {
            state: PollReadinessState::Degraded,
            router_connected: true,
            consecutive_failures: self.consecutive_poll_failures,
            last_successful_poll: previous.last_successful_poll,
            last_successful_at: previous.last_successful_at,
            last_error: Some(message),
        }
    }

    fn connection_failure(&mut self, message: String) -> PollReadiness {
        self.consecutive_poll_failures = self.consecutive_poll_failures.saturating_add(1);
        let previous = self.readiness_tx.borrow().clone();
        PollReadiness {
            state: PollReadinessState::Degraded,
            router_connected: false,
            consecutive_failures: self.consecutive_poll_failures,
            last_successful_poll: previous.last_successful_poll,
            last_successful_at: previous.last_successful_at,
            last_error: Some(message),
        }
    }

    fn stopped(&self) -> PollReadiness {
        let previous = self.readiness_tx.borrow().clone();
        PollReadiness {
            state: PollReadinessState::Stopped,
            router_connected: false,
            consecutive_failures: previous.consecutive_failures,
            last_successful_poll: previous.last_successful_poll,
            last_successful_at: previous.last_successful_at,
            last_error: previous.last_error,
        }
    }

    /// Publish readiness under the apply gate and never for a stopped worker, so a
    /// deleted device cannot observe a post-tombstone state change.
    async fn publish_readiness(&self, readiness: PollReadiness) -> bool {
        let _gate = self.lifecycle.apply.clone().lock_owned().await;
        if *self.stop_rx.borrow() {
            return false;
        }
        self.readiness_tx.send_replace(readiness);
        true
    }

    async fn publish_connection_status(&self, last_poll: Option<String>) -> bool {
        let _gate = self.lifecycle.apply.clone().lock_owned().await;
        if *self.stop_rx.borrow() {
            return false;
        }
        self.snapshot_cache
            .publish_connection_status(
                &self.spec.device_id,
                self.spec.binding.runtime_generation,
                false,
                last_poll,
            )
            .await;
        true
    }

    pub(crate) async fn run(mut self) {
        info!(
            device_id = %self.spec.device_id,
            router_id = self.spec.binding.router_id,
            poll_secs = self.spec.poll_interval.as_secs_f64(),
            "Device worker started"
        );

        let mut next_poll = tokio::time::Instant::now();
        if *self.stop_rx.borrow() {
            let readiness = self.stopped();
            self.readiness_tx.send_replace(readiness);
            return;
        }
        self.publish_connection_status(None).await;

        loop {
            tokio::select! {
                biased;
                changed = self.stop_rx.changed() => {
                    if changed.is_err() || *self.stop_rx.borrow() {
                        info!(device_id = %self.spec.device_id, "Device worker shutdown requested");
                        break;
                    }
                }
                command = self.command_rx.recv() => {
                    match command {
                        Some(WorkerCommand::SetPollInterval(interval)) => {
                            self.spec.poll_interval = interval;
                            next_poll = tokio::time::Instant::now() + interval;
                        }
                        Some(WorkerCommand::Stop) | None => break,
                    }
                }
                _ = tokio::time::sleep_until(next_poll) => {
                    match AssertUnwindSafe(self.poll_tick()).catch_unwind().await {
                        Ok(TickOutcome::Continue) => {}
                        Ok(TickOutcome::Cancelled) => {
                            info!(
                                device_id = %self.spec.device_id,
                                "Device worker stopped during a poll"
                            );
                            break;
                        }
                        Ok(TickOutcome::Fenced) => {
                            warn!(
                                device_id = %self.spec.device_id,
                                "Device worker fenced; dropping this runtime without publishing"
                            );
                            return;
                        }
                        Err(_) => {
                            error!(
                                device_id = %self.spec.device_id,
                                "Poll tick panicked; isolating failure and rebuilding the router client"
                            );
                            let readiness = self.poll_failure("poll tick panicked".to_string());
                            self.publish_readiness(readiness).await;
                        }
                    }
                    next_poll = tokio::time::Instant::now() + self.spec.poll_interval;
                }
            }
        }

        let readiness = self.stopped();
        self.readiness_tx.send_replace(readiness);
    }

    /// Execute one poll cycle: connect and fetch outside every gate, persist in a
    /// tracked blocking job, then apply and publish under the apply gate.
    async fn poll_tick(&mut self) -> TickOutcome {
        if !self.try_connect().await {
            if *self.stop_rx.borrow() {
                return TickOutcome::Cancelled;
            }
            debug!(device_id = %self.spec.device_id, "Poll tick skipped - no router connection");
            self.publish_connection_status(Some(chrono::Utc::now().to_rfc3339()))
                .await;
            return TickOutcome::Continue;
        }

        let fetch = self
            .client
            .as_ref()
            .expect("client must be Some after a successful connect")
            .fetch_all();
        let data = tokio::select! {
            biased;
            _ = self.stop_rx.changed() => return TickOutcome::Cancelled,
            result = fetch => match result {
                Ok(data) => data,
                Err(error) => {
                    warn!(device_id = %self.spec.device_id, "Poll failed: {error}");
                    let readiness = self.poll_failure(error.to_string());
                    self.publish_readiness(readiness).await;
                    self.publish_connection_status(Some(chrono::Utc::now().to_rfc3339()))
                        .await;
                    return TickOutcome::Continue;
                }
            },
        };
        if *self.stop_rx.borrow() {
            return TickOutcome::Cancelled;
        }

        let wan_names = crate::poller::transform::wan_interface_names(&data);
        {
            // Count the job before it is enqueued so a concurrent drain either
            // observes the permit or a stop, never an idle tracker.
            let _gate = self.lifecycle.apply.clone().lock_owned().await;
            if *self.stop_rx.borrow() {
                return TickOutcome::Cancelled;
            }
            let permit = self.job_tracker.track();
            let input = ObservationInput {
                traffic_db: self.traffic_db.clone(),
                binding: self.spec.binding,
                host: self.spec.connection.host.clone(),
                data,
                wan_names,
                baselines: self.exact_counter_baselines.clone(),
                prev_counters: self.prev_counters.clone(),
                prev_uptime_seconds: self.prev_uptime_seconds,
                last_successful_sample_at: self.last_successful_sample_at,
            };
            self.jobs.spawn_blocking(move || {
                let _permit = permit;
                run_observation(input)
            });
        }

        let joined = tokio::select! {
            biased;
            _ = self.stop_rx.changed() => return TickOutcome::Cancelled,
            joined = self.jobs.join_next() => joined,
        };
        let observed = match joined {
            Some(Ok(Ok(observed))) => observed,
            Some(Ok(Err(ObservationFailure::Fenced))) => {
                info!(
                    device_id = %self.spec.device_id,
                    "Observation fenced; discarding the result"
                );
                return TickOutcome::Fenced;
            }
            Some(Ok(Err(ObservationFailure::Storage(message)))) => {
                let readiness = self.storage_failure(message);
                self.publish_readiness(readiness).await;
                return TickOutcome::Continue;
            }
            Some(Err(error)) => {
                let readiness =
                    self.storage_failure(format!("traffic persistence task failed: {error}"));
                self.publish_readiness(readiness).await;
                return TickOutcome::Continue;
            }
            None => return TickOutcome::Continue,
        };

        // Probes are collected outside the gate; only the merge is gated.
        let probe_snapshot = self.probe_state.snapshot().await;
        let _gate = self.lifecycle.apply.clone().lock_owned().await;
        if *self.stop_rx.borrow() {
            return TickOutcome::Cancelled;
        }
        #[cfg(test)]
        self.lifecycle.run_before_publish_hook();
        match self
            .traffic_db
            .managed_binding_is_current(self.spec.binding)
        {
            Ok(true) => {}
            Ok(false) => {
                info!(
                    device_id = %self.spec.device_id,
                    "Device binding moved before publication; discarding the result"
                );
                return TickOutcome::Fenced;
            }
            Err(error) => {
                let readiness = self.storage_failure(format!("device fence check failed: {error}"));
                self.readiness_tx.send_replace(readiness);
                return TickOutcome::Continue;
            }
        }

        let mut snapshot = observed.snapshot;
        snapshot.latency_probes = probe_snapshot.results;
        snapshot.stability = probe_snapshot.stability;

        // Traffic history: push the latest point and prune to the 6h window.
        let latest_pt = { snapshot.traffic.points.first().cloned() };
        if let Some(pt) = &latest_pt {
            self.traffic_history.push(pt.clone());
            let cutoff = chrono::Utc::now() - chrono::Duration::hours(6);
            self.traffic_history.retain(|p| {
                chrono::DateTime::parse_from_rfc3339(&p.timestamp)
                    .map(|ts| ts.with_timezone(&chrono::Utc) >= cutoff)
                    .unwrap_or(false)
            });
            snapshot.traffic.points = self.traffic_history.clone();
        }

        for wan_pt in &snapshot.wan_traffic_points {
            if let Some(wan_name) = &wan_pt.wan_name {
                let buffer = self
                    .wan_traffic_history
                    .entry(wan_name.clone())
                    .or_insert_with(|| Vec::with_capacity(7200));
                buffer.push(wan_pt.clone());
                let cutoff = chrono::Utc::now() - chrono::Duration::hours(6);
                buffer.retain(|p| {
                    chrono::DateTime::parse_from_rfc3339(&p.timestamp)
                        .map(|ts| ts.with_timezone(&chrono::Utc) >= cutoff)
                        .unwrap_or(false)
                });
            }
        }

        // Apply the authoritative overrides before caching, so an older poll
        // cannot undo a committed override.
        crate::db::apply_device_overrides(
            &mut snapshot.wifi,
            &self.traffic_db,
            self.spec.binding.router_id,
        );
        // One diff decides the scoped v2 frame.
        let update = if self.first_poll {
            None
        } else {
            self.prev_snapshot
                .as_ref()
                .map(|prev| diff_snapshots(prev, &snapshot))
                .filter(has_changes)
                .map(Arc::new)
        };
        let change = if self.first_poll {
            Some(PublishedChange::Snapshot)
        } else {
            update.clone().map(PublishedChange::Update)
        };
        self.snapshot_cache
            .publish(
                &self.spec.device_id,
                self.spec.binding.runtime_generation,
                Arc::new(snapshot.clone()),
                change,
            )
            .await;

        self.exact_counter_baselines = observed.baselines;
        self.prev_counters = observed.prev_counters;
        self.prev_uptime_seconds = observed.prev_uptime_seconds;
        self.last_successful_sample_at = Some(observed.last_successful_sample_at);

        if self.first_poll {
            info!(
                device_id = %self.spec.device_id,
                "First poll successful - sending snapshot"
            );
            self.first_poll = false;
        }
        self.prev_snapshot = Some(snapshot);

        let readiness = if observed.storage_errors.is_empty() {
            self.ready()
        } else {
            self.storage_failure(observed.storage_errors.join("; "))
        };
        self.readiness_tx.send_replace(readiness);
        TickOutcome::Continue
    }

    /// Attempt to connect using this worker's immutable connection version.
    async fn try_connect(&mut self) -> bool {
        if self.client.is_some() {
            return true;
        }
        if self.spec.connection.password.is_empty() {
            let readiness = self.connection_failure("router credentials are not configured".into());
            self.publish_readiness(readiness).await;
            return false;
        }
        if *self.stop_rx.borrow() {
            return false;
        }
        if Instant::now() < self.reconnect_not_before {
            debug!(
                device_id = %self.spec.device_id,
                "Device worker: reconnect deferred for {:?}",
                self.reconnect_not_before
                    .saturating_duration_since(Instant::now())
            );
            return false;
        }

        let connector = self.connector.clone();
        let connection = self.spec.connection.clone();
        let connect = connector(connection);
        let result = tokio::select! {
            biased;
            _ = self.stop_rx.changed() => {
                return false;
            }
            result = connect => result,
        };

        match result {
            Ok(client) => {
                if *self.stop_rx.borrow() {
                    return false;
                }
                info!(
                    device_id = %self.spec.device_id,
                    host = %self.spec.connection.host,
                    port = self.spec.connection.port,
                    scheme = %self.spec.connection.scheme,
                    "Device worker connected to router"
                );
                self.client = Some(client);
                self.first_poll = true;
                self.reconnect_failures = 0;
                self.reconnect_not_before = Instant::now();
                true
            }
            Err(error) => {
                self.schedule_reconnect();
                warn!(
                    device_id = %self.spec.device_id,
                    "Device worker reconnect failed ({error}); next attempt in {:?}",
                    self.reconnect_not_before
                        .saturating_duration_since(Instant::now())
                );
                let readiness = self.connection_failure(error.to_string());
                self.publish_readiness(readiness).await;
                false
            }
        }
    }
}

/// Owned inputs of one blocking observation job. Everything the job needs is
/// captured before the worker releases the apply gate.
struct ObservationInput {
    traffic_db: Arc<TrafficDb>,
    binding: ManagedRouterBinding,
    host: String,
    data: RouterData,
    wan_names: Vec<String>,
    baselines: HashMap<i64, CounterBaseline>,
    prev_counters: HashMap<String, (u64, u64)>,
    prev_uptime_seconds: Option<u64>,
    last_successful_sample_at: Option<Instant>,
}

/// Resolve the durable identity, persist exact traffic, and transform the
/// observation. Runs on a blocking thread without the apply gate; the durable
/// fence inside each write is authoritative.
fn run_observation(input: ObservationInput) -> Result<PersistedObservation, ObservationFailure> {
    let ObservationInput {
        traffic_db,
        binding,
        host,
        data,
        wan_names,
        mut baselines,
        prev_counters,
        prev_uptime_seconds,
        last_successful_sample_at,
    } = input;
    let sampled_at = data.counter_sample_time.monotonic;
    let sampled_at_ms = data.counter_sample_time.unix_ms;

    match traffic_db.resolve_router(
        binding,
        data.system.hardware_identity.as_deref(),
        &host,
        sampled_at_ms,
    ) {
        Ok(router) => debug_assert_eq!(router.id, binding.router_id),
        Err(DatabaseError::FenceRejected { .. }) => return Err(ObservationFailure::Fenced),
        Err(error) => {
            return Err(ObservationFailure::Storage(format!(
                "router identity persistence failed: {error}"
            )))
        }
    }

    let mut storage_errors = Vec::new();
    let mut monthly_usage_gb = 0.0;
    match persist_exact_traffic(&traffic_db, &mut baselines, binding, &data, &wan_names) {
        Ok(result) => {
            debug_assert_eq!(result.router_id, binding.router_id);
            storage_errors.extend(result.errors);
            match monthly_usage_gb_v4(
                &traffic_db,
                binding.router_id,
                result.aggregate_interface_id,
                sampled_at_ms,
            ) {
                Ok(usage) => monthly_usage_gb = usage,
                Err(error) => storage_errors.push(format!("monthly traffic query failed: {error}")),
            }
        }
        Err(DatabaseError::FenceRejected { .. }) => return Err(ObservationFailure::Fenced),
        Err(error) => storage_errors.push(format!("traffic persistence failed: {error}")),
    }

    let sample_elapsed_secs = last_successful_sample_at
        .map(|previous| sampled_at.saturating_duration_since(previous).as_secs_f64());
    let current_counters: HashMap<String, (u64, u64)> = data
        .interfaces
        .iter()
        .filter_map(|iface| Some((iface.name.clone(), (iface.rx_byte?, iface.tx_byte?))))
        .collect();
    let current_uptime_seconds = data.system.uptime_seconds;
    let ip_allocations = data
        .dhcp_leases
        .iter()
        .filter(|l| l.status == "bound")
        .count() as u32;

    let previous_sample =
        last_successful_sample_at.map(|_| crate::poller::transform::PreviousCounterSample {
            counters: &prev_counters,
            uptime_seconds: prev_uptime_seconds,
            elapsed_secs: sample_elapsed_secs
                .expect("elapsed time must accompany a successful sample"),
        });
    let mut snapshot = crate::poller::transform::to_dashboard_snapshot(
        data,
        previous_sample,
        Vec::new(),
        IspStability {
            online_rate: 100.0,
            segments: vec![],
            window_minutes: 30,
        },
        monthly_usage_gb,
    )
    .map_err(|error| ObservationFailure::Storage(format!("snapshot transform failed: {error}")))?;
    snapshot.gateway.ip_allocations = ip_allocations;

    Ok(PersistedObservation {
        snapshot,
        baselines,
        prev_counters: current_counters,
        prev_uptime_seconds: current_uptime_seconds,
        last_successful_sample_at: sampled_at,
        storage_errors,
    })
}

/// Compute a shallow diff between two snapshots.
fn diff_snapshots(prev: &DashboardSnapshot, current: &DashboardSnapshot) -> DashboardUpdate {
    let traffic = current.traffic.points.last().cloned();

    DashboardUpdate {
        system: if prev.system != current.system {
            Some(current.system.clone())
        } else {
            None
        },
        gateway: if prev.gateway != current.gateway {
            Some(current.gateway.clone())
        } else {
            None
        },
        interfaces: if prev.interfaces != current.interfaces {
            Some(current.interfaces.clone())
        } else {
            None
        },
        isp: if prev.isp != current.isp {
            Some(current.isp.clone())
        } else {
            None
        },
        traffic,
        latency_probes: if prev.latency_probes != current.latency_probes {
            Some(current.latency_probes.clone())
        } else {
            None
        },
        wifi: if prev.wifi != current.wifi {
            Some(current.wifi.clone())
        } else {
            None
        },
        stability: if prev.stability != current.stability {
            Some(current.stability.clone())
        } else {
            None
        },
        interface_statuses: if prev.interface_statuses != current.interface_statuses {
            Some(current.interface_statuses.clone())
        } else {
            None
        },
        timestamp: current.timestamp.clone(),
        wans: if prev.wans != current.wans {
            Some(current.wans.clone())
        } else {
            None
        },
        wans_isp: if prev.wans_isp != current.wans_isp {
            Some(current.wans_isp.clone())
        } else {
            None
        },
        wan_traffic_points: if !current.wan_traffic_points.is_empty() {
            Some(current.wan_traffic_points.clone())
        } else {
            None
        },
    }
}

/// Check if a differential update has any actual changes.
fn has_changes(update: &DashboardUpdate) -> bool {
    update.system.is_some()
        || update.gateway.is_some()
        || update.interfaces.is_some()
        || update.isp.is_some()
        || update.traffic.is_some()
        || update.latency_probes.is_some()
        || update.wifi.is_some()
        || update.stability.is_some()
        || update.interface_statuses.is_some()
        || update.wans.is_some()
        || update.wans_isp.is_some()
        || update.wan_traffic_points.is_some()
}

fn persist_exact_traffic(
    traffic_db: &TrafficDb,
    baselines: &mut HashMap<i64, CounterBaseline>,
    binding: ManagedRouterBinding,
    data: &RouterData,
    wan_names: &[String],
) -> Result<ExactPersistenceResult, DatabaseError> {
    let router_id = binding.router_id;
    let observed_at_ms = data.counter_sample_time.unix_ms;
    let active_interface_keys = data
        .interfaces
        .iter()
        .map(durable_interface_key)
        .collect::<HashSet<_>>();
    let mut interface_resolution_failed = false;
    let aggregate_interface = traffic_db.upsert_router_interface(
        binding,
        AGGREGATE_INTERFACE_KEY,
        "Aggregate",
        "aggregate",
        None,
        observed_at_ms,
    )?;
    let mut errors = Vec::new();
    let mut active_interface_ids = HashSet::from([aggregate_interface.id]);
    let mut aggregate_rx = 0_u64;
    let mut aggregate_tx = 0_u64;
    let mut aggregate_complete = !wan_names.is_empty();
    let mut aggregate_continuous = !wan_names.is_empty();
    let mut aggregate_members = Vec::with_capacity(wan_names.len());

    for wan_name in wan_names {
        let Some(interface) = data
            .interfaces
            .iter()
            .find(|interface| interface.name == *wan_name)
        else {
            aggregate_complete = false;
            interface_resolution_failed = true;
            errors.push(format!(
                "WAN interface {wan_name} disappeared during sampling"
            ));
            continue;
        };

        let interface_key = durable_interface_key(interface);
        let hardware_id =
            (!interface.mac_address.trim().is_empty()).then_some(interface.mac_address.as_str());
        let record = match traffic_db.upsert_router_interface(
            binding,
            &interface_key,
            &interface.name,
            "wan",
            hardware_id,
            observed_at_ms,
        ) {
            Ok(record) => record,
            Err(error @ DatabaseError::FenceRejected { .. }) => return Err(error),
            Err(error) => {
                aggregate_complete = false;
                interface_resolution_failed = true;
                errors.push(format!(
                    "failed to resolve WAN interface {}: {error}",
                    interface.name
                ));
                continue;
            }
        };
        active_interface_ids.insert(record.id);
        aggregate_members.push(record.id);
        if let Err(error) = traffic_db.project_observed_port(
            binding,
            record.id,
            &interface.name,
            &interface_key,
            observed_at_ms,
        ) {
            match error {
                DatabaseError::FenceRejected { .. } => return Err(error),
                error => warn!(
                    router_id,
                    interface_id = record.id,
                    %error,
                    "Observed port projection failed; continuing the poll"
                ),
            }
        }

        let (Some(rx_counter), Some(tx_counter)) = (interface.rx_byte, interface.tx_byte) else {
            aggregate_complete = false;
            baselines.remove(&record.id);
            errors.push(format!(
                "WAN interface {} omitted a byte counter; exact sampling paused",
                interface.name
            ));
            continue;
        };
        let observation = CounterObservation {
            binding,
            interface_id: record.id,
            rx_counter,
            tx_counter,
            observed_at_ms,
            monotonic: data.counter_sample_time.monotonic,
            uptime_seconds: data.system.uptime_seconds,
            member_signature: None,
            forced_gap: None,
        };
        match persist_counter_observation(traffic_db, baselines, &observation) {
            Ok(CounterPersistenceOutcome::ExactSample) => {}
            Ok(CounterPersistenceOutcome::Initialized | CounterPersistenceOutcome::Gap) => {
                aggregate_continuous = false;
            }
            Err(error @ DatabaseError::FenceRejected { .. }) => return Err(error),
            Err(error) => {
                aggregate_continuous = false;
                errors.push(format!(
                    "failed to persist WAN interface {}: {error}",
                    interface.name
                ));
            }
        }

        match (
            aggregate_rx.checked_add(rx_counter),
            aggregate_tx.checked_add(tx_counter),
        ) {
            (Some(rx), Some(tx)) => {
                aggregate_rx = rx;
                aggregate_tx = tx;
            }
            _ => {
                aggregate_complete = false;
                errors.push("aggregate WAN counters overflowed u64".to_string());
            }
        }
    }

    aggregate_members.sort_unstable();
    let aggregate_signature = aggregate_members
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    if aggregate_complete {
        let observation = CounterObservation {
            binding,
            interface_id: aggregate_interface.id,
            rx_counter: aggregate_rx,
            tx_counter: aggregate_tx,
            observed_at_ms,
            monotonic: data.counter_sample_time.monotonic,
            uptime_seconds: data.system.uptime_seconds,
            member_signature: Some(&aggregate_signature),
            forced_gap: (!aggregate_continuous).then_some((
                "wan_member_discontinuity",
                "one or more aggregate WAN members lacked an exact interval",
            )),
        };
        if let Err(error) = persist_counter_observation(traffic_db, baselines, &observation) {
            if let DatabaseError::FenceRejected { .. } = error {
                return Err(error);
            }
            errors.push(format!("failed to persist aggregate WAN traffic: {error}"));
        }
    } else {
        baselines.remove(&aggregate_interface.id);
    }

    baselines.retain(|interface_id, _| active_interface_ids.contains(interface_id));
    if !interface_resolution_failed {
        let active_interface_keys = active_interface_keys.into_iter().collect::<Vec<_>>();
        if let Err(error) =
            traffic_db.retire_absent_interfaces(binding, &active_interface_keys, observed_at_ms)
        {
            match error {
                DatabaseError::FenceRejected { .. } => return Err(error),
                error => warn!(
                    router_id,
                    %error,
                    "Interface retirement failed; it will be retried on the next poll"
                ),
            }
        }
    }
    Ok(ExactPersistenceResult {
        router_id,
        aggregate_interface_id: aggregate_interface.id,
        errors,
    })
}

fn durable_interface_key(interface: &InterfaceEntry) -> String {
    if interface.id.trim().is_empty() {
        format!("name:{}", interface.name)
    } else {
        format!("routeros:{}", interface.id)
    }
}

fn persist_counter_observation(
    traffic_db: &TrafficDb,
    baselines: &mut HashMap<i64, CounterBaseline>,
    observation: &CounterObservation<'_>,
) -> Result<CounterPersistenceOutcome, DatabaseError> {
    let current_marker = boot_marker(observation.observed_at_ms, observation.uptime_seconds);
    let rx_counter = observation.rx_counter.to_string();
    let tx_counter = observation.tx_counter.to_string();

    let Some(previous) = baselines.get(&observation.interface_id).cloned() else {
        let binding = observation.binding;
        let checkpoint = CounterCheckpointInput {
            router_id: binding.router_id,
            interface_id: observation.interface_id,
            rx_counter: &rx_counter,
            tx_counter: &tx_counter,
            observed_at_ms: observation.observed_at_ms,
            reboot_marker: current_marker.as_deref(),
        };
        if traffic_db.initialize_checkpoint_if_absent(binding, &checkpoint)? {
            baselines.insert(
                observation.interface_id,
                baseline_from_observation(observation, current_marker),
            );
            return Ok(CounterPersistenceOutcome::Initialized);
        }

        let existing = traffic_db
            .counter_checkpoint(binding.router_id, observation.interface_id)?
            .ok_or_else(|| {
                DatabaseError::Verification(
                    "counter checkpoint disappeared after initialization conflict".into(),
                )
            })?;
        if observation.observed_at_ms == existing.observed_at_ms
            && existing.rx_counter == rx_counter
            && existing.tx_counter == tx_counter
            && existing.reboot_marker.as_deref() == current_marker.as_deref()
        {
            baselines.insert(
                observation.interface_id,
                baseline_from_observation(observation, current_marker),
            );
            return Ok(CounterPersistenceOutcome::Initialized);
        }
        if observation.observed_at_ms <= existing.observed_at_ms {
            return Err(DatabaseError::Verification(format!(
                "counter sample timestamp {} does not advance checkpoint {}",
                observation.observed_at_ms, existing.observed_at_ms
            )));
        }
        let gap = TrafficGapInput {
            router_id: binding.router_id,
            interface_id: Some(observation.interface_id),
            started_at_ms: existing.observed_at_ms,
            ended_at_ms: observation.observed_at_ms,
            reason: "poller_discontinuity",
            details: Some("counter baseline was unavailable in the current process"),
        };
        traffic_db.commit_gap_and_checkpoint(binding, &gap, &checkpoint)?;
        baselines.insert(
            observation.interface_id,
            baseline_from_observation(observation, current_marker),
        );
        return Ok(CounterPersistenceOutcome::Gap);
    };

    if observation.observed_at_ms <= previous.observed_at_ms {
        return Err(DatabaseError::Verification(format!(
            "counter sample timestamp {} does not advance baseline {}",
            observation.observed_at_ms, previous.observed_at_ms
        )));
    }
    let elapsed = observation
        .monotonic
        .saturating_duration_since(previous.monotonic);
    let wall_elapsed_ms = observation
        .observed_at_ms
        .saturating_sub(previous.observed_at_ms);
    let current_boot_epoch =
        estimated_boot_epoch(observation.observed_at_ms, observation.uptime_seconds);
    let uptime_continuous =
        previous.uptime_seconds.is_some() && observation.uptime_seconds.is_some();
    let rebooted = previous
        .uptime_seconds
        .zip(observation.uptime_seconds)
        .is_some_and(|(previous, current)| current < previous)
        || previous
            .boot_epoch_seconds
            .zip(current_boot_epoch)
            .is_some_and(|(previous, current)| previous.abs_diff(current) > 5);
    let marker = if rebooted {
        current_marker
    } else {
        previous.reboot_marker.clone().or(current_marker)
    };
    let checkpoint = CounterCheckpointInput {
        router_id: observation.binding.router_id,
        interface_id: observation.interface_id,
        rx_counter: &rx_counter,
        tx_counter: &tx_counter,
        observed_at_ms: observation.observed_at_ms,
        reboot_marker: marker.as_deref(),
    };

    let member_changed = previous.member_signature.as_deref() != observation.member_signature;
    let clock_consistent = sampling_clocks_are_consistent(wall_elapsed_ms, elapsed);
    let elapsed_secs = elapsed.as_secs_f64();
    let rx_rate = crate::poller::transform::calculate_counter_rate(
        Some(previous.rx_counter),
        observation.rx_counter,
        previous.uptime_seconds,
        observation.uptime_seconds,
        Some(elapsed_secs),
    );
    let tx_rate = crate::poller::transform::calculate_counter_rate(
        Some(previous.tx_counter),
        observation.tx_counter,
        previous.uptime_seconds,
        observation.uptime_seconds,
        Some(elapsed_secs),
    );

    let exact_deltas = rx_rate
        .delta_bytes
        .zip(tx_rate.delta_bytes)
        .zip(rx_rate.bits_per_second.zip(tx_rate.bits_per_second));
    let exact_deltas = exact_deltas.and_then(|((rx, tx), (rx_bps, tx_bps))| {
        Some((
            i64::try_from(rx).ok()?,
            i64::try_from(tx).ok()?,
            rx_bps,
            tx_bps,
        ))
    });

    if !member_changed
        && observation.forced_gap.is_none()
        && !rebooted
        && uptime_continuous
        && clock_consistent
    {
        if let Some((download_bytes, upload_bytes, download_bps, upload_bps)) = exact_deltas {
            let sample = TrafficSampleInput {
                router_id: observation.binding.router_id,
                interface_id: observation.interface_id,
                started_at_ms: previous.observed_at_ms,
                ended_at_ms: observation.observed_at_ms,
                duration_ms: wall_elapsed_ms,
                download_bytes,
                upload_bytes,
                download_bps,
                upload_bps,
                quality: TrafficQuality::Exact,
                source: EXACT_TRAFFIC_SOURCE,
            };
            traffic_db.commit_sample_and_checkpoint(observation.binding, &sample, &checkpoint)?;
            baselines.insert(
                observation.interface_id,
                baseline_from_observation(observation, marker),
            );
            return Ok(CounterPersistenceOutcome::ExactSample);
        }
    }

    let (reason, details) = if member_changed {
        (
            "wan_membership_changed",
            "aggregate WAN interface membership changed",
        )
    } else if let Some(forced_gap) = observation.forced_gap {
        forced_gap
    } else if !uptime_continuous {
        (
            "uptime_unavailable",
            "router uptime was unavailable for reboot detection",
        )
    } else if rebooted {
        ("router_rebooted", "router uptime decreased between samples")
    } else if !clock_consistent {
        (
            "clock_discontinuity",
            "wall-clock and monotonic sample intervals diverged",
        )
    } else if matches!(
        rx_rate.transition,
        crate::poller::transform::CounterTransition::Reset
    ) || matches!(
        tx_rate.transition,
        crate::poller::transform::CounterTransition::Reset
    ) {
        ("counter_reset", "one or more interface counters decreased")
    } else if matches!(
        rx_rate.transition,
        crate::poller::transform::CounterTransition::InvalidElapsed
    ) || matches!(
        tx_rate.transition,
        crate::poller::transform::CounterTransition::InvalidElapsed
    ) {
        ("invalid_elapsed", "counter sample elapsed time was invalid")
    } else {
        (
            "counter_discontinuity",
            "counter delta could not be represented as an exact SQLite integer",
        )
    };
    let gap = TrafficGapInput {
        router_id: observation.binding.router_id,
        interface_id: Some(observation.interface_id),
        started_at_ms: previous.observed_at_ms,
        ended_at_ms: observation.observed_at_ms,
        reason,
        details: Some(details),
    };
    traffic_db.commit_gap_and_checkpoint(observation.binding, &gap, &checkpoint)?;
    baselines.insert(
        observation.interface_id,
        baseline_from_observation(observation, marker),
    );
    Ok(CounterPersistenceOutcome::Gap)
}

fn baseline_from_observation(
    observation: &CounterObservation<'_>,
    reboot_marker: Option<String>,
) -> CounterBaseline {
    CounterBaseline {
        rx_counter: observation.rx_counter,
        tx_counter: observation.tx_counter,
        observed_at_ms: observation.observed_at_ms,
        monotonic: observation.monotonic,
        uptime_seconds: observation.uptime_seconds,
        boot_epoch_seconds: estimated_boot_epoch(
            observation.observed_at_ms,
            observation.uptime_seconds,
        ),
        reboot_marker,
        member_signature: observation.member_signature.map(str::to_string),
    }
}

fn boot_marker(observed_at_ms: i64, uptime_seconds: Option<u64>) -> Option<String> {
    estimated_boot_epoch(observed_at_ms, uptime_seconds)
        .map(|boot_epoch| format!("boot-epoch:{boot_epoch}"))
}

fn estimated_boot_epoch(observed_at_ms: i64, uptime_seconds: Option<u64>) -> Option<i64> {
    uptime_seconds.map(|uptime| {
        let uptime = i64::try_from(uptime).unwrap_or(i64::MAX);
        observed_at_ms.div_euclid(1000).saturating_sub(uptime)
    })
}

fn sampling_clocks_are_consistent(wall_elapsed_ms: i64, monotonic_elapsed: Duration) -> bool {
    if wall_elapsed_ms <= 0 || monotonic_elapsed.is_zero() {
        return false;
    }
    let monotonic_ms = i64::try_from(monotonic_elapsed.as_millis()).unwrap_or(i64::MAX);
    let difference = wall_elapsed_ms.abs_diff(monotonic_ms);
    let tolerance = 250_u64.saturating_add(monotonic_ms.unsigned_abs() / 100);
    difference <= tolerance
}

fn monthly_usage_gb_v4(
    traffic_db: &TrafficDb,
    router_id: i64,
    aggregate_interface_id: i64,
    now_ms: i64,
) -> Result<f64, DatabaseError> {
    let now = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms).ok_or_else(|| {
        DatabaseError::Verification("counter sample contains an invalid Unix timestamp".into())
    })?;
    let month_start = now
        .with_day(1)
        .and_then(|value| value.with_hour(0))
        .and_then(|value| value.with_minute(0))
        .and_then(|value| value.with_second(0))
        .and_then(|value| value.with_nanosecond(0))
        .ok_or_else(|| DatabaseError::Verification("failed to calculate month boundary".into()))?;
    if month_start.timestamp_millis() >= now_ms {
        return Ok(0.0);
    }
    let result = traffic_db.query_traffic_v4(&TrafficQuery {
        router_id,
        interface_id: aggregate_interface_id,
        from_ms: month_start.timestamp_millis(),
        to_ms: now_ms,
        max_points: 1,
    })?;
    let download = result
        .totals
        .download_bytes
        .parse::<f64>()
        .map_err(|_| DatabaseError::Verification("invalid monthly download total".into()))?;
    let upload = result
        .totals
        .upload_bytes
        .parse::<f64>()
        .map_err(|_| DatabaseError::Verification("invalid monthly upload total".into()))?;
    Ok((download + upload) / 1_000_000_000.0)
}

/// Create a backend instance based on the router type in the connection config.
pub(crate) async fn connect_backend(
    config: RouterConnectionConfig,
) -> Result<Box<dyn RouterBackend>, AppError> {
    use crate::backends::routeros::client::RouterOsClient;

    match config.router_type {
        RouterType::RouterOs => {
            let client = RouterOsClient::connect(&config).await?;
            Ok(Box::new(client))
        }
    }
}

pub(crate) type BackendFuture =
    Pin<Box<dyn Future<Output = Result<Box<dyn RouterBackend>, AppError>> + Send>>;

/// Function used to construct one worker's Adapter. This is a construction seam,
/// not a replacement for `RouterBackend`.
pub type BackendConnector = Arc<dyn Fn(RouterConnectionConfig) -> BackendFuture + Send + Sync>;

pub(crate) fn routeros_connector() -> BackendConnector {
    Arc::new(|config| Box::pin(connect_backend(config)))
}

fn reconnect_delay(failures: u32) -> Duration {
    let exponent = failures.saturating_sub(1).min(5);
    Duration::from_secs((1u64 << exponent).min(MAX_RECONNECT_DELAY_SECS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn test_binding(router_id: i64) -> ManagedRouterBinding {
        ManagedRouterBinding {
            router_id,
            runtime_generation: 0,
        }
    }

    fn exact_traffic_fixture() -> (TrafficDb, i64, i64) {
        let db = TrafficDb::open(&PathBuf::from(":memory:")).unwrap();
        let router = db
            .create_test_router(Some("serial-1"), "192.0.2.1", 1_000)
            .unwrap();
        let interface = db
            .upsert_router_interface(
                test_binding(router.id),
                "routeros:*1",
                "wan1",
                "wan",
                Some("00:11:22:33:44:55"),
                1_000,
            )
            .unwrap();
        (db, router.id, interface.id)
    }

    fn observation(
        router_id: i64,
        interface_id: i64,
        counters: (u64, u64),
        observed_at_ms: i64,
        monotonic: Instant,
        uptime_seconds: u64,
        member_signature: Option<&str>,
    ) -> CounterObservation<'_> {
        CounterObservation {
            binding: test_binding(router_id),
            interface_id,
            rx_counter: counters.0,
            tx_counter: counters.1,
            observed_at_ms,
            monotonic,
            uptime_seconds: Some(uptime_seconds),
            member_signature,
            forced_gap: None,
        }
    }

    fn observation_with_optional_uptime(
        router_id: i64,
        interface_id: i64,
        rx_counter: u64,
        tx_counter: u64,
        observed_at_ms: i64,
        monotonic: Instant,
        uptime_seconds: Option<u64>,
    ) -> CounterObservation<'static> {
        CounterObservation {
            binding: test_binding(router_id),
            interface_id,
            rx_counter,
            tx_counter,
            observed_at_ms,
            monotonic,
            uptime_seconds,
            member_signature: None,
            forced_gap: None,
        }
    }

    fn router_data(
        sampled_at_ms: i64,
        monotonic: Instant,
        uptime_seconds: Option<u64>,
        wan_a: (u64, u64),
        wan_b: (u64, u64),
    ) -> RouterData {
        let interface = |id: &str, name: &str, counters: (u64, u64)| InterfaceEntry {
            id: id.into(),
            name: name.into(),
            iface_type: "ether".into(),
            mac_address: format!("00:11:22:33:44:{id}"),
            running: true,
            rx_byte: Some(counters.0),
            tx_byte: Some(counters.1),
            default_name: name.into(),
        };
        let route = |id: &str, interface: &str, distance| crate::backends::RouteEntry {
            id: id.into(),
            dst_address: "0.0.0.0/0".into(),
            gateway: "192.0.2.254".into(),
            gateway_status: "reachable".into(),
            interface: interface.into(),
            active: true,
            disabled: false,
            distance,
        };
        RouterData {
            counter_sample_time: crate::backends::CounterSampleTime {
                monotonic,
                unix_ms: sampled_at_ms,
            },
            system: crate::backends::SystemData {
                hardware_identity: Some("serial-1".into()),
                uptime: String::new(),
                uptime_seconds,
                cpu_load: 0.0,
                free_memory: 0,
                total_memory: 0,
                free_hdd: 0,
                total_hdd: 0,
                architecture_name: String::new(),
                board_name: String::new(),
                version: String::new(),
            },
            identity: crate::backends::IdentityData {
                name: "router".into(),
            },
            ip_addresses: vec![],
            ipv6_addresses: vec![],
            interfaces: vec![
                interface("1", "wan-a", wan_a),
                interface("2", "wan-b", wan_b),
            ],
            routes: vec![route("1", "wan-a", 1), route("2", "wan-b", 2)],
            ipv6_routes: vec![],
            arp_entries: vec![],
            ipv6_neighbors: vec![],
            dhcp_leases: vec![],
            wireless_clients: vec![],
            connection_count: 0,
            ipv6_connection_count: 0,
        }
    }

    #[test]
    fn reconnect_backoff_is_exponential_and_bounded() {
        let delays: Vec<_> = (1..=8).map(reconnect_delay).collect();

        assert_eq!(delays[0], Duration::from_secs(1));
        assert_eq!(delays[1], Duration::from_secs(2));
        assert_eq!(delays[2], Duration::from_secs(4));
        assert_eq!(delays[3], Duration::from_secs(8));
        assert_eq!(delays[4], Duration::from_secs(16));
        assert_eq!(delays[5], Duration::from_secs(30));
        assert_eq!(delays[6], Duration::from_secs(30));
        assert_eq!(delays[7], Duration::from_secs(30));
    }

    #[test]
    fn exact_counter_baseline_does_not_claim_initial_traffic() {
        let (db, router_id, interface_id) = exact_traffic_fixture();
        let mut baselines = HashMap::new();
        let started = Instant::now();

        persist_counter_observation(
            &db,
            &mut baselines,
            &observation(
                router_id,
                interface_id,
                (1_000, 2_000),
                1_000,
                started,
                100,
                None,
            ),
        )
        .unwrap();
        let initial = db
            .query_traffic_v4(&TrafficQuery {
                router_id,
                interface_id,
                from_ms: 0,
                to_ms: 1_001,
                max_points: 10,
            })
            .unwrap();
        assert!(initial.points.is_empty());
        assert_eq!(initial.coverage.covered_duration_ms, 0);

        persist_counter_observation(
            &db,
            &mut baselines,
            &observation(
                router_id,
                interface_id,
                (1_500, 2_750),
                6_000,
                started + Duration::from_secs(5),
                105,
                None,
            ),
        )
        .unwrap();
        let measured = db
            .query_traffic_v4(&TrafficQuery {
                router_id,
                interface_id,
                from_ms: 1_000,
                to_ms: 6_000,
                max_points: 10,
            })
            .unwrap();
        assert_eq!(measured.totals.exact_download_bytes, "500");
        assert_eq!(measured.totals.exact_upload_bytes, "750");
        assert_eq!(measured.coverage.exact_duration_ms, 5_000);
        assert_eq!(measured.coverage.gap_count, 0);
    }

    #[test]
    fn process_restart_records_gap_before_resuming_exact_samples() {
        let (db, router_id, interface_id) = exact_traffic_fixture();
        let started = Instant::now();
        let mut original_process = HashMap::new();
        persist_counter_observation(
            &db,
            &mut original_process,
            &observation(router_id, interface_id, (10, 20), 1_000, started, 100, None),
        )
        .unwrap();

        let mut restarted_process = HashMap::new();
        persist_counter_observation(
            &db,
            &mut restarted_process,
            &observation(
                router_id,
                interface_id,
                (110, 220),
                6_000,
                started + Duration::from_secs(5),
                105,
                None,
            ),
        )
        .unwrap();
        let restart_range = db
            .query_traffic_v4(&TrafficQuery {
                router_id,
                interface_id,
                from_ms: 1_000,
                to_ms: 6_000,
                max_points: 10,
            })
            .unwrap();
        assert_eq!(restart_range.totals.download_bytes, "0");
        assert_eq!(restart_range.coverage.gap_count, 1);

        persist_counter_observation(
            &db,
            &mut restarted_process,
            &observation(
                router_id,
                interface_id,
                (160, 300),
                11_000,
                started + Duration::from_secs(10),
                110,
                None,
            ),
        )
        .unwrap();
        let resumed = db
            .query_traffic_v4(&TrafficQuery {
                router_id,
                interface_id,
                from_ms: 6_000,
                to_ms: 11_000,
                max_points: 10,
            })
            .unwrap();
        assert_eq!(resumed.totals.exact_download_bytes, "50");
        assert_eq!(resumed.totals.exact_upload_bytes, "80");
    }

    #[test]
    fn reboot_with_higher_counters_is_a_gap_not_exact_traffic() {
        let (db, router_id, interface_id) = exact_traffic_fixture();
        let mut baselines = HashMap::new();
        let started = Instant::now();
        persist_counter_observation(
            &db,
            &mut baselines,
            &observation(
                router_id,
                interface_id,
                (100, 200),
                1_000,
                started,
                10_000,
                None,
            ),
        )
        .unwrap();
        persist_counter_observation(
            &db,
            &mut baselines,
            &observation(
                router_id,
                interface_id,
                (500, 700),
                6_000,
                started + Duration::from_secs(5),
                5,
                None,
            ),
        )
        .unwrap();

        let result = db
            .query_traffic_v4(&TrafficQuery {
                router_id,
                interface_id,
                from_ms: 1_000,
                to_ms: 6_000,
                max_points: 10,
            })
            .unwrap();
        assert_eq!(result.totals.download_bytes, "0");
        assert_eq!(result.coverage.gap_count, 1);
    }

    #[test]
    fn boot_epoch_detects_reboot_after_uptime_surpasses_old_value() {
        let (db, router_id, interface_id) = exact_traffic_fixture();
        let mut baselines = HashMap::new();
        let started = Instant::now();
        persist_counter_observation(
            &db,
            &mut baselines,
            &observation(
                router_id,
                interface_id,
                (100, 200),
                1_000,
                started,
                10_000,
                None,
            ),
        )
        .unwrap();

        let elapsed = Duration::from_secs(30_000);
        persist_counter_observation(
            &db,
            &mut baselines,
            &observation(
                router_id,
                interface_id,
                (50_000, 70_000),
                30_001_000,
                started + elapsed,
                20_000,
                None,
            ),
        )
        .unwrap();

        let result = db
            .query_traffic_v4(&TrafficQuery {
                router_id,
                interface_id,
                from_ms: 1_000,
                to_ms: 30_001_000,
                max_points: 10,
            })
            .unwrap();
        assert_eq!(result.totals.download_bytes, "0");
        assert_eq!(result.coverage.gap_count, 1);
    }

    #[test]
    fn missing_uptime_requires_two_continuous_observations_before_exact_traffic() {
        let (db, router_id, interface_id) = exact_traffic_fixture();
        let mut baselines = HashMap::new();
        let started = Instant::now();
        for (counter, timestamp, elapsed, uptime) in [
            (100, 1_000, 0, Some(100)),
            (150, 6_000, 5, None),
            (200, 11_000, 10, Some(110)),
            (250, 16_000, 15, Some(115)),
        ] {
            persist_counter_observation(
                &db,
                &mut baselines,
                &observation_with_optional_uptime(
                    router_id,
                    interface_id,
                    counter,
                    counter,
                    timestamp,
                    started + Duration::from_secs(elapsed),
                    uptime,
                ),
            )
            .unwrap();
        }

        let result = db
            .query_traffic_v4(&TrafficQuery {
                router_id,
                interface_id,
                from_ms: 1_000,
                to_ms: 16_000,
                max_points: 10,
            })
            .unwrap();
        assert_eq!(result.totals.exact_download_bytes, "50");
        assert_eq!(result.totals.exact_upload_bytes, "50");
        assert_eq!(result.coverage.exact_duration_ms, 5_000);
        assert_eq!(result.coverage.estimated_duration_ms, 0);
        assert_eq!(result.coverage.covered_duration_ms, 5_000);
        assert_eq!(result.coverage.gap_count, 2);
    }

    #[test]
    fn aggregate_gaps_when_one_member_reset_is_masked_by_another_member() {
        let db = TrafficDb::open(&PathBuf::from(":memory:")).unwrap();
        let router = db
            .create_test_router(Some("serial-1"), "192.0.2.1", 1_000)
            .unwrap();
        let started = Instant::now();
        let mut baselines = HashMap::new();
        let first = router_data(1_000, started, Some(100), (1_000, 1_000), (1_000, 1_000));
        let wan_names = crate::poller::transform::wan_interface_names(&first);
        let first_result = persist_exact_traffic(
            &db,
            &mut baselines,
            test_binding(router.id),
            &first,
            &wan_names,
        )
        .unwrap();

        let second = router_data(
            6_000,
            started + Duration::from_secs(5),
            Some(105),
            (0, 0),
            (3_000, 3_000),
        );
        let second_wans = crate::poller::transform::wan_interface_names(&second);
        persist_exact_traffic(
            &db,
            &mut baselines,
            test_binding(router.id),
            &second,
            &second_wans,
        )
        .unwrap();

        let aggregate = db
            .query_traffic_v4(&TrafficQuery {
                router_id: router.id,
                interface_id: first_result.aggregate_interface_id,
                from_ms: 1_000,
                to_ms: 6_000,
                max_points: 10,
            })
            .unwrap();
        assert_eq!(aggregate.totals.download_bytes, "0");
        assert_eq!(aggregate.totals.upload_bytes, "0");
        assert_eq!(aggregate.totals.exact_download_bytes, "0");
        assert_eq!(aggregate.totals.exact_upload_bytes, "0");
        assert_eq!(aggregate.coverage.exact_duration_ms, 0);
        assert_eq!(aggregate.coverage.covered_duration_ms, 0);
        assert_eq!(aggregate.coverage.gap_count, 1);

        let wan_b = db
            .traffic_interface_for_query(router.id, Some("wan-b"))
            .unwrap()
            .unwrap();
        let wan_b_result = db
            .query_traffic_v4(&TrafficQuery {
                router_id: router.id,
                interface_id: wan_b.id,
                from_ms: 1_000,
                to_ms: 6_000,
                max_points: 10,
            })
            .unwrap();
        assert_eq!(wan_b_result.totals.exact_download_bytes, "2000");
    }

    #[test]
    fn clock_step_larger_than_sampling_tolerance_creates_gap() {
        assert!(sampling_clocks_are_consistent(
            3_020,
            Duration::from_secs(3)
        ));
        assert!(!sampling_clocks_are_consistent(
            6_000,
            Duration::from_secs(3)
        ));
        assert!(!sampling_clocks_are_consistent(500, Duration::from_secs(3)));
    }

    #[test]
    fn failed_persistence_does_not_advance_the_durable_baseline() {
        let (db, router_id, interface_id) = exact_traffic_fixture();
        let mut baselines = HashMap::new();
        let started = Instant::now();
        persist_counter_observation(
            &db,
            &mut baselines,
            &observation(
                router_id,
                interface_id,
                (100, 200),
                1_000,
                started,
                100,
                None,
            ),
        )
        .unwrap();
        let before = baselines.get(&interface_id).unwrap().clone();

        let error = persist_counter_observation(
            &db,
            &mut baselines,
            &observation(
                router_id,
                interface_id,
                (150, 250),
                1_000,
                started + Duration::from_secs(5),
                105,
                None,
            ),
        )
        .unwrap_err();
        assert!(error.to_string().contains("does not advance baseline"));
        let after = baselines.get(&interface_id).unwrap();
        assert_eq!(after.rx_counter, before.rx_counter);
        assert_eq!(after.tx_counter, before.tx_counter);
        assert_eq!(after.observed_at_ms, before.observed_at_ms);
    }

    fn attach_managed_asset(db: &TrafficDb, router_id: i64) {
        let conn = db.test_connection();
        let workspace: i64 = conn
            .query_row(
                "SELECT id FROM workspaces WHERE name = 'Default'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO workspace_devices(router_id, workspace_id, added_at_ms)
             VALUES(?1, ?2, 1)",
            rusqlite::params![router_id, workspace],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO network_assets(asset_id, router_id, kind, name, revision,
                 created_at_ms, updated_at_ms)
             VALUES(?1, ?2, 'router', 'test-router', 0, 1, 1)",
            rusqlite::params![format!("asset-{router_id}"), router_id],
        )
        .unwrap();
    }

    #[test]
    fn failed_port_projection_does_not_fail_traffic_persistence() {
        let db = TrafficDb::open(&PathBuf::from(":memory:")).unwrap();
        let router = db
            .create_test_router(Some("serial-1"), "192.0.2.1", 1_000)
            .unwrap();
        attach_managed_asset(&db, router.id);
        db.test_connection()
            .execute_batch(
                "CREATE TRIGGER fail_port_projection BEFORE INSERT ON asset_ports
                 BEGIN SELECT RAISE(ABORT, 'forced projection failure'); END;",
            )
            .unwrap();
        let mut baselines = HashMap::new();
        let started = Instant::now();
        let first = router_data(1_000, started, Some(100), (100, 100), (100, 100));
        persist_exact_traffic(
            &db,
            &mut baselines,
            test_binding(router.id),
            &first,
            &crate::poller::transform::wan_interface_names(&first),
        )
        .unwrap();
        let second = router_data(
            6_000,
            started + Duration::from_secs(5),
            Some(105),
            (200, 200),
            (200, 200),
        );
        persist_exact_traffic(
            &db,
            &mut baselines,
            test_binding(router.id),
            &second,
            &crate::poller::transform::wan_interface_names(&second),
        )
        .unwrap();

        let conn = db.test_connection();
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM asset_ports", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert!(
            conn.query_row(
                "SELECT COUNT(*) FROM traffic_samples WHERE router_id = ?1",
                [router.id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
                > 0,
            "traffic samples must survive a failed port projection"
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM counter_checkpoints WHERE router_id = ?1",
                [router.id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            3
        );
    }

    #[test]
    fn interface_retirement_marks_absent_interfaces_and_clears_on_reappearance() {
        let db = TrafficDb::open(&PathBuf::from(":memory:")).unwrap();
        let router = db.create_test_router(None, "192.0.2.1", 1_000).unwrap();
        let binding = test_binding(router.id);
        let mut baselines = HashMap::new();
        let started = Instant::now();
        let first = router_data(1_000, started, Some(100), (100, 100), (100, 100));
        persist_exact_traffic(
            &db,
            &mut baselines,
            binding,
            &first,
            &crate::poller::transform::wan_interface_names(&first),
        )
        .unwrap();

        let mut second = router_data(
            6_000,
            started + Duration::from_secs(5),
            Some(105),
            (200, 200),
            (200, 200),
        );
        second
            .interfaces
            .retain(|interface| interface.name == "wan-a");
        second.routes.retain(|route| route.interface == "wan-a");
        persist_exact_traffic(
            &db,
            &mut baselines,
            binding,
            &second,
            &crate::poller::transform::wan_interface_names(&second),
        )
        .unwrap();

        let retired: Vec<(String, Option<i64>)> = db
            .test_connection()
            .prepare(
                "SELECT interface_key, retired_at_ms FROM router_interfaces
                 WHERE router_id = ?1 ORDER BY interface_key",
            )
            .unwrap()
            .query_map([router.id], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            retired,
            vec![
                ("__aggregate__".into(), None),
                ("routeros:1".into(), None),
                ("routeros:2".into(), Some(6_000)),
            ]
        );

        let third = router_data(
            11_000,
            started + Duration::from_secs(10),
            Some(110),
            (300, 300),
            (300, 300),
        );
        persist_exact_traffic(
            &db,
            &mut baselines,
            binding,
            &third,
            &crate::poller::transform::wan_interface_names(&third),
        )
        .unwrap();
        let retired: Option<i64> = db
            .test_connection()
            .query_row(
                "SELECT retired_at_ms FROM router_interfaces
                 WHERE router_id = ?1 AND interface_key = 'routeros:2'",
                [router.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(retired, None);
    }
}
