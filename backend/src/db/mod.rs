use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
#[cfg(test)]
use std::sync::{Arc, MutexGuard};
use tracing::info;

#[cfg(test)]
use crate::secrets::EncryptedSecret;

pub(crate) mod device_config;
mod key_management;
mod legacy_import;
#[cfg(test)]
mod legacy_import_tests;
mod maintenance;
#[allow(dead_code)]
pub(crate) mod managed_registry;
mod schema;
#[cfg(test)]
mod scoped_config_tests;
#[allow(dead_code)] // RV-021 exposes the asset, port, link and layout operations.
pub(crate) mod topology;
#[cfg(test)]
mod topology_tests;
mod traffic_v4;
mod types;
#[cfg(test)]
mod workspace_tests;
#[allow(dead_code)] // RV-018 exposes the remaining workspace operations over HTTP.
pub(crate) mod workspaces;

#[allow(unused_imports)]
pub use workspaces::{
    Workspace, WorkspaceDevice, WorkspaceDevicePage, WorkspaceError, WorkspaceMetadataUpdate,
    WorkspaceResult, WorkspaceSummary, DEFAULT_WORKSPACE_DEVICES_PAGE, MAX_WORKSPACES,
    MAX_WORKSPACE_DEVICES_PAGE,
};

#[allow(unused_imports)]
pub(crate) use topology::{
    AssetPage, AssetPort, AssetUpdate, GraphAssetRef, GraphSnapshot, LayoutPosition, LayoutUpdate,
    LinkEndpoint, LinkPage, LinkUpdate, NetworkAsset, NewAsset, NewLink, NewPort, PortPage,
    PortUpdate, TopologyError, TopologyLayout, TopologyLink, TopologyQueryControl, TopologyResult,
    WorkspaceOverview, DEFAULT_ASSETS_PAGE, DEFAULT_LINKS_PAGE, DEFAULT_PORTS_PAGE,
    DEFAULT_SNAPSHOT_ASSETS_PAGE, DEFAULT_SNAPSHOT_LINKS_PAGE, DEFAULT_VIEW_KEY, MAX_ASSETS_PAGE,
    MAX_LAYOUT_ASSETS, MAX_LINKS_PAGE, MAX_MANUAL_ASSETS_PER_WORKSPACE,
    MAX_MANUAL_LINKS_PER_WORKSPACE, MAX_MANUAL_PORTS_PER_ASSET, MAX_PORTS_PAGE,
    MAX_SNAPSHOT_ASSETS_PAGE, MAX_SNAPSHOT_LINKS_PAGE,
};

#[allow(unused_imports)]
pub use key_management::{
    rotate_key, verify_key, KeyManagementError, KeyRotationReport, KeyVerificationReport,
};
pub use maintenance::{
    backup_database, check_database, export_legacy, migrate_database, restore_database,
};
#[allow(unused_imports)]
pub use traffic_v4::{
    CounterCheckpoint, CounterCheckpointInput, RouterInterfaceRecord, RouterRecord, TrafficBucket,
    TrafficCoverage, TrafficGapInput, TrafficQuality, TrafficQuery, TrafficQueryResult,
    TrafficSampleInput, TrafficTotals,
};
#[allow(unused_imports)] // RV-006 wires the coordinator deletion path.
pub(crate) use traffic_v4::{ManagedRouterBinding, TombstoneOutcome};
pub(crate) use traffic_v4::{
    TrafficHistoryLookup, TrafficHistoryRequest, TrafficHistorySnapshot, TrafficInterfaceSelector,
    TrafficQueryControl, TrafficRouterSources,
};
#[allow(unused_imports)]
pub use types::{
    BackupArtifact, DatabaseError, DatabaseReport, MigrationReport, RestoreReport,
    CURRENT_SCHEMA_VERSION,
};

/// A user-assigned device override stored in SQLite.
#[derive(Debug, Clone)]
pub struct DeviceOverride {
    pub mac: String,
    pub custom_name: Option<String>,
    pub custom_type: Option<String>,
    pub updated_at: i64,
}

/// A latency probe target stored in SQLite.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProbeTargetRow {
    pub id: i64,
    pub name: String,
    pub host: String,
    pub category: String,
    pub sort_order: i64,
}

#[derive(Debug, Clone)]
pub struct AdminRecord {
    pub username: String,
    pub password_hash: String,
    pub credential_version: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuthSessionRecord {
    pub id: String,
    #[serde(skip_serializing)]
    pub token_hash: Vec<u8>,
    #[serde(skip_serializing)]
    pub csrf_hash: Vec<u8>,
    pub username: String,
    pub role: String,
    pub kind: String,
    pub auth_method: String,
    pub display_name: String,
    pub provider_name: Option<String>,
    #[serde(skip_serializing)]
    pub identity_issuer: Option<String>,
    #[serde(skip_serializing)]
    pub identity_subject: Option<String>,
    #[serde(skip_serializing)]
    pub oidc_policy_fingerprint: Option<Vec<u8>>,
    pub label: Option<String>,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub idle_expires_at: Option<i64>,
    pub absolute_expires_at: i64,
    pub revoked_at: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct PairingRecord {
    pub id: String,
    pub role: String,
    pub label: String,
    pub expires_at: i64,
}

/// Deterministic interleaving seams for observation-write tests. Each setter is
/// one-shot: taking the hook before calling it keeps repeated polls from
/// deadlocking a test that armed it once.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestHooks {
    pub(crate) before_sample_write: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    pub(crate) before_sample_commit: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    pub(crate) before_runtime_reconcile: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    pub(crate) before_override_apply: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    pub(crate) before_snapshot_links: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

#[cfg(test)]
impl TestHooks {
    pub(crate) fn set_before_sample_write(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self
            .before_sample_write
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = hook;
    }

    pub(crate) fn run_before_sample_write(&self) {
        run_hook(&self.before_sample_write);
    }

    pub(crate) fn set_before_sample_commit(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self
            .before_sample_commit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = hook;
    }

    pub(crate) fn run_before_sample_commit(&self) {
        run_hook(&self.before_sample_commit);
    }

    pub(crate) fn set_before_runtime_reconcile(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self
            .before_runtime_reconcile
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = hook;
    }

    pub(crate) fn run_before_runtime_reconcile(&self) {
        run_hook(&self.before_runtime_reconcile);
    }

    pub(crate) fn set_before_override_apply(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self
            .before_override_apply
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = hook;
    }

    pub(crate) fn run_before_override_apply(&self) {
        run_hook(&self.before_override_apply);
    }

    pub(crate) fn set_before_snapshot_links(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self
            .before_snapshot_links
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = hook;
    }

    pub(crate) fn run_before_snapshot_links(&self) {
        run_hook(&self.before_snapshot_links);
    }
}

#[cfg(test)]
fn run_hook(slot: &Mutex<Option<Arc<dyn Fn() + Send + Sync>>>) {
    let hook = slot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(hook) = hook {
        hook();
    }
}

/// A simple SQLite-backed store for traffic history and device overrides.
///
/// Thread-safe via a Mutex — writes are infrequent (every poll tick),
/// reads are REST API queries (low concurrency).
pub struct TrafficDb {
    conn: Mutex<Connection>,
    _lock: Option<maintenance::DatabaseLock>,
    path: PathBuf,
    #[cfg(test)]
    pub(crate) hooks: TestHooks,
}

impl TrafficDb {
    /// Test-only direct connection for assertions outside this module.
    #[cfg(test)]
    pub(crate) fn test_connection(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Open (or create) the SQLite database at the given path.
    #[cfg(test)]
    pub fn open(path: &Path) -> Result<Self, DatabaseError> {
        let (mut conn, lock, migration) = maintenance::open_runtime(path)?;

        // Seed default probe targets (idempotent — skips if any exist)
        seed_default_probe_targets_inner(&mut conn)?;

        if let Some(backup) = &migration.backup {
            info!(
                "Migrated traffic DB from v{} to v{}; verified backup: {} ({}, {} rows)",
                migration.from_version,
                migration.to_version,
                backup.path.display(),
                backup.sha256,
                backup.table_counts.values().sum::<u64>()
            );
        }
        info!("Traffic DB opened at {}", path.display());
        Ok(Self {
            conn: Mutex::new(conn),
            _lock: lock,
            path: path.to_path_buf(),
            #[cfg(test)]
            hooks: TestHooks::default(),
        })
    }

    /// Open under the writer lock without changing schema or configuration.
    /// The caller must complete `finish_migrations` before using runtime state.
    pub fn open_for_bootstrap(path: &Path) -> Result<Self, DatabaseError> {
        let (conn, lock) = maintenance::open_bootstrap_runtime(path)?;
        Ok(Self {
            conn: Mutex::new(conn),
            _lock: lock,
            path: path.to_path_buf(),
            #[cfg(test)]
            hooks: TestHooks::default(),
        })
    }

    pub fn finish_migrations(
        &self,
        env: &crate::config::Config,
        cipher: &crate::secrets::SecretCipher,
    ) -> Result<MigrationReport, DatabaseError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let migration = maintenance::finish_runtime_migration(&self.path, &mut conn, env, cipher)?;
        seed_default_probe_targets_inner(&mut conn)?;
        if let Some(backup) = &migration.backup {
            info!(
                "Migrated traffic DB from v{} to v{}; verified backup: {} ({}, {} rows)",
                migration.from_version,
                migration.to_version,
                backup.path.display(),
                backup.sha256,
                backup.table_counts.values().sum::<u64>()
            );
        }
        Ok(migration)
    }

    // ── Device Overrides ─────────────────────────────────────────

    /// Insert or update a device override.
    /// If both custom_name and custom_type are None, delete the override instead.
    pub fn upsert_device_override(
        &self,
        router_id: i64,
        mac: &str,
        custom_name: Option<&str>,
        custom_type: Option<&str>,
    ) -> Result<(), rusqlite::Error> {
        if custom_name.is_none() && custom_type.is_none() {
            return self.delete_device_override(router_id, mac);
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        require_override_owner(&conn, router_id)?;
        conn.execute(
            "INSERT INTO device_overrides(router_id,mac,custom_name,custom_type,updated_at)
             VALUES(?1,?2,?3,?4,unixepoch())
             ON CONFLICT(router_id,mac) DO UPDATE SET custom_name=excluded.custom_name,
                 custom_type=excluded.custom_type,updated_at=excluded.updated_at",
            params![
                router_id,
                mac.to_ascii_lowercase(),
                custom_name,
                custom_type
            ],
        )?;
        Ok(())
    }

    /// Get all device overrides owned by one managed router.
    pub fn get_all_device_overrides(
        &self,
        router_id: i64,
    ) -> Result<Vec<DeviceOverride>, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let mut stmt = conn.prepare(
            "SELECT mac, custom_name, custom_type, updated_at
             FROM device_overrides WHERE router_id = ?1",
        )?;
        let overrides = stmt
            .query_map(params![router_id], |row| {
                Ok(DeviceOverride {
                    mac: row.get(0)?,
                    custom_name: row.get(1)?,
                    custom_type: row.get(2)?,
                    updated_at: row.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(overrides)
    }

    /// Delete a device override by MAC for one managed router.
    pub fn delete_device_override(&self, router_id: i64, mac: &str) -> Result<(), rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        require_override_owner(&conn, router_id)?;
        conn.execute(
            "DELETE FROM device_overrides WHERE router_id = ?1 AND mac = ?2",
            params![router_id, mac.to_ascii_lowercase()],
        )?;
        Ok(())
    }

    // ── Probe Targets ─────────────────────────────────────────

    /// Get all probe targets ordered by sort_order, then id.
    pub fn get_all_probe_targets(&self) -> Result<Vec<ProbeTargetRow>, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        query_probe_targets(&conn)
    }

    /// Replace all probe targets in a transaction (DELETE all + INSERT new).
    pub fn replace_all_probe_targets(
        &self,
        targets: &[ProbeTargetRow],
    ) -> Result<Vec<ProbeTargetRow>, rusqlite::Error> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM probe_targets", [])?;
        {
            let mut statement = tx.prepare(
                "INSERT INTO probe_targets(name, host, category, sort_order)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for target in targets {
                statement.execute(params![
                    target.name,
                    target.host,
                    target.category,
                    target.sort_order
                ])?;
            }
        }
        let stored = query_probe_targets(&tx)?;
        tx.commit()?;
        Ok(stored)
    }

    /// Reset probe targets to defaults: DELETE all, re-seed.
    pub fn reset_probe_targets(&self) -> Result<Vec<ProbeTargetRow>, rusqlite::Error> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM probe_targets", [])?;
        insert_default_probe_targets(&tx)?;
        let stored = query_probe_targets(&tx)?;
        tx.commit()?;
        Ok(stored)
    }

    // ── Config Store ────────────────────────────────────────────

    /// Set a config key/value (INSERT OR REPLACE).
    #[cfg(test)]
    pub fn set_config(&self, key: &str, value: &str) -> Result<(), rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES (?1, ?2)",
            params![key, value],
        )?;
        Ok(())
    }

    /// Get all config entries as a HashMap.
    pub fn get_all_config(&self) -> Result<HashMap<String, String>, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let mut stmt = conn.prepare("SELECT key, value FROM config")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        rows.collect()
    }

    pub fn instance_id(&self) -> Result<String, rusqlite::Error> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction()?;
        let existing = tx
            .query_row(
                "SELECT value FROM config WHERE key = 'instance_id'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let instance_id = existing.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        tx.execute(
            "INSERT OR IGNORE INTO config(key, value) VALUES ('instance_id', ?1)",
            params![instance_id],
        )?;
        tx.commit()?;
        Ok(instance_id)
    }

    #[cfg(test)]
    pub fn load_secret(&self, name: &str) -> Result<Option<EncryptedSecret>, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.query_row(
            "SELECT ciphertext, nonce, key_id FROM encrypted_secrets WHERE name = ?1",
            params![name],
            |row| {
                Ok(EncryptedSecret {
                    ciphertext: row.get(0)?,
                    nonce: row.get(1)?,
                    key_id: row.get(2)?,
                })
            },
        )
        .optional()
    }

    /// Test-only helper that stores an encrypted secret row without touching
    /// service or device configuration revisions.
    #[cfg(test)]
    pub fn store_secret_row(
        &self,
        name: &str,
        encrypted: &EncryptedSecret,
    ) -> Result<(), rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.execute(
            "INSERT INTO encrypted_secrets(name, ciphertext, nonce, key_id, updated_at)
             VALUES (?1, ?2, ?3, ?4, unixepoch())
             ON CONFLICT(name) DO UPDATE SET
                ciphertext = excluded.ciphertext,
                nonce = excluded.nonce,
                key_id = excluded.key_id,
                updated_at = excluded.updated_at",
            params![
                name,
                encrypted.ciphertext,
                encrypted.nonce,
                encrypted.key_id
            ],
        )?;
        Ok(())
    }

    /// Apply service-config changes under one immediate transaction with an
    /// optimistic revision check. `None` means the caller's revision is stale;
    /// device keys are rejected so service writes never touch device state.
    pub fn save_service_config(
        &self,
        values: &[(String, String)],
        expected_revision: u64,
    ) -> Result<Option<u64>, rusqlite::Error> {
        if values.iter().any(|(key, _)| {
            !crate::config_store::MUTABLE_SERVICE_CONFIG_KEYS.contains(&key.as_str())
        }) {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = tx
            .query_row(
                "SELECT value FROM config WHERE key = 'config_revision'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        if current != expected_revision {
            return Ok(None);
        }
        for (key, value) in values {
            tx.execute(
                "INSERT INTO config(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
        }
        let next = current
            .checked_add(1)
            .ok_or(rusqlite::Error::InvalidQuery)?;
        tx.execute(
            "INSERT INTO config(key, value) VALUES ('config_revision', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![next.to_string()],
        )?;
        tx.commit()?;
        Ok(Some(next))
    }

    pub fn admin(&self) -> Result<Option<AdminRecord>, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.query_row(
            "SELECT username, password_hash, credential_version FROM admins WHERE id = 1",
            [],
            |row| {
                Ok(AdminRecord {
                    username: row.get(0)?,
                    password_hash: row.get(1)?,
                    credential_version: row.get(2)?,
                })
            },
        )
        .optional()
    }

    pub fn create_admin(&self, username: &str, password_hash: &str) -> Result<(), rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.execute(
            "INSERT INTO admins(id, username, password_hash) VALUES (1, ?1, ?2)",
            params![username, password_hash],
        )?;
        Ok(())
    }

    pub fn replace_admin_password(
        &self,
        username: &str,
        password_hash: &str,
    ) -> Result<(), rusqlite::Error> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE admins SET username = ?1, password_hash = ?2,
                 credential_version = credential_version + 1, updated_at = unixepoch()
             WHERE id = 1",
            params![username, password_hash],
        )?;
        tx.execute(
            "UPDATE auth_sessions SET revoked_at = unixepoch() WHERE revoked_at IS NULL",
            [],
        )?;
        tx.execute(
            "UPDATE pairing_codes SET used_at = unixepoch() WHERE used_at IS NULL",
            [],
        )?;
        tx.commit()
    }

    #[cfg(test)]
    pub fn store_setup_token(
        &self,
        token_hash: &[u8],
        expires_at: i64,
    ) -> Result<(), rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.execute(
            "INSERT OR REPLACE INTO setup_tokens(id, token_hash, expires_at, used_at)
             VALUES (1, ?1, ?2, NULL)",
            params![token_hash, expires_at],
        )?;
        Ok(())
    }

    pub fn store_setup_token_if_no_admin(
        &self,
        token_hash: &[u8],
        expires_at: i64,
    ) -> Result<bool, rusqlite::Error> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let admin_exists: bool =
            tx.query_row("SELECT EXISTS(SELECT 1 FROM admins)", [], |row| row.get(0))?;
        if admin_exists {
            tx.rollback()?;
            return Ok(false);
        }
        tx.execute(
            "INSERT OR REPLACE INTO setup_tokens(id, token_hash, expires_at, used_at)
             VALUES (1, ?1, ?2, NULL)",
            params![token_hash, expires_at],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub fn setup_token_is_valid(
        &self,
        token_hash: &[u8],
        now: i64,
    ) -> Result<bool, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM setup_tokens
                 WHERE id = 1 AND token_hash = ?1
                   AND used_at IS NULL AND expires_at > ?2
             ) AND NOT EXISTS(SELECT 1 FROM admins)",
            params![token_hash, now],
            |row| row.get(0),
        )
    }

    pub fn expired_setup_token_hash(&self, now: i64) -> Result<Option<Vec<u8>>, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.query_row(
            "SELECT token_hash FROM setup_tokens
             WHERE id = 1 AND used_at IS NULL AND expires_at <= ?1",
            params![now],
            |row| row.get(0),
        )
        .optional()
    }

    pub fn current_setup_token_hash(&self) -> Result<Option<Vec<u8>>, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.query_row(
            "SELECT token_hash FROM setup_tokens WHERE id = 1 AND used_at IS NULL",
            [],
            |row| row.get(0),
        )
        .optional()
    }

    pub fn invalidate_setup_token_if_matches(
        &self,
        token_hash: &[u8],
        now: i64,
    ) -> Result<bool, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        Ok(conn.execute(
            "UPDATE setup_tokens SET token_hash = X'', expires_at = 0, used_at = ?1
             WHERE id = 1 AND token_hash = ?2 AND used_at IS NULL",
            params![now, token_hash],
        )? == 1)
    }

    pub fn consume_setup_and_create_admin_and_session(
        &self,
        token_hash: &[u8],
        now: i64,
        username: &str,
        password_hash: &str,
        session: &AuthSessionRecord,
    ) -> Result<bool, rusqlite::Error> {
        if session.username != username
            || session.role != "admin"
            || session.kind != "standard"
            || session.auth_method != "password"
        {
            return Err(rusqlite::Error::InvalidQuery);
        }

        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE setup_tokens SET used_at = ?1
             WHERE id = 1 AND token_hash = ?2 AND used_at IS NULL AND expires_at > ?1
               AND NOT EXISTS(SELECT 1 FROM admins)",
            params![now, token_hash],
        )?;
        if changed != 1 {
            tx.rollback()?;
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO admins(id, username, password_hash) VALUES (1, ?1, ?2)",
            params![username, password_hash],
        )?;
        insert_session_inner(&tx, session)?;
        tx.commit()?;
        Ok(true)
    }

    #[cfg(test)]
    pub fn insert_session(&self, session: &AuthSessionRecord) -> Result<(), rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        insert_session_inner(&conn, session)?;
        Ok(())
    }

    pub fn insert_standard_session_if_admin_version(
        &self,
        session: &AuthSessionRecord,
        expected_credential_version: i64,
    ) -> Result<bool, rusqlite::Error> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let credentials_unchanged: bool = tx.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM admins
                 WHERE id = 1 AND username = ?1 AND credential_version = ?2
             )",
            params![session.username, expected_credential_version],
            |row| row.get(0),
        )?;
        if !credentials_unchanged
            || session.kind != "standard"
            || session.role != "admin"
            || session.auth_method != "password"
        {
            tx.rollback()?;
            return Ok(false);
        }
        insert_session_inner(&tx, session)?;
        tx.commit()?;
        Ok(true)
    }

    pub fn insert_oidc_session(&self, session: &AuthSessionRecord) -> Result<(), rusqlite::Error> {
        if session.kind != "standard"
            || session.auth_method != "oidc"
            || session.identity_issuer.is_none()
            || session.identity_subject.is_none()
            || session.oidc_policy_fingerprint.is_none()
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        insert_session_inner(&conn, session)
    }

    pub fn session_by_token_hash(
        &self,
        token_hash: &[u8],
    ) -> Result<Option<AuthSessionRecord>, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.query_row(
            "SELECT id, token_hash, csrf_hash, username, role, kind, auth_method,
                    display_name, provider_name, identity_issuer, identity_subject,
                    oidc_policy_fingerprint, label, created_at, last_seen_at,
                    idle_expires_at, absolute_expires_at, revoked_at
             FROM auth_sessions WHERE token_hash = ?1",
            params![token_hash],
            map_session_row,
        )
        .optional()
    }

    pub fn touch_session_if_active_throttled(
        &self,
        id: &str,
        username: &str,
        role: &str,
        kind: &str,
        now: i64,
        minimum_interval_secs: i64,
    ) -> Result<bool, rusqlite::Error> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction()?;
        let changed = tx.execute(
            "UPDATE auth_sessions SET last_seen_at = ?1,
                idle_expires_at = CASE WHEN kind = 'standard' THEN ?1 + 43200 ELSE NULL END
             WHERE id = ?2
               AND username = ?3
               AND role = ?4
               AND kind = ?5
               AND revoked_at IS NULL
               AND absolute_expires_at > ?1
               AND (idle_expires_at IS NULL OR idle_expires_at > ?1)
               AND last_seen_at <= ?1 - ?6",
            params![now, id, username, role, kind, minimum_interval_secs],
        )?;
        let active = if changed == 1 {
            true
        } else {
            session_is_active_inner(&tx, id, username, role, kind, now)?
        };
        tx.commit()?;
        Ok(active)
    }

    pub fn session_is_active(
        &self,
        id: &str,
        username: &str,
        role: &str,
        kind: &str,
        now: i64,
    ) -> Result<bool, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        session_is_active_inner(&conn, id, username, role, kind, now)
    }

    pub fn list_sessions(&self) -> Result<Vec<AuthSessionRecord>, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let mut stmt = conn.prepare(
            "SELECT id, token_hash, csrf_hash, username, role, kind, auth_method,
                    display_name, provider_name, identity_issuer, identity_subject,
                    oidc_policy_fingerprint, label, created_at, last_seen_at,
                    idle_expires_at, absolute_expires_at, revoked_at
             FROM auth_sessions ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], map_session_row)?;
        rows.collect()
    }

    pub fn revoke_session(&self, id: &str, now: i64) -> Result<bool, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let changed = conn.execute(
            "UPDATE auth_sessions SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
            params![now, id],
        )?;
        Ok(changed == 1)
    }

    pub fn revoke_oidc_sessions_with_other_policy(
        &self,
        current_fingerprint: Option<&[u8]>,
        now: i64,
    ) -> Result<usize, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        match current_fingerprint {
            Some(fingerprint) => conn.execute(
                "UPDATE auth_sessions SET revoked_at = ?1
                 WHERE auth_method = 'oidc' AND revoked_at IS NULL
                   AND (oidc_policy_fingerprint IS NULL OR oidc_policy_fingerprint <> ?2)",
                params![now, fingerprint],
            ),
            None => conn.execute(
                "UPDATE auth_sessions SET revoked_at = ?1
                 WHERE auth_method = 'oidc' AND revoked_at IS NULL",
                params![now],
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_pairing_if_authorized(
        &self,
        pairing: &PairingRecord,
        code_hash: &[u8],
        creator_session_id: &str,
        creator_username: &str,
        creator_role: &str,
        creator_kind: &str,
        now: i64,
        expected_credential_version: Option<i64>,
    ) -> Result<bool, rusqlite::Error> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let authorized: bool = tx.query_row(
            "SELECT EXISTS(
                 SELECT 1
                 FROM auth_sessions AS session
                 WHERE session.id = ?1
                   AND session.username = ?2
                   AND session.role = ?3
                   AND session.kind = ?4
                   AND session.role = 'admin'
                   AND session.revoked_at IS NULL
                   AND session.absolute_expires_at > ?5
                   AND (session.idle_expires_at IS NULL OR session.idle_expires_at > ?5)
                   AND (?6 IS NULL OR EXISTS(
                       SELECT 1 FROM admins AS admin
                       WHERE admin.id = 1 AND admin.credential_version = ?6
                   ))
             )",
            params![
                creator_session_id,
                creator_username,
                creator_role,
                creator_kind,
                now,
                expected_credential_version,
            ],
            |row| row.get(0),
        )?;
        if !authorized {
            tx.rollback()?;
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO pairing_codes(
                id, code_hash, role, label, created_by_session_id, created_at, expires_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                pairing.id,
                code_hash,
                pairing.role,
                pairing.label,
                creator_session_id,
                now,
                pairing.expires_at,
            ],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Read-only preflight for anonymous pairing. Successful candidates are
    /// rechecked and consumed atomically by `consume_pairing_and_insert_session`.
    pub fn pairing_is_eligible(&self, code_hash: &[u8], now: i64) -> Result<bool, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.query_row(
            "SELECT EXISTS(
                 SELECT 1
                 FROM pairing_codes AS pairing
                 JOIN auth_sessions AS creator
                   ON creator.id = pairing.created_by_session_id
                 WHERE pairing.code_hash = ?1
                   AND pairing.used_at IS NULL
                   AND pairing.expires_at > ?2
                   AND creator.role = 'admin'
                   AND creator.revoked_at IS NULL
                   AND creator.absolute_expires_at > ?2
                   AND (creator.idle_expires_at IS NULL OR creator.idle_expires_at > ?2)
             )",
            params![code_hash, now],
            |row| row.get(0),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn consume_pairing_and_insert_session(
        &self,
        code_hash: &[u8],
        now: i64,
        session_id: &str,
        token_hash: &[u8],
        csrf_hash: &[u8],
        viewer_lifetime_secs: i64,
        admin_lifetime_secs: i64,
    ) -> Result<Option<AuthSessionRecord>, rusqlite::Error> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let pairing_and_username = tx
            .query_row(
                "SELECT pairing.id, pairing.role, pairing.label, pairing.expires_at,
                        creator.username, creator.display_name
                 FROM pairing_codes AS pairing
                 JOIN auth_sessions AS creator
                   ON creator.id = pairing.created_by_session_id
                 WHERE pairing.code_hash = ?1
                   AND pairing.used_at IS NULL
                   AND pairing.expires_at > ?2
                   AND creator.role = 'admin'
                   AND creator.revoked_at IS NULL
                   AND creator.absolute_expires_at > ?2
                   AND (creator.idle_expires_at IS NULL OR creator.idle_expires_at > ?2)",
                params![code_hash, now],
                |row| {
                    Ok((
                        PairingRecord {
                            id: row.get(0)?,
                            role: row.get(1)?,
                            label: row.get(2)?,
                            expires_at: row.get(3)?,
                        },
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((pairing, username, display_name)) = pairing_and_username else {
            tx.rollback()?;
            return Ok(None);
        };
        let lifetime_secs = if pairing.role == "viewer" {
            viewer_lifetime_secs
        } else {
            admin_lifetime_secs
        };
        let session = AuthSessionRecord {
            id: session_id.to_string(),
            token_hash: token_hash.to_vec(),
            csrf_hash: csrf_hash.to_vec(),
            username,
            role: pairing.role,
            kind: "fixed".to_string(),
            auth_method: "pairing".to_string(),
            display_name,
            provider_name: None,
            identity_issuer: None,
            identity_subject: None,
            oidc_policy_fingerprint: None,
            label: Some(pairing.label),
            created_at: now,
            last_seen_at: now,
            idle_expires_at: None,
            absolute_expires_at: now.saturating_add(lifetime_secs),
            revoked_at: None,
        };
        insert_session_inner(&tx, &session)?;
        let consumed = tx.execute(
            "UPDATE pairing_codes SET used_at = ?1 WHERE id = ?2 AND used_at IS NULL",
            params![now, pairing.id],
        )?;
        if consumed != 1 {
            tx.rollback()?;
            return Ok(None);
        }
        tx.commit()?;
        Ok(Some(session))
    }
}

fn insert_session_inner(
    conn: &rusqlite::Connection,
    session: &AuthSessionRecord,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO auth_sessions(
            id, token_hash, csrf_hash, username, role, kind, auth_method, display_name,
            provider_name, identity_issuer, identity_subject, oidc_policy_fingerprint,
            label, created_at, last_seen_at, idle_expires_at, absolute_expires_at, revoked_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                   ?15, ?16, ?17, ?18)",
        params![
            session.id,
            session.token_hash,
            session.csrf_hash,
            session.username,
            session.role,
            session.kind,
            session.auth_method,
            session.display_name,
            session.provider_name,
            session.identity_issuer,
            session.identity_subject,
            session.oidc_policy_fingerprint,
            session.label,
            session.created_at,
            session.last_seen_at,
            session.idle_expires_at,
            session.absolute_expires_at,
            session.revoked_at,
        ],
    )?;
    Ok(())
}

fn session_is_active_inner(
    conn: &rusqlite::Connection,
    id: &str,
    username: &str,
    role: &str,
    kind: &str,
    now: i64,
) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM auth_sessions
             WHERE id = ?1
               AND username = ?2
               AND role = ?3
               AND kind = ?4
               AND revoked_at IS NULL
               AND absolute_expires_at > ?5
               AND (idle_expires_at IS NULL OR idle_expires_at > ?5)
         )",
        params![id, username, role, kind, now],
        |row| row.get(0),
    )
}

fn map_session_row(row: &rusqlite::Row<'_>) -> Result<AuthSessionRecord, rusqlite::Error> {
    Ok(AuthSessionRecord {
        id: row.get(0)?,
        token_hash: row.get(1)?,
        csrf_hash: row.get(2)?,
        username: row.get(3)?,
        role: row.get(4)?,
        kind: row.get(5)?,
        auth_method: row.get(6)?,
        display_name: row.get(7)?,
        provider_name: row.get(8)?,
        identity_issuer: row.get(9)?,
        identity_subject: row.get(10)?,
        oidc_policy_fingerprint: row.get(11)?,
        label: row.get(12)?,
        created_at: row.get(13)?,
        last_seen_at: row.get(14)?,
        idle_expires_at: row.get(15)?,
        absolute_expires_at: row.get(16)?,
        revoked_at: row.get(17)?,
    })
}

// ═══════════════════════════════════════════════════════════════════
// Device Override Application
// ═══════════════════════════════════════════════════════════════════

use crate::ws::protocol::WifiInfo;

/// Apply stored device overrides to the devices in a WifiInfo snapshot.
/// Called by the poll engine after each fetch, and by the API handler
/// after a user saves an override.
pub fn apply_device_overrides(wifi: &mut WifiInfo, db: &TrafficDb, router_id: i64) {
    let Ok(overrides) = db.get_all_device_overrides(router_id) else {
        return;
    };
    let override_map: std::collections::HashMap<String, DeviceOverride> = overrides
        .into_iter()
        .map(|o| (o.mac.to_ascii_lowercase(), o))
        .collect();
    for device in &mut wifi.devices {
        if let Some(ov) = override_map.get(&device.mac.to_ascii_lowercase()) {
            device.custom_name = ov.custom_name.clone();
            device.custom_type = ov.custom_type.clone();
        } else {
            device.custom_name = None;
            device.custom_type = None;
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
// Probe target seed data
// ═══════════════════════════════════════════════════════════════════

fn query_probe_targets(conn: &Connection) -> Result<Vec<ProbeTargetRow>, rusqlite::Error> {
    let mut statement = conn.prepare(
        "SELECT id, name, host, category, sort_order
         FROM probe_targets ORDER BY sort_order, id",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok(ProbeTargetRow {
                id: row.get(0)?,
                name: row.get(1)?,
                host: row.get(2)?,
                category: row.get(3)?,
                sort_order: row.get(4)?,
            })
        })?
        .collect();
    rows
}

/// Seed default probe targets into the database.
/// Idempotent: does nothing if any rows already exist.
fn seed_default_probe_targets_inner(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM probe_targets", [], |row| row.get(0))?;
    if count > 0 {
        return Ok(());
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let inserted = insert_default_probe_targets(&tx)?;
    tx.commit()?;
    info!("Seeded {inserted} default probe targets");
    Ok(())
}

fn insert_default_probe_targets(conn: &Connection) -> Result<usize, rusqlite::Error> {
    let defaults = crate::poller::transform::default_latency_probe_targets(&[]);
    let mut statement = conn.prepare(
        "INSERT INTO probe_targets(name, host, category, sort_order)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (i, (name, host, category)) in defaults.iter().enumerate() {
        statement.execute(params![name, host, category, i as i64])?;
    }
    Ok(defaults.len())
}

fn require_override_owner(conn: &Connection, router_id: i64) -> Result<(), rusqlite::Error> {
    let managed: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM routers r JOIN managed_device_config c ON c.router_id=r.id
         WHERE r.id=?1 AND r.management_state='managed' AND r.deleted_at_ms IS NULL)",
        [router_id],
        |r| r.get(0),
    )?;
    if managed {
        Ok(())
    } else {
        Err(rusqlite::Error::InvalidQuery)
    }
}

#[cfg(test)]
mod scoped_override_tests {
    use super::*;

    #[test]
    fn overrides_are_isolated_by_router_and_normalized_mac() {
        let db = TrafficDb::open(&PathBuf::from(":memory:")).unwrap();
        {
            let conn = db.conn.lock().unwrap();
            for (uuid, host) in [("router-a", "192.0.2.1"), ("router-b", "192.0.2.2")] {
                conn.execute(
                    "INSERT INTO routers(internal_uuid, fallback_target, identity_source,
                     first_seen_at_ms, last_seen_at_ms, management_state)
                     VALUES (?1, ?2, 'fallback', 1, 1, 'managed')",
                    params![uuid, host],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO managed_device_config(router_id,router_type,host,port,scheme,username,accept_invalid_certs,poll_interval_secs)
                     VALUES(?1,'routeros',?2,443,'https','admin',0,3)",
                    params![conn.last_insert_rowid(),host],
                ).unwrap();
            }
        }
        let ids = {
            let conn = db.conn.lock().unwrap();
            let mut stmt = conn.prepare("SELECT id FROM routers ORDER BY id").unwrap();
            stmt.query_map([], |row| row.get::<_, i64>(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        let (a, b) = (ids[0], ids[1]);
        let mixed_mac = "AA:BB:CC:DD:EE:FF";
        db.upsert_device_override(a, mixed_mac, Some("A name"), Some("phone"))
            .unwrap();
        db.upsert_device_override(
            b,
            &mixed_mac.to_ascii_lowercase(),
            Some("B name"),
            Some("laptop"),
        )
        .unwrap();
        assert_eq!(
            db.get_all_device_overrides(a).unwrap()[0].mac,
            mixed_mac.to_ascii_lowercase()
        );
        assert_eq!(
            db.get_all_device_overrides(a).unwrap()[0].updated_at,
            db.get_all_device_overrides(b).unwrap()[0].updated_at
        );

        let wifi = || WifiInfo {
            interface_count: 0,
            client_count: 1,
            packet_loss_pct: 0.0,
            retransmit_pct: 0.0,
            devices: vec![crate::ws::protocol::Device {
                mac: mixed_mac.to_string(),
                hostname: "host".into(),
                ip: "192.0.2.10".into(),
                device_type: "unknown".into(),
                signal: None,
                connected_duration: 0,
                dhcp_status: None,
                dhcp_expires: None,
                interface: None,
                arp_status: None,
                custom_name: None,
                custom_type: None,
            }],
        };
        let mut snapshot_a = wifi();
        let mut snapshot_b = wifi();
        apply_device_overrides(&mut snapshot_a, &db, a);
        apply_device_overrides(&mut snapshot_b, &db, b);
        assert_eq!(snapshot_a.devices[0].custom_name.as_deref(), Some("A name"));
        assert_eq!(snapshot_b.devices[0].custom_name.as_deref(), Some("B name"));
        assert_eq!(snapshot_b.devices[0].custom_type.as_deref(), Some("laptop"));

        db.upsert_device_override(a, mixed_mac, Some("A changed"), Some("tablet"))
            .unwrap();
        assert_eq!(
            db.get_all_device_overrides(b).unwrap()[0]
                .custom_name
                .as_deref(),
            Some("B name")
        );
        db.upsert_device_override(a, mixed_mac, None, None).unwrap();
        assert!(db.get_all_device_overrides(a).unwrap().is_empty());
        assert_eq!(
            db.get_all_device_overrides(b).unwrap()[0]
                .custom_name
                .as_deref(),
            Some("B name")
        );
        apply_device_overrides(&mut snapshot_a, &db, a);
        assert_eq!(snapshot_a.devices[0].custom_name, None);
        assert_eq!(snapshot_a.devices[0].custom_type, None);
        apply_device_overrides(&mut snapshot_b, &db, b);
        assert_eq!(snapshot_b.devices[0].custom_name.as_deref(), Some("B name"));
        db.delete_device_override(a, mixed_mac).unwrap();
        assert_eq!(db.get_all_device_overrides(b).unwrap().len(), 1);
        db.conn.lock().unwrap().execute(
            "UPDATE routers SET management_state='deleted',deleted_at_ms=10,runtime_generation=runtime_generation+1 WHERE id=?1", [a],
        ).unwrap();
        assert!(db
            .upsert_device_override(a, mixed_mac, Some("revive"), None)
            .is_err());
        assert!(db.delete_device_override(a, mixed_mac).is_err());
        assert_eq!(
            db.get_all_device_overrides(b).unwrap()[0]
                .custom_name
                .as_deref(),
            Some("B name")
        );
    }
}

#[cfg(test)]
mod probe_target_tests {
    use super::*;

    fn memory_db() -> TrafficDb {
        TrafficDb::open(&PathBuf::from(":memory:")).unwrap()
    }

    fn target(name: &str, host: &str, sort_order: i64) -> ProbeTargetRow {
        ProbeTargetRow {
            id: 0,
            name: name.to_string(),
            host: host.to_string(),
            category: "custom".to_string(),
            sort_order,
        }
    }

    #[test]
    fn probe_target_replacement_is_atomic_on_insert_failure() {
        let db = memory_db();
        let stored = db
            .replace_all_probe_targets(&[
                target("First", "192.0.2.1", 0),
                target("Second", "192.0.2.2", 1),
            ])
            .unwrap();
        assert_eq!(stored, db.get_all_probe_targets().unwrap());
        db.conn
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER fail_probe_insert
                 BEFORE INSERT ON probe_targets
                 WHEN NEW.name = 'Fail'
                 BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;",
            )
            .unwrap();

        assert!(db
            .replace_all_probe_targets(&[
                target("Replacement", "198.51.100.1", 0),
                target("Fail", "198.51.100.2", 1),
            ])
            .is_err());
        assert_eq!(db.get_all_probe_targets().unwrap(), stored);
    }

    #[test]
    fn probe_target_reset_rolls_back_when_default_seed_fails() {
        let db = memory_db();
        let stored = db
            .replace_all_probe_targets(&[target("Existing", "192.0.2.1", 0)])
            .unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER fail_probe_reset
                 BEFORE INSERT ON probe_targets
                 BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;",
            )
            .unwrap();

        assert!(db.reset_probe_targets().is_err());
        assert_eq!(db.get_all_probe_targets().unwrap(), stored);
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;

    fn memory_db() -> TrafficDb {
        TrafficDb::open(&PathBuf::from(":memory:")).unwrap()
    }

    fn standard_session(id: &str, token_byte: u8, absolute_expires_at: i64) -> AuthSessionRecord {
        AuthSessionRecord {
            id: id.into(),
            token_hash: vec![token_byte; 32],
            csrf_hash: vec![token_byte.saturating_add(1); 32],
            username: "admin".into(),
            role: "admin".into(),
            kind: "standard".into(),
            auth_method: "password".into(),
            display_name: "admin".into(),
            provider_name: None,
            identity_issuer: None,
            identity_subject: None,
            oidc_policy_fingerprint: None,
            label: None,
            created_at: 100,
            last_seen_at: 100,
            idle_expires_at: Some(43_300),
            absolute_expires_at,
            revoked_at: None,
        }
    }

    fn oidc_session(
        id: &str,
        token_byte: u8,
        username: &str,
        fingerprint: &[u8],
    ) -> AuthSessionRecord {
        let mut session = standard_session(id, token_byte, 999_999);
        session.username = username.into();
        session.display_name = format!("{username} display");
        session.auth_method = "oidc".into();
        session.provider_name = Some("Example SSO".into());
        session.identity_issuer = Some("https://idp.example/".into());
        session.identity_subject = Some("subject-123".into());
        session.oidc_policy_fingerprint = Some(fingerprint.to_vec());
        session
    }

    fn pairing(id: &str, role: &str, expires_at: i64) -> PairingRecord {
        PairingRecord {
            id: id.into(),
            role: role.into(),
            label: format!("{role} display"),
            expires_at,
        }
    }

    #[test]
    fn concurrent_setup_creates_exactly_one_admin_session() {
        let db = std::sync::Arc::new(memory_db());
        let token_hash = vec![9; 32];
        db.store_setup_token(&token_hash, 1_000).unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for index in 0..2 {
            let db = db.clone();
            let token_hash = token_hash.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                let session =
                    standard_session(&format!("setup-session-{index}"), 20 + index, 1_000);
                barrier.wait();
                db.consume_setup_and_create_admin_and_session(
                    &token_hash,
                    100,
                    "admin",
                    "password-hash",
                    &session,
                )
                .unwrap()
            }));
        }

        let successes = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .filter(|success| *success)
            .count();
        assert_eq!(successes, 1);
        assert_eq!(db.admin().unwrap().unwrap().username, "admin");
        assert_eq!(db.list_sessions().unwrap().len(), 1);
    }

    #[test]
    fn setup_token_issue_and_admin_creation_are_serialized() {
        for iteration in 0..16 {
            let db = std::sync::Arc::new(memory_db());
            let original_hash = vec![9; 32];
            let replacement_hash = vec![10; 32];
            db.store_setup_token(&original_hash, 1_000).unwrap();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));

            let issue_db = db.clone();
            let issue_barrier = barrier.clone();
            let issue_hash = replacement_hash.clone();
            let issuer = std::thread::spawn(move || {
                issue_barrier.wait();
                issue_db
                    .store_setup_token_if_no_admin(&issue_hash, 1_000)
                    .unwrap()
            });

            let setup_db = db.clone();
            let setup_barrier = barrier.clone();
            let setup_hash = original_hash.clone();
            let setup = std::thread::spawn(move || {
                let session = standard_session(
                    &format!("setup-issue-race-{iteration}"),
                    40 + iteration,
                    1_000,
                );
                setup_barrier.wait();
                setup_db
                    .consume_setup_and_create_admin_and_session(
                        &setup_hash,
                        100,
                        "admin",
                        "password-hash",
                        &session,
                    )
                    .unwrap()
            });

            let issued = issuer.join().unwrap();
            let configured = setup.join().unwrap();
            assert_ne!(issued, configured);
            assert!(
                !(db.admin().unwrap().is_some()
                    && db.current_setup_token_hash().unwrap().is_some())
            );
        }
    }

    fn insert_pairing(
        db: &TrafficDb,
        record: &PairingRecord,
        code_byte: u8,
        creator: &AuthSessionRecord,
    ) {
        assert!(db
            .insert_pairing_if_authorized(
                record,
                &[code_byte; 32],
                &creator.id,
                &creator.username,
                &creator.role,
                &creator.kind,
                100,
                Some(1),
            )
            .unwrap());
    }

    #[test]
    fn http_session_touch_is_throttled_to_five_minutes() {
        let db = memory_db();
        let session = standard_session("session-1", 1, 999_999);
        db.insert_session(&session).unwrap();

        assert!(db
            .touch_session_if_active_throttled("session-1", "admin", "admin", "standard", 399, 300,)
            .unwrap());
        let untouched = db.session_by_token_hash(&[1; 32]).unwrap().unwrap();
        assert_eq!(untouched.last_seen_at, 100);
        assert_eq!(untouched.idle_expires_at, Some(43_300));

        assert!(db
            .touch_session_if_active_throttled("session-1", "admin", "admin", "standard", 400, 300,)
            .unwrap());
        let updated = db.session_by_token_hash(&[1; 32]).unwrap().unwrap();
        assert_eq!(updated.last_seen_at, 400);
        assert_eq!(updated.idle_expires_at, Some(43_600));

        assert!(db
            .touch_session_if_active_throttled("session-1", "admin", "admin", "standard", 699, 300,)
            .unwrap());
        assert_eq!(
            db.session_by_token_hash(&[1; 32])
                .unwrap()
                .unwrap()
                .last_seen_at,
            400
        );
    }

    #[test]
    fn websocket_revalidation_is_read_only_and_rejects_revocation() {
        let db = memory_db();
        let session = standard_session("session-1", 1, 999_999);
        db.insert_session(&session).unwrap();
        assert!(db
            .session_is_active("session-1", "admin", "admin", "standard", 200)
            .unwrap());
        let unchanged = db.session_by_token_hash(&[1; 32]).unwrap().unwrap();
        assert_eq!(unchanged.last_seen_at, 100);
        assert_eq!(unchanged.idle_expires_at, Some(43_300));

        db.revoke_session("session-1", 150).unwrap();
        assert!(!db
            .session_is_active("session-1", "admin", "admin", "standard", 200)
            .unwrap());
    }

    #[test]
    fn standard_session_insert_rechecks_credential_version() {
        let db = memory_db();
        db.create_admin("admin", "hash-v1").unwrap();
        let first = standard_session("session-1", 1, 999_999);
        assert!(db
            .insert_standard_session_if_admin_version(&first, 1)
            .unwrap());

        db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE admins SET credential_version = credential_version + 1",
                [],
            )
            .unwrap();
        let stale = standard_session("session-2", 3, 999_999);
        assert!(!db
            .insert_standard_session_if_admin_version(&stale, 1)
            .unwrap());
        assert!(db.session_by_token_hash(&[3; 32]).unwrap().is_none());
    }

    #[test]
    fn oidc_identity_can_have_multiple_active_browser_sessions() {
        let db = memory_db();
        let first = oidc_session("oidc-1", 1, "external-admin", &[7; 32]);
        let second = oidc_session("oidc-2", 3, "external-admin", &[7; 32]);
        db.insert_oidc_session(&first).unwrap();
        db.insert_oidc_session(&second).unwrap();

        let sessions = db.list_sessions().unwrap();
        assert_eq!(sessions.len(), 2);
        assert!(sessions.iter().all(|session| {
            session.revoked_at.is_none()
                && session.identity_issuer.as_deref() == Some("https://idp.example/")
                && session.identity_subject.as_deref() == Some("subject-123")
        }));
    }

    #[test]
    fn startup_policy_reconciliation_revokes_stale_oidc_sessions_and_pairings() {
        let db = memory_db();
        db.create_admin("local-admin", "hash-v1").unwrap();
        let current = oidc_session("current", 1, "external-admin", &[7; 32]);
        let stale = oidc_session("stale", 3, "external-admin", &[8; 32]);
        db.insert_oidc_session(&current).unwrap();
        db.insert_oidc_session(&stale).unwrap();
        assert!(db
            .insert_pairing_if_authorized(
                &pairing("stale-pairing", "viewer", 1_000),
                &[9; 32],
                &stale.id,
                &stale.username,
                &stale.role,
                &stale.kind,
                100,
                None,
            )
            .unwrap());

        assert_eq!(
            db.revoke_oidc_sessions_with_other_policy(Some(&[7; 32]), 150)
                .unwrap(),
            1
        );
        assert!(db
            .session_is_active("current", "external-admin", "admin", "standard", 200)
            .unwrap());
        assert!(!db
            .session_is_active("stale", "external-admin", "admin", "standard", 200)
            .unwrap());
        assert!(!db.pairing_is_eligible(&[9; 32], 200).unwrap());

        assert_eq!(
            db.revoke_oidc_sessions_with_other_policy(None, 250)
                .unwrap(),
            1
        );
        assert!(!db
            .session_is_active("current", "external-admin", "admin", "standard", 300)
            .unwrap());
    }

    #[test]
    fn oidc_admin_can_pair_devices_but_admin_pairing_rechecks_local_credentials() {
        let db = memory_db();
        db.create_admin("local-admin", "hash-v1").unwrap();
        let creator = oidc_session("oidc-admin", 1, "external-admin", &[7; 32]);
        db.insert_oidc_session(&creator).unwrap();

        assert!(db
            .insert_pairing_if_authorized(
                &pairing("viewer-pairing", "viewer", 1_000),
                &[9; 32],
                &creator.id,
                &creator.username,
                &creator.role,
                &creator.kind,
                100,
                None,
            )
            .unwrap());
        let fixed = db
            .consume_pairing_and_insert_session(
                &[9; 32],
                200,
                "fixed-viewer",
                &[10; 32],
                &[11; 32],
                1_000,
                1_000,
            )
            .unwrap()
            .unwrap();
        assert_eq!(fixed.username, "external-admin");
        assert_eq!(fixed.auth_method, "pairing");

        assert!(db
            .insert_pairing_if_authorized(
                &pairing("admin-pairing-current", "admin", 1_000),
                &[12; 32],
                &creator.id,
                &creator.username,
                &creator.role,
                &creator.kind,
                200,
                Some(1),
            )
            .unwrap());

        db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE admins SET credential_version = credential_version + 1",
                [],
            )
            .unwrap();
        assert!(!db
            .insert_pairing_if_authorized(
                &pairing("admin-pairing", "admin", 1_000),
                &[13; 32],
                &creator.id,
                &creator.username,
                &creator.role,
                &creator.kind,
                200,
                Some(1),
            )
            .unwrap());
    }

    #[test]
    fn oidc_viewer_cannot_create_viewer_or_admin_pairings() {
        let db = memory_db();
        db.create_admin("local-admin", "hash-v1").unwrap();
        let mut creator = oidc_session("oidc-viewer", 1, "external-viewer", &[7; 32]);
        creator.role = "viewer".into();
        db.insert_oidc_session(&creator).unwrap();

        assert!(!db
            .insert_pairing_if_authorized(
                &pairing("viewer-pairing", "viewer", 1_000),
                &[9; 32],
                &creator.id,
                &creator.username,
                &creator.role,
                &creator.kind,
                100,
                None,
            )
            .unwrap());
        assert!(!db
            .insert_pairing_if_authorized(
                &pairing("admin-pairing", "admin", 1_000),
                &[10; 32],
                &creator.id,
                &creator.username,
                &creator.role,
                &creator.kind,
                100,
                Some(1),
            )
            .unwrap());
        assert_eq!(
            db.conn
                .lock()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM pairing_codes", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn admin_pairing_insert_rechecks_credential_version() {
        let db = memory_db();
        db.create_admin("admin", "hash-v1").unwrap();
        let creator = standard_session("creator", 1, 999_999);
        db.insert_session(&creator).unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE admins SET credential_version = credential_version + 1",
                [],
            )
            .unwrap();

        assert!(!db
            .insert_pairing_if_authorized(
                &pairing("pairing-1", "admin", 1_000),
                &[9; 32],
                &creator.id,
                &creator.username,
                &creator.role,
                &creator.kind,
                100,
                Some(1),
            )
            .unwrap());
    }

    #[test]
    fn password_reset_revokes_sessions_and_invalidates_pairings() {
        let db = memory_db();
        db.create_admin("admin", "hash-v1").unwrap();
        let creator = standard_session("creator", 1, 999_999);
        db.insert_session(&creator).unwrap();
        let oidc_creator = oidc_session("oidc-creator", 3, "external-admin", &[7; 32]);
        db.insert_oidc_session(&oidc_creator).unwrap();

        insert_pairing(
            &db,
            &pairing("consumed-pairing", "viewer", 1_000),
            9,
            &creator,
        );
        let fixed = db
            .consume_pairing_and_insert_session(
                &[9; 32],
                150,
                "fixed-viewer",
                &[10; 32],
                &[11; 32],
                1_000,
                1_000,
            )
            .unwrap()
            .unwrap();
        assert_eq!(fixed.auth_method, "pairing");

        assert!(db
            .insert_pairing_if_authorized(
                &pairing("password-pairing", "viewer", 1_000),
                &[12; 32],
                &creator.id,
                &creator.username,
                &creator.role,
                &creator.kind,
                150,
                None,
            )
            .unwrap());
        assert!(db
            .insert_pairing_if_authorized(
                &pairing("oidc-pairing", "viewer", 1_000),
                &[13; 32],
                &oidc_creator.id,
                &oidc_creator.username,
                &oidc_creator.role,
                &oidc_creator.kind,
                150,
                None,
            )
            .unwrap());
        assert_eq!(
            db.list_sessions()
                .unwrap()
                .iter()
                .map(|session| session.auth_method.as_str())
                .collect::<std::collections::BTreeSet<_>>(),
            std::collections::BTreeSet::from(["oidc", "pairing", "password"])
        );
        assert!(db.pairing_is_eligible(&[12; 32], 200).unwrap());
        assert!(db.pairing_is_eligible(&[13; 32], 200).unwrap());

        db.replace_admin_password("admin", "hash-v2").unwrap();
        assert_eq!(db.admin().unwrap().unwrap().credential_version, 2);
        assert!(db
            .list_sessions()
            .unwrap()
            .iter()
            .all(|session| session.revoked_at.is_some()));
        for (code, session_id) in [([12; 32], "password-fixed"), ([13; 32], "oidc-fixed")] {
            assert!(!db.pairing_is_eligible(&code, 200).unwrap());
            assert!(db
                .consume_pairing_and_insert_session(
                    &code, 200, session_id, &[20; 32], &[21; 32], 1_000, 1_000,
                )
                .unwrap()
                .is_none());
        }
        assert_eq!(
            db.conn
                .lock()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM pairing_codes WHERE used_at IS NULL",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
            0
        );
    }

    #[test]
    fn pairing_consume_rejects_expired_and_revoked_creators() {
        let expired_db = memory_db();
        expired_db.create_admin("admin", "hash").unwrap();
        let expiring_creator = standard_session("expiring", 1, 150);
        expired_db.insert_session(&expiring_creator).unwrap();
        insert_pairing(
            &expired_db,
            &pairing("pairing-expired", "viewer", 1_000),
            9,
            &expiring_creator,
        );
        assert!(!expired_db.pairing_is_eligible(&[9; 32], 200).unwrap());
        assert!(expired_db
            .consume_pairing_and_insert_session(
                &[9; 32],
                200,
                "fixed-expired",
                &[10; 32],
                &[11; 32],
                1_000,
                1_000,
            )
            .unwrap()
            .is_none());

        let revoked_db = memory_db();
        revoked_db.create_admin("admin", "hash").unwrap();
        let revoked_creator = standard_session("revoked", 1, 999_999);
        revoked_db.insert_session(&revoked_creator).unwrap();
        insert_pairing(
            &revoked_db,
            &pairing("pairing-revoked", "viewer", 1_000),
            9,
            &revoked_creator,
        );
        revoked_db.revoke_session("revoked", 150).unwrap();
        assert!(!revoked_db.pairing_is_eligible(&[9; 32], 200).unwrap());
        assert!(revoked_db
            .consume_pairing_and_insert_session(
                &[9; 32],
                200,
                "fixed-revoked",
                &[10; 32],
                &[11; 32],
                1_000,
                1_000,
            )
            .unwrap()
            .is_none());
    }

    #[test]
    fn pairing_consume_and_session_insert_rollback_together() {
        let db = memory_db();
        db.create_admin("admin", "hash").unwrap();
        let creator = standard_session("creator", 1, 999_999);
        db.insert_session(&creator).unwrap();
        insert_pairing(&db, &pairing("pairing-1", "viewer", 1_000), 9, &creator);

        assert!(!db.pairing_is_eligible(&[8; 32], 200).unwrap());
        assert!(db.pairing_is_eligible(&[9; 32], 200).unwrap());

        assert!(db
            .consume_pairing_and_insert_session(
                &[9; 32], 200, "creator", &[10; 32], &[11; 32], 1_000, 1_000,
            )
            .is_err());
        let fixed = db
            .consume_pairing_and_insert_session(
                &[9; 32], 200, "fixed", &[10; 32], &[11; 32], 1_000, 1_000,
            )
            .unwrap()
            .unwrap();
        assert_eq!(fixed.role, "viewer");
        assert!(db
            .consume_pairing_and_insert_session(
                &[9; 32], 200, "fixed-2", &[12; 32], &[13; 32], 1_000, 1_000,
            )
            .unwrap()
            .is_none());
        assert!(!db.pairing_is_eligible(&[9; 32], 200).unwrap());
    }

    #[test]
    fn pairing_preflight_remains_read_only_while_another_connection_is_writing() {
        let directory = std::env::temp_dir().join(format!(
            "routerview-pairing-preflight-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("routerview.db");
        let db = TrafficDb::open(&path).unwrap();
        db.conn
            .lock()
            .unwrap()
            .busy_timeout(std::time::Duration::from_millis(50))
            .unwrap();
        db.create_admin("admin", "hash").unwrap();
        let creator = standard_session("creator", 1, 999_999);
        db.insert_session(&creator).unwrap();
        insert_pairing(&db, &pairing("pairing-1", "viewer", 1_000), 9, &creator);

        let writer = Connection::open(&path).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert!(!db.pairing_is_eligible(&[8; 32], 200).unwrap());
        assert!(db.pairing_is_eligible(&[9; 32], 200).unwrap());
        writer.execute_batch("ROLLBACK").unwrap();

        drop(writer);
        drop(db);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn concurrent_pairing_consumers_create_exactly_one_session() {
        let db = std::sync::Arc::new(memory_db());
        db.create_admin("admin", "hash").unwrap();
        let creator = standard_session("creator", 1, 999_999);
        db.insert_session(&creator).unwrap();
        insert_pairing(&db, &pairing("pairing-1", "viewer", 1_000), 9, &creator);

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let consumers: Vec<_> = ["fixed-1", "fixed-2"]
            .into_iter()
            .enumerate()
            .map(|(index, session_id)| {
                let db = db.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    db.consume_pairing_and_insert_session(
                        &[9; 32],
                        200,
                        session_id,
                        &[10 + index as u8; 32],
                        &[20 + index as u8; 32],
                        1_000,
                        1_000,
                    )
                    .unwrap()
                })
            })
            .collect();
        let sessions: Vec<_> = consumers
            .into_iter()
            .map(|consumer| consumer.join().unwrap())
            .collect();

        assert_eq!(
            sessions.iter().filter(|session| session.is_some()).count(),
            1
        );
        assert_eq!(db.list_sessions().unwrap().len(), 2);
    }

    #[test]
    fn security_schema_migrates_existing_admin_credential_version() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE admins (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 username TEXT NOT NULL UNIQUE,
                 password_hash TEXT NOT NULL,
                 created_at INTEGER NOT NULL DEFAULT (unixepoch()),
                 updated_at INTEGER NOT NULL DEFAULT (unixepoch())
             );
             INSERT INTO admins(id, username, password_hash) VALUES (1, 'admin', 'hash');",
        )
        .unwrap();

        schema::bootstrap_security_schema(&mut conn).unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT credential_version FROM admins WHERE id = 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            1
        );
        assert!(conn
            .prepare("SELECT 1 FROM schema_migrations WHERE name = 'admin_credential_version_v1'",)
            .unwrap()
            .exists([])
            .unwrap());
    }

    #[test]
    fn config_revision_check_is_atomic() {
        let db = memory_db();
        assert_eq!(
            db.save_service_config(&[("theme".into(), "dark".into())], 0)
                .unwrap(),
            Some(1)
        );
        assert_eq!(
            db.save_service_config(&[("theme".into(), "light".into())], 0)
                .unwrap(),
            None
        );
        let config = db.get_all_config().unwrap();
        assert_eq!(config.get("theme").map(String::as_str), Some("dark"));
        assert_eq!(config.get("config_revision").map(String::as_str), Some("1"));
    }
}
