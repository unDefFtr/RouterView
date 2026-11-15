use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use super::topology;
use super::workspaces::{self, WorkspaceError, WorkspaceResult};
use super::{managed_registry, ManagedRouterBinding, TrafficDb};
use crate::secrets::{device_password_slot, EncryptedSecret, SecretCipher};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedDeviceConfig {
    pub router_type: String,
    pub display_name: Option<String>,
    pub host: String,
    pub port: u16,
    pub scheme: String,
    pub username: String,
    pub accept_invalid_certs: bool,
    pub poll_interval_secs: u64,
    pub onboarding_state: String,
    pub revision: u64,
    pub password: Option<Vec<u8>>,
}

/// Connection and polling fields owned by one managed device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedDeviceConnection {
    pub router_type: String,
    pub host: String,
    pub port: u16,
    pub scheme: String,
    pub username: String,
    pub accept_invalid_certs: bool,
    pub poll_interval_secs: u64,
}

/// Registry projection used by the managed-device API. It never carries the
/// password, its ciphertext, or any key material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedDeviceRow {
    pub router_id: i64,
    pub device_id: String,
    pub display_name: Option<String>,
    pub hardware_identity: Option<String>,
    pub management_state: String,
    pub deleted_at_ms: Option<i64>,
    pub config_revision: Option<u64>,
    pub poll_interval_secs: Option<u64>,
    pub onboarding_state: Option<String>,
    pub host: Option<String>,
    pub username: Option<String>,
    pub password_set: bool,
    /// Owning workspace from the v9 membership row. The tombstone removes the
    /// membership, so a deleted identity reports `None`.
    pub workspace_id: Option<String>,
    /// The managed asset created by registration or the v10 backfill. The
    /// tombstone removes it, so a deleted identity reports `None`.
    pub asset_id: Option<String>,
}

/// Admission result for a device-scoped realtime subscription: the integer
/// binding and the durable runtime generation are resolved together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ManagedDeviceRuntime {
    pub router_id: i64,
    pub runtime_generation: i64,
}

/// One managed device with a configuration row, ready for a worker runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedRuntimeDevice {
    pub device_id: String,
    pub binding: ManagedRouterBinding,
    pub config: ManagedDeviceConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedRegistration {
    pub router_id: i64,
    pub device_id: String,
    pub asset_id: String,
    pub revision: u64,
    pub runtime_generation: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManagedConfigUpdate {
    pub revision: u64,
    pub runtime_generation: i64,
}

const DISPLAY_NAME_MAX_BYTES: usize = 80;

fn trimmed_display_name(value: Option<&str>) -> Result<Option<String>, rusqlite::Error> {
    let Some(value) = value else {
        return Ok(None);
    };
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.len() > DISPLAY_NAME_MAX_BYTES {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(Some(value.to_string()))
}

fn map_topology_registration_error(error: topology::TopologyError) -> WorkspaceError {
    match error {
        topology::TopologyError::Database(error) => WorkspaceError::Database(error),
        topology::TopologyError::Verification(message) => WorkspaceError::Verification(message),
        other => WorkspaceError::Verification(other.to_string()),
    }
}

/// Shared connection limits for registration and configuration writes.
pub(crate) fn validate_connection(
    connection: &ManagedDeviceConnection,
) -> Result<(), rusqlite::Error> {
    if connection.router_type != "routeros"
        || connection.host.trim().is_empty()
        || connection.host.len() > 253
        || connection.port == 0
        || connection.scheme != "http" && connection.scheme != "https"
        || connection.username.trim().is_empty()
        || connection.username.len() > 256
        || !(1..=30).contains(&connection.poll_interval_secs)
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

/// One configuration row plus its router-level metadata.
fn load_config_row(
    conn: &Connection,
    router_id: i64,
    device_id: &str,
) -> Result<Option<ManagedDeviceConfig>, rusqlite::Error> {
    conn.query_row(
        "SELECT c.router_type,c.host,c.port,c.scheme,c.username,c.accept_invalid_certs,
                c.poll_interval_secs,c.onboarding_state,c.revision,r.display_name
         FROM managed_device_config c JOIN routers r ON r.id=c.router_id
         WHERE c.router_id=?1 AND r.internal_uuid=?2 AND r.management_state='managed'
           AND r.deleted_at_ms IS NULL",
        params![router_id, device_id],
        |r| {
            Ok(ManagedDeviceConfig {
                router_type: r.get(0)?,
                host: r.get(1)?,
                port: r.get(2)?,
                scheme: r.get(3)?,
                username: r.get(4)?,
                accept_invalid_certs: r.get(5)?,
                poll_interval_secs: r.get(6)?,
                onboarding_state: r.get(7)?,
                revision: r.get(8)?,
                display_name: r.get(9)?,
                password: None,
            })
        },
    )
    .optional()
}

const MANAGED_ROW_COLUMNS: &str =
    "r.id,r.internal_uuid,r.display_name,r.hardware_identity,r.management_state,
     r.deleted_at_ms,c.revision,c.poll_interval_secs,c.onboarding_state,c.host,c.username,
     w.workspace_id,a.asset_id";

const MANAGED_ROW_SOURCE: &str = "FROM routers r
     LEFT JOIN managed_device_config c ON c.router_id=r.id
     LEFT JOIN workspace_devices wd ON wd.router_id=r.id
     LEFT JOIN workspaces w ON w.id=wd.workspace_id
     LEFT JOIN network_assets a ON a.router_id=r.id";

const LIVE_MANAGED_ROW: &str = "r.management_state='managed' AND r.deleted_at_ms IS NULL";

fn map_managed_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ManagedDeviceRow> {
    Ok(ManagedDeviceRow {
        router_id: r.get(0)?,
        device_id: r.get(1)?,
        display_name: r.get(2)?,
        hardware_identity: r.get(3)?,
        management_state: r.get(4)?,
        deleted_at_ms: r.get(5)?,
        config_revision: r
            .get::<_, Option<i64>>(6)?
            .and_then(|value| u64::try_from(value).ok()),
        poll_interval_secs: r
            .get::<_, Option<i64>>(7)?
            .and_then(|value| u64::try_from(value).ok()),
        onboarding_state: r.get(8)?,
        host: r.get(9)?,
        username: r.get(10)?,
        password_set: false,
        workspace_id: r.get(11)?,
        asset_id: r.get(12)?,
    })
}

/// Largest parameter list used by one secret-existence statement. The
/// Workspace page is bounded by `MAX_WORKSPACE_DEVICES_PAGE` (500), so its
/// detail load is always a single batched statement; the unbounded global
/// registry list is chunked at the same bound.
const SECRET_EXISTENCE_CHUNK: usize = 500;

/// Resolves `password_set` for a bounded set of rows with batched
/// secret-existence statements instead of one query per device. Only slot names
/// leave the database; no ciphertext or plaintext credential is read.
fn fill_password_flags(
    conn: &Connection,
    rows: &mut [ManagedDeviceRow],
) -> Result<(), rusqlite::Error> {
    let mut slots = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        if row.management_state == "managed" {
            slots.push((index, device_password_slot(&row.device_id)));
        }
    }
    if slots.is_empty() {
        return Ok(());
    }
    let mut present = std::collections::HashSet::with_capacity(slots.len());
    for chunk in slots.chunks(SECRET_EXISTENCE_CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let mut statement = conn.prepare(&format!(
            "SELECT name FROM encrypted_secrets WHERE name IN ({placeholders})"
        ))?;
        present.extend(
            statement
                .query_map(
                    rusqlite::params_from_iter(chunk.iter().map(|(_, slot)| slot)),
                    |row| row.get::<_, String>(0),
                )?
                .collect::<Result<Vec<_>, _>>()?,
        );
    }
    for (index, slot) in slots {
        rows[index].password_set = present.contains(&slot);
    }
    Ok(())
}

fn select_managed_row(
    conn: &Connection,
    filter_managed: bool,
    device_id: Option<&str>,
) -> Result<Vec<ManagedDeviceRow>, rusqlite::Error> {
    let mut sql = format!("SELECT {MANAGED_ROW_COLUMNS} {MANAGED_ROW_SOURCE}");
    match (filter_managed, device_id) {
        (true, _) => sql.push_str(&format!(" WHERE {LIVE_MANAGED_ROW}")),
        (false, Some(_)) => sql.push_str(" WHERE r.internal_uuid=?1"),
        (false, None) => {}
    }
    sql.push_str(" ORDER BY r.id");

    let mut stmt = conn.prepare(&sql)?;
    let mut rows = match device_id {
        Some(device_id) => stmt
            .query_map([device_id], map_managed_row)?
            .collect::<Vec<_>>(),
        None => stmt.query_map([], map_managed_row)?.collect::<Vec<_>>(),
    }
    .into_iter()
    .collect::<Result<Vec<_>, _>>()?;
    fill_password_flags(conn, &mut rows)?;
    Ok(rows)
}

impl TrafficDb {
    /// Resolve the integer binding that owns one public managed identity.
    pub(crate) fn managed_router_id(
        &self,
        device_id: &str,
    ) -> Result<Option<i64>, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.query_row(
            "SELECT id FROM routers WHERE internal_uuid=?1 AND management_state='managed' AND deleted_at_ms IS NULL",
            [device_id],
            |r| r.get(0),
        )
        .optional()
    }

    /// Runtime generation of one live managed device. The lifecycle distinction
    /// (unknown, deleted, not managed) comes from `find_managed_device`; this
    /// lookup only admits rows that are managed right now.
    pub(crate) fn managed_device_runtime(
        &self,
        device_id: &str,
    ) -> Result<Option<ManagedDeviceRuntime>, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.query_row(
            "SELECT id, runtime_generation FROM routers
             WHERE internal_uuid=?1 AND management_state='managed' AND deleted_at_ms IS NULL",
            [device_id],
            |r| {
                Ok(ManagedDeviceRuntime {
                    router_id: r.get(0)?,
                    runtime_generation: r.get(1)?,
                })
            },
        )
        .optional()
    }

    pub fn list_managed_devices(&self) -> Result<Vec<ManagedDeviceRow>, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        select_managed_row(&conn, true, None)
    }

    /// Projection without the managed-state filter so the API can distinguish a
    /// live device from a deleted, history-only, or unknown identity.
    pub fn find_managed_device(
        &self,
        device_id: &str,
    ) -> Result<Option<ManagedDeviceRow>, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        Ok(select_managed_row(&conn, false, Some(device_id))?
            .into_iter()
            .next())
    }

    /// Live managed-device detail rows for an already bounded set of internal
    /// router ids, using the same projection as the global registry. The
    /// workspace member page resolves its ordering and cursor first, so this
    /// never scans beyond one page.
    pub fn live_managed_device_rows(
        &self,
        router_ids: &[i64],
    ) -> Result<Vec<ManagedDeviceRow>, rusqlite::Error> {
        if router_ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let placeholders = vec!["?"; router_ids.len()].join(",");
        let mut stmt = conn.prepare(&format!(
            "SELECT {MANAGED_ROW_COLUMNS} {MANAGED_ROW_SOURCE}
             WHERE {LIVE_MANAGED_ROW} AND r.id IN ({placeholders})
             ORDER BY r.id"
        ))?;
        let mut rows = stmt
            .query_map(rusqlite::params_from_iter(router_ids), map_managed_row)?
            .collect::<Result<Vec<_>, _>>()?;
        fill_password_flags(&conn, &mut rows)?;
        Ok(rows)
    }

    /// One transaction creates the router binding, its configuration row, its
    /// scoped credential, and exactly one workspace membership. Workspace
    /// resolution happens in the same transaction, and the post-condition is
    /// checked before commit. No network call happens here.
    pub fn register_managed_device(
        &self,
        device_id: &str,
        workspace_id: Option<&str>,
        display_name: Option<&str>,
        connection: &ManagedDeviceConnection,
        secret: &EncryptedSecret,
        now_ms: i64,
    ) -> WorkspaceResult<ManagedRegistration> {
        validate_connection(connection)?;
        let display_name = trimmed_display_name(display_name)?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let resolved_workspace = workspaces::resolve_registration_workspace(&tx, workspace_id)?;
        let binding = managed_registry::register_managed_router_with_id(
            &tx,
            None,
            &connection.host,
            now_ms,
            device_id,
        )
        .map_err(|_| WorkspaceError::Database(rusqlite::Error::InvalidQuery))?;
        if let Some(display_name) = display_name.as_deref() {
            tx.execute(
                "UPDATE routers SET display_name=?1 WHERE id=?2",
                params![display_name, binding.router_id],
            )?;
        }
        tx.execute(
            "INSERT INTO managed_device_config(router_id,router_type,host,port,scheme,username,
             accept_invalid_certs,poll_interval_secs,onboarding_state,revision)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'pending',0)",
            params![
                binding.router_id,
                connection.router_type,
                connection.host,
                connection.port,
                connection.scheme,
                connection.username,
                connection.accept_invalid_certs,
                connection.poll_interval_secs
            ],
        )?;
        let slot = device_password_slot(device_id);
        tx.execute(
            "INSERT INTO encrypted_secrets(name,ciphertext,nonce,key_id,updated_at)
             VALUES(?1,?2,?3,?4,unixepoch())",
            params![slot, secret.ciphertext, secret.nonce, secret.key_id],
        )?;
        workspaces::insert_registration_membership(
            &tx,
            binding.router_id,
            resolved_workspace,
            now_ms,
        )?;
        workspaces::verify_membership(&tx, binding.router_id, resolved_workspace)?;
        let asset_name =
            topology::normalize_asset_name(display_name.as_deref(), &connection.host, device_id);
        topology::insert_managed_asset(&tx, binding.router_id, &asset_name, now_ms)
            .map_err(map_topology_registration_error)?;
        let asset_id = topology::verify_managed_asset(&tx, binding.router_id)
            .map_err(map_topology_registration_error)?;
        tx.commit()?;
        Ok(ManagedRegistration {
            router_id: binding.router_id,
            device_id: device_id.to_string(),
            asset_id,
            revision: 0,
            runtime_generation: binding.runtime_generation,
        })
    }

    pub fn load_managed_device_config(
        &self,
        router_id: i64,
        device_id: &str,
        instance_id: &str,
        cipher: &SecretCipher,
    ) -> Result<Option<ManagedDeviceConfig>, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let Some(mut config) = load_config_row(&conn, router_id, device_id)? else {
            return Ok(None);
        };
        let slot = device_password_slot(device_id);
        let encrypted = conn
            .query_row(
                "SELECT ciphertext,nonce,key_id FROM encrypted_secrets WHERE name=?1",
                [&slot],
                |r| {
                    Ok(EncryptedSecret {
                        ciphertext: r.get(0)?,
                        nonce: r.get(1)?,
                        key_id: r.get(2)?,
                    })
                },
            )
            .optional()?;
        config.password = encrypted
            .map(|secret| {
                cipher
                    .decrypt(instance_id, &slot, &secret)
                    .map_err(|_| rusqlite::Error::InvalidQuery)
            })
            .transpose()?;
        Ok(Some(config))
    }

    /// Device-local CAS update. `None` means the revision moved or the row
    /// stopped being managed; the caller maps that to 409. `display_name`,
    /// `poll_interval_secs`, and `onboarding_state` keep the runtime generation;
    /// connection and credential changes advance it so the old runtime drains.
    #[allow(clippy::too_many_arguments)]
    pub fn save_managed_device_config(
        &self,
        router_id: i64,
        device_id: &str,
        expected_revision: u64,
        values: &[(&str, &str)],
        secret: Option<&EncryptedSecret>,
        clear_secret: bool,
        connection_changed: bool,
    ) -> Result<Option<ManagedConfigUpdate>, rusqlite::Error> {
        if secret.is_some() && clear_secret {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let valid: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM routers WHERE id=?1 AND internal_uuid=?2 AND management_state='managed' AND deleted_at_ms IS NULL)",
            params![router_id, device_id],
            |r| r.get(0),
        )?;
        if !valid {
            return Ok(None);
        }
        let current: Option<u64> = tx
            .query_row(
                "SELECT revision FROM managed_device_config WHERE router_id=?1",
                [router_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current) = current else {
            return Ok(None);
        };
        if current != expected_revision {
            return Ok(None);
        }
        let next = current
            .checked_add(1)
            .ok_or(rusqlite::Error::InvalidQuery)?;
        let slot = device_password_slot(device_id);
        let had_secret: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM encrypted_secrets WHERE name=?1)",
            [&slot],
            |r| r.get(0),
        )?;
        // A durable generation update that cannot be represented must fail here,
        // before any configuration, credential, or revision row is written.
        if (connection_changed || secret.is_some() || (clear_secret && had_secret))
            && tx.query_row(
                "SELECT runtime_generation FROM routers WHERE id=?1",
                [router_id],
                |r| r.get::<_, i64>(0),
            )? == i64::MAX
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
        for (key, value) in values {
            match *key {
                "display_name" => {
                    let display_name = trimmed_display_name(Some(value))?;
                    tx.execute(
                        "UPDATE routers SET display_name=?1 WHERE id=?2",
                        params![display_name, router_id],
                    )?;
                }
                "router_type" => {
                    tx.execute(
                        "UPDATE managed_device_config SET router_type=?1 WHERE router_id=?2",
                        params![value, router_id],
                    )?;
                }
                "host" => {
                    tx.execute(
                        "UPDATE managed_device_config SET host=?1 WHERE router_id=?2",
                        params![value, router_id],
                    )?;
                }
                "port" => {
                    tx.execute(
                        "UPDATE managed_device_config SET port=?1 WHERE router_id=?2",
                        params![value, router_id],
                    )?;
                }
                "scheme" => {
                    tx.execute(
                        "UPDATE managed_device_config SET scheme=?1 WHERE router_id=?2",
                        params![value, router_id],
                    )?;
                }
                "username" => {
                    tx.execute(
                        "UPDATE managed_device_config SET username=?1 WHERE router_id=?2",
                        params![value, router_id],
                    )?;
                }
                "accept_invalid_certs" => {
                    tx.execute(
                        "UPDATE managed_device_config SET accept_invalid_certs=?1 WHERE router_id=?2",
                        params![value, router_id],
                    )?;
                }
                "poll_interval_secs" => {
                    tx.execute(
                        "UPDATE managed_device_config SET poll_interval_secs=?1 WHERE router_id=?2",
                        params![value, router_id],
                    )?;
                }
                "onboarding_state" => {
                    tx.execute(
                        "UPDATE managed_device_config SET onboarding_state=?1 WHERE router_id=?2",
                        params![value, router_id],
                    )?;
                }
                _ => return Err(rusqlite::Error::InvalidQuery),
            }
        }
        if let Some(secret) = secret {
            tx.execute("INSERT INTO encrypted_secrets(name,ciphertext,nonce,key_id,updated_at) VALUES(?1,?2,?3,?4,unixepoch()) ON CONFLICT(name) DO UPDATE SET ciphertext=excluded.ciphertext,nonce=excluded.nonce,key_id=excluded.key_id,updated_at=excluded.updated_at",params![slot,secret.ciphertext,secret.nonce,secret.key_id])?;
        }
        if clear_secret {
            tx.execute("DELETE FROM encrypted_secrets WHERE name=?1", [&slot])?;
        }
        tx.execute(
            "UPDATE managed_device_config SET revision=?1 WHERE router_id=?2",
            params![next, router_id],
        )?;
        if (connection_changed || secret.is_some() || (clear_secret && had_secret))
            && tx.execute("UPDATE routers SET runtime_generation=runtime_generation+1 WHERE id=?1 AND runtime_generation < 9223372036854775807",[router_id])?!=1 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let runtime_generation: i64 = tx.query_row(
            "SELECT runtime_generation FROM routers WHERE id=?1",
            [router_id],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(Some(ManagedConfigUpdate {
            revision: next,
            runtime_generation,
        }))
    }

    /// Every managed device with a configuration row. Startup acquires a fresh
    /// runtime generation; a non-startup read reports the current one. Devices
    /// without a configuration row are skipped.
    pub fn list_managed_runtime_devices(
        &self,
        acquire_generation: bool,
        instance_id: &str,
        cipher: &SecretCipher,
    ) -> Result<Vec<ManagedRuntimeDevice>, rusqlite::Error> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut stmt = tx.prepare(
            "SELECT r.id,r.internal_uuid FROM routers r
             JOIN managed_device_config c ON c.router_id=r.id
             WHERE r.management_state='managed' AND r.deleted_at_ms IS NULL
             ORDER BY r.id",
        )?;
        let devices: Vec<(i64, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        let mut runtime = Vec::with_capacity(devices.len());
        for (router_id, device_id) in devices {
            let runtime_generation = if acquire_generation {
                managed_registry::acquire_generation(&tx, router_id)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?
            } else {
                tx.query_row(
                    "SELECT runtime_generation FROM routers WHERE id=?1",
                    [router_id],
                    |r| r.get(0),
                )?
            };
            let Some(mut config) = load_config_row(&tx, router_id, &device_id)? else {
                continue;
            };
            let slot = device_password_slot(&device_id);
            let encrypted = tx
                .query_row(
                    "SELECT ciphertext,nonce,key_id FROM encrypted_secrets WHERE name=?1",
                    [&slot],
                    |r| {
                        Ok(EncryptedSecret {
                            ciphertext: r.get(0)?,
                            nonce: r.get(1)?,
                            key_id: r.get(2)?,
                        })
                    },
                )
                .optional()?;
            config.password = encrypted
                .map(|secret| {
                    cipher
                        .decrypt(instance_id, &slot, &secret)
                        .map_err(|_| rusqlite::Error::InvalidQuery)
                })
                .transpose()?;
            runtime.push(ManagedRuntimeDevice {
                device_id,
                binding: ManagedRouterBinding {
                    router_id,
                    runtime_generation,
                },
                config,
            });
        }
        tx.commit()?;
        Ok(runtime)
    }

    /// Service liveness probe for `/api/ready`; device state never gates it.
    pub fn health_check(&self) -> Result<(), rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))?;
        Ok(())
    }
}
