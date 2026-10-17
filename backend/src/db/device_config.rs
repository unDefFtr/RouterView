use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use super::{ManagedRouterBinding, TrafficDb};
use crate::secrets::{device_password_slot, EncryptedSecret, SecretCipher};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedDeviceConfig {
    pub router_type: String,
    pub host: String,
    pub port: u16,
    pub scheme: String,
    pub username: String,
    pub accept_invalid_certs: bool,
    pub poll_interval_secs: u64,
    pub revision: u64,
    pub password: Option<Vec<u8>>,
}

/// The temporary singleton runtime may use only its durable import binding, or
/// one explicitly configured device after an empty import. Never elect a replacement
/// for a deleted imported owner or admit a multi-device database to this runtime.
fn singleton_device(conn: &Connection) -> Result<Option<(i64, String)>, rusqlite::Error> {
    let (imported, no_device): (Option<i64>, bool) = conn.query_row(
        "SELECT router_id,no_device FROM managed_import_completion WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut stmt = conn.prepare("SELECT id,internal_uuid FROM routers WHERE management_state='managed' AND deleted_at_ms IS NULL LIMIT 2")?;
    let mut rows = stmt.query([])?;
    let candidate = rows
        .next()?
        .map(|r| Ok::<_, rusqlite::Error>((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        .transpose()?;
    if rows.next()?.is_some() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    match (imported, no_device) {
        (None, true) => Ok(candidate),
        (Some(owner), false) => Ok(candidate.filter(|row| row.0 == owner)),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

impl TrafficDb {
    pub fn managed_device_id(&self, router_id: i64) -> Result<String, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.query_row("SELECT internal_uuid FROM routers WHERE id=?1 AND management_state='managed' AND deleted_at_ms IS NULL", [router_id], |r| r.get(0))
    }

    pub fn managed_device_onboarding_complete(
        &self,
        router_id: i64,
    ) -> Result<bool, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        conn.query_row("SELECT EXISTS(SELECT 1 FROM managed_device_config c JOIN routers r ON r.id=c.router_id WHERE c.router_id=?1 AND c.onboarding_state='complete' AND r.management_state='managed' AND r.deleted_at_ms IS NULL)", [router_id], |r| r.get(0))
    }

    pub fn singleton_device_for_update(&self) -> Result<Option<(i64, String)>, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        singleton_device(&conn)
    }

    pub fn singleton_managed_device_id(&self) -> Result<Option<i64>, rusqlite::Error> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        Ok(singleton_device(&conn)?.map(|row| row.0))
    }

    pub(crate) fn singleton_runtime_binding(
        &self,
        acquire_generation: bool,
    ) -> Result<Option<ManagedRouterBinding>, rusqlite::Error> {
        // Observation seam: the first-device creation path reaches this call after
        // releasing its config write guard and before reading the binding.
        #[cfg(test)]
        self.hooks.run_before_runtime_binding();
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let binding = if let Some((id, _)) = singleton_device(&tx)? {
            let generation = if acquire_generation {
                super::managed_registry::acquire_generation(&tx, id)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?
            } else {
                tx.query_row(
                    "SELECT runtime_generation FROM routers WHERE id=?1",
                    [id],
                    |r| r.get(0),
                )?
            };
            Some(ManagedRouterBinding {
                router_id: id,
                runtime_generation: generation,
            })
        } else {
            None
        };
        tx.commit()?;
        Ok(binding)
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
        let config = conn.query_row(
            "SELECT c.router_type,c.host,c.port,c.scheme,c.username,c.accept_invalid_certs,c.poll_interval_secs,c.revision FROM managed_device_config c JOIN routers r ON r.id=c.router_id WHERE c.router_id=?1 AND r.internal_uuid=?2 AND r.management_state='managed' AND r.deleted_at_ms IS NULL",
            params![router_id,device_id], |r| Ok(ManagedDeviceConfig {
                router_type:r.get(0)?,host:r.get(1)?,port:r.get(2)?,scheme:r.get(3)?,username:r.get(4)?,
                accept_invalid_certs:r.get(5)?,poll_interval_secs:r.get(6)?,revision:r.get(7)?,password:None,
            }),
        ).optional()?;
        let Some(mut config) = config else {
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

    /// None explicitly creates the first device after a durable empty import.
    /// Existing targets use a device-local CAS; stale writes cannot touch service
    /// values, credentials, generations, or another router's configuration.
    #[allow(clippy::too_many_arguments)]
    pub fn save_managed_device_config(
        &self,
        router_id: Option<i64>,
        device_id: &str,
        expected_revision: u64,
        values: &[(&str, &str)],
        service_values: &[(String, String)],
        secret: Option<&EncryptedSecret>,
        clear_secret: bool,
        connection_changed: bool,
    ) -> Result<Option<u64>, rusqlite::Error> {
        if secret.is_some() && clear_secret {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let creating = router_id.is_none();
        let router_id = if let Some(id) = router_id {
            id
        } else {
            let state: (Option<i64>, bool) = tx.query_row(
                "SELECT router_id,no_device FROM managed_import_completion WHERE id=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let managed: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM routers WHERE management_state='managed')",
                [],
                |r| r.get(0),
            )?;
            if state != (None, true) || managed || expected_revision != 0 {
                return Ok(None);
            }
            let host = values
                .iter()
                .find(|(key, _)| *key == "host")
                .map(|(_, v)| *v)
                .unwrap_or("192.168.88.1");
            let now = chrono::Utc::now().timestamp_millis();
            tx.execute("INSERT INTO routers(internal_uuid,fallback_target,identity_source,first_seen_at_ms,last_seen_at_ms,management_state,runtime_generation) VALUES(?1,?2,'fallback',?3,?3,'managed',0)",params![device_id,host,now])?;
            tx.last_insert_rowid()
        };
        let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM routers WHERE id=?1 AND internal_uuid=?2 AND management_state='managed' AND deleted_at_ms IS NULL)",params![router_id,device_id],|r|r.get(0))?;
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
        let current = match current {
            Some(current) => current,
            None if creating => 0,
            None => return Ok(None),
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
        if creating {
            tx.execute("INSERT INTO managed_device_config(router_id,router_type,host,port,scheme,username,accept_invalid_certs,poll_interval_secs,onboarding_state,revision) VALUES(?1,'routeros','192.168.88.1',443,'https','admin',0,3,'pending',0)",[router_id])?;
        }
        for (key, value) in values {
            let sql = match *key {
                "router_type" => {
                    "UPDATE managed_device_config SET router_type=?1 WHERE router_id=?2"
                }
                "host" => "UPDATE managed_device_config SET host=?1 WHERE router_id=?2",
                "port" => "UPDATE managed_device_config SET port=?1 WHERE router_id=?2",
                "scheme" => "UPDATE managed_device_config SET scheme=?1 WHERE router_id=?2",
                "username" => "UPDATE managed_device_config SET username=?1 WHERE router_id=?2",
                "accept_invalid_certs" => {
                    "UPDATE managed_device_config SET accept_invalid_certs=?1 WHERE router_id=?2"
                }
                "poll_interval_secs" => {
                    "UPDATE managed_device_config SET poll_interval_secs=?1 WHERE router_id=?2"
                }
                "onboarding_state" => {
                    "UPDATE managed_device_config SET onboarding_state=?1 WHERE router_id=?2"
                }
                _ => return Err(rusqlite::Error::InvalidQuery),
            };
            tx.execute(sql, params![value, router_id])?;
        }
        let slot = device_password_slot(device_id);
        if let Some(secret) = secret {
            tx.execute("INSERT INTO encrypted_secrets(name,ciphertext,nonce,key_id,updated_at) VALUES(?1,?2,?3,?4,unixepoch()) ON CONFLICT(name) DO UPDATE SET ciphertext=excluded.ciphertext,nonce=excluded.nonce,key_id=excluded.key_id,updated_at=excluded.updated_at",params![slot,secret.ciphertext,secret.nonce,secret.key_id])?;
        }
        if clear_secret {
            tx.execute("DELETE FROM encrypted_secrets WHERE name=?1", [slot])?;
        }
        tx.execute(
            "UPDATE managed_device_config SET revision=?1 WHERE router_id=?2",
            params![next, router_id],
        )?;
        if (connection_changed || secret.is_some() || (clear_secret && had_secret))
            && tx.execute("UPDATE routers SET runtime_generation=runtime_generation+1 WHERE id=?1 AND runtime_generation < 9223372036854775807",[router_id])?!=1 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        for (key, value) in service_values {
            if !matches!(
                key.as_str(),
                "probe_interval_secs"
                    | "db_raw_retention_days"
                    | "db_total_retention_days"
                    | "latency_good_ms"
                    | "latency_poor_ms"
                    | "theme"
            ) {
                return Err(rusqlite::Error::InvalidQuery);
            }
            tx.execute("INSERT INTO config(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![key,value])?;
        }
        if !service_values.is_empty() {
            let current: Option<String> = tx
                .query_row(
                    "SELECT value FROM config WHERE key='config_revision'",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            let next = current
                .as_deref()
                .unwrap_or("0")
                .parse::<u64>()
                .map_err(|_| rusqlite::Error::InvalidQuery)?
                .checked_add(1)
                .ok_or(rusqlite::Error::InvalidQuery)?;
            tx.execute("INSERT INTO config(key,value) VALUES('config_revision',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[next.to_string()])?;
        }
        tx.commit()?;
        Ok(Some(next))
    }
}
