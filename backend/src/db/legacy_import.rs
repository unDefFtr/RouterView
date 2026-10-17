use std::collections::HashMap;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use zeroize::Zeroizing;

use crate::config::Config;
use crate::error::AppError;
use crate::secrets::{device_password_slot, EncryptedSecret, SecretCipher};

use super::managed_registry::{self, LegacyImportInput};
use super::types::{DatabaseError, DatabaseResult};

const DEVICE_KEYS: &[&str] = &[
    "router_type",
    "routeros_type",
    "router_host",
    "routeros_host",
    "router_port",
    "routeros_port",
    "router_scheme",
    "routeros_scheme",
    "router_username",
    "routeros_username",
    "router_password",
    "routeros_password",
    "accept_invalid_certs",
    "poll_interval_secs",
    "wizard_completed",
];

/// Effective legacy device connection used only by the one-time import.
struct LegacyConnection {
    router_type: String,
    host: String,
    port: u16,
    scheme: String,
    username: String,
    password: String,
    accept_invalid_certs: bool,
    poll_interval_secs: u64,
}

impl LegacyConnection {
    /// DB canonical key > DB legacy alias > environment > built-in default.
    /// Callers perform the alias-conflict and legacy-type checks themselves.
    fn resolve(env: &Config, values: &HashMap<String, String>) -> Self {
        let get = |key: &str| -> Option<&str> { values.get(key).map(|s| s.as_str()) };
        Self {
            router_type: get("router_type")
                .and_then(|s| match s.to_lowercase().as_str() {
                    "routeros" => Some("routeros".to_string()),
                    _ => None,
                })
                .unwrap_or_else(|| match env.router_type {
                    crate::backends::RouterType::RouterOs => "routeros".to_string(),
                }),
            host: get("router_host")
                .or_else(|| get("routeros_host"))
                .map(|s| s.to_string())
                .unwrap_or_else(|| env.router_host.clone()),
            port: get("router_port")
                .or_else(|| get("routeros_port"))
                .and_then(|s| s.parse().ok())
                .unwrap_or(env.router_port),
            scheme: get("router_scheme")
                .or_else(|| get("routeros_scheme"))
                .map(|s| s.to_lowercase())
                .filter(|s| s == "http" || s == "https")
                .unwrap_or_else(|| env.router_scheme.clone()),
            username: get("router_username")
                .or_else(|| get("routeros_username"))
                .map(|s| s.to_string())
                .unwrap_or_else(|| env.router_username.clone()),
            password: get("router_password")
                .or_else(|| get("routeros_password"))
                .map(|s| s.to_string())
                .unwrap_or_else(|| env.router_password.clone()),
            accept_invalid_certs: get("accept_invalid_certs")
                .map(|s| s == "true" || s == "1")
                .unwrap_or(env.accept_invalid_certs),
            poll_interval_secs: get("poll_interval_secs")
                .and_then(|s| s.parse().ok())
                .unwrap_or(env.poll_interval_secs),
        }
    }

    fn validate(&self, allow_insecure_http: bool) -> Result<(), AppError> {
        if self.port == 0 {
            return Err(AppError::InvalidData(
                "router_port must be between 1 and 65535".into(),
            ));
        }
        if !(1..=30).contains(&self.poll_interval_secs) {
            return Err(AppError::InvalidData(
                "poll_interval_secs must be between 1 and 30".into(),
            ));
        }
        if self.host.trim().is_empty() || self.host.len() > 253 {
            return Err(AppError::InvalidData(
                "router_host must contain 1 to 253 characters".into(),
            ));
        }
        if self.username.trim().is_empty() || self.username.len() > 256 {
            return Err(AppError::InvalidData(
                "router_username must contain 1 to 256 characters".into(),
            ));
        }
        if self.router_type != "routeros" {
            return Err(AppError::InvalidData(
                "unsupported legacy router type".into(),
            ));
        }
        if self.scheme != "https" && !(self.scheme == "http" && allow_insecure_http) {
            return Err(AppError::InvalidData(
                "HTTP router management is disabled by deployment policy".into(),
            ));
        }
        Ok(())
    }
}

/// Schema, binding, credentials, MAC ownership and completion share the caller's transaction.
pub(crate) fn import_once(
    tx: &Transaction<'_>,
    env: &Config,
    cipher: &SecretCipher,
) -> DatabaseResult<()> {
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM managed_import_completion WHERE id=1)",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return validate_completion(tx);
    }
    let values: HashMap<String, String> = tx
        .prepare("SELECT key,value FROM config")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (canonical, alias) in [
        ("router_type", "routeros_type"),
        ("router_host", "routeros_host"),
        ("router_port", "routeros_port"),
        ("router_scheme", "routeros_scheme"),
        ("router_username", "routeros_username"),
        ("router_password", "routeros_password"),
    ] {
        if let (Some(a), Some(b)) = (values.get(canonical), values.get(alias)) {
            if a != b {
                return Err(failure("conflicting legacy configuration aliases"));
            }
        }
    }
    let mut legacy = LegacyConnection::resolve(env, &values);
    // Preserve the old merge semantics for legacy router type aliases as well.
    if !values.contains_key("router_type") {
        if let Some(kind) = values.get("routeros_type") {
            if kind != "routeros" {
                return Err(failure("unsupported legacy router type"));
            }
        }
    }
    let instance = values
        .get("instance_id")
        .cloned()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    if instance.is_empty() {
        return Err(failure("empty encryption instance identity"));
    }
    let mut password = Zeroizing::new(std::mem::take(&mut legacy.password));
    if password.is_empty() {
        *password = env.router_password.clone();
    }
    let mut secrets = tx.prepare("SELECT name,ciphertext,nonce,key_id FROM encrypted_secrets")?;
    for row in secrets.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            EncryptedSecret {
                ciphertext: r.get(1)?,
                nonce: r.get(2)?,
                key_id: r.get(3)?,
            },
        ))
    })? {
        let (name, encrypted) = row?;
        let decrypted = Zeroizing::new(
            cipher
                .decrypt(&instance, &name, &encrypted)
                .map_err(|_| failure("legacy encrypted secret verification failed"))?,
        );
        if name == "router_password" {
            let text = std::str::from_utf8(&decrypted)
                .map_err(|_| failure("legacy password is not UTF-8"))?;
            if ["router_password", "routeros_password"]
                .iter()
                .filter_map(|key| values.get(*key))
                .any(|plain| !plain.is_empty() && plain != text)
            {
                return Err(failure("encrypted and plaintext legacy passwords conflict"));
            }
            *password = text.to_owned();
        } else if name.starts_with("device/") {
            return Err(failure("device credentials exist before singleton import"));
        }
    }
    drop(secrets);
    legacy
        .validate(env.allow_insecure_router_http)
        .map_err(|_| failure("invalid effective legacy configuration"))?;
    if password.len() > 1024 {
        return Err(failure("legacy router password exceeds credential limit"));
    }
    let revision = values
        .get("config_revision")
        .map(|v| v.parse::<i64>())
        .transpose()
        .map_err(|_| failure("invalid legacy configuration revision"))?
        .unwrap_or(0);
    if revision < 0 {
        return Err(failure("invalid legacy configuration revision"));
    }
    let has_mac_overrides: bool =
        tx.query_row("SELECT EXISTS(SELECT 1 FROM device_overrides)", [], |r| {
            r.get(0)
        })?;
    let input = LegacyImportInput {
        connection_configured: !password.is_empty(),
        has_legacy_intent: env.legacy_connection_intent
            || DEVICE_KEYS.iter().any(|k| values.contains_key(*k)),
        has_mac_overrides,
        router_type: "routeros".into(),
        host: legacy.host.clone(),
        port: i64::from(legacy.port),
        scheme: legacy.scheme.clone(),
        username: legacy.username.clone(),
        accept_invalid_certs: legacy.accept_invalid_certs,
        poll_interval_secs: i64::try_from(legacy.poll_interval_secs)
            .map_err(|_| failure("invalid polling interval"))?,
        hardware_identity: None,
        observed_at_ms: chrono::Utc::now().timestamp_millis(),
    };
    managed_registry::import_once(tx, &input, |tx, owner, _, _| {
        tx.execute(
            "INSERT OR IGNORE INTO config(key,value) VALUES('instance_id',?1)",
            [&instance],
        )?;
        if let Some(id) = owner {
            tx.execute("UPDATE managed_device_config SET revision=?1,onboarding_state=?2 WHERE router_id=?3",
                params![revision, if values.get("wizard_completed").is_some_and(|v| v == "true" || v == "1") { "complete" } else { "pending" }, id])?;
            if !password.is_empty() {
                let public_id: String =
                    tx.query_row("SELECT internal_uuid FROM routers WHERE id=?1", [id], |r| {
                        r.get(0)
                    })?;
                let slot = device_password_slot(&public_id);
                let encrypted = cipher
                    .encrypt(&instance, &slot, password.as_bytes())
                    .map_err(|_| failure("device password encryption failed"))?;
                tx.execute("INSERT INTO encrypted_secrets(name,ciphertext,nonce,key_id,updated_at) VALUES(?1,?2,?3,?4,unixepoch())",
                    params![slot, encrypted.ciphertext, encrypted.nonce, encrypted.key_id])?;
                let stored = tx.query_row(
                    "SELECT ciphertext,nonce,key_id FROM encrypted_secrets WHERE name=?1",
                    [&slot],
                    |r| {
                        Ok(EncryptedSecret {
                            ciphertext: r.get(0)?,
                            nonce: r.get(1)?,
                            key_id: r.get(2)?,
                        })
                    },
                )?;
                let verified = Zeroizing::new(
                    cipher
                        .decrypt(&instance, &slot, &stored)
                        .map_err(|_| failure("device password verification failed"))?,
                );
                if verified.as_slice() != password.as_bytes() {
                    return Err(failure("device password verification mismatch"));
                }
            }
        }
        migrate_overrides(tx, owner)?;
        tx.execute(
            "DELETE FROM encrypted_secrets WHERE name='router_password'",
            [],
        )?;
        for key in DEVICE_KEYS {
            tx.execute("DELETE FROM config WHERE key=?1", [key])?;
        }
        Ok(())
    })?;
    validate_completion(tx)
}

pub(crate) fn migrate_overrides(tx: &Transaction<'_>, owner: Option<i64>) -> DatabaseResult<()> {
    tx.execute_batch(
        "ALTER TABLE device_overrides RENAME TO legacy_device_overrides;
        CREATE TABLE device_overrides (
            router_id INTEGER NOT NULL REFERENCES routers(id),
            mac TEXT NOT NULL CHECK(mac=lower(mac)), custom_name TEXT, custom_type TEXT,
            updated_at INTEGER NOT NULL DEFAULT(unixepoch()), PRIMARY KEY(router_id,mac)
        );",
    )?;
    let collision: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM legacy_device_overrides GROUP BY lower(mac) HAVING count(*)>1)", [], |r| r.get(0))?;
    if collision {
        return Err(failure("legacy MAC overrides collide after normalization"));
    }
    if let Some(id) = owner {
        tx.execute(
            "INSERT INTO device_overrides(router_id,mac,custom_name,custom_type,updated_at)
            SELECT ?1,lower(mac),custom_name,custom_type,updated_at FROM legacy_device_overrides",
            [id],
        )?;
    } else {
        let populated: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM legacy_device_overrides)",
            [],
            |r| r.get(0),
        )?;
        if populated {
            return Err(failure("legacy MAC overrides have no import owner"));
        }
    }
    tx.execute_batch("DROP TABLE legacy_device_overrides;")?;
    Ok(())
}

/// Refuse incomplete RV-003 development databases and orphan/noncanonical ownership.
pub(crate) fn validate_completion(conn: &Connection) -> DatabaseResult<()> {
    let completion: Option<(Option<i64>, bool)> = conn
        .query_row(
            "SELECT router_id,no_device FROM managed_import_completion WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((owner, no_device)) = completion else {
        return Err(failure("managed-device import is incomplete"));
    };
    if no_device != owner.is_none() {
        return Err(failure("invalid managed-device completion"));
    }
    if let Some(id) = owner {
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM routers WHERE id=?1)",
            [id],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(failure("imported identity is missing"));
        }
    }
    for key in DEVICE_KEYS {
        if conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM config WHERE key=?1)",
            [key],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(failure("legacy device configuration remains after import"));
        }
    }
    let composite: i64 = conn.query_row("SELECT count(*) FROM pragma_table_info('device_overrides') WHERE (name='router_id' AND pk=1) OR (name='mac' AND pk=2)", [], |r| r.get(0))?;
    if composite != 2 {
        return Err(failure("MAC ownership migration is incomplete"));
    }
    let invalid: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM managed_device_config c JOIN routers r ON r.id=c.router_id
             WHERE r.management_state<>'managed' OR r.deleted_at_ms IS NOT NULL)
         OR EXISTS(SELECT 1 FROM routers r LEFT JOIN managed_device_config c ON c.router_id=r.id
             WHERE r.management_state='managed' AND c.router_id IS NULL)
         OR EXISTS(SELECT 1 FROM device_overrides d JOIN routers r ON r.id=d.router_id
             WHERE r.management_state<>'managed' OR d.mac<>lower(d.mac))",
        [],
        |r| r.get(0),
    )?;
    if invalid {
        return Err(failure("invalid managed configuration or MAC ownership"));
    }
    let mut stmt = conn.prepare("SELECT name FROM encrypted_secrets")?;
    for name in stmt.query_map([], |r| r.get::<_, String>(0))? {
        let name = name?;
        if name == "router_password" {
            return Err(failure("legacy password remains after import"));
        }
        if let Some(encoded) = name.strip_prefix("device/") {
            let encoded = encoded
                .strip_suffix("/router_password")
                .ok_or_else(|| failure("invalid device secret slot"))?;
            let bytes = URL_SAFE_NO_PAD
                .decode(encoded)
                .map_err(|_| failure("invalid device secret encoding"))?;
            let id = std::str::from_utf8(&bytes)
                .map_err(|_| failure("invalid device secret identity"))?;
            if device_password_slot(id) != name {
                return Err(failure("noncanonical device secret slot"));
            }
            let valid: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM routers r JOIN managed_device_config c ON c.router_id=r.id WHERE r.internal_uuid=?1 AND r.management_state='managed' AND r.deleted_at_ms IS NULL)", [id], |r| r.get(0))?;
            if !valid {
                return Err(failure("device secret has no managed configuration owner"));
            }
        }
    }
    Ok(())
}

fn failure(message: &str) -> DatabaseError {
    DatabaseError::Verification(message.into())
}
