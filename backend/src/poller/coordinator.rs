use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{broadcast, mpsc, watch, RwLock};
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

use super::lifecycle::{BlockingJobTracker, DeviceLifecycle};
use super::services::{
    default_probe_runner, MaintenanceService, MaintenanceServiceHandle, ProbeRunner, ProbeService,
    ProbeServiceHandle, ServiceRealtime, MAINTENANCE_INTERVAL,
};
use super::snapshot_cache::SnapshotCache;
#[cfg(test)]
use super::worker::PollReadinessState;
use super::worker::{BackendConnector, DeviceWorker, PollReadiness, WorkerCommand};
use crate::backends::{RouterConnectionConfig, RouterType};
use crate::config_store::ServiceConfig;
use crate::db::device_config::ManagedDeviceConfig;
use crate::db::{ManagedRouterBinding, TombstoneOutcome, TrafficDb};
use crate::error::AppError;
use crate::ws::protocol::ServerMessage;

const WORKER_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Immutable version of one managed device's runtime configuration.
#[derive(Debug, Clone)]
pub(crate) struct DeviceRuntimeSpec {
    pub device_id: String,
    pub binding: ManagedRouterBinding,
    pub connection: RouterConnectionConfig,
    pub poll_interval: Duration,
    /// Only the durable legacy publisher may write the unscoped WebSocket stream.
    pub legacy_publish: bool,
}

impl DeviceRuntimeSpec {
    pub(crate) fn from_device_config(
        device_id: String,
        binding: ManagedRouterBinding,
        config: &ManagedDeviceConfig,
        allow_insecure_http: bool,
        legacy_publish: bool,
    ) -> Result<Self, AppError> {
        let router_type = match config.router_type.as_str() {
            "routeros" => RouterType::RouterOs,
            _ => {
                return Err(AppError::InvalidData(
                    "unsupported managed router type".into(),
                ))
            }
        };
        let password = String::from_utf8(config.password.clone().unwrap_or_default())
            .map_err(|_| AppError::Secret("router password is not valid UTF-8".into()))?;
        Ok(Self {
            device_id,
            binding,
            connection: RouterConnectionConfig {
                router_type,
                host: config.host.clone(),
                port: config.port,
                scheme: config.scheme.clone(),
                username: config.username.clone(),
                password,
                accept_invalid_certs: config.accept_invalid_certs,
                allow_insecure_http,
            },
            poll_interval: Duration::from_secs(config.poll_interval_secs.max(1)),
            legacy_publish,
        })
    }
}

#[derive(Clone)]
pub(crate) struct CoordinatorOptions {
    pub probe_runner: ProbeRunner,
    pub maintenance_interval: Duration,
    pub probe_interval: Option<Duration>,
    /// Deadline for stopping a worker and draining its blocking jobs.
    pub drain_timeout: Duration,
}

impl Default for CoordinatorOptions {
    fn default() -> Self {
        Self {
            probe_runner: default_probe_runner(),
            maintenance_interval: MAINTENANCE_INTERVAL,
            probe_interval: None,
            drain_timeout: WORKER_DRAIN_TIMEOUT,
        }
    }
}

struct DeviceSlot {
    /// Serializes lifecycle commands for this device.
    command: Arc<tokio::sync::Mutex<()>>,
    /// Short result-application and publication gate shared with the worker.
    lifecycle: Arc<DeviceLifecycle>,
    /// Tracks the worker's blocking observation jobs.
    jobs: Arc<BlockingJobTracker>,
    /// Current runtime. Never held across an await boundary.
    runtime: std::sync::Mutex<Option<RuntimeEntry>>,
}

struct RuntimeEntry {
    spec: DeviceRuntimeSpec,
    command_tx: mpsc::UnboundedSender<WorkerCommand>,
    stop_tx: watch::Sender<bool>,
    handle: JoinHandle<()>,
    jobs: Arc<BlockingJobTracker>,
}

/// Snapshot of a live runtime used to keep the runtime mutex out of awaits.
struct RuntimeEntryView {
    spec: DeviceRuntimeSpec,
    command_tx: mpsc::UnboundedSender<WorkerCommand>,
    stop_tx: watch::Sender<bool>,
}

impl RuntimeEntry {
    /// Stop the worker, join its task, and wait for every tracked blocking job.
    /// Success therefore means no further observation can reach this device.
    async fn drain(mut self, drain_timeout: Duration) -> Result<(), String> {
        let _ = self.stop_tx.send_replace(true);
        let _ = self.command_tx.send(WorkerCommand::Stop);
        let deadline = tokio::time::Instant::now() + drain_timeout;
        let mut worker_error = None;
        match tokio::time::timeout_at(deadline, &mut self.handle).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => worker_error = Some(format!("device worker join failed: {error}")),
            Err(_) => {
                self.handle.abort();
                let _ = self.handle.await;
                return Err("device worker did not drain within the lifecycle timeout".into());
            }
        }
        if tokio::time::timeout_at(deadline, self.jobs.wait_idle())
            .await
            .is_err()
        {
            let outstanding = self.jobs.outstanding();
            return Err(format!(
                "blocking observation jobs did not drain within the lifecycle timeout \
                 ({outstanding} outstanding)"
            ));
        }
        match worker_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

struct ServiceHandles {
    probe: JoinHandle<()>,
    maintenance: JoinHandle<()>,
}

impl ServiceHandles {
    async fn drain(mut self, drain_timeout: Duration) {
        match tokio::time::timeout(drain_timeout, async {
            tokio::join!(&mut self.probe, &mut self.maintenance)
        })
        .await
        {
            Ok((probe, maintenance)) => {
                if let Err(error) = probe {
                    warn!(%error, "Probe service task failed");
                }
                if let Err(error) = maintenance {
                    warn!(%error, "Database maintenance task failed");
                }
            }
            Err(error) => {
                warn!(%error, "Service tasks did not stop within the lifecycle timeout");
                self.probe.abort();
                self.maintenance.abort();
                let _ = tokio::join!(self.probe, self.maintenance);
            }
        }
    }
}

struct CoordinatorInner {
    config: Arc<RwLock<ServiceConfig>>,
    broadcast_tx: broadcast::Sender<Arc<ServerMessage>>,
    snapshot_cache: Arc<SnapshotCache>,
    traffic_db: Arc<TrafficDb>,
    probe_targets: Arc<RwLock<Vec<(String, String, String)>>>,
    probe_state: ProbeServiceHandle,
    service_realtime: Arc<ServiceRealtime>,
    maintenance_state: MaintenanceServiceHandle,
    connector: BackendConnector,
    options: CoordinatorOptions,
    shutdown_tx: watch::Sender<bool>,
    slots: Mutex<HashMap<String, Arc<DeviceSlot>>>,
    readiness: Mutex<HashMap<String, watch::Sender<PollReadiness>>>,
    supervisor_error: Mutex<Option<String>>,
    services: Mutex<Option<ServiceHandles>>,
    probe_service_instances: AtomicU64,
    maintenance_service_instances: AtomicU64,
}

impl CoordinatorInner {
    fn is_shutting_down(&self) -> bool {
        *self.shutdown_tx.borrow()
    }

    fn device_slot(&self, device_id: &str) -> Arc<DeviceSlot> {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slots
            .entry(device_id.to_string())
            .or_insert_with(|| {
                Arc::new(DeviceSlot {
                    command: Arc::new(tokio::sync::Mutex::new(())),
                    lifecycle: DeviceLifecycle::new(),
                    jobs: BlockingJobTracker::new(),
                    runtime: std::sync::Mutex::new(None),
                })
            })
            .clone()
    }

    fn require_current_binding(&self, binding: ManagedRouterBinding) -> Result<(), String> {
        match self.traffic_db.managed_binding_is_current(binding) {
            Ok(true) => Ok(()),
            Ok(false) => Err(format!(
                "device {} is not managed at runtime generation {}",
                binding.router_id, binding.runtime_generation
            )),
            Err(error) => Err(format!("device fence check failed: {error}")),
        }
    }

    fn spawn_worker(&self, slot: &Arc<DeviceSlot>, spec: DeviceRuntimeSpec) {
        let (readiness_tx, _readiness_rx) = watch::channel(PollReadiness::starting());
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let (stop_tx, stop_rx) = watch::channel(false);
        let worker = DeviceWorker::new(
            spec.clone(),
            self.connector.clone(),
            self.traffic_db.clone(),
            self.broadcast_tx.clone(),
            self.snapshot_cache.clone(),
            self.probe_state.clone(),
            slot.lifecycle.clone(),
            slot.jobs.clone(),
            readiness_tx.clone(),
            command_rx,
            stop_rx,
        );
        self.readiness
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(spec.device_id.clone(), readiness_tx.clone());
        let entry = RuntimeEntry {
            spec,
            command_tx,
            stop_tx,
            handle: tokio::spawn(worker.run()),
            jobs: slot.jobs.clone(),
        };
        *slot
            .runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(entry);
    }

    fn remove_readiness(&self, device_id: &str) {
        self.readiness
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(device_id);
    }

    /// Install or reconcile one device runtime. The caller holds the device
    /// command queue, so lifecycle commands for this device are serialized.
    async fn reconcile_locked(
        &self,
        slot: &Arc<DeviceSlot>,
        spec: DeviceRuntimeSpec,
    ) -> Result<(), String> {
        let existing = {
            let runtime = slot
                .runtime
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            runtime.as_ref().map(|entry| RuntimeEntryView {
                spec: entry.spec.clone(),
                command_tx: entry.command_tx.clone(),
                stop_tx: entry.stop_tx.clone(),
            })
        };
        let Some(current) = existing else {
            if self.is_shutting_down() {
                return Err("device coordinator is shutting down".into());
            }
            let _gate = slot.lifecycle.apply.clone().lock_owned().await;
            if self.is_shutting_down() {
                return Err("device coordinator is shutting down".into());
            }
            self.require_current_binding(spec.binding)?;
            if self.is_shutting_down() {
                return Err("device coordinator is shutting down".into());
            }
            self.spawn_worker(slot, spec);
            return Ok(());
        };

        if spec.binding.router_id == current.spec.binding.router_id
            && spec.binding.runtime_generation < current.spec.binding.runtime_generation
        {
            return Err(format!(
                "stale runtime generation {} for device {}",
                spec.binding.runtime_generation, current.spec.device_id
            ));
        }
        let same_runtime = current.spec.device_id == spec.device_id
            && current.spec.binding == spec.binding
            && current.spec.connection == spec.connection
            && current.spec.legacy_publish == spec.legacy_publish;
        if same_runtime {
            let _gate = slot.lifecycle.apply.clone().lock_owned().await;
            if self.is_shutting_down() {
                return Err("device coordinator is shutting down".into());
            }
            self.require_current_binding(spec.binding)?;
            let interval_changed = current.spec.poll_interval != spec.poll_interval;
            if interval_changed {
                let _ = current
                    .command_tx
                    .send(WorkerCommand::SetPollInterval(spec.poll_interval));
            }
            let mut runtime = slot
                .runtime
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(entry) = runtime.as_mut() {
                entry.spec = spec;
            }
            return Ok(());
        }

        // A different binding or connection replaces the runtime: never start a
        // replacement from a spec whose durable binding already moved.
        let _gate = slot.lifecycle.apply.clone().lock_owned().await;
        if self.is_shutting_down() {
            return Err("device coordinator is shutting down".into());
        }
        self.require_current_binding(spec.binding)?;
        // Fence the replaced generation before the old worker stops publishing.
        self.snapshot_cache
            .begin_replacement(&spec.device_id, spec.binding.runtime_generation)
            .await;
        let _ = current.stop_tx.send_replace(true);
        drop(_gate);
        let entry = slot
            .runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(entry) = entry {
            if let Err(error) = entry.drain(self.options.drain_timeout).await {
                self.set_device_stopped(&current.spec.device_id, &error);
                return Err(error);
            }
        }
        if self.is_shutting_down() {
            return Err("device coordinator is shutting down".into());
        }
        self.spawn_worker(slot, spec);
        Ok(())
    }

    /// Record a stopped readiness value for a device whose runtime could not be
    /// drained. The slot stays so a repeated command retries the drain.
    fn set_device_stopped(&self, device_id: &str, error: &str) {
        if let Some(sender) = self.readiness_sender(device_id) {
            sender.send_replace(PollReadiness::stopped(format!(
                "device worker drain failed: {error}"
            )));
        }
    }

    fn readiness_sender(&self, device_id: &str) -> Option<watch::Sender<PollReadiness>> {
        self.readiness
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(device_id)
            .cloned()
    }

    async fn stop_all_devices(&self) {
        let slots = {
            let slots = self
                .slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            slots
                .iter()
                .map(|(device_id, slot)| (device_id.clone(), slot.clone()))
                .collect::<Vec<_>>()
        };
        for (device_id, slot) in slots {
            let _command = slot.command.clone().lock_owned().await;
            let entry = slot
                .runtime
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(entry) = entry {
                if let Err(error) = entry.drain(self.options.drain_timeout).await {
                    warn!(%device_id, %error, "Device worker drain failed");
                }
            }
            self.remove_readiness(&device_id);
        }
    }

    fn spawn_services(&self) {
        let mut services = self
            .services
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if services.is_some() {
            return;
        }
        let probe = tokio::spawn(
            ProbeService::new(
                self.config.clone(),
                self.probe_targets.clone(),
                self.probe_state.clone(),
                self.service_realtime.clone(),
                self.options.probe_runner.clone(),
                self.options.probe_interval,
                self.shutdown_tx.subscribe(),
            )
            .run(),
        );
        self.probe_service_instances.fetch_add(1, Ordering::SeqCst);
        let maintenance = tokio::spawn(
            MaintenanceService::new(
                self.traffic_db.clone(),
                self.config.clone(),
                self.maintenance_state.clone(),
                self.options.maintenance_interval,
                self.shutdown_tx.subscribe(),
            )
            .run(),
        );
        self.maintenance_service_instances
            .fetch_add(1, Ordering::SeqCst);
        *services = Some(ServiceHandles { probe, maintenance });
    }

    fn take_services(&self) -> Option<ServiceHandles> {
        self.services
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    #[cfg(test)]
    fn aggregate_readiness(&self) -> PollReadiness {
        if let Some(error) = self
            .supervisor_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        {
            return PollReadiness::stopped(error);
        }
        let readiness = self
            .readiness
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .map(|sender| sender.borrow().clone())
            .collect::<Vec<_>>();
        let mut readiness = aggregate_readiness(readiness);
        if let Some(error) = self.maintenance_state.last_error() {
            readiness.state = PollReadinessState::Degraded;
            readiness.last_error = Some(error);
        }
        readiness
    }

    pub(crate) fn readiness_for(&self, device_id: &str) -> Option<PollReadiness> {
        self.readiness
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(device_id)
            .map(|sender| sender.borrow().clone())
    }

    #[cfg(test)]
    fn service_instance_counts(&self) -> (u64, u64) {
        (
            self.probe_service_instances.load(Ordering::SeqCst),
            self.maintenance_service_instances.load(Ordering::SeqCst),
        )
    }
}

#[cfg(test)]
fn aggregate_readiness(readiness: Vec<PollReadiness>) -> PollReadiness {
    if readiness.is_empty() {
        return PollReadiness::stopped("no managed device worker is running");
    }
    let all_ready = readiness
        .iter()
        .all(|entry| entry.state == PollReadinessState::Ready);
    let all_starting = readiness
        .iter()
        .all(|entry| entry.state == PollReadinessState::Starting);
    let all_stopped = readiness
        .iter()
        .all(|entry| entry.state == PollReadinessState::Stopped);
    let state = if all_ready {
        PollReadinessState::Ready
    } else if all_starting {
        PollReadinessState::Starting
    } else if all_stopped {
        PollReadinessState::Stopped
    } else {
        PollReadinessState::Degraded
    };
    let latest = readiness
        .iter()
        .filter_map(|entry| entry.last_successful_at.map(|at| (at, entry)))
        .max_by_key(|(at, _)| *at);
    PollReadiness {
        state,
        router_connected: readiness.iter().all(|entry| entry.router_connected),
        consecutive_failures: readiness.iter().fold(0_u32, |total, entry| {
            total.saturating_add(entry.consecutive_failures)
        }),
        last_successful_poll: latest.and_then(|(_, entry)| entry.last_successful_poll.clone()),
        last_successful_at: latest.map(|(at, _)| at),
        last_error: readiness.iter().find_map(|entry| entry.last_error.clone()),
    }
}

/// Global owner of device runtimes and the single service-task set.
pub(crate) struct DeviceCoordinator {
    inner: Arc<CoordinatorInner>,
}

impl Clone for DeviceCoordinator {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl DeviceCoordinator {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        config: Arc<RwLock<ServiceConfig>>,
        broadcast_tx: broadcast::Sender<Arc<ServerMessage>>,
        snapshot_cache: Arc<SnapshotCache>,
        traffic_db: Arc<TrafficDb>,
        probe_targets: Arc<RwLock<Vec<(String, String, String)>>>,
        options: CoordinatorOptions,
    ) -> Self {
        Self::new_with_connector(
            config,
            broadcast_tx,
            snapshot_cache,
            traffic_db,
            probe_targets,
            super::worker::routeros_connector(),
            options,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_with_connector(
        config: Arc<RwLock<ServiceConfig>>,
        broadcast_tx: broadcast::Sender<Arc<ServerMessage>>,
        snapshot_cache: Arc<SnapshotCache>,
        traffic_db: Arc<TrafficDb>,
        probe_targets: Arc<RwLock<Vec<(String, String, String)>>>,
        connector: BackendConnector,
        options: CoordinatorOptions,
    ) -> Self {
        let (shutdown_tx, _) = watch::channel(false);
        let probe_state = ProbeServiceHandle::new();
        let maintenance_state = MaintenanceServiceHandle::default();
        Self {
            inner: Arc::new(CoordinatorInner {
                config,
                broadcast_tx,
                snapshot_cache,
                traffic_db,
                probe_targets,
                probe_state,
                service_realtime: ServiceRealtime::new(),
                maintenance_state,
                connector,
                options,
                shutdown_tx,
                slots: Mutex::new(HashMap::new()),
                readiness: Mutex::new(HashMap::new()),
                supervisor_error: Mutex::new(None),
                services: Mutex::new(None),
                probe_service_instances: AtomicU64::new(0),
                maintenance_service_instances: AtomicU64::new(0),
            }),
        }
    }

    pub(crate) fn control(&self) -> CoordinatorControl {
        CoordinatorControl {
            inner: self.inner.clone(),
        }
    }

    /// Start the single service-task set and the requested device runtimes, then
    /// wait for process shutdown. Lifecycle commands can run concurrently.
    pub(crate) async fn run(self, initial_specs: Vec<DeviceRuntimeSpec>) {
        self.inner.spawn_services();
        let control = self.control();
        for spec in initial_specs {
            if let Err(error) = control.upsert_device(spec).await {
                error!(%error, "Failed to start device worker");
            }
        }

        let mut shutdown_rx = self.inner.shutdown_tx.subscribe();
        if !*shutdown_rx.borrow() {
            let _ = shutdown_rx.changed().await;
        }
        self.inner.shutdown_tx.send_replace(true);

        self.inner.stop_all_devices().await;
        if let Some(services) = self.inner.take_services() {
            services.drain(self.inner.options.drain_timeout).await;
        }
        info!("Device coordinator stopped");
    }
}

/// Held for the duration of one device lifecycle command. The command queue is
/// serialized per device, so a command that commits a configuration change, an
/// override, or a deletion cannot interleave with another command for it.
pub(crate) struct DeviceCommandGuard {
    inner: Arc<CoordinatorInner>,
    slot: Arc<DeviceSlot>,
    _command: tokio::sync::OwnedMutexGuard<()>,
}

impl DeviceCommandGuard {
    /// Acquire the short result-application gate while the command queue is held.
    pub(crate) async fn apply(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.slot.lifecycle.apply.clone().lock_owned().await
    }

    /// Install or reconcile the runtime for this device after the command's
    /// durable commit succeeded.
    pub(crate) async fn reconcile(self, spec: DeviceRuntimeSpec) -> Result<(), String> {
        self.inner.reconcile_locked(&self.slot, spec).await
    }
}

/// Outcome of a completed device deletion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeviceDeletion {
    Deleted,
    AlreadyDeleted,
}

/// Outcome of the service-level readiness evaluation exposed by `/api/ready`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ServiceReadiness {
    pub ready: bool,
    pub reason: &'static str,
}

/// Why a device deletion did not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DeviceDeleteError {
    NotFound,
    NotManaged,
    Database(String),
    /// The tombstone committed, but the runtime or its blocking jobs did not drain.
    DrainFailed(String),
}

/// Process-level handle to the global coordinator.
#[derive(Clone)]
pub struct CoordinatorControl {
    inner: Arc<CoordinatorInner>,
}

impl CoordinatorControl {
    #[cfg(test)]
    pub fn readiness(&self) -> PollReadiness {
        self.inner.aggregate_readiness()
    }

    pub(crate) fn readiness_for(&self, device_id: &str) -> Option<PollReadiness> {
        self.inner.readiness_for(device_id)
    }

    /// The single host-level service stream baseline. It is never multiplied per
    /// device and never carries device identity.
    pub(crate) fn service_realtime(&self) -> Arc<ServiceRealtime> {
        self.inner.service_realtime.clone()
    }

    /// Service-level readiness. Device inventory, connectivity, and per-device
    /// errors never make the service itself not ready.
    pub(crate) fn service_readiness(&self) -> ServiceReadiness {
        if self
            .inner
            .supervisor_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
        {
            return ServiceReadiness {
                ready: false,
                reason: "supervisor_failed",
            };
        }
        if self.inner.is_shutting_down() {
            return ServiceReadiness {
                ready: false,
                reason: "shutting_down",
            };
        }
        if self.inner.maintenance_state.last_error().is_some() {
            return ServiceReadiness {
                ready: false,
                reason: "maintenance_degraded",
            };
        }
        ServiceReadiness {
            ready: true,
            reason: "ready",
        }
    }

    /// Test-only observation of the installed runtime connection without
    /// creating a slot or disturbing the lifecycle.
    #[cfg(test)]
    pub(crate) fn runtime_connection_for(&self, device_id: &str) -> Option<RouterConnectionConfig> {
        let slot = {
            let slots = self
                .inner
                .slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            slots.get(device_id).cloned()
        }?;
        let runtime = slot
            .runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        runtime.as_ref().map(|entry| entry.spec.connection.clone())
    }

    /// Test-only probe for whether a lifecycle command currently owns this
    /// device's command queue. Never creates a slot.
    #[cfg(test)]
    pub(crate) fn device_command_is_locked(&self, device_id: &str) -> bool {
        let slot = {
            let slots = self
                .inner
                .slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            slots.get(device_id).cloned()
        };
        slot.is_some_and(|slot| slot.command.try_lock().is_err())
    }

    pub fn request_shutdown(&self) {
        self.inner.shutdown_tx.send_replace(true);
    }

    pub fn shutdown_requested(&self) -> bool {
        self.inner.is_shutting_down()
    }

    pub fn report_unexpected_exit(&self, message: impl Into<String>) {
        *self
            .inner
            .supervisor_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(message.into());
    }

    /// Serialize one lifecycle command for a device. Rejects once shutdown began
    /// so no command can install a runtime after the stop sweep.
    pub(crate) async fn begin_device_command(
        &self,
        device_id: &str,
    ) -> Result<DeviceCommandGuard, String> {
        if self.inner.is_shutting_down() {
            return Err("device coordinator is shutting down".into());
        }
        let slot = self.inner.device_slot(device_id);
        let command = slot.command.clone().lock_owned().await;
        if self.inner.is_shutting_down() {
            return Err("device coordinator is shutting down".into());
        }
        Ok(DeviceCommandGuard {
            inner: self.inner.clone(),
            slot,
            _command: command,
        })
    }

    /// Acquire only the result-application gate, creating the slot if needed.
    /// Used for device-local changes that must not wait for a full command queue.
    pub(crate) async fn lock_device_apply(
        &self,
        device_id: &str,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>, String> {
        if self.inner.is_shutting_down() {
            return Err("device coordinator is shutting down".into());
        }
        let slot = self.inner.device_slot(device_id);
        Ok(slot.lifecycle.apply.clone().lock_owned().await)
    }

    /// Idempotently install or update one device runtime. Connection/binding
    /// changes replace only that device's Adapter and drain the old runtime;
    /// interval-only changes update its timer.
    pub(crate) async fn upsert_device(&self, spec: DeviceRuntimeSpec) -> Result<(), String> {
        let command = self.begin_device_command(&spec.device_id).await?;
        command.reconcile(spec).await
    }

    /// Commit the durable tombstone, then drain the runtime and blocking jobs.
    /// Success is reported only after no further observation can reach the
    /// device.
    pub(crate) async fn delete_device(
        &self,
        device_id: &str,
    ) -> Result<DeviceDeletion, DeviceDeleteError> {
        let command = self
            .begin_device_command(device_id)
            .await
            .map_err(DeviceDeleteError::Database)?;
        let slot = command.slot.clone();
        let deletion = {
            // Wait for any in-flight publication, but never forever: a wedged gate
            // must fail before the tombstone commits.
            let _gate = tokio::time::timeout(self.inner.options.drain_timeout, command.apply())
                .await
                .map_err(|_| {
                    DeviceDeleteError::DrainFailed(
                        "the device apply gate did not release within the lifecycle timeout".into(),
                    )
                })?;
            let outcome = self
                .inner
                .traffic_db
                .tombstone_managed_device(device_id, chrono::Utc::now().timestamp_millis())
                .map_err(|error| DeviceDeleteError::Database(error.to_string()))?;
            let deletion = match outcome {
                TombstoneOutcome::Tombstoned {
                    runtime_generation, ..
                } => {
                    self.inner
                        .snapshot_cache
                        .mark_deleted(device_id, runtime_generation)
                        .await;
                    DeviceDeletion::Deleted
                }
                TombstoneOutcome::AlreadyDeleted {
                    runtime_generation, ..
                } => {
                    self.inner
                        .snapshot_cache
                        .mark_deleted(device_id, runtime_generation)
                        .await;
                    DeviceDeletion::AlreadyDeleted
                }
                TombstoneOutcome::NotManaged { .. } => return Err(DeviceDeleteError::NotManaged),
                TombstoneOutcome::NotFound => return Err(DeviceDeleteError::NotFound),
            };
            let stop_tx = slot
                .runtime
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_ref()
                .map(|entry| entry.stop_tx.clone());
            if let Some(stop_tx) = stop_tx {
                let _ = stop_tx.send_replace(true);
            }
            deletion
        };

        let entry = slot
            .runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        let drain_timeout = self.inner.options.drain_timeout;
        let drained = match entry {
            Some(entry) => entry.drain(drain_timeout).await,
            // An earlier attempt may have dropped the runtime while a blocking
            // observation job was still running; the tracker still owns it.
            None => match tokio::time::timeout(drain_timeout, slot.jobs.wait_idle()).await {
                Ok(()) => Ok(()),
                Err(_) => Err(format!(
                    "blocking observation jobs did not drain within the lifecycle timeout \
                     ({} outstanding)",
                    slot.jobs.outstanding()
                )),
            },
        };
        if let Err(error) = drained {
            // The tombstone stands; keep the slot and tracker so a repeated
            // deletion retries the drain and can succeed later.
            self.inner.set_device_stopped(device_id, &error);
            return Err(DeviceDeleteError::DrainFailed(error));
        }
        self.inner.remove_readiness(device_id);
        {
            let mut slots = self
                .inner
                .slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if slots
                .get(device_id)
                .is_some_and(|current| Arc::ptr_eq(current, &slot))
            {
                slots.remove(device_id);
            }
        }
        drop(command);
        Ok(deletion)
    }

    #[cfg(test)]
    pub(crate) fn set_before_publish_hook(
        &self,
        device_id: &str,
        hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        let slots = self
            .inner
            .slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(slot) = slots.get(device_id) {
            slot.lifecycle.set_before_publish_hook(hook);
        }
    }

    #[cfg(test)]
    pub(crate) fn device_slot_count(&self) -> usize {
        self.inner
            .slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    #[cfg(test)]
    pub(crate) fn tracked_jobs(&self, device_id: &str) -> usize {
        let slots = self
            .inner
            .slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slots
            .get(device_id)
            .map(|slot| slot.jobs.outstanding())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn probe_service(&self) -> ProbeServiceHandle {
        self.inner.probe_state.clone()
    }

    #[cfg(test)]
    pub(crate) fn maintenance_service(&self) -> MaintenanceServiceHandle {
        self.inner.maintenance_state.clone()
    }

    #[cfg(test)]
    pub(crate) fn service_instance_counts(&self) -> (u64, u64) {
        self.inner.service_instance_counts()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering};
    use std::time::Instant;

    use async_trait::async_trait;

    use crate::backends::{
        CounterSampleTime, IdentityData, InterfaceEntry, RouteEntry, RouterBackend, RouterData,
        RouterType, SystemData,
    };
    use crate::db::{DatabaseError, TrafficQuery};
    use crate::error::AppError;
    use crate::poller::snapshot_cache;
    use crate::ws::protocol::LatencyProbe;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum FakeMode {
        Data,
        Stall,
        Fail,
    }

    struct FakeDevice {
        host: String,
        serial: String,
        connect_calls: AtomicUsize,
        fetch_calls: AtomicUsize,
        connect_started: AtomicUsize,
        fetch_started: AtomicUsize,
        live_backends: AtomicUsize,
        stall_connect: AtomicBool,
        mode: Mutex<FakeMode>,
        /// When present, connect (or fetch) blocks until a permit is released.
        connect_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
        fetch_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    }

    impl FakeDevice {
        fn new(host: &str, serial: &str) -> Arc<Self> {
            Arc::new(Self {
                host: host.into(),
                serial: serial.into(),
                connect_calls: AtomicUsize::new(0),
                fetch_calls: AtomicUsize::new(0),
                connect_started: AtomicUsize::new(0),
                fetch_started: AtomicUsize::new(0),
                live_backends: AtomicUsize::new(0),
                stall_connect: AtomicBool::new(false),
                mode: Mutex::new(FakeMode::Data),
                connect_gate: Mutex::new(None),
                fetch_gate: Mutex::new(None),
            })
        }

        fn set_mode(&self, mode: FakeMode) {
            *self.mode.lock().unwrap() = mode;
        }

        fn connects(&self) -> usize {
            self.connect_calls.load(AtomicOrdering::SeqCst)
        }

        fn fetches(&self) -> usize {
            self.fetch_calls.load(AtomicOrdering::SeqCst)
        }

        fn connects_started(&self) -> usize {
            self.connect_started.load(AtomicOrdering::SeqCst)
        }

        fn fetches_started(&self) -> usize {
            self.fetch_started.load(AtomicOrdering::SeqCst)
        }

        fn live_backends(&self) -> usize {
            self.live_backends.load(AtomicOrdering::SeqCst)
        }

        /// Install a gate that blocks new connects until release_connect runs.
        fn gate_connect(&self) -> Arc<tokio::sync::Semaphore> {
            let gate = Arc::new(tokio::sync::Semaphore::new(0));
            *self.connect_gate.lock().unwrap() = Some(gate.clone());
            gate
        }

        fn gate_fetch(&self) -> Arc<tokio::sync::Semaphore> {
            let gate = Arc::new(tokio::sync::Semaphore::new(0));
            *self.fetch_gate.lock().unwrap() = Some(gate.clone());
            gate
        }

        async fn await_connect_gate(&self) {
            let gate = self.connect_gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                let _ = gate.acquire().await;
            }
        }

        async fn await_fetch_gate(&self) {
            let gate = self.fetch_gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                let _ = gate.acquire().await;
            }
        }

        fn data(&self, call: usize) -> RouterData {
            let sampled_at = chrono::Utc::now().timestamp_millis();
            let monotonic = Instant::now();
            let rx = 1_000 + call as u64 * 100;
            let tx = 2_000 + call as u64 * 100;
            fake_router_data(
                &self.serial,
                &self.host,
                sampled_at,
                monotonic,
                Some(100),
                rx,
                tx,
            )
        }
    }

    struct FakeBackend {
        device: Arc<FakeDevice>,
    }

    impl Drop for FakeBackend {
        fn drop(&mut self) {
            self.device
                .live_backends
                .fetch_sub(1, AtomicOrdering::SeqCst);
        }
    }

    #[async_trait]
    impl RouterBackend for FakeBackend {
        async fn connect(_config: &RouterConnectionConfig) -> Result<Self, AppError>
        where
            Self: Sized,
        {
            Err(AppError::RouterUnreachable)
        }

        async fn fetch_all(&self) -> Result<RouterData, AppError> {
            self.device
                .fetch_started
                .fetch_add(1, AtomicOrdering::SeqCst);
            self.device.await_fetch_gate().await;
            let call = self.device.fetch_calls.fetch_add(1, AtomicOrdering::SeqCst) + 1;
            let mode = *self.device.mode.lock().unwrap();
            match mode {
                FakeMode::Data => Ok(self.device.data(call)),
                FakeMode::Fail => Err(AppError::RouterUnreachable),
                FakeMode::Stall => std::future::pending().await,
            }
        }

        async fn test_connection(
            _config: &RouterConnectionConfig,
        ) -> Result<crate::backends::ConnectionTestResult, AppError>
        where
            Self: Sized,
        {
            Ok(crate::backends::ConnectionTestResult {
                success: false,
                model: None,
                version: None,
                error: Some("test backend".into()),
            })
        }
    }

    fn fake_router_data(
        serial: &str,
        host: &str,
        sampled_at_ms: i64,
        monotonic: Instant,
        uptime_seconds: Option<u64>,
        rx: u64,
        tx: u64,
    ) -> RouterData {
        RouterData {
            counter_sample_time: CounterSampleTime {
                monotonic,
                unix_ms: sampled_at_ms,
            },
            system: SystemData {
                hardware_identity: Some(serial.into()),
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
            identity: IdentityData { name: host.into() },
            ip_addresses: vec![],
            ipv6_addresses: vec![],
            interfaces: vec![InterfaceEntry {
                id: "1".into(),
                name: "wan-a".into(),
                iface_type: "ether".into(),
                mac_address: "00:11:22:33:44:55".into(),
                running: true,
                rx_byte: Some(rx),
                tx_byte: Some(tx),
                default_name: "wan-a".into(),
            }],
            routes: vec![RouteEntry {
                id: "1".into(),
                dst_address: "0.0.0.0/0".into(),
                gateway: "192.0.2.254".into(),
                gateway_status: "reachable".into(),
                interface: "wan-a".into(),
                active: true,
                disabled: false,
                distance: 1,
            }],
            ipv6_routes: vec![],
            arp_entries: vec![],
            ipv6_neighbors: vec![],
            dhcp_leases: vec![],
            wireless_clients: vec![],
            connection_count: 0,
            ipv6_connection_count: 0,
        }
    }

    type DeviceMap = Arc<Mutex<HashMap<String, Arc<FakeDevice>>>>;

    fn connector_for(devices: DeviceMap) -> BackendConnector {
        Arc::new(move |config: RouterConnectionConfig| {
            let devices = devices.clone();
            Box::pin(async move {
                let device = {
                    let devices = devices.lock().unwrap();
                    devices.get(&config.host).cloned()
                }
                .ok_or(AppError::RouterUnreachable)?;
                device.connect_started.fetch_add(1, AtomicOrdering::SeqCst);
                if device.stall_connect.load(AtomicOrdering::SeqCst) {
                    return std::future::pending().await;
                }
                device.await_connect_gate().await;
                device.connect_calls.fetch_add(1, AtomicOrdering::SeqCst);
                assert_eq!(
                    device.live_backends(),
                    0,
                    "a replacement Adapter must never coexist with the drained one"
                );
                device.live_backends.fetch_add(1, AtomicOrdering::SeqCst);
                Ok(Box::new(FakeBackend { device }) as Box<dyn RouterBackend>)
            })
        })
    }

    fn test_config() -> ServiceConfig {
        ServiceConfig {
            revision: 0,
            probe_interval_secs: 1,
            server_port: 3001,
            db_raw_retention_days: 7,
            db_total_retention_days: 90,
            theme: "system".into(),
            latency_good_ms: 30,
            latency_poor_ms: 100,
            allow_insecure_router_http: false,
        }
    }

    struct Harness {
        control: CoordinatorControl,
        handle: JoinHandle<()>,
        snapshots: Arc<snapshot_cache::SnapshotCache>,
        broadcasts: tokio::sync::broadcast::Sender<Arc<ServerMessage>>,
    }

    impl Harness {
        async fn shutdown(self) {
            self.control.request_shutdown();
            tokio::time::timeout(Duration::from_secs(2), self.handle)
                .await
                .expect("coordinator should stop")
                .expect("coordinator task should not panic");
        }
    }

    /// Blocking gate used by the one-shot test hooks. Hooks run on a blocking
    /// thread or a multi-threaded worker, so a condition variable is safe.
    #[derive(Default)]
    struct Gate {
        open: std::sync::Mutex<bool>,
        changed: std::sync::Condvar,
        reached: AtomicBool,
    }

    impl Gate {
        fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }

        /// Announce arrival, then block until the test opens the gate.
        fn signal_and_wait(&self) {
            self.reached.store(true, AtomicOrdering::SeqCst);
            self.wait();
        }

        fn reached(&self) -> bool {
            self.reached.load(AtomicOrdering::SeqCst)
        }

        fn wait(&self) {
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

        fn open(&self) {
            *self
                .open
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
            self.changed.notify_all();
        }
    }

    fn blocking_hook(gate: &Arc<Gate>) -> Arc<dyn Fn() + Send + Sync> {
        let gate = gate.clone();
        Arc::new(move || gate.signal_and_wait())
    }

    fn test_router(db: &TrafficDb, host: &str, serial: &str) -> (i64, String, DeviceRuntimeSpec) {
        let router = db.create_test_router(Some(serial), host, 1_000).unwrap();
        let binding = ManagedRouterBinding {
            router_id: router.id,
            runtime_generation: 0,
        };
        let spec = DeviceRuntimeSpec {
            device_id: router.internal_uuid.clone(),
            binding,
            connection: RouterConnectionConfig {
                router_type: RouterType::RouterOs,
                host: host.into(),
                port: 443,
                scheme: "https".into(),
                username: "admin".into(),
                password: "secret".into(),
                accept_invalid_certs: false,
                allow_insecure_http: false,
            },
            poll_interval: Duration::from_millis(50),
            legacy_publish: true,
        };
        (router.id, router.internal_uuid, spec)
    }

    fn cached_snapshot(model: &str) -> Arc<crate::ws::protocol::DashboardSnapshot> {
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

    async fn subscribed(
        harness: &Harness,
        spec: &DeviceRuntimeSpec,
    ) -> (
        snapshot_cache::DeviceBaseline,
        tokio::sync::broadcast::Receiver<Arc<snapshot_cache::DeviceEvent>>,
    ) {
        match harness
            .snapshots
            .subscribe(&spec.device_id, spec.binding.runtime_generation)
            .await
        {
            snapshot_cache::DeviceSubscriptionStart::Active { baseline, receiver } => {
                (baseline, receiver)
            }
            snapshot_cache::DeviceSubscriptionStart::Deleted { .. } => {
                panic!("device under test must not be tombstoned")
            }
        }
    }

    fn start_harness(
        db: Arc<TrafficDb>,
        devices: DeviceMap,
        specs: Vec<DeviceRuntimeSpec>,
        options: CoordinatorOptions,
    ) -> Harness {
        let config = Arc::new(RwLock::new(test_config()));
        let (broadcast_tx, _) = broadcast::channel(32);
        let snapshot_cache = SnapshotCache::new();
        let probe_targets = Arc::new(RwLock::new(Vec::new()));
        let coordinator = DeviceCoordinator::new_with_connector(
            config,
            broadcast_tx.clone(),
            snapshot_cache.clone(),
            db.clone(),
            probe_targets,
            connector_for(devices.clone()),
            options,
        );
        let control = coordinator.control();
        let handle = tokio::spawn(coordinator.run(specs));
        Harness {
            control,
            handle,
            snapshots: snapshot_cache,
            broadcasts: broadcast_tx,
        }
    }

    fn fast_options() -> (CoordinatorOptions, Arc<AtomicUsize>) {
        let batches = Arc::new(AtomicUsize::new(0));
        let counter = batches.clone();
        let options = CoordinatorOptions {
            probe_runner: Arc::new(move |_targets, _good, _poor| {
                let batches = counter.clone();
                Box::pin(async move {
                    batches.fetch_add(1, AtomicOrdering::SeqCst);
                    Vec::<LatencyProbe>::new()
                })
            }),
            maintenance_interval: Duration::from_millis(30),
            probe_interval: Some(Duration::from_millis(30)),
            drain_timeout: Duration::from_secs(5),
        };
        (options, batches)
    }

    async fn wait_until(mut condition: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while !condition() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("condition timed out");
    }

    async fn wait_ready(control: &CoordinatorControl, device_id: &str) {
        wait_until(|| {
            control
                .readiness_for(device_id)
                .is_some_and(|readiness| readiness.state == PollReadinessState::Ready)
        })
        .await;
    }

    async fn wait_fetches(device: &FakeDevice, minimum: usize) {
        wait_until(|| device.fetches() >= minimum).await;
    }

    fn aggregate_interface_id(db: &TrafficDb, router_id: i64) -> i64 {
        db.traffic_interface_for_query(router_id, None)
            .unwrap()
            .unwrap()
            .id
    }

    fn router_sample_count(db: &TrafficDb, router_id: i64) -> i64 {
        db.test_connection()
            .query_row(
                "SELECT count(*) FROM traffic_samples WHERE router_id=?1",
                [router_id],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn aggregate_totals(db: &TrafficDb, router_id: i64) -> (String, u64) {
        let interface_id = aggregate_interface_id(db, router_id);
        let result = db
            .query_traffic_v4(&TrafficQuery {
                router_id,
                interface_id,
                from_ms: 0,
                to_ms: i64::MAX / 4,
                max_points: 10,
            })
            .unwrap();
        (
            result.totals.exact_download_bytes.clone(),
            result.coverage.gap_count,
        )
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn one_device_preserves_exact_traffic_and_readiness() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (router_id, _, spec) = test_router(&db, "fake-a", "serial-a");
        let device = FakeDevice::new("fake-a", "serial-a");
        let devices = Arc::new(Mutex::new(HashMap::from([(
            "fake-a".to_string(),
            device.clone(),
        )])));
        let (options, _batches) = fast_options();
        let harness = start_harness(db.clone(), devices, vec![spec.clone()], options);

        wait_ready(&harness.control, &spec.device_id).await;
        wait_fetches(&device, 3).await;
        let (exact_download, gaps) = aggregate_totals(&db, router_id);
        assert!(exact_download.parse::<u64>().unwrap() > 0);
        assert_eq!(gaps, 0);
        assert!(
            harness.control.readiness().router_connected,
            "single device readiness remains connected"
        );
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stalled_connect_on_a_does_not_block_b() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (_, _, spec_a) = test_router(&db, "fake-a", "serial-a");
        let (_, _, spec_b) = test_router(&db, "fake-b", "serial-b");
        let device_a = FakeDevice::new("fake-a", "serial-a");
        device_a.stall_connect.store(true, AtomicOrdering::SeqCst);
        let device_b = FakeDevice::new("fake-b", "serial-b");
        let devices = Arc::new(Mutex::new(HashMap::from([
            ("fake-a".to_string(), device_a.clone()),
            ("fake-b".to_string(), device_b.clone()),
        ])));
        let (options, _batches) = fast_options();
        let harness = start_harness(db, devices, vec![spec_a.clone(), spec_b.clone()], options);

        wait_ready(&harness.control, &spec_b.device_id).await;
        wait_fetches(&device_b, 2).await;
        assert_ne!(
            harness
                .control
                .readiness_for(&spec_a.device_id)
                .unwrap()
                .state,
            PollReadinessState::Ready
        );
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stalled_fetch_on_a_does_not_block_b() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (_, _, spec_a) = test_router(&db, "fake-a", "serial-a");
        let (_, _, spec_b) = test_router(&db, "fake-b", "serial-b");
        let device_a = FakeDevice::new("fake-a", "serial-a");
        device_a.set_mode(FakeMode::Stall);
        let device_b = FakeDevice::new("fake-b", "serial-b");
        let devices = Arc::new(Mutex::new(HashMap::from([
            ("fake-a".to_string(), device_a),
            ("fake-b".to_string(), device_b.clone()),
        ])));
        let (options, _batches) = fast_options();
        let harness = start_harness(db, devices, vec![spec_a.clone(), spec_b.clone()], options);

        wait_ready(&harness.control, &spec_b.device_id).await;
        wait_fetches(&device_b, 2).await;
        assert_ne!(
            harness
                .control
                .readiness_for(&spec_a.device_id)
                .unwrap()
                .state,
            PollReadinessState::Ready
        );
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn devices_keep_independent_counters_and_readiness() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (router_a, _, spec_a) = test_router(&db, "fake-a", "serial-a");
        let (router_b, _, spec_b) = test_router(&db, "fake-b", "serial-b");
        let device_a = FakeDevice::new("fake-a", "serial-a");
        let device_b = FakeDevice::new("fake-b", "serial-b");
        let devices = Arc::new(Mutex::new(HashMap::from([
            ("fake-a".to_string(), device_a.clone()),
            ("fake-b".to_string(), device_b.clone()),
        ])));
        let (options, _batches) = fast_options();
        let harness = start_harness(
            db.clone(),
            devices,
            vec![spec_a.clone(), spec_b.clone()],
            options,
        );

        wait_ready(&harness.control, &spec_a.device_id).await;
        wait_ready(&harness.control, &spec_b.device_id).await;
        wait_fetches(&device_a, 3).await;
        wait_fetches(&device_b, 3).await;
        let (a_exact, a_gaps) = aggregate_totals(&db, router_a);
        let (b_exact, b_gaps) = aggregate_totals(&db, router_b);
        assert!(a_exact.parse::<u64>().unwrap() > 0);
        assert!(b_exact.parse::<u64>().unwrap() > 0);
        assert_eq!(a_gaps, 0);
        assert_eq!(b_gaps, 0);

        device_a.set_mode(FakeMode::Fail);
        wait_until(|| {
            harness
                .control
                .readiness_for(&spec_a.device_id)
                .is_some_and(|readiness| readiness.state == PollReadinessState::Degraded)
        })
        .await;
        let b_fetches = device_b.fetches();
        wait_fetches(&device_b, b_fetches + 2).await;
        assert_eq!(
            harness
                .control
                .readiness_for(&spec_b.device_id)
                .unwrap()
                .state,
            PollReadinessState::Ready
        );
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn interval_only_change_keeps_adapter_and_counter_baseline() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (router_id, _, spec) = test_router(&db, "fake-a", "serial-a");
        let device = FakeDevice::new("fake-a", "serial-a");
        let devices = Arc::new(Mutex::new(HashMap::from([(
            "fake-a".to_string(),
            device.clone(),
        )])));
        let (options, _batches) = fast_options();
        let harness = start_harness(db.clone(), devices, vec![spec.clone()], options);
        wait_ready(&harness.control, &spec.device_id).await;
        wait_fetches(&device, 3).await;
        let connects_before = device.connects();
        let fetches_before = device.fetches();
        let mut changed = spec.clone();
        changed.poll_interval = Duration::from_millis(120);
        harness.control.upsert_device(changed).await.unwrap();

        wait_fetches(&device, fetches_before + 1).await;
        assert_eq!(
            device.connects(),
            connects_before,
            "interval changes must not rebuild the Adapter"
        );
        let (exact_download, gaps) = aggregate_totals(&db, router_id);
        assert!(exact_download.parse::<u64>().unwrap() > 0);
        assert_eq!(gaps, 0, "interval changes must not reset counter baselines");
        assert_eq!(
            durable_generation(&db, router_id),
            spec.binding.runtime_generation,
            "an interval-only change must not advance the durable generation"
        );
        assert!(db.managed_binding_is_current(spec.binding).unwrap());
        let stale = ManagedRouterBinding {
            router_id,
            runtime_generation: spec.binding.runtime_generation + 1,
        };
        let stale_sample = crate::db::TrafficSampleInput {
            router_id,
            interface_id: 1,
            started_at_ms: 0,
            ended_at_ms: 5_000,
            duration_ms: 5_000,
            download_bytes: 1,
            upload_bytes: 1,
            download_bps: 1.0,
            upload_bps: 1.0,
            quality: crate::db::TrafficQuality::Exact,
            source: "stale-generation",
        };
        let stale_checkpoint = crate::db::CounterCheckpointInput {
            router_id,
            interface_id: 1,
            rx_counter: "1",
            tx_counter: "1",
            observed_at_ms: 5_000,
            reboot_marker: None,
        };
        assert!(matches!(
            db.commit_sample_and_checkpoint(stale, &stale_sample, &stale_checkpoint),
            Err(DatabaseError::FenceRejected { .. })
        ));
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn editing_a_connection_does_not_replace_b_adapter() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (router_a, _, spec_a) = test_router(&db, "fake-a", "serial-a");
        let (_, _, spec_b) = test_router(&db, "fake-b", "serial-b");
        let device_a = FakeDevice::new("fake-a", "serial-a");
        let device_b = FakeDevice::new("fake-b", "serial-b");
        let devices = Arc::new(Mutex::new(HashMap::from([
            ("fake-a".to_string(), device_a.clone()),
            ("fake-b".to_string(), device_b.clone()),
        ])));
        let (options, _batches) = fast_options();
        let harness = start_harness(
            db.clone(),
            devices,
            vec![spec_a.clone(), spec_b.clone()],
            options,
        );
        wait_ready(&harness.control, &spec_a.device_id).await;
        wait_ready(&harness.control, &spec_b.device_id).await;
        wait_fetches(&device_a, 3).await;
        wait_fetches(&device_b, 3).await;
        let a_connects = device_a.connects();
        let b_connects = device_b.connects();
        let a_fetches = device_a.fetches();
        let b_fetches = device_b.fetches();

        let mut changed = spec_a.clone();
        changed.connection.username = "changed".into();
        harness.control.upsert_device(changed).await.unwrap();

        wait_until(|| device_a.connects() > a_connects).await;
        wait_until(|| device_a.fetches() > a_fetches).await;
        assert_eq!(
            device_b.connects(),
            b_connects,
            "editing A must not replace B's Adapter"
        );
        wait_fetches(&device_b, b_fetches + 1).await;
        assert_eq!(
            harness
                .control
                .readiness_for(&spec_b.device_id)
                .unwrap()
                .state,
            PollReadinessState::Ready
        );
        // A drained runtime restarts without in-process counter baselines, so the
        // reconnect window is recorded as a sampling gap instead of fabricated
        // exact traffic; A's history stays readable and B is untouched.
        let (exact_download, gaps) = aggregate_totals(&db, router_a);
        assert!(exact_download.parse::<u64>().unwrap() > 0);
        assert!(
            gaps >= 1,
            "the replacement restart window must be recorded as a gap"
        );
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stale_runtime_generation_cannot_replace_a_newer_worker() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (_, _, spec) = test_router(&db, "fake-a", "serial-a");
        let device = FakeDevice::new("fake-a", "serial-a");
        let devices = Arc::new(Mutex::new(HashMap::from([("fake-a".to_string(), device)])));
        let (options, _batches) = fast_options();
        let harness = start_harness(db.clone(), devices, vec![spec.clone()], options);
        wait_ready(&harness.control, &spec.device_id).await;

        // The durable row must already carry the generation the command installs.
        db.test_connection()
            .execute(
                "UPDATE routers SET runtime_generation = 1 WHERE id = ?1",
                [spec.binding.router_id],
            )
            .unwrap();
        let mut newer = spec.clone();
        newer.binding.runtime_generation = 1;
        harness.control.upsert_device(newer).await.unwrap();
        let error = harness
            .control
            .upsert_device(spec)
            .await
            .expect_err("older generation must not replace a newer runtime");
        assert!(error.contains("stale runtime generation"));
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn zero_one_and_many_devices_share_one_service_schedule() {
        for device_count in [0, 1, 2] {
            let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
            let mut devices = HashMap::new();
            let mut specs = Vec::new();
            for index in 0..device_count {
                let host = format!("fake-{index}");
                let serial = format!("serial-{index}");
                let (_, _, spec) = test_router(&db, &host, &serial);
                let device = FakeDevice::new(&host, &serial);
                device.stall_connect.store(true, AtomicOrdering::SeqCst);
                devices.insert(host, device);
                specs.push(spec);
            }
            let (options, batches) = fast_options();
            let harness = start_harness(db, Arc::new(Mutex::new(devices)), specs, options);

            wait_until(|| harness.control.service_instance_counts() == (1, 1)).await;
            tokio::time::sleep(Duration::from_millis(140)).await;
            assert_eq!(harness.control.service_instance_counts(), (1, 1));
            assert!(
                batches.load(AtomicOrdering::SeqCst) >= 2,
                "one probe scheduler must run without router connections"
            );
            assert!(
                harness.control.probe_service().cycles().await >= 2,
                "probe scheduler exposes one scheduling loop"
            );
            assert!(
                harness.control.maintenance_service().cycles() >= 2,
                "one maintenance scheduler must run with zero or more devices"
            );
            harness.shutdown().await;
        }
    }
    fn drain_options(drain_timeout: Duration) -> (CoordinatorOptions, Arc<AtomicUsize>) {
        let (mut options, batches) = fast_options();
        options.drain_timeout = drain_timeout;
        // Lifecycle races must not depend on the maintenance or probe schedules.
        options.maintenance_interval = Duration::from_secs(3600);
        options.probe_interval = Some(Duration::from_secs(3600));
        (options, batches)
    }

    fn history_readable(db: &TrafficDb, internal_uuid: &str) -> bool {
        let conn = db.test_connection();
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM traffic_samples s JOIN routers r ON r.id = s.router_id
             WHERE r.internal_uuid = ?1)",
            [internal_uuid],
            |row| row.get::<_, bool>(0),
        )
        .unwrap()
    }

    fn sample_count(db: &TrafficDb) -> i64 {
        let conn = db.test_connection();
        conn.query_row("SELECT COUNT(*) FROM traffic_samples", [], |row| row.get(0))
            .unwrap()
    }

    fn durable_generation(db: &TrafficDb, router_id: i64) -> i64 {
        let conn = db.test_connection();
        conn.query_row(
            "SELECT runtime_generation FROM routers WHERE id = ?1",
            [router_id],
            |row| row.get(0),
        )
        .unwrap()
    }

    async fn wait_connects_started(device: &FakeDevice, minimum: usize) {
        wait_until(|| device.connects_started() >= minimum).await;
    }

    async fn wait_fetches_started(device: &FakeDevice, minimum: usize) {
        wait_until(|| device.fetches_started() >= minimum).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn connect_completion_after_deletion_never_starts_a_runtime() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (router_id, device_id, spec) = test_router(&db, "fake-a", "serial-a");
        let device = FakeDevice::new("fake-a", "serial-a");
        let gate = device.gate_connect();
        let devices = Arc::new(Mutex::new(HashMap::from([(
            "fake-a".to_string(),
            device.clone(),
        )])));
        let (options, _batches) = drain_options(Duration::from_secs(2));
        let harness = start_harness(db.clone(), devices, vec![spec.clone()], options);

        wait_connects_started(&device, 1).await;
        let deletion = tokio::spawn({
            let control = harness.control.clone();
            let device_id = device_id.clone();
            async move { control.delete_device(&device_id).await }
        });
        wait_until(|| harness.control.readiness_for(&spec.device_id).is_some()).await;
        // The worker is parked inside connect: the deletion cannot report success.
        assert!(
            !deletion.is_finished(),
            "delete must wait for the connect gate"
        );
        gate.add_permits(1);
        let outcome = deletion.await.unwrap();
        assert_eq!(outcome, Ok(DeviceDeletion::Deleted));
        assert_eq!(device.live_backends(), 0, "no Adapter may survive deletion");
        assert_eq!(durable_generation(&db, router_id), 1);
        assert!(!history_readable(&db, &device_id));
        assert!(harness.snapshots.read_legacy().await.is_none());
        assert!(harness.control.readiness_for(&spec.device_id).is_none());
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn fetch_completion_after_deletion_writes_no_observation() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (router_id, device_id, spec) = test_router(&db, "fake-a", "serial-a");
        let device = FakeDevice::new("fake-a", "serial-a");
        let gate = device.gate_fetch();
        let devices = Arc::new(Mutex::new(HashMap::from([(
            "fake-a".to_string(),
            device.clone(),
        )])));
        let (options, _batches) = drain_options(Duration::from_secs(2));
        let harness = start_harness(db.clone(), devices, vec![spec.clone()], options);

        wait_fetches_started(&device, 1).await;
        assert_eq!(
            harness.control.delete_device(&device_id).await,
            Ok(DeviceDeletion::Deleted)
        );
        gate.add_permits(1);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(device.live_backends(), 0);
        assert!(!history_readable(&db, &device_id));
        assert_eq!(durable_generation(&db, router_id), 1);
        assert!(harness.snapshots.read_legacy().await.is_none());
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn observation_blocked_before_the_sample_transaction_is_fenced() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (router_id, device_id, spec) = test_router(&db, "fake-a", "serial-a");
        let device = FakeDevice::new("fake-a", "serial-a");
        let devices = Arc::new(Mutex::new(HashMap::from([(
            "fake-a".to_string(),
            device.clone(),
        )])));
        let (options, _batches) = drain_options(Duration::from_secs(2));
        let harness = start_harness(db.clone(), devices, vec![spec.clone()], options);
        let mut broadcasts = harness.broadcasts.subscribe();

        // The first poll only establishes the durable checkpoint; arm the seam for
        // the first observation that would commit a sample.
        wait_ready(&harness.control, &spec.device_id).await;
        let gate = Gate::new();
        db.hooks.set_before_sample_write(Some(blocking_hook(&gate)));
        wait_until(|| gate.reached()).await;

        let cached_before = harness.snapshots.read_legacy().await;
        let samples_before = sample_count(&db);
        let readiness_before = harness.control.readiness_for(&spec.device_id);
        // Drop everything published before the tombstone; only later messages count.
        while broadcasts.try_recv().is_ok() {}

        assert_eq!(
            db.tombstone_managed_device(&device_id, chrono::Utc::now().timestamp_millis())
                .unwrap(),
            crate::db::TombstoneOutcome::Tombstoned {
                router_id,
                runtime_generation: 1,
            }
        );
        gate.open();
        wait_until(|| harness.control.tracked_jobs(&spec.device_id) == 0).await;

        assert_eq!(
            sample_count(&db),
            samples_before,
            "the fenced observation must not commit a sample"
        );
        let cached_after = harness.snapshots.read_legacy().await;
        match (&cached_before, &cached_after) {
            (Some(before), Some(after)) => assert!(
                Arc::ptr_eq(before, after),
                "a fenced observation must not republish the snapshot"
            ),
            (None, None) => {}
            _ => panic!("the cache entry appeared or vanished without a publication"),
        }
        assert_eq!(
            harness.control.readiness_for(&spec.device_id),
            readiness_before,
            "a fenced observation must not publish readiness"
        );
        let mut published = Vec::new();
        while let Ok(message) = broadcasts.try_recv() {
            published.push(message);
        }
        let dashboard: Vec<&str> = published
            .iter()
            .filter_map(|message| match message.as_ref() {
                ServerMessage::Snapshot { .. } => Some("snapshot"),
                ServerMessage::Update { .. } => Some("update"),
                ServerMessage::ConnectionStatus { .. } => None,
            })
            .collect();
        assert!(
            dashboard.is_empty(),
            "no dashboard message may be broadcast after the tombstone: {dashboard:?}"
        );
        wait_until(|| device.live_backends() == 0).await;
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn tombstone_waits_for_the_sample_commit_and_later_observations_stop() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (router_id, device_id, spec) = test_router(&db, "fake-a", "serial-a");
        let device = FakeDevice::new("fake-a", "serial-a");
        let devices = Arc::new(Mutex::new(HashMap::from([(
            "fake-a".to_string(),
            device.clone(),
        )])));
        let (options, _batches) = drain_options(Duration::from_secs(2));
        let harness = start_harness(db.clone(), devices, vec![spec.clone()], options);

        wait_ready(&harness.control, &spec.device_id).await;
        // Count first: the hook holds the database mutex while it is armed.
        let samples_before = sample_count(&db);
        let gate = Gate::new();
        db.hooks
            .set_before_sample_commit(Some(blocking_hook(&gate)));
        wait_until(|| gate.reached()).await;

        let done = Arc::new(AtomicBool::new(false));
        let tombstone = {
            let db = db.clone();
            let device_id = device_id.clone();
            let done = done.clone();
            std::thread::spawn(move || {
                let outcome = db
                    .tombstone_managed_device(&device_id, chrono::Utc::now().timestamp_millis())
                    .unwrap();
                done.store(true, AtomicOrdering::SeqCst);
                outcome
            })
        };
        for _ in 0..32 {
            std::thread::yield_now();
        }
        assert!(
            !done.load(AtomicOrdering::SeqCst),
            "the tombstone must wait for the in-flight sample transaction"
        );
        gate.open();
        assert_eq!(
            tombstone.join().unwrap(),
            crate::db::TombstoneOutcome::Tombstoned {
                router_id,
                runtime_generation: 1,
            }
        );
        let committed = sample_count(&db);
        assert!(
            committed > samples_before,
            "the in-flight sample commits before the tombstone"
        );
        wait_until(|| harness.control.tracked_jobs(&spec.device_id) == 0).await;
        assert_eq!(
            sample_count(&db),
            committed,
            "no observation may commit after the tombstone"
        );
        harness.shutdown().await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn publish_hook_after_tombstone_discards_cache_readiness_and_broadcast() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (router_id, device_id, spec) = test_router(&db, "fake-a", "serial-a");
        let device = FakeDevice::new("fake-a", "serial-a");
        let devices = Arc::new(Mutex::new(HashMap::from([(
            "fake-a".to_string(),
            device.clone(),
        )])));
        let (options, _batches) = drain_options(Duration::from_secs(2));
        let harness = start_harness(db.clone(), devices, vec![spec.clone()], options);
        let mut broadcasts = harness.broadcasts.subscribe();
        wait_ready(&harness.control, &spec.device_id).await;

        let gate = Gate::new();
        harness
            .control
            .set_before_publish_hook(&spec.device_id, Some(blocking_hook(&gate)));
        wait_until(|| gate.reached()).await;
        let readiness_before = harness.control.readiness_for(&spec.device_id);
        assert!(readiness_before.is_some());
        while broadcasts.try_recv().is_ok() {}

        // Tombstone directly: the worker holds the apply gate inside the hook, so the
        // deletion path itself could not run yet.
        assert_eq!(
            db.tombstone_managed_device(&device_id, chrono::Utc::now().timestamp_millis())
                .unwrap(),
            crate::db::TombstoneOutcome::Tombstoned {
                router_id,
                runtime_generation: 1,
            }
        );
        gate.open();
        // The worker must observe the tombstone, leave, and publish nothing.
        assert_eq!(
            harness.control.delete_device(&device_id).await,
            Ok(DeviceDeletion::AlreadyDeleted)
        );
        assert!(harness.snapshots.read_legacy().await.is_none());
        assert!(harness.control.readiness_for(&spec.device_id).is_none());
        let mut published = Vec::new();
        while let Ok(message) = broadcasts.try_recv() {
            published.push(message);
        }
        assert!(
            !published.iter().any(|message| matches!(
                message.as_ref(),
                ServerMessage::Snapshot { .. } | ServerMessage::Update { .. }
            )),
            "a fenced worker must not broadcast a dashboard message"
        );
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn blocked_job_reports_drain_failure_then_succeeds_on_retry() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (router_id, device_id, spec) = test_router(&db, "fake-a", "serial-a");
        let device = FakeDevice::new("fake-a", "serial-a");
        let devices = Arc::new(Mutex::new(HashMap::from([(
            "fake-a".to_string(),
            device.clone(),
        )])));
        let (options, _batches) = drain_options(Duration::from_millis(100));
        let harness = start_harness(db.clone(), devices, vec![spec.clone()], options);
        wait_ready(&harness.control, &spec.device_id).await;

        let gate = Gate::new();
        db.hooks.set_before_sample_write(Some(blocking_hook(&gate)));
        wait_until(|| gate.reached()).await;

        let failure = harness.control.delete_device(&device_id).await;
        assert!(
            matches!(failure, Err(DeviceDeleteError::DrainFailed(_))),
            "an undrainable job must not report success: {failure:?}"
        );
        // The realtime eviction is committed with the tombstone, even though the
        // drain failed, so no subscriber keeps a live view of a deleted device.
        assert!(matches!(
            harness.snapshots.recover(&spec.device_id).await,
            snapshot_cache::DeviceRecovery::Deleted {
                runtime_generation: 1
            }
        ));
        assert!(
            !harness
                .snapshots
                .publish(
                    &spec.device_id,
                    1,
                    cached_snapshot("late"),
                    false,
                    Some(snapshot_cache::PublishedChange::Snapshot),
                )
                .await,
            "a late publication cannot recreate a tombstoned device"
        );
        assert_eq!(
            db.tombstone_managed_device(&device_id, chrono::Utc::now().timestamp_millis())
                .unwrap(),
            crate::db::TombstoneOutcome::AlreadyDeleted {
                router_id,
                runtime_generation: 1,
            }
        );
        assert_eq!(
            harness
                .control
                .readiness_for(&spec.device_id)
                .map(|readiness| readiness.state),
            Some(PollReadinessState::Stopped)
        );
        assert_eq!(harness.control.tracked_jobs(&spec.device_id), 1);

        gate.open();
        wait_until(|| harness.control.tracked_jobs(&spec.device_id) == 0).await;
        let retried = harness.control.delete_device(&device_id).await;
        assert_eq!(retried, Ok(DeviceDeletion::AlreadyDeleted));
        assert!(harness.snapshots.read_legacy().await.is_none());
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn tombstoned_device_is_never_restarted_from_a_stale_spec() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (router_id, device_id, spec) = test_router(&db, "fake-a", "serial-a");
        // Make this device the durable singleton owner, as a real import would.
        db.test_connection()
            .execute(
                "INSERT INTO managed_import_completion(id, router_id, no_device, completed_at_ms)
                 VALUES(1, ?1, 0, 1)",
                [router_id],
            )
            .unwrap();
        assert_eq!(
            db.tombstone_managed_device(&device_id, chrono::Utc::now().timestamp_millis())
                .unwrap(),
            crate::db::TombstoneOutcome::Tombstoned {
                router_id,
                runtime_generation: 1,
            }
        );
        assert!(
            db.legacy_device_id().unwrap().is_none(),
            "a tombstoned owner must not yield a legacy publisher"
        );

        let device = FakeDevice::new("fake-a", "serial-a");
        let devices = Arc::new(Mutex::new(HashMap::from([(
            "fake-a".to_string(),
            device.clone(),
        )])));
        let (options, _batches) = drain_options(Duration::from_secs(2));
        let harness = start_harness(db.clone(), devices, vec![], options);
        let error = harness
            .control
            .upsert_device(spec.clone())
            .await
            .expect_err("a tombstoned binding must not start a runtime");
        assert!(
            error.contains("not managed at runtime generation"),
            "unexpected error: {error}"
        );
        assert_eq!(
            device.connects_started(),
            0,
            "no Adapter may be constructed"
        );
        assert!(harness.control.readiness_for(&spec.device_id).is_none());
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn deleting_a_keeps_b_fetching_and_writing() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (router_a, device_a_id, spec_a) = test_router(&db, "fake-a", "serial-a");
        let (router_b, _, spec_b) = test_router(&db, "fake-b", "serial-b");
        let device_a = FakeDevice::new("fake-a", "serial-a");
        let device_b = FakeDevice::new("fake-b", "serial-b");
        let devices = Arc::new(Mutex::new(HashMap::from([
            ("fake-a".to_string(), device_a.clone()),
            ("fake-b".to_string(), device_b.clone()),
        ])));
        let (options, _batches) = drain_options(Duration::from_secs(2));
        let harness = start_harness(
            db.clone(),
            devices,
            vec![spec_a.clone(), spec_b.clone()],
            options,
        );
        wait_ready(&harness.control, &spec_a.device_id).await;
        wait_ready(&harness.control, &spec_b.device_id).await;

        let gate = Gate::new();
        harness
            .control
            .set_before_publish_hook(&spec_a.device_id, Some(blocking_hook(&gate)));
        wait_until(|| gate.reached()).await;
        let deletion = tokio::spawn({
            let control = harness.control.clone();
            let device_a_id = device_a_id.clone();
            async move { control.delete_device(&device_a_id).await }
        });
        let b_fetches = device_b.fetches();
        wait_fetches(&device_b, b_fetches + 2).await;
        assert!(
            !deletion.is_finished(),
            "deleting A must wait for A's publish gate"
        );
        gate.open();
        assert_eq!(deletion.await.unwrap(), Ok(DeviceDeletion::Deleted));

        assert_eq!(
            harness
                .control
                .readiness_for(&spec_b.device_id)
                .unwrap()
                .state,
            PollReadinessState::Ready
        );
        let (b_exact, b_gaps) = aggregate_totals(&db, router_b);
        assert!(b_exact.parse::<u64>().unwrap() > 0);
        assert_eq!(b_gaps, 0);
        assert!(harness.snapshots.read_legacy().await.is_some());
        assert_eq!(durable_generation(&db, router_a), 1);
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn connection_replacement_drops_the_old_adapter_before_reconnecting() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (_, _, spec) = test_router(&db, "fake-a", "serial-a");
        let device = FakeDevice::new("fake-a", "serial-a");
        let devices = Arc::new(Mutex::new(HashMap::from([(
            "fake-a".to_string(),
            device.clone(),
        )])));
        let (options, _batches) = drain_options(Duration::from_secs(2));
        let harness = start_harness(db.clone(), devices, vec![spec.clone()], options);
        wait_ready(&harness.control, &spec.device_id).await;
        assert_eq!(device.live_backends(), 1);

        let gate = device.gate_connect();
        let mut changed = spec.clone();
        changed.connection.username = "replacement".into();
        let reconnect = tokio::spawn({
            let control = harness.control.clone();
            async move { control.upsert_device(changed).await }
        });
        wait_connects_started(&device, 2).await;
        assert_eq!(
            device.live_backends(),
            0,
            "the drained Adapter is dropped before the replacement connects"
        );
        gate.add_permits(1);
        reconnect.await.unwrap().unwrap();
        wait_ready(&harness.control, &spec.device_id).await;
        assert_eq!(device.live_backends(), 1);
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn lifecycle_commands_for_one_device_are_serialized() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (_, device_id, spec) = test_router(&db, "fake-a", "serial-a");
        let device = FakeDevice::new("fake-a", "serial-a");
        let devices = Arc::new(Mutex::new(HashMap::from([(
            "fake-a".to_string(),
            device.clone(),
        )])));
        let (options, _batches) = drain_options(Duration::from_secs(2));
        let harness = start_harness(db.clone(), devices, vec![spec.clone()], options);
        wait_ready(&harness.control, &spec.device_id).await;
        let connects_before = device.connects_started();

        let command = harness
            .control
            .begin_device_command(&spec.device_id)
            .await
            .unwrap();
        let deletion = tokio::spawn({
            let control = harness.control.clone();
            let device_id = device_id.clone();
            async move { control.delete_device(&device_id).await }
        });
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        assert!(
            !deletion.is_finished(),
            "the command queue serializes deletion"
        );
        drop(command);
        assert_eq!(deletion.await.unwrap(), Ok(DeviceDeletion::Deleted));
        assert_eq!(
            device.connects_started(),
            connects_before,
            "a deletion must not construct a replacement Adapter"
        );

        let error = harness
            .control
            .upsert_device(spec.clone())
            .await
            .expect_err("a deleted device must not be restarted");
        assert!(error.contains("not managed at runtime generation"));
        assert_eq!(device.connects_started(), connects_before);
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn non_legacy_worker_polls_without_emitting_or_publishing_legacy() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (_, _, mut spec) = test_router(&db, "fake-a", "serial-a");
        spec.legacy_publish = false;
        let device = FakeDevice::new("fake-a", "serial-a");
        let devices = Arc::new(Mutex::new(HashMap::from([(
            "fake-a".to_string(),
            device.clone(),
        )])));
        let (options, _batches) = drain_options(Duration::from_secs(2));
        let config = Arc::new(RwLock::new(test_config()));
        let (broadcast_tx, _) = broadcast::channel(32);
        let mut receiver = broadcast_tx.subscribe();
        let snapshot_cache = SnapshotCache::new();
        let probe_targets = Arc::new(RwLock::new(Vec::new()));
        let coordinator = DeviceCoordinator::new_with_connector(
            config,
            broadcast_tx.clone(),
            snapshot_cache.clone(),
            db.clone(),
            probe_targets,
            connector_for(devices),
            options,
        );
        let control = coordinator.control();
        let handle = tokio::spawn(coordinator.run(vec![spec.clone()]));

        wait_ready(&control, &spec.device_id).await;
        wait_fetches(&device, 1).await;
        // Persistence, readiness, and its own cache entry still work.
        let entries = snapshot_cache.write_guard().await;
        let entry = entries
            .entries
            .get(&spec.device_id)
            .expect("own snapshot cached");
        assert!(!entry.legacy);
        drop(entries);
        assert!(snapshot_cache.read_legacy().await.is_none());
        assert_eq!(
            control.readiness_for(&spec.device_id).unwrap().state,
            PollReadinessState::Ready
        );
        assert!(
            receiver.try_recv().is_err(),
            "non-legacy worker must not emit"
        );
        wait_until(|| router_sample_count(&db, spec.binding.router_id) > 0).await;

        control.request_shutdown();
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("coordinator should stop")
            .expect("coordinator task should not panic");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn only_the_designated_worker_contributes_to_the_legacy_view() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (_, _, spec_a) = test_router(&db, "fake-a", "serial-a");
        let (_, _, mut spec_b) = test_router(&db, "fake-b", "serial-b");
        spec_b.legacy_publish = false;
        let device_a = FakeDevice::new("fake-a", "serial-a");
        let device_b = FakeDevice::new("fake-b", "serial-b");
        let devices = Arc::new(Mutex::new(HashMap::from([
            ("fake-a".to_string(), device_a.clone()),
            ("fake-b".to_string(), device_b.clone()),
        ])));
        let (options, _batches) = drain_options(Duration::from_secs(2));
        let config = Arc::new(RwLock::new(test_config()));
        let (broadcast_tx, _) = broadcast::channel(64);
        let mut receiver = broadcast_tx.subscribe();
        let snapshot_cache = SnapshotCache::new();
        let probe_targets = Arc::new(RwLock::new(Vec::new()));
        let coordinator = DeviceCoordinator::new_with_connector(
            config,
            broadcast_tx.clone(),
            snapshot_cache.clone(),
            db.clone(),
            probe_targets,
            connector_for(devices),
            options,
        );
        let control = coordinator.control();
        let handle = tokio::spawn(coordinator.run(vec![spec_a.clone(), spec_b.clone()]));

        wait_ready(&control, &spec_a.device_id).await;
        wait_ready(&control, &spec_b.device_id).await;
        wait_fetches(&device_a, 2).await;
        wait_fetches(&device_b, 2).await;

        // The legacy view is exactly the designated device's cache entry while
        // both devices keep polling and only the designated device emits.
        let entries = snapshot_cache.write_guard().await;
        assert!(entries.entries.get(&spec_a.device_id).unwrap().legacy);
        assert!(!entries.entries.get(&spec_b.device_id).unwrap().legacy);
        let legacy_snapshot = entries
            .entries
            .get(&spec_a.device_id)
            .unwrap()
            .snapshot
            .clone()
            .expect("designated device has a cached snapshot");
        drop(entries);
        assert!(Arc::ptr_eq(
            &snapshot_cache.read_legacy().await.unwrap(),
            &legacy_snapshot
        ));
        assert!(receiver.try_recv().is_ok());

        // Deleting the designated device leaves no legacy view and never
        // promotes the remaining worker.
        let deletion = control.delete_device(&spec_a.device_id).await;
        assert_eq!(deletion, Ok(DeviceDeletion::Deleted));
        assert!(snapshot_cache.read_legacy().await.is_none());
        let readiness_b = control.readiness_for(&spec_b.device_id);
        assert_eq!(
            readiness_b.map(|readiness| readiness.state),
            Some(PollReadinessState::Ready)
        );
        assert!(snapshot_cache
            .write_guard()
            .await
            .entries
            .contains_key(&spec_b.device_id));

        control.request_shutdown();
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("coordinator should stop")
            .expect("coordinator task should not panic");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn hardware_identity_conflict_degrades_scope_without_merging_records() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let claimed = db
            .create_test_router(Some("SERIAL-X"), "fake-a", 1_000)
            .unwrap();
        let unclaimed = db.create_test_router(None, "fake-b", 1_000).unwrap();
        let spec_b = DeviceRuntimeSpec {
            device_id: unclaimed.internal_uuid.clone(),
            binding: ManagedRouterBinding {
                router_id: unclaimed.id,
                runtime_generation: 0,
            },
            connection: RouterConnectionConfig {
                router_type: RouterType::RouterOs,
                host: "fake-b".into(),
                port: 443,
                scheme: "https".into(),
                username: "admin".into(),
                password: "secret".into(),
                accept_invalid_certs: false,
                allow_insecure_http: false,
            },
            poll_interval: Duration::from_millis(50),
            legacy_publish: true,
        };
        let device_b = FakeDevice::new("fake-b", "SERIAL-X");
        let devices = Arc::new(Mutex::new(HashMap::from([(
            "fake-b".to_string(),
            device_b.clone(),
        )])));
        let (options, _batches) = drain_options(Duration::from_secs(2));
        let harness = start_harness(db.clone(), devices, vec![spec_b.clone()], options);

        wait_until(|| {
            harness
                .control
                .readiness_for(&spec_b.device_id)
                .is_some_and(|readiness| readiness.state == PollReadinessState::Degraded)
        })
        .await;
        let readiness = harness.control.readiness_for(&spec_b.device_id).unwrap();
        assert!(
            readiness
                .last_error
                .as_deref()
                .is_some_and(|error| error.contains("hardware identity conflict")),
            "unexpected readiness: {readiness:?}"
        );

        assert_eq!(router_sample_count(&db, unclaimed.id), 0);
        assert_eq!(router_sample_count(&db, claimed.id), 0);
        let (state, hardware, internal) = db
            .test_connection()
            .query_row(
                "SELECT management_state,hardware_identity,internal_uuid FROM routers WHERE id=?1",
                [unclaimed.id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(state, "managed");
        assert_eq!(hardware, None);
        assert_eq!(internal, unclaimed.internal_uuid);
        let claimed_row: (String, Option<String>) = db
            .test_connection()
            .query_row(
                "SELECT management_state,hardware_identity FROM routers WHERE id=?1",
                [claimed.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(claimed_row, ("managed".into(), Some("SERIAL-X".into())));
        assert!(harness.snapshots.read_legacy().await.is_none());
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn replacement_resets_only_the_replaced_devices_stream() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (router_a, _, spec_a) = test_router(&db, "fake-a", "serial-a");
        let (_, _, mut spec_b) = test_router(&db, "fake-b", "serial-b");
        spec_b.legacy_publish = false;
        let device_a = FakeDevice::new("fake-a", "serial-a");
        let device_b = FakeDevice::new("fake-b", "serial-b");
        let devices = Arc::new(Mutex::new(HashMap::from([
            ("fake-a".to_string(), device_a.clone()),
            ("fake-b".to_string(), device_b.clone()),
        ])));
        let (options, _batches) = fast_options();
        let harness = start_harness(
            db.clone(),
            devices,
            vec![spec_a.clone(), spec_b.clone()],
            options,
        );
        wait_ready(&harness.control, &spec_a.device_id).await;
        wait_ready(&harness.control, &spec_b.device_id).await;
        wait_fetches(&device_a, 1).await;
        wait_fetches(&device_b, 1).await;

        let (a_baseline, mut a_events) = subscribed(&harness, &spec_a).await;
        let (b_baseline, mut b_events) = subscribed(&harness, &spec_b).await;
        assert!(a_baseline.snapshot.is_some());
        assert!(b_baseline.snapshot.is_some());

        // Advance A's durable generation, then replace only A's runtime.
        let new_generation = spec_a.binding.runtime_generation + 1;
        db.test_connection()
            .execute(
                "UPDATE routers SET runtime_generation=?1 WHERE id=?2",
                rusqlite::params![new_generation, router_a],
            )
            .unwrap();
        let mut replaced = spec_a.clone();
        replaced.binding.runtime_generation = new_generation;
        replaced.connection.username = "changed".into();
        harness.control.upsert_device(replaced).await.unwrap();

        let reset = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let event = a_events.recv().await.expect("A stream stays open");
                if matches!(
                    &event.payload,
                    snapshot_cache::DeviceEventPayload::Reset { .. }
                ) {
                    return event;
                }
            }
        })
        .await
        .expect("the replaced generation ends with a reset");
        assert_eq!(reset.runtime_generation, spec_a.binding.runtime_generation);
        assert!(reset.sequence > a_baseline.sequence);

        let snapshot = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let event = a_events.recv().await.expect("A stream stays open");
                // Every frame after the reset belongs to the new generation's
                // series; the old generation is fenced.
                assert_eq!(event.runtime_generation, new_generation);
                if matches!(
                    &event.payload,
                    snapshot_cache::DeviceEventPayload::Snapshot(_)
                ) {
                    return event;
                }
            }
        })
        .await
        .expect("the replacement publishes a fresh snapshot");
        assert_eq!(snapshot.runtime_generation, new_generation);
        assert!(snapshot.sequence >= 1);

        // B keeps its generation, its cursor series, and its cached snapshot.
        match harness.snapshots.recover(&spec_b.device_id).await {
            snapshot_cache::DeviceRecovery::Active(baseline) => {
                assert_eq!(baseline.generation, spec_b.binding.runtime_generation);
                assert!(baseline.snapshot.is_some());
            }
            other => panic!("B must stay active, got {other:?}"),
        }
        while let Ok(event) = b_events.try_recv() {
            assert_eq!(event.runtime_generation, spec_b.binding.runtime_generation);
            assert!(
                !matches!(
                    &event.payload,
                    snapshot_cache::DeviceEventPayload::Reset { .. }
                ),
                "replacing A must never reset B"
            );
            assert!(event.sequence > b_baseline.sequence);
        }
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn deletion_evicts_only_the_deleted_devices_stream() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (_, _, spec_a) = test_router(&db, "fake-a", "serial-a");
        let (_, _, mut spec_b) = test_router(&db, "fake-b", "serial-b");
        spec_b.legacy_publish = false;
        let device_a = FakeDevice::new("fake-a", "serial-a");
        let device_b = FakeDevice::new("fake-b", "serial-b");
        let devices = Arc::new(Mutex::new(HashMap::from([
            ("fake-a".to_string(), device_a.clone()),
            ("fake-b".to_string(), device_b.clone()),
        ])));
        let (options, _batches) = drain_options(Duration::from_secs(2));
        let harness = start_harness(
            db.clone(),
            devices,
            vec![spec_a.clone(), spec_b.clone()],
            options,
        );
        wait_ready(&harness.control, &spec_a.device_id).await;
        wait_ready(&harness.control, &spec_b.device_id).await;
        wait_fetches(&device_a, 1).await;
        wait_fetches(&device_b, 1).await;

        let (a_baseline, mut a_events) = subscribed(&harness, &spec_a).await;
        let (b_baseline, mut b_events) = subscribed(&harness, &spec_b).await;
        assert!(a_baseline.snapshot.is_some());
        assert!(b_baseline.snapshot.is_some());

        assert_eq!(
            harness.control.delete_device(&spec_a.device_id).await,
            Ok(DeviceDeletion::Deleted)
        );
        let deleted = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let event = a_events
                    .recv()
                    .await
                    .expect("A stream drains its last frame");
                if matches!(&event.payload, snapshot_cache::DeviceEventPayload::Deleted) {
                    return event;
                }
            }
        })
        .await
        .expect("the deleted device ends its stream");
        assert!(deleted.runtime_generation > a_baseline.generation);
        assert!(matches!(
            harness.snapshots.recover(&spec_a.device_id).await,
            snapshot_cache::DeviceRecovery::Deleted { .. }
        ));
        assert!(
            !harness
                .snapshots
                .publish(
                    &spec_a.device_id,
                    deleted.runtime_generation,
                    cached_snapshot("late"),
                    false,
                    None,
                )
                .await
        );
        assert!(harness.snapshots.read_legacy().await.is_none());

        // B keeps streaming on its own generation and cursor series.
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let event = b_events.recv().await.expect("B stream stays open");
                if event.runtime_generation == b_baseline.generation
                    && event.sequence > b_baseline.sequence
                {
                    return;
                }
            }
        })
        .await
        .expect("deleting A must not stop B");
        assert!(matches!(
            harness.snapshots.recover(&spec_b.device_id).await,
            snapshot_cache::DeviceRecovery::Active(_)
        ));
        harness.shutdown().await;
    }
}
