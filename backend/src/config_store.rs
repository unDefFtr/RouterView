use std::collections::HashMap;

use crate::config::Config;
use crate::db::TrafficDb;
use crate::error::AppError;
use crate::secrets::SecretCipher;

/// Service-scoped configuration merged from environment defaults and database
/// overrides. It never holds device connection fields or credentials.
#[derive(Clone, Debug)]
pub struct ServiceConfig {
    pub revision: u64,
    pub probe_interval_secs: u64,
    pub server_port: u16,
    pub db_raw_retention_days: u64,
    pub db_total_retention_days: u64,
    pub theme: String,
    pub latency_good_ms: u64,
    pub latency_poor_ms: u64,
    pub allow_insecure_router_http: bool,
}

impl ServiceConfig {
    /// Finish the one-time import before reading service overrides.
    pub fn load(db: &TrafficDb, env: &Config, cipher: &SecretCipher) -> Result<Self, AppError> {
        db.finish_migrations(env, cipher)
            .map_err(|error| AppError::Internal(error.to_string()))?;
        let config = Self::from_env_and_db(env, &db.get_all_config()?);
        config.validate()?;
        Ok(config)
    }

    #[cfg(test)]
    pub(crate) fn test_defaults() -> Self {
        Self::from_env_and_db(&Config::test_defaults(), &HashMap::new())
    }

    /// Build from env Config (defaults) and optional DB overrides.
    pub fn from_env_and_db(env: &Config, db_overrides: &HashMap<String, String>) -> Self {
        let get = |key: &str| -> Option<&str> { db_overrides.get(key).map(|s| s.as_str()) };

        Self {
            revision: get("config_revision")
                .and_then(|value| value.parse().ok())
                .unwrap_or(0),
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

    pub fn validate(&self) -> Result<(), AppError> {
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
        if !matches!(self.theme.as_str(), "system" | "light" | "dark") {
            return Err(AppError::InvalidData(
                "theme must be system, light, or dark".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_out_of_range_service_and_latency_values() {
        let mut config = ServiceConfig::test_defaults();
        config.probe_interval_secs = 9;
        assert!(config.validate().is_err());

        config = ServiceConfig::test_defaults();
        config.latency_good_ms = 501;
        assert!(config.validate().is_err());

        config = ServiceConfig::test_defaults();
        config.latency_poor_ms = 2001;
        assert!(config.validate().is_err());

        config = ServiceConfig::test_defaults();
        config.latency_good_ms = 100;
        config.latency_poor_ms = 100;
        assert!(config.validate().is_err());

        config = ServiceConfig::test_defaults();
        config.theme = "solarized".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn fresh_load_uses_service_defaults_and_no_device_credentials() {
        let db = TrafficDb::open_for_bootstrap(std::path::Path::new(":memory:")).unwrap();
        let cipher = SecretCipher::from_bytes([19; 32]);
        let mut env = Config::test_defaults();
        ServiceConfig::load(&db, &env, &cipher).unwrap();
        env.router_host = "env-router.example".into();
        env.router_password = "legacy-env-password".into();
        env.allow_insecure_router_http = true;
        let loaded = ServiceConfig::load(&db, &env, &cipher).unwrap();
        assert_eq!(loaded.probe_interval_secs, env.probe_interval_secs);
        assert_eq!(loaded.server_port, env.server_port);
        assert!(loaded.allow_insecure_router_http);
    }
}
