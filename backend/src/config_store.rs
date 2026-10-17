use std::collections::HashMap;

use crate::backends::RouterType;
use crate::config::Config;
use crate::db::TrafficDb;
use crate::error::AppError;
use crate::secrets::SecretCipher;

/// Runtime configuration merged from environment variables (defaults)
/// and database overrides. DB values take precedence over env values.
#[derive(Clone, Debug)]
pub struct MergedConfig {
    pub revision: u64,
    // Router type
    pub router_type: RouterType,

    // Router connection
    pub router_host: String,
    pub router_port: u16,
    pub router_scheme: String,
    pub router_username: String,
    pub router_password: String,
    pub accept_invalid_certs: bool,

    // Polling
    pub poll_interval_secs: u64,
    pub probe_interval_secs: u64,

    // Server
    pub server_port: u16,

    // DB retention
    pub db_raw_retention_days: u64,
    pub db_total_retention_days: u64,

    // UI
    pub theme: String,

    // Latency thresholds
    pub latency_good_ms: u64,
    pub latency_poor_ms: u64,

    pub allow_insecure_router_http: bool,
}

impl MergedConfig {
    /// Build from env Config (defaults) and optional DB overrides.
    pub fn from_env_and_db(env: &Config, db_overrides: &HashMap<String, String>) -> Self {
        let get = |key: &str| -> Option<&str> { db_overrides.get(key).map(|s| s.as_str()) };

        let router_type = get("router_type")
            .and_then(|s| match s.to_lowercase().as_str() {
                "routeros" => Some(RouterType::RouterOs),
                _ => None,
            })
            .unwrap_or(env.router_type);

        Self {
            revision: get("config_revision")
                .and_then(|value| value.parse().ok())
                .unwrap_or(0),
            router_type,

            // Accept both new and legacy DB key names for router fields
            router_host: get("router_host")
                .or_else(|| get("routeros_host"))
                .map(|s| s.to_string())
                .unwrap_or_else(|| env.router_host.clone()),

            router_port: get("router_port")
                .or_else(|| get("routeros_port"))
                .and_then(|s| s.parse().ok())
                .unwrap_or(env.router_port),

            router_scheme: get("router_scheme")
                .or_else(|| get("routeros_scheme"))
                .map(|s| s.to_lowercase())
                .filter(|s| s == "http" || s == "https")
                .unwrap_or_else(|| env.router_scheme.clone()),

            router_username: get("router_username")
                .or_else(|| get("routeros_username"))
                .map(|s| s.to_string())
                .unwrap_or_else(|| env.router_username.clone()),

            router_password: get("router_password")
                .or_else(|| get("routeros_password"))
                .map(|s| s.to_string())
                .unwrap_or_else(|| env.router_password.clone()),

            accept_invalid_certs: get("accept_invalid_certs")
                .map(|s| s == "true" || s == "1")
                .unwrap_or(env.accept_invalid_certs),

            poll_interval_secs: get("poll_interval_secs")
                .and_then(|s| s.parse().ok())
                .unwrap_or(env.poll_interval_secs),

            probe_interval_secs: get("probe_interval_secs")
                .and_then(|s| s.parse().ok())
                .unwrap_or(env.probe_interval_secs),

            server_port: get("server_port")
                .and_then(|s| s.parse().ok())
                .unwrap_or(env.server_port),

            db_raw_retention_days: get("db_raw_retention_days")
                .and_then(|s| s.parse().ok())
                .unwrap_or(env.db_raw_retention_days),

            db_total_retention_days: get("db_total_retention_days")
                .and_then(|s| s.parse().ok())
                .unwrap_or(env.db_total_retention_days),

            theme: get("theme")
                .map(|s| s.to_string())
                .unwrap_or_else(|| "system".to_string()),

            latency_good_ms: get("latency_good_ms")
                .and_then(|s| s.parse().ok())
                .unwrap_or(env.latency_good_ms),

            latency_poor_ms: get("latency_poor_ms")
                .and_then(|s| s.parse().ok())
                .unwrap_or(env.latency_poor_ms),

            allow_insecure_router_http: env.allow_insecure_router_http,
        }
    }

    /// Whether the connection configuration has been filled in (credentials exist).
    pub fn has_connection_config(&self) -> bool {
        !self.router_password.is_empty()
    }

    pub fn validate(&self) -> Result<(), AppError> {
        if self.router_port == 0 {
            return Err(AppError::InvalidData(
                "router_port must be between 1 and 65535".into(),
            ));
        }
        if !(1..=30).contains(&self.poll_interval_secs) {
            return Err(AppError::InvalidData(
                "poll_interval_secs must be between 1 and 30".into(),
            ));
        }
        if !(10..=600).contains(&self.probe_interval_secs) {
            return Err(AppError::InvalidData(
                "probe_interval_secs must be between 10 and 600".into(),
            ));
        }
        if !(1..=30).contains(&self.db_raw_retention_days) {
            return Err(AppError::InvalidData(
                "db_raw_retention_days must be between 1 and 30".into(),
            ));
        }
        if !(7..=365).contains(&self.db_total_retention_days)
            || self.db_total_retention_days < self.db_raw_retention_days
        {
            return Err(AppError::InvalidData(
                "db_total_retention_days must be between 7 and 365 and not less than raw retention"
                    .into(),
            ));
        }
        if !(1..=500).contains(&self.latency_good_ms) {
            return Err(AppError::InvalidData(
                "latency_good_ms must be between 1 and 500".into(),
            ));
        }
        if !(1..=2000).contains(&self.latency_poor_ms) {
            return Err(AppError::InvalidData(
                "latency_poor_ms must be between 1 and 2000".into(),
            ));
        }
        if self.latency_good_ms >= self.latency_poor_ms {
            return Err(AppError::InvalidData(
                "latency_good_ms must be less than latency_poor_ms".into(),
            ));
        }
        if self.router_host.trim().is_empty() || self.router_host.len() > 253 {
            return Err(AppError::InvalidData(
                "router_host must contain 1 to 253 characters".into(),
            ));
        }
        if self.router_username.trim().is_empty() || self.router_username.len() > 128 {
            return Err(AppError::InvalidData(
                "router_username must contain 1 to 128 characters".into(),
            ));
        }
        if self.router_scheme != "https"
            && !(self.router_scheme == "http" && self.allow_insecure_router_http)
        {
            return Err(AppError::InvalidData(
                "HTTP router management is disabled by deployment policy".into(),
            ));
        }
        if !matches!(self.theme.as_str(), "system" | "light" | "dark") {
            return Err(AppError::InvalidData(
                "theme must be system, light, or dark".into(),
            ));
        }
        Ok(())
    }
}

/// Persists runtime config overrides in the SQLite `config` table.
pub struct ConfigStore;

impl ConfigStore {
    /// Finish the one-time import before exposing durable managed configuration.
    pub fn load(
        db: &TrafficDb,
        env: &Config,
        cipher: &SecretCipher,
    ) -> Result<MergedConfig, AppError> {
        db.finish_migrations(env, cipher)
            .map_err(|error| AppError::Internal(error.to_string()))?;
        let mut service = db.get_all_config()?;
        let router_id = db.singleton_managed_device_id()?;
        let mut runtime_env = env.clone();
        // Deployment connection variables are not a live fallback after import.
        runtime_env.router_host = "192.168.88.1".into();
        runtime_env.router_port = 443;
        runtime_env.router_scheme = "https".into();
        runtime_env.router_username = "admin".into();
        runtime_env.router_type = RouterType::RouterOs;
        runtime_env.poll_interval_secs = 3;
        runtime_env.router_password.clear();
        runtime_env.accept_invalid_certs = false;
        let service_keys = [
            "probe_interval_secs",
            "server_port",
            "db_raw_retention_days",
            "db_total_retention_days",
            "theme",
            "latency_good_ms",
            "latency_poor_ms",
            "allow_insecure_router_http",
        ];
        service.retain(|key, _| service_keys.contains(&key.as_str()));
        let mut merged = MergedConfig::from_env_and_db(&runtime_env, &service);
        if let Some(router_id) = router_id {
            // Resolve the durable public identity from its selected integer binding.
            let device_id = db.managed_device_id(router_id)?;
            if let Some(device) =
                db.load_managed_device_config(router_id, &device_id, &db.instance_id()?, cipher)?
            {
                merged.revision = device.revision;
                merged.router_type = match device.router_type.as_str() {
                    "routeros" => RouterType::RouterOs,
                    _ => {
                        return Err(AppError::InvalidData(
                            "unsupported managed router type".into(),
                        ))
                    }
                };
                merged.router_host = device.host;
                merged.router_port = device.port;
                merged.router_scheme = device.scheme;
                merged.router_username = device.username;
                merged.accept_invalid_certs = device.accept_invalid_certs;
                merged.poll_interval_secs = device.poll_interval_secs;
                merged.router_password = device
                    .password
                    .map(|bytes| {
                        String::from_utf8(bytes).map_err(|_| {
                            AppError::Secret("router password is not valid UTF-8".into())
                        })
                    })
                    .transpose()?
                    .unwrap_or_default();
            }
        }
        merged.validate()?;
        Ok(merged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_config() -> MergedConfig {
        MergedConfig {
            router_type: RouterType::RouterOs,
            revision: 0,
            router_host: "192.168.88.1".into(),
            router_port: 443,
            router_scheme: "https".into(),
            router_username: "admin".into(),
            router_password: "secret".into(),
            accept_invalid_certs: false,
            poll_interval_secs: 3,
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

    #[test]
    fn rejects_out_of_range_router_and_latency_values() {
        let mut config = valid_config();
        config.router_port = 0;
        assert!(config.validate().is_err());

        config = valid_config();
        config.latency_good_ms = 501;
        assert!(config.validate().is_err());

        config = valid_config();
        config.latency_poor_ms = 2001;
        assert!(config.validate().is_err());
    }

    #[test]
    fn fresh_load_uses_built_in_device_defaults_and_ignores_runtime_environment_password() {
        let db = TrafficDb::open_for_bootstrap(std::path::Path::new(":memory:")).unwrap();
        let cipher = SecretCipher::from_bytes([19; 32]);
        let mut env = Config::test_defaults();
        ConfigStore::load(&db, &env, &cipher).unwrap();
        env.router_host = "env-router.example".into();
        env.router_password = "legacy-env-password".into();
        let loaded = ConfigStore::load(&db, &env, &cipher).unwrap();
        assert_ne!(loaded.router_host, env.router_host);
        assert!(loaded.router_password.is_empty());
    }
}
