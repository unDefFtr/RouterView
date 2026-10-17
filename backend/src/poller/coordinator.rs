use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{broadcast, mpsc, watch, RwLock};
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

use super::services::{
    default_probe_runner, MaintenanceService, MaintenanceServiceHandle, ProbeRunner, ProbeService,
    ProbeServiceHandle, MAINTENANCE_INTERVAL,
};
use super::worker::{
    BackendConnector, DeviceWorker, PollReadiness, PollReadinessState, WorkerCommand,
};
use crate::backends::RouterConnectionConfig;
use crate::config_store::MergedConfig;
use crate::db::{ManagedRouterBinding, TrafficDb};
use crate::ws::protocol::{DashboardSnapshot, ServerMessage};

const WORKER_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Immutable version of one managed device's runtime configuration.
#[derive(Debug, Clone)]
pub(crate) struct DeviceRuntimeSpec {
    pub device_id: String,
    pub binding: ManagedRouterBinding,
    pub connection: RouterConnectionConfig,
    pub poll_interval: Duration,
}

impl DeviceRuntimeSpec {
    pub(crate) fn from_merged(
        device_id: String,
        binding: ManagedRouterBinding,
        cfg: &MergedConfig,
    ) -> Self {
        Self {
            device_id,
            binding,
            connection: RouterConnectionConfig {
                router_type: cfg.router_type,
                host: cfg.router_host.clone(),
                port: cfg.router_port,
                scheme: cfg.router_scheme.clone(),
                username: cfg.router_username.clone(),
                password: cfg.router_password.clone(),
                accept_invalid_certs: cfg.accept_invalid_certs,
                allow_insecure_http: cfg.allow_insecure_router_http,
            },
            poll_interval: Duration::from_secs(cfg.poll_interval_secs.max(1)),
        }
    }
}

#[derive(Clone)]
pub(crate) struct CoordinatorOptions {
    pub probe_runner: ProbeRunner,
    pub maintenance_interval: Duration,
    pub probe_interval: Option<Duration>,
}

impl Default for CoordinatorOptions {
    fn default() -> Self {
        Self {
            probe_runner: default_probe_runner(),
            maintenance_interval: MAINTENANCE_INTERVAL,
            probe_interval: None,
        }
    }
}

struct DeviceSlot {
    lifecycle: tokio::sync::Mutex<Option<RuntimeEntry>>,
}

struct RuntimeEntry {
    spec: DeviceRuntimeSpec,
    command_tx: mpsc::UnboundedSender<WorkerCommand>,
    stop_tx: watch::Sender<bool>,
    handle: JoinHandle<()>,
}

impl RuntimeEntry {
    async fn drain(mut self) -> Result<(), String> {
        let _ = self.stop_tx.send_replace(true);
        let _ = self.command_tx.send(WorkerCommand::Stop);
        match tokio::time::timeout(WORKER_DRAIN_TIMEOUT, &mut self.handle).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(format!("device worker join failed: {error}")),
            Err(_) => {
                self.handle.abort();
                let _ = self.handle.await;
                Err("device worker did not drain within the lifecycle timeout".into())
            }
        }
    }
}

struct ServiceHandles {
    probe: JoinHandle<()>,
    maintenance: JoinHandle<()>,
}

impl ServiceHandles {
    async fn drain(mut self) {
        match tokio::time::timeout(WORKER_DRAIN_TIMEOUT, async {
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
    config: Arc<RwLock<MergedConfig>>,
    broadcast_tx: broadcast::Sender<Arc<ServerMessage>>,
    snapshot_cache: Arc<RwLock<Option<Arc<DashboardSnapshot>>>>,
    traffic_db: Arc<TrafficDb>,
    probe_targets: Arc<RwLock<Vec<(String, String, String)>>>,
    probe_state: ProbeServiceHandle,
    maintenance_state: MaintenanceServiceHandle,
    connector: BackendConnector,
    options: CoordinatorOptions,
    shutdown_tx: watch::Sender<bool>,
    slots: Mutex<HashMap<String, Arc<DeviceSlot>>>,
    readiness: Mutex<HashMap<String, watch::Receiver<PollReadiness>>>,
    supervisor_error: Mutex<Option<String>>,
    services: Mutex<Option<ServiceHandles>>,
    probe_service_instances: AtomicU64,
    maintenance_service_instances: AtomicU64,
}

impl CoordinatorInner {
    fn is_shutting_down(&self) -> bool {
        *self.shutdown_tx.borrow()
    }

    fn spawn_worker(&self, spec: DeviceRuntimeSpec) -> RuntimeEntry {
        let (readiness_tx, readiness_rx) = watch::channel(PollReadiness::starting());
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let (stop_tx, stop_rx) = watch::channel(false);
        let worker = DeviceWorker::new(
            spec.clone(),
            self.connector.clone(),
            self.traffic_db.clone(),
            self.broadcast_tx.clone(),
            self.snapshot_cache.clone(),
            self.probe_state.clone(),
            readiness_tx,
            command_rx,
            stop_rx,
        );
        self.readiness
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(spec.device_id.clone(), readiness_rx);
        RuntimeEntry {
            spec,
            command_tx,
            stop_tx,
            handle: tokio::spawn(worker.run()),
        }
    }

    async fn upsert_device(&self, spec: DeviceRuntimeSpec) -> Result<(), String> {
        if self.is_shutting_down() {
            return Err("device coordinator is shutting down".into());
        }
        let slot = {
            let mut slots = self
                .slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            slots
                .entry(spec.device_id.clone())
                .or_insert_with(|| {
                    Arc::new(DeviceSlot {
                        lifecycle: tokio::sync::Mutex::new(None),
                    })
                })
                .clone()
        };
        let mut lifecycle = slot.lifecycle.lock().await;
        if self.is_shutting_down() {
            return Err("device coordinator is shutting down".into());
        }

        match lifecycle.as_mut() {
            None => {
                *lifecycle = Some(self.spawn_worker(spec));
                Ok(())
            }
            Some(entry) => {
                if spec.binding.router_id == entry.spec.binding.router_id
                    && spec.binding.runtime_generation < entry.spec.binding.runtime_generation
                {
                    return Err(format!(
                        "stale runtime generation {} for device {}",
                        spec.binding.runtime_generation, spec.device_id
                    ));
                }
                let same_runtime = entry.spec.device_id == spec.device_id
                    && entry.spec.binding == spec.binding
                    && entry.spec.connection == spec.connection;
                if same_runtime {
                    if entry.spec.poll_interval != spec.poll_interval {
                        let _ = entry
                            .command_tx
                            .send(WorkerCommand::SetPollInterval(spec.poll_interval));
                    }
                } else {
                    let _ = entry
                        .command_tx
                        .send(WorkerCommand::ReplaceRuntime(spec.clone()));
                }
                entry.spec = spec;
                Ok(())
            }
        }
    }

    #[allow(dead_code)] // RV-006 wires deletion to this drain boundary.
    async fn remove_device(&self, device_id: &str) -> Result<bool, String> {
        let slot = {
            let slots = self
                .slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            slots.get(device_id).cloned()
        };
        let Some(slot) = slot else {
            return Ok(false);
        };
        let mut lifecycle = slot.lifecycle.lock().await;
        let entry = lifecycle.take();
        self.readiness
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(device_id);
        {
            let mut slots = self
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
        let result = match entry {
            Some(entry) => entry.drain().await.map(|()| true),
            None => Ok(true),
        };
        drop(lifecycle);
        result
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
            let mut lifecycle = slot.lifecycle.lock().await;
            let entry = lifecycle.take();
            drop(lifecycle);
            if let Some(entry) = entry {
                if let Err(error) = entry.drain().await {
                    warn!(%device_id, %error, "Device worker drain failed");
                }
            }
        }
        self.readiness
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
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
            .map(|receiver| receiver.borrow().clone())
            .collect::<Vec<_>>();
        let mut readiness = aggregate_readiness(readiness);
        if let Some(error) = self.maintenance_state.last_error() {
            readiness.state = PollReadinessState::Degraded;
            readiness.last_error = Some(error);
        }
        readiness
    }

    #[cfg(test)]
    fn readiness_for(&self, device_id: &str) -> Option<PollReadiness> {
        self.readiness
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(device_id)
            .map(|receiver| receiver.borrow().clone())
    }

    #[cfg(test)]
    fn service_instance_counts(&self) -> (u64, u64) {
        (
            self.probe_service_instances.load(Ordering::SeqCst),
            self.maintenance_service_instances.load(Ordering::SeqCst),
        )
    }
}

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
        config: Arc<RwLock<MergedConfig>>,
        broadcast_tx: broadcast::Sender<Arc<ServerMessage>>,
        snapshot_cache: Arc<RwLock<Option<Arc<DashboardSnapshot>>>>,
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
        config: Arc<RwLock<MergedConfig>>,
        broadcast_tx: broadcast::Sender<Arc<ServerMessage>>,
        snapshot_cache: Arc<RwLock<Option<Arc<DashboardSnapshot>>>>,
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
        for spec in initial_specs {
            if let Err(error) = self.inner.upsert_device(spec).await {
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
            services.drain().await;
        }
        info!("Device coordinator stopped");
    }
}

/// Process-level handle to the global coordinator.
#[derive(Clone)]
pub struct CoordinatorControl {
    inner: Arc<CoordinatorInner>,
}

impl CoordinatorControl {
    pub fn readiness(&self) -> PollReadiness {
        self.inner.aggregate_readiness()
    }

    #[cfg(test)]
    pub(crate) fn readiness_for(&self, device_id: &str) -> Option<PollReadiness> {
        self.inner.readiness_for(device_id)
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

    /// Idempotently install or update one device runtime. Connection/binding
    /// changes replace only that device's Adapter; interval-only changes update
    /// its timer. Durable generation fencing at side-effect boundaries is RV-006.
    pub(crate) async fn upsert_device(&self, spec: DeviceRuntimeSpec) -> Result<(), String> {
        self.inner.upsert_device(spec).await
    }

    /// Stop and drain one runtime. This is the lifecycle boundary RV-006 will
    /// combine with a durable tombstone and generation advance.
    #[allow(dead_code)] // RV-006 wires deletion to this drain boundary.
    pub(crate) async fn remove_device(&self, device_id: &str) -> Result<bool, String> {
        self.inner.remove_device(device_id).await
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
    use crate::db::TrafficQuery;
    use crate::error::AppError;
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
        stall_connect: AtomicBool,
        mode: Mutex<FakeMode>,
    }

    impl FakeDevice {
        fn new(host: &str, serial: &str) -> Arc<Self> {
            Arc::new(Self {
                host: host.into(),
                serial: serial.into(),
                connect_calls: AtomicUsize::new(0),
                fetch_calls: AtomicUsize::new(0),
                stall_connect: AtomicBool::new(false),
                mode: Mutex::new(FakeMode::Data),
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

    #[async_trait]
    impl RouterBackend for FakeBackend {
        async fn connect(_config: &RouterConnectionConfig) -> Result<Self, AppError>
        where
            Self: Sized,
        {
            Err(AppError::RouterUnreachable)
        }

        async fn fetch_all(&self) -> Result<RouterData, AppError> {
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
                device.connect_calls.fetch_add(1, AtomicOrdering::SeqCst);
                if device.stall_connect.load(AtomicOrdering::SeqCst) {
                    return std::future::pending().await;
                }
                Ok(Box::new(FakeBackend { device }) as Box<dyn RouterBackend>)
            })
        })
    }

    fn test_config() -> MergedConfig {
        MergedConfig {
            revision: 0,
            router_type: RouterType::RouterOs,
            router_host: "192.168.88.1".into(),
            router_port: 443,
            router_scheme: "https".into(),
            router_username: "admin".into(),
            router_password: String::new(),
            accept_invalid_certs: false,
            poll_interval_secs: 1,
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
        };
        (router.id, router.internal_uuid, spec)
    }

    fn start_harness(
        db: Arc<TrafficDb>,
        devices: DeviceMap,
        specs: Vec<DeviceRuntimeSpec>,
        options: CoordinatorOptions,
    ) -> Harness {
        let config = Arc::new(RwLock::new(test_config()));
        let (broadcast_tx, _) = broadcast::channel(32);
        let snapshot_cache = Arc::new(RwLock::new(None));
        let probe_targets = Arc::new(RwLock::new(Vec::new()));
        let coordinator = DeviceCoordinator::new_with_connector(
            config,
            broadcast_tx,
            snapshot_cache,
            db.clone(),
            probe_targets,
            connector_for(devices.clone()),
            options,
        );
        let control = coordinator.control();
        let handle = tokio::spawn(coordinator.run(specs));
        Harness { control, handle }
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
        let (_, gaps) = aggregate_totals(&db, router_a);
        assert_eq!(gaps, 0, "connection replacement preserves exact baselines");
        harness.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stale_runtime_generation_cannot_replace_a_newer_worker() {
        let db = Arc::new(TrafficDb::open(&std::path::PathBuf::from(":memory:")).unwrap());
        let (_, _, spec) = test_router(&db, "fake-a", "serial-a");
        let device = FakeDevice::new("fake-a", "serial-a");
        let devices = Arc::new(Mutex::new(HashMap::from([("fake-a".to_string(), device)])));
        let (options, _batches) = fast_options();
        let harness = start_harness(db, devices, vec![spec.clone()], options);
        wait_ready(&harness.control, &spec.device_id).await;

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
}
