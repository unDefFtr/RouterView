use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use super::topology::{normalize_asset_name, normalize_observed_port_label};
use super::types::{BackupArtifact, DatabaseError, DatabaseResult, CURRENT_SCHEMA_VERSION};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LegacyCounts {
    pub traffic_points: u64,
    pub traffic_1m: u64,
}

pub fn user_version(conn: &Connection) -> DatabaseResult<i64> {
    Ok(conn.query_row("PRAGMA user_version", [], |row| row.get(0))?)
}

pub fn legacy_counts(conn: &Connection) -> DatabaseResult<LegacyCounts> {
    Ok(LegacyCounts {
        traffic_points: table_count_if_present(conn, "traffic_points")?,
        traffic_1m: table_count_if_present(conn, "traffic_1m")?,
    })
}

pub fn has_user_tables(conn: &Connection) -> DatabaseResult<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM sqlite_schema
             WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
         )",
        [],
        |row| row.get(0),
    )?)
}

pub fn bootstrap_security_schema(conn: &mut Connection) -> DatabaseResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS config (
             key   TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );",
    )?;
    migrate_v3_security(&tx)?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
pub fn apply_migrations(
    conn: &mut Connection,
    original_version: i64,
    backup: Option<&BackupArtifact>,
) -> DatabaseResult<()> {
    apply_migrations_with_import(conn, original_version, backup, |tx| {
        if table_exists(tx, "device_overrides")? {
            super::legacy_import::migrate_overrides(tx, None)?;
        }
        Ok(())
    })
}

pub(crate) fn apply_migrations_with_import(
    conn: &mut Connection,
    original_version: i64,
    backup: Option<&BackupArtifact>,
    import: impl FnOnce(&rusqlite::Transaction<'_>) -> DatabaseResult<()>,
) -> DatabaseResult<()> {
    if original_version > CURRENT_SCHEMA_VERSION {
        return Err(DatabaseError::UnsupportedVersion {
            found: original_version,
            supported: CURRENT_SCHEMA_VERSION,
        });
    }
    if original_version == CURRENT_SCHEMA_VERSION {
        return Ok(());
    }
    let mut import = Some(import);
    let before = legacy_counts(conn)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let result = (|| -> DatabaseResult<()> {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS database_migrations (
                 version                 INTEGER PRIMARY KEY,
                 name                    TEXT NOT NULL,
                 source_version          INTEGER NOT NULL,
                 applied_at              INTEGER NOT NULL DEFAULT (unixepoch()),
                 backup_path             TEXT,
                 backup_sha256           TEXT,
                 legacy_points_count     INTEGER NOT NULL,
                 legacy_rollups_count    INTEGER NOT NULL
             );",
        )?;
        if original_version < 1 {
            migrate_v1_core(&tx)?;
            record_migration(&tx, 1, "core_schema", original_version, backup, before)?;
        }
        if original_version < 2 {
            migrate_v2_legacy_composite_keys(&tx)?;
            record_migration(
                &tx,
                2,
                "legacy_traffic_composite_keys",
                original_version,
                backup,
                before,
            )?;
        }
        if original_version < 3 {
            migrate_v3_security(&tx)?;
            record_migration(
                &tx,
                3,
                "security_and_configuration",
                original_version,
                backup,
                before,
            )?;
        }
        if original_version < 4 {
            migrate_v4_exact_traffic(&tx, before)?;
            record_migration(
                &tx,
                4,
                "router_scoped_exact_traffic",
                original_version,
                backup,
                before,
            )?;
        }
        if original_version < 5 {
            migrate_v5_rollup_cutoff_index(&tx)?;
            record_migration(
                &tx,
                5,
                "traffic_rollup_cutoff_index",
                original_version,
                backup,
                before,
            )?;
        }
        if original_version < 6 {
            migrate_v6_retention_cutoff_indexes(&tx)?;
            record_migration(
                &tx,
                6,
                "traffic_retention_cutoff_indexes",
                original_version,
                backup,
                before,
            )?;
        }
        if original_version < 7 {
            migrate_v7_oidc_sessions(&tx)?;
            record_migration(
                &tx,
                7,
                "oidc_session_identity",
                original_version,
                backup,
                before,
            )?;
        }
        if original_version < 8 {
            migrate_v8_managed_registry(&tx)?;
            import.take().expect("import callback consumed once")(&tx)?;
            record_migration(
                &tx,
                8,
                "managed_router_registry",
                original_version,
                backup,
                before,
            )?;
        }
        if original_version < 9 {
            migrate_v9_workspaces(&tx)?;
            record_migration(
                &tx,
                9,
                "workspaces_and_membership",
                original_version,
                backup,
                before,
            )?;
        }
        if original_version < 10 {
            migrate_v10_network_topology(&tx)?;
            record_migration(
                &tx,
                10,
                "network_assets_and_topology",
                original_version,
                backup,
                before,
            )?;
        }

        let after = legacy_counts(&tx)?;
        if before != after {
            return Err(DatabaseError::Verification(format!(
                "legacy row counts changed during migration: before={before:?}, after={after:?}"
            )));
        }
        let foreign_key_violations: i64 =
            tx.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })?;
        if foreign_key_violations != 0 {
            return Err(DatabaseError::Verification(format!(
                "migration produced {foreign_key_violations} foreign-key violations"
            )));
        }
        tx.execute_batch(&format!("PRAGMA user_version = {CURRENT_SCHEMA_VERSION};"))?;
        Ok(())
    })();

    match result {
        Ok(()) => {
            tx.commit()?;
            Ok(())
        }
        Err(error) => {
            let _ = tx.rollback();
            Err(error)
        }
    }
}

#[cfg(test)]
pub(super) fn create_pre_registry_fixture(conn: &Connection, version: i64) -> DatabaseResult<()> {
    assert!((3..=7).contains(&version));
    migrate_v1_core(conn)?;
    migrate_v2_legacy_composite_keys(conn)?;
    migrate_v3_security(conn)?;
    if version >= 4 {
        migrate_v4_exact_traffic(conn, LegacyCounts::default())?;
    }
    if version >= 5 {
        migrate_v5_rollup_cutoff_index(conn)?;
    }
    if version >= 6 {
        migrate_v6_retention_cutoff_indexes(conn)?;
    }
    if version >= 7 {
        migrate_v7_oidc_sessions(conn)?;
    }
    conn.pragma_update(None, "user_version", version)?;
    Ok(())
}

#[cfg(test)]
pub(super) fn create_v8_fixture(conn: &Connection) -> DatabaseResult<()> {
    create_pre_registry_fixture(conn, 7)?;
    migrate_v8_managed_registry(conn)?;
    conn.pragma_update(None, "user_version", 8)?;
    Ok(())
}

#[cfg(test)]
pub(super) fn create_v9_fixture(conn: &Connection) -> DatabaseResult<()> {
    create_v8_fixture(conn)?;
    migrate_v9_workspaces(conn)?;
    conn.pragma_update(None, "user_version", 9)?;
    Ok(())
}

fn migrate_v1_core(conn: &Connection) -> DatabaseResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS traffic_points (
             ts           INTEGER NOT NULL,
             download_bps REAL NOT NULL,
             upload_bps   REAL NOT NULL,
             wan_name     TEXT NOT NULL DEFAULT '',
             PRIMARY KEY (ts, wan_name)
         );
         CREATE TABLE IF NOT EXISTS traffic_1m (
             bucket       INTEGER NOT NULL,
             download_avg REAL NOT NULL,
             upload_avg   REAL NOT NULL,
             wan_name     TEXT NOT NULL DEFAULT '',
             PRIMARY KEY (bucket, wan_name)
         );
         CREATE TABLE IF NOT EXISTS config (
             key   TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS device_overrides (
             mac         TEXT PRIMARY KEY,
             custom_name TEXT,
             custom_type TEXT,
             updated_at  INTEGER NOT NULL DEFAULT (unixepoch())
         );
         CREATE TABLE IF NOT EXISTS probe_targets (
             id         INTEGER PRIMARY KEY AUTOINCREMENT,
             name       TEXT NOT NULL,
             host       TEXT NOT NULL,
             category   TEXT NOT NULL DEFAULT 'custom',
             sort_order INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS database_migrations (
             version                 INTEGER PRIMARY KEY,
             name                    TEXT NOT NULL,
             source_version          INTEGER NOT NULL,
             applied_at              INTEGER NOT NULL DEFAULT (unixepoch()),
             backup_path             TEXT,
             backup_sha256           TEXT,
             legacy_points_count     INTEGER NOT NULL,
             legacy_rollups_count    INTEGER NOT NULL
         );",
    )?;
    Ok(())
}

fn migrate_v2_legacy_composite_keys(conn: &Connection) -> DatabaseResult<()> {
    normalize_legacy_table(conn, LegacyTable::Points)?;
    normalize_legacy_table(conn, LegacyTable::MinuteRollups)?;
    Ok(())
}

fn migrate_v3_security(conn: &Connection) -> DatabaseResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
             name       TEXT PRIMARY KEY,
             applied_at INTEGER NOT NULL DEFAULT (unixepoch())
         );
         CREATE TABLE IF NOT EXISTS encrypted_secrets (
             name       TEXT PRIMARY KEY,
             ciphertext BLOB NOT NULL,
             nonce      BLOB NOT NULL,
             key_id     TEXT NOT NULL,
             updated_at INTEGER NOT NULL DEFAULT (unixepoch())
         );
         CREATE TABLE IF NOT EXISTS admins (
             id                 INTEGER PRIMARY KEY CHECK (id = 1),
             username           TEXT NOT NULL UNIQUE,
             password_hash      TEXT NOT NULL,
             credential_version INTEGER NOT NULL DEFAULT 1 CHECK (credential_version > 0),
             created_at         INTEGER NOT NULL DEFAULT (unixepoch()),
             updated_at         INTEGER NOT NULL DEFAULT (unixepoch())
         );
         CREATE TABLE IF NOT EXISTS auth_sessions (
             id                  TEXT PRIMARY KEY,
             token_hash          BLOB NOT NULL UNIQUE,
             csrf_hash           BLOB NOT NULL,
             username            TEXT NOT NULL,
             role                TEXT NOT NULL CHECK (role IN ('viewer', 'admin')),
             kind                TEXT NOT NULL CHECK (kind IN ('standard', 'fixed')),
             label               TEXT,
             created_at          INTEGER NOT NULL,
             last_seen_at        INTEGER NOT NULL,
             idle_expires_at     INTEGER,
             absolute_expires_at INTEGER NOT NULL,
             revoked_at          INTEGER
         );
         CREATE INDEX IF NOT EXISTS idx_auth_sessions_token
             ON auth_sessions(token_hash);
         CREATE INDEX IF NOT EXISTS idx_auth_sessions_expiry
             ON auth_sessions(absolute_expires_at, revoked_at);
         CREATE TABLE IF NOT EXISTS pairing_codes (
             id                    TEXT PRIMARY KEY,
             code_hash             BLOB NOT NULL UNIQUE,
             role                  TEXT NOT NULL CHECK (role IN ('viewer', 'admin')),
             label                 TEXT NOT NULL,
             created_by_session_id TEXT NOT NULL,
             created_at            INTEGER NOT NULL,
             expires_at            INTEGER NOT NULL,
             used_at               INTEGER,
             FOREIGN KEY(created_by_session_id) REFERENCES auth_sessions(id)
         );
         CREATE TABLE IF NOT EXISTS setup_tokens (
             id         INTEGER PRIMARY KEY CHECK (id = 1),
             token_hash BLOB NOT NULL,
             expires_at INTEGER NOT NULL,
             used_at    INTEGER
         );
         INSERT OR IGNORE INTO schema_migrations(name)
             VALUES ('security_auth_secrets_v1');",
    )?;

    let has_credential_version = conn
        .prepare("SELECT 1 FROM pragma_table_info('admins') WHERE name = 'credential_version'")?
        .exists([])?;
    if !has_credential_version {
        conn.execute(
            "ALTER TABLE admins ADD COLUMN credential_version INTEGER NOT NULL DEFAULT 1
             CHECK (credential_version > 0)",
            [],
        )?;
    }
    conn.execute(
        "INSERT OR IGNORE INTO schema_migrations(name)
         VALUES ('admin_credential_version_v1')",
        [],
    )?;
    Ok(())
}

fn migrate_v7_oidc_sessions(conn: &Connection) -> DatabaseResult<()> {
    let columns = [
        (
            "auth_method",
            "ALTER TABLE auth_sessions ADD COLUMN auth_method TEXT NOT NULL DEFAULT 'password' CHECK (auth_method IN ('password', 'oidc', 'pairing'))",
        ),
        (
            "display_name",
            "ALTER TABLE auth_sessions ADD COLUMN display_name TEXT NOT NULL DEFAULT ''",
        ),
        (
            "provider_name",
            "ALTER TABLE auth_sessions ADD COLUMN provider_name TEXT",
        ),
        (
            "identity_issuer",
            "ALTER TABLE auth_sessions ADD COLUMN identity_issuer TEXT",
        ),
        (
            "identity_subject",
            "ALTER TABLE auth_sessions ADD COLUMN identity_subject TEXT",
        ),
        (
            "oidc_policy_fingerprint",
            "ALTER TABLE auth_sessions ADD COLUMN oidc_policy_fingerprint BLOB",
        ),
    ];
    for (column, statement) in columns {
        let exists = conn
            .prepare("SELECT 1 FROM pragma_table_info('auth_sessions') WHERE name = ?1")?
            .exists([column])?;
        if !exists {
            conn.execute(statement, [])?;
        }
    }
    conn.execute_batch(
        "UPDATE auth_sessions
         SET auth_method = CASE WHEN kind = 'fixed' THEN 'pairing' ELSE 'password' END,
             display_name = username
         WHERE display_name = '';
         CREATE INDEX IF NOT EXISTS idx_auth_sessions_oidc_identity
             ON auth_sessions(identity_issuer, identity_subject)
             WHERE auth_method = 'oidc';",
    )?;
    Ok(())
}

fn migrate_v8_managed_registry(conn: &Connection) -> DatabaseResult<()> {
    conn.execute_batch(
        "ALTER TABLE routers ADD COLUMN management_state TEXT NOT NULL DEFAULT 'history_only'
             CHECK (management_state IN ('history_only', 'managed', 'deleted'));
         ALTER TABLE routers ADD COLUMN deleted_at_ms INTEGER;
         ALTER TABLE routers ADD COLUMN runtime_generation INTEGER NOT NULL DEFAULT 0
             CHECK (runtime_generation >= 0);
         ALTER TABLE routers ADD COLUMN display_name TEXT;
         DROP INDEX IF EXISTS idx_routers_hardware_identity;
         CREATE UNIQUE INDEX idx_routers_managed_hardware_identity
             ON routers(hardware_identity)
             WHERE management_state = 'managed' AND hardware_identity IS NOT NULL;
         CREATE TRIGGER routers_lifecycle_consistency_insert
             BEFORE INSERT ON routers
             WHEN (NEW.management_state = 'deleted' AND NEW.deleted_at_ms IS NULL)
               OR (NEW.management_state <> 'deleted' AND NEW.deleted_at_ms IS NOT NULL)
             BEGIN SELECT RAISE(ABORT, 'router management_state/deleted_at_ms mismatch'); END;
         CREATE TRIGGER routers_lifecycle_consistency_update
             BEFORE UPDATE OF management_state, deleted_at_ms ON routers
             WHEN (NEW.management_state = 'deleted' AND NEW.deleted_at_ms IS NULL)
               OR (NEW.management_state <> 'deleted' AND NEW.deleted_at_ms IS NOT NULL)
             BEGIN SELECT RAISE(ABORT, 'router management_state/deleted_at_ms mismatch'); END;
         CREATE TRIGGER routers_tombstone_permanent
             BEFORE UPDATE OF management_state ON routers
             WHEN OLD.management_state = 'deleted' AND NEW.management_state <> 'deleted'
             BEGIN SELECT RAISE(ABORT, 'deleted router tombstone is permanent'); END;
         CREATE TRIGGER routers_generation_monotonic
             BEFORE UPDATE OF runtime_generation ON routers
             WHEN NEW.runtime_generation < OLD.runtime_generation
             BEGIN SELECT RAISE(ABORT, 'runtime_generation cannot decrease'); END;
         CREATE TABLE managed_device_config (
             router_id INTEGER PRIMARY KEY,
            router_type TEXT NOT NULL CHECK (router_type = 'routeros'),
            host TEXT NOT NULL CHECK (length(trim(host)) <= 253),
            port INTEGER NOT NULL CHECK (port BETWEEN 1 AND 65535),
            scheme TEXT NOT NULL CHECK (scheme IN ('http', 'https')),
            username TEXT NOT NULL CHECK (length(username) <= 256),
            accept_invalid_certs INTEGER NOT NULL CHECK (accept_invalid_certs IN (0, 1)),
             poll_interval_secs INTEGER NOT NULL CHECK (poll_interval_secs > 0),
             onboarding_state TEXT NOT NULL DEFAULT 'pending'
                 CHECK (onboarding_state IN ('pending', 'complete')),
             revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
             CHECK ((onboarding_state = 'pending') OR
                    (length(trim(host)) > 0 AND length(username) > 0)),
             FOREIGN KEY(router_id) REFERENCES routers(id) ON DELETE CASCADE
         );
         CREATE TABLE managed_import_completion (
             id INTEGER PRIMARY KEY CHECK (id = 1),
             router_id INTEGER UNIQUE,
             no_device INTEGER NOT NULL CHECK (no_device IN (0, 1)),
             completed_at_ms INTEGER NOT NULL,
             CHECK ((no_device = 1 AND router_id IS NULL) OR
                    (no_device = 0 AND router_id IS NOT NULL)),
             FOREIGN KEY(router_id) REFERENCES routers(id)
         );",
    )?;
    Ok(())
}

fn migrate_v9_workspaces(conn: &Connection) -> DatabaseResult<()> {
    conn.execute_batch(
        "CREATE TABLE workspaces (
             id            INTEGER PRIMARY KEY AUTOINCREMENT,
             workspace_id  TEXT NOT NULL UNIQUE,
             name          TEXT NOT NULL
                 CHECK (length(trim(name)) BETWEEN 1 AND 64 AND name = trim(name)),
             description   TEXT CHECK (description IS NULL OR length(description) <= 500),
             revision      INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
             created_at_ms INTEGER NOT NULL,
             updated_at_ms INTEGER NOT NULL
         );
         CREATE UNIQUE INDEX idx_workspaces_name_nocase ON workspaces(name COLLATE NOCASE);

         CREATE TABLE workspace_defaults (
             id                INTEGER PRIMARY KEY CHECK (id = 1),
             workspace_id      INTEGER NOT NULL UNIQUE,
             designated_at_ms  INTEGER NOT NULL,
             FOREIGN KEY(workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
         );

         CREATE TABLE workspace_devices (
             router_id    INTEGER PRIMARY KEY,
             workspace_id INTEGER NOT NULL,
             added_at_ms  INTEGER NOT NULL,
             FOREIGN KEY(router_id) REFERENCES routers(id) ON DELETE RESTRICT,
             FOREIGN KEY(workspace_id) REFERENCES workspaces(id) ON DELETE RESTRICT
         );
         CREATE INDEX idx_workspace_devices_workspace
             ON workspace_devices(workspace_id, router_id);

         CREATE TRIGGER workspace_devices_managed_only_insert
         BEFORE INSERT ON workspace_devices
         WHEN NOT EXISTS (SELECT 1 FROM routers
                          WHERE id = NEW.router_id AND management_state = 'managed')
         BEGIN SELECT RAISE(ABORT, 'workspace membership requires a managed router'); END;

         CREATE TRIGGER workspace_devices_managed_only_update
         BEFORE UPDATE OF router_id, workspace_id ON workspace_devices
         WHEN NOT EXISTS (SELECT 1 FROM routers
                          WHERE id = NEW.router_id AND management_state = 'managed')
         BEGIN SELECT RAISE(ABORT, 'workspace membership requires a managed router'); END;

         CREATE TRIGGER workspace_devices_router_immutable_update
         BEFORE UPDATE OF router_id ON workspace_devices
         WHEN NEW.router_id <> OLD.router_id
         BEGIN SELECT RAISE(ABORT, 'workspace membership router is immutable'); END;

         CREATE TRIGGER workspace_devices_managed_delete
         BEFORE DELETE ON workspace_devices
         WHEN EXISTS (SELECT 1 FROM routers
                      WHERE id = OLD.router_id AND management_state = 'managed')
         BEGIN SELECT RAISE(ABORT, 'delete the managed device before its workspace membership'); END;",
    )?;

    let now_ms = migration_now_ms();
    let workspace_id = uuid::Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO workspaces(workspace_id, name, description, revision, created_at_ms,
                                updated_at_ms)
         VALUES(?1, 'Default', NULL, 0, ?2, ?2)",
        params![workspace_id, now_ms],
    )?;
    let internal_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO workspace_defaults(id, workspace_id, designated_at_ms)
         VALUES(1, ?1, ?2)",
        params![internal_id, now_ms],
    )?;
    conn.execute(
        "INSERT INTO workspace_devices(router_id, workspace_id, added_at_ms)
         SELECT id, ?1, ?2 FROM routers
         WHERE management_state = 'managed' AND deleted_at_ms IS NULL",
        params![internal_id, now_ms],
    )?;

    verify_v9_workspaces(conn)
}

fn verify_v9_workspaces(conn: &Connection) -> DatabaseResult<()> {
    let workspaces: i64 =
        conn.query_row("SELECT COUNT(*) FROM workspaces", [], |row| row.get(0))?;
    let defaults: i64 = conn.query_row(
        "SELECT COUNT(*) FROM workspace_defaults d
         JOIN workspaces w ON w.id = d.workspace_id
         WHERE d.id = 1",
        [],
        |row| row.get(0),
    )?;
    let managed: i64 = conn.query_row(
        "SELECT COUNT(*) FROM routers
         WHERE management_state = 'managed' AND deleted_at_ms IS NULL",
        [],
        |row| row.get(0),
    )?;
    let memberships: i64 = conn.query_row("SELECT COUNT(*) FROM workspace_devices", [], |row| {
        row.get(0)
    })?;
    let missing: i64 = conn.query_row(
        "SELECT COUNT(*) FROM routers r
         LEFT JOIN workspace_devices wd ON wd.router_id = r.id
         WHERE r.management_state = 'managed' AND r.deleted_at_ms IS NULL
           AND wd.router_id IS NULL",
        [],
        |row| row.get(0),
    )?;
    let invalid: i64 = conn.query_row(
        "SELECT COUNT(*) FROM workspace_devices wd
         JOIN routers r ON r.id = wd.router_id
         WHERE r.management_state <> 'managed' OR r.deleted_at_ms IS NOT NULL",
        [],
        |row| row.get(0),
    )?;
    if workspaces != 1 || defaults != 1 || missing != 0 || invalid != 0 || memberships != managed {
        return Err(DatabaseError::Verification(format!(
            "workspace backfill invariant failed: workspaces={workspaces}, defaults={defaults}, \
             managed={managed}, memberships={memberships}, missing={missing}, invalid={invalid}"
        )));
    }
    Ok(())
}

fn migrate_v10_network_topology(conn: &Connection) -> DatabaseResult<()> {
    conn.execute_batch(
        "ALTER TABLE router_interfaces ADD COLUMN retired_at_ms INTEGER;

         CREATE TABLE network_assets (
             id                 INTEGER PRIMARY KEY AUTOINCREMENT,
             asset_id           TEXT NOT NULL UNIQUE,
             router_id          INTEGER UNIQUE,
             workspace_id       INTEGER,
             kind               TEXT NOT NULL
                 CHECK (kind IN ('router','switch','access_point','server','host','unknown')),
             name               TEXT NOT NULL
                 CHECK (length(trim(name)) BETWEEN 1 AND 128 AND name = trim(name)),
             description        TEXT CHECK (description IS NULL OR length(description) <= 500),
             vendor             TEXT CHECK (vendor IS NULL OR length(vendor) <= 128),
             model              TEXT CHECK (model IS NULL OR length(model) <= 128),
             serial             TEXT CHECK (serial IS NULL OR length(serial) <= 128),
             management_address TEXT
                 CHECK (management_address IS NULL OR length(management_address) <= 253),
             revision           INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
             created_at_ms      INTEGER NOT NULL,
             updated_at_ms      INTEGER NOT NULL,
             CHECK ((router_id IS NULL) <> (workspace_id IS NULL)),
             CHECK (router_id IS NULL OR kind = 'router'),
             FOREIGN KEY(router_id) REFERENCES routers(id) ON DELETE RESTRICT,
             FOREIGN KEY(workspace_id) REFERENCES workspaces(id) ON DELETE RESTRICT
         );
         CREATE INDEX idx_network_assets_workspace ON network_assets(workspace_id);

         CREATE TRIGGER network_assets_managed_membership_insert
         BEFORE INSERT ON network_assets
         WHEN NEW.router_id IS NOT NULL
          AND NOT EXISTS (SELECT 1 FROM workspace_devices wd
                          WHERE wd.router_id = NEW.router_id)
         BEGIN SELECT RAISE(ABORT, 'managed asset requires workspace membership'); END;

         CREATE TRIGGER network_assets_router_immutable_update
         BEFORE UPDATE OF router_id ON network_assets
         WHEN NEW.router_id IS NOT OLD.router_id
         BEGIN SELECT RAISE(ABORT, 'asset device link is immutable'); END;

         CREATE TRIGGER network_assets_workspace_immutable_update
         BEFORE UPDATE OF workspace_id ON network_assets
         WHEN NEW.workspace_id IS NOT OLD.workspace_id
         BEGIN SELECT RAISE(ABORT, 'asset workspace is immutable'); END;

         CREATE TRIGGER network_assets_managed_delete
         BEFORE DELETE ON network_assets
         WHEN OLD.router_id IS NOT NULL
          AND EXISTS (SELECT 1 FROM routers
                      WHERE id = OLD.router_id AND management_state = 'managed')
         BEGIN SELECT RAISE(ABORT, 'managed asset is removed with its device'); END;

         CREATE TRIGGER workspace_devices_keep_assets
         BEFORE DELETE ON workspace_devices
         WHEN EXISTS (SELECT 1 FROM network_assets WHERE router_id = OLD.router_id)
         BEGIN SELECT RAISE(ABORT, 'delete the managed asset before its workspace membership'); END;

         CREATE TABLE asset_ports (
             id            INTEGER PRIMARY KEY AUTOINCREMENT,
             port_id       TEXT NOT NULL UNIQUE,
             asset_id      INTEGER NOT NULL,
             interface_id  INTEGER UNIQUE,
             label         TEXT NOT NULL
                 CHECK (length(label) BETWEEN 1 AND 128 AND label = trim(label)),
             medium        TEXT NOT NULL DEFAULT 'unknown'
                 CHECK (medium IN ('copper','fiber','wireless','virtual','unknown')),
             notes         TEXT CHECK (notes IS NULL OR length(notes) <= 500),
             revision      INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
             created_at_ms INTEGER NOT NULL,
             updated_at_ms INTEGER NOT NULL,
             FOREIGN KEY(asset_id) REFERENCES network_assets(id) ON DELETE CASCADE,
             FOREIGN KEY(interface_id) REFERENCES router_interfaces(id) ON DELETE CASCADE
         );
         CREATE INDEX idx_asset_ports_asset ON asset_ports(asset_id, id);

         CREATE TRIGGER asset_ports_interface_owner_insert
         BEFORE INSERT ON asset_ports
         WHEN NEW.interface_id IS NOT NULL
          AND NOT EXISTS (
              SELECT 1 FROM network_assets a
              JOIN router_interfaces i ON i.router_id = a.router_id
              WHERE a.id = NEW.asset_id AND i.id = NEW.interface_id)
         BEGIN SELECT RAISE(ABORT, 'port interface belongs to another asset'); END;

         CREATE TRIGGER asset_ports_interface_owner_update
         BEFORE UPDATE OF asset_id, interface_id ON asset_ports
         WHEN NEW.interface_id IS NOT NULL
          AND NOT EXISTS (
              SELECT 1 FROM network_assets a
              JOIN router_interfaces i ON i.router_id = a.router_id
              WHERE a.id = NEW.asset_id AND i.id = NEW.interface_id)
         BEGIN SELECT RAISE(ABORT, 'port interface belongs to another asset'); END;

         CREATE TRIGGER asset_ports_asset_immutable_update
         BEFORE UPDATE OF asset_id ON asset_ports
         WHEN NEW.asset_id <> OLD.asset_id
         BEGIN SELECT RAISE(ABORT, 'port asset is immutable'); END;

         CREATE TABLE topology_links (
             id               INTEGER PRIMARY KEY AUTOINCREMENT,
             link_id          TEXT NOT NULL UNIQUE,
             workspace_id     INTEGER NOT NULL,
             source_asset_id  INTEGER NOT NULL,
             target_asset_id  INTEGER NOT NULL,
             source_port_id   INTEGER,
             target_port_id   INTEGER,
             relation         TEXT NOT NULL
                 CHECK (relation IN ('physical','wireless','lag','vlan_trunk','tunnel',
                                     'logical','unknown')),
             layer            TEXT NOT NULL DEFAULT 'physical'
                 CHECK (layer IN ('physical','logical')),
             provenance       TEXT NOT NULL DEFAULT 'manual'
                 CHECK (provenance IN ('manual','observed','inferred')),
             confidence       REAL
                 CHECK (confidence IS NULL OR (confidence >= 0.0 AND confidence <= 1.0)),
             evidence         TEXT CHECK (evidence IS NULL OR length(evidence) <= 256),
             label            TEXT CHECK (label IS NULL OR length(label) <= 128),
             notes            TEXT CHECK (notes IS NULL OR length(notes) <= 500),
             first_seen_at_ms INTEGER,
             last_seen_at_ms  INTEGER,
             revision         INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
             created_at_ms    INTEGER NOT NULL,
             updated_at_ms    INTEGER NOT NULL,
             CHECK (source_asset_id <> target_asset_id),
             CHECK (provenance <> 'manual' OR
                    (confidence IS NULL AND evidence IS NULL
                     AND first_seen_at_ms IS NULL AND last_seen_at_ms IS NULL)),
             CHECK (provenance = 'manual' OR
                    (first_seen_at_ms IS NOT NULL AND last_seen_at_ms IS NOT NULL)),
             FOREIGN KEY(workspace_id) REFERENCES workspaces(id) ON DELETE RESTRICT,
             FOREIGN KEY(source_asset_id) REFERENCES network_assets(id) ON DELETE CASCADE,
             FOREIGN KEY(target_asset_id) REFERENCES network_assets(id) ON DELETE CASCADE,
             FOREIGN KEY(source_port_id) REFERENCES asset_ports(id) ON DELETE SET NULL,
             FOREIGN KEY(target_port_id) REFERENCES asset_ports(id) ON DELETE SET NULL
         );
         CREATE INDEX idx_topology_links_workspace ON topology_links(workspace_id, id);
         CREATE INDEX idx_topology_links_source_asset ON topology_links(source_asset_id);
         CREATE INDEX idx_topology_links_target_asset ON topology_links(target_asset_id);

         CREATE TRIGGER topology_links_endpoints_scope_insert
         BEFORE INSERT ON topology_links
         WHEN NOT EXISTS (
              SELECT 1 FROM network_assets a
              LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
              WHERE a.id = NEW.source_asset_id
                AND COALESCE(a.workspace_id, wd.workspace_id) = NEW.workspace_id)
           OR NOT EXISTS (
              SELECT 1 FROM network_assets a
              LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
              WHERE a.id = NEW.target_asset_id
                AND COALESCE(a.workspace_id, wd.workspace_id) = NEW.workspace_id)
         BEGIN SELECT RAISE(ABORT, 'topology link endpoints must belong to the link workspace'); END;

         CREATE TRIGGER topology_links_endpoints_scope_update
         BEFORE UPDATE OF workspace_id, source_asset_id, target_asset_id ON topology_links
         WHEN NOT EXISTS (
              SELECT 1 FROM network_assets a
              LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
              WHERE a.id = NEW.source_asset_id
                AND COALESCE(a.workspace_id, wd.workspace_id) = NEW.workspace_id)
           OR NOT EXISTS (
              SELECT 1 FROM network_assets a
              LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
              WHERE a.id = NEW.target_asset_id
                AND COALESCE(a.workspace_id, wd.workspace_id) = NEW.workspace_id)
         BEGIN SELECT RAISE(ABORT, 'topology link endpoints must belong to the link workspace'); END;

         CREATE TRIGGER topology_links_port_owner_insert
         BEFORE INSERT ON topology_links
         WHEN (NEW.source_port_id IS NOT NULL AND NOT EXISTS (
                   SELECT 1 FROM asset_ports
                   WHERE id = NEW.source_port_id AND asset_id = NEW.source_asset_id))
           OR (NEW.target_port_id IS NOT NULL AND NOT EXISTS (
                   SELECT 1 FROM asset_ports
                   WHERE id = NEW.target_port_id AND asset_id = NEW.target_asset_id))
         BEGIN SELECT RAISE(ABORT, 'link port does not belong to its endpoint asset'); END;

         CREATE TRIGGER topology_links_port_owner_update
         BEFORE UPDATE OF workspace_id, source_asset_id, target_asset_id,
                          source_port_id, target_port_id ON topology_links
         WHEN (NEW.source_port_id IS NOT NULL AND NOT EXISTS (
                   SELECT 1 FROM asset_ports
                   WHERE id = NEW.source_port_id AND asset_id = NEW.source_asset_id))
           OR (NEW.target_port_id IS NOT NULL AND NOT EXISTS (
                   SELECT 1 FROM asset_ports
                   WHERE id = NEW.target_port_id AND asset_id = NEW.target_asset_id))
         BEGIN SELECT RAISE(ABORT, 'link port does not belong to its endpoint asset'); END;

         CREATE TRIGGER workspace_devices_links_block_move
         BEFORE UPDATE OF workspace_id ON workspace_devices
         WHEN NEW.workspace_id <> OLD.workspace_id
          AND EXISTS (
              SELECT 1 FROM network_assets a
              WHERE a.router_id = OLD.router_id
                AND (EXISTS (SELECT 1 FROM topology_links l
                             WHERE l.source_asset_id = a.id)
                     OR EXISTS (SELECT 1 FROM topology_links l
                                WHERE l.target_asset_id = a.id)))
         BEGIN SELECT RAISE(ABORT, 'device asset has topology links'); END;

         CREATE TABLE topology_layouts (
             id            INTEGER PRIMARY KEY AUTOINCREMENT,
             layout_id     TEXT NOT NULL UNIQUE,
             workspace_id  INTEGER NOT NULL,
             view_key      TEXT NOT NULL DEFAULT 'default',
             revision      INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
             viewport_x    REAL NOT NULL DEFAULT 0
                 CHECK (viewport_x BETWEEN -10000000 AND 10000000),
             viewport_y    REAL NOT NULL DEFAULT 0
                 CHECK (viewport_y BETWEEN -10000000 AND 10000000),
             viewport_zoom REAL NOT NULL DEFAULT 1
                 CHECK (viewport_zoom >= 0.1 AND viewport_zoom <= 8.0),
             updated_at_ms INTEGER NOT NULL,
             UNIQUE(workspace_id, view_key),
             FOREIGN KEY(workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
         );

         CREATE TABLE topology_layout_nodes (
             layout_id INTEGER NOT NULL,
             asset_id  INTEGER NOT NULL,
             x         REAL NOT NULL CHECK (x BETWEEN -10000000 AND 10000000),
             y         REAL NOT NULL CHECK (y BETWEEN -10000000 AND 10000000),
             PRIMARY KEY(layout_id, asset_id),
             FOREIGN KEY(layout_id) REFERENCES topology_layouts(id) ON DELETE CASCADE,
             FOREIGN KEY(asset_id) REFERENCES network_assets(id) ON DELETE CASCADE
         ) WITHOUT ROWID;
         CREATE INDEX idx_topology_layout_nodes_asset
             ON topology_layout_nodes(asset_id);

         CREATE TRIGGER topology_layout_nodes_scope_insert
         BEFORE INSERT ON topology_layout_nodes
         WHEN NOT EXISTS (
              SELECT 1 FROM topology_layouts l
              JOIN network_assets a ON a.id = NEW.asset_id
              LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
              WHERE l.id = NEW.layout_id
                AND COALESCE(a.workspace_id, wd.workspace_id) = l.workspace_id)
         BEGIN SELECT RAISE(ABORT, 'layout node asset is not in the layout workspace'); END;

         CREATE TRIGGER topology_layout_nodes_scope_update
         BEFORE UPDATE OF layout_id, asset_id ON topology_layout_nodes
         WHEN NOT EXISTS (
              SELECT 1 FROM topology_layouts l
              JOIN network_assets a ON a.id = NEW.asset_id
              LEFT JOIN workspace_devices wd ON wd.router_id = a.router_id
              WHERE l.id = NEW.layout_id
                AND COALESCE(a.workspace_id, wd.workspace_id) = l.workspace_id)
         BEGIN SELECT RAISE(ABORT, 'layout node asset is not in the layout workspace'); END;

         CREATE TRIGGER topology_layouts_workspace_immutable_update
         BEFORE UPDATE OF workspace_id ON topology_layouts
         WHEN NEW.workspace_id <> OLD.workspace_id
         BEGIN SELECT RAISE(ABORT, 'topology layout workspace is immutable'); END;",
    )?;

    let now_ms = migration_now_ms();
    let managed_routers: Vec<(i64, String, Option<String>, String)> = {
        let mut statement = conn.prepare(
            "SELECT id, internal_uuid, display_name, fallback_target FROM routers
             WHERE management_state = 'managed' AND deleted_at_ms IS NULL
             ORDER BY id",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };

    {
        let mut insert_asset = conn.prepare(
            "INSERT INTO network_assets(
                 asset_id, router_id, workspace_id, kind, name, description, vendor, model,
                 serial, management_address, revision, created_at_ms, updated_at_ms
             ) VALUES(?1, ?2, NULL, 'router', ?3, NULL, NULL, NULL, NULL, NULL, 0, ?4, ?4)",
        )?;
        for (router_id, internal_uuid, display_name, fallback_target) in &managed_routers {
            let name =
                normalize_asset_name(display_name.as_deref(), fallback_target, internal_uuid);
            insert_asset.execute(params![
                uuid::Uuid::new_v4().to_string(),
                router_id,
                name,
                now_ms
            ])?;
        }
    }

    {
        let workspace_ids: Vec<i64> = {
            let mut statement = conn.prepare("SELECT id FROM workspaces ORDER BY id")?;
            let rows = statement
                .query_map([], |row| row.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        let mut insert_layout = conn.prepare(
            "INSERT INTO topology_layouts(
                 layout_id, workspace_id, view_key, revision, viewport_x, viewport_y,
                 viewport_zoom, updated_at_ms
             ) VALUES(?1, ?2, 'default', 0, 0, 0, 1, ?3)",
        )?;
        for workspace_id in workspace_ids {
            insert_layout.execute(params![
                uuid::Uuid::new_v4().to_string(),
                workspace_id,
                now_ms
            ])?;
        }
    }

    {
        let ports: Vec<(i64, i64, String, String)> = {
            let mut statement = conn.prepare(
                "SELECT a.id, i.id, i.name, i.interface_key
                 FROM router_interfaces i
                 JOIN network_assets a ON a.router_id = i.router_id
                 WHERE i.interface_key <> '__aggregate__'
                 ORDER BY i.id",
            )?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        let mut insert_port = conn.prepare(
            "INSERT INTO asset_ports(
                 port_id, asset_id, interface_id, label, medium, notes, revision,
                 created_at_ms, updated_at_ms
             ) VALUES(?1, ?2, ?3, ?4, 'unknown', NULL, 0, ?5, ?5)",
        )?;
        for (asset_id, interface_id, name, interface_key) in ports {
            let label = normalize_observed_port_label(&name, &interface_key);
            insert_port.execute(params![
                uuid::Uuid::new_v4().to_string(),
                asset_id,
                interface_id,
                label,
                now_ms
            ])?;
        }
    }

    verify_v10_topology(conn)
}

fn verify_v10_topology(conn: &Connection) -> DatabaseResult<()> {
    let managed: i64 = conn.query_row(
        "SELECT COUNT(*) FROM routers
         WHERE management_state = 'managed' AND deleted_at_ms IS NULL",
        [],
        |row| row.get(0),
    )?;
    let managed_assets: i64 = conn.query_row(
        "SELECT COUNT(*) FROM network_assets WHERE router_id IS NOT NULL",
        [],
        |row| row.get(0),
    )?;
    let missing_assets: i64 = conn.query_row(
        "SELECT COUNT(*) FROM routers r
         LEFT JOIN network_assets a ON a.router_id = r.id
         WHERE r.management_state = 'managed' AND r.deleted_at_ms IS NULL
           AND a.id IS NULL",
        [],
        |row| row.get(0),
    )?;
    let foreign_assets: i64 = conn.query_row(
        "SELECT COUNT(*) FROM network_assets a
         JOIN routers r ON r.id = a.router_id
         WHERE a.router_id IS NOT NULL
           AND (r.management_state <> 'managed' OR r.deleted_at_ms IS NOT NULL)",
        [],
        |row| row.get(0),
    )?;
    let invalid_assets: i64 = conn.query_row(
        "SELECT COUNT(*) FROM network_assets
         WHERE (router_id IS NULL) = (workspace_id IS NULL)
            OR (router_id IS NOT NULL AND kind <> 'router')",
        [],
        |row| row.get(0),
    )?;
    let missing_memberships: i64 = conn.query_row(
        "SELECT COUNT(*) FROM routers r
         LEFT JOIN workspace_devices wd ON wd.router_id = r.id
         WHERE r.management_state = 'managed' AND r.deleted_at_ms IS NULL
           AND wd.router_id IS NULL",
        [],
        |row| row.get(0),
    )?;
    let expected_ports: i64 = conn.query_row(
        "SELECT COUNT(*) FROM router_interfaces i
         JOIN network_assets a ON a.router_id = i.router_id
         WHERE i.interface_key <> '__aggregate__'",
        [],
        |row| row.get(0),
    )?;
    let ports: i64 = conn.query_row("SELECT COUNT(*) FROM asset_ports", [], |row| row.get(0))?;
    let missing_ports: i64 = conn.query_row(
        "SELECT COUNT(*) FROM router_interfaces i
         JOIN network_assets a ON a.router_id = i.router_id
         LEFT JOIN asset_ports p ON p.interface_id = i.id
         WHERE i.interface_key <> '__aggregate__' AND p.id IS NULL",
        [],
        |row| row.get(0),
    )?;
    let invalid_ports: i64 = conn.query_row(
        "SELECT COUNT(*) FROM asset_ports p
         LEFT JOIN router_interfaces i ON i.id = p.interface_id
         WHERE p.interface_id IS NOT NULL
           AND (i.id IS NULL
                OR i.interface_key = '__aggregate__'
                OR i.router_id IS NULL
                OR NOT EXISTS (
                    SELECT 1 FROM network_assets a
                    WHERE a.id = p.asset_id AND a.router_id = i.router_id))",
        [],
        |row| row.get(0),
    )?;
    let workspaces: i64 =
        conn.query_row("SELECT COUNT(*) FROM workspaces", [], |row| row.get(0))?;
    let default_layouts: i64 = conn.query_row(
        "SELECT COUNT(*) FROM topology_layouts WHERE view_key = 'default'",
        [],
        |row| row.get(0),
    )?;
    let missing_layouts: i64 = conn.query_row(
        "SELECT COUNT(*) FROM workspaces w
         LEFT JOIN topology_layouts l ON l.workspace_id = w.id AND l.view_key = 'default'
         WHERE l.id IS NULL",
        [],
        |row| row.get(0),
    )?;
    if managed != managed_assets
        || missing_assets != 0
        || foreign_assets != 0
        || invalid_assets != 0
        || missing_memberships != 0
        || expected_ports != ports
        || missing_ports != 0
        || invalid_ports != 0
        || default_layouts != workspaces
        || missing_layouts != 0
    {
        return Err(DatabaseError::Verification(format!(
            "topology backfill invariant failed: managed={managed}, \
             managed_assets={managed_assets}, missing_assets={missing_assets}, \
             foreign_assets={foreign_assets}, invalid_assets={invalid_assets}, \
             missing_memberships={missing_memberships}, expected_ports={expected_ports}, \
             ports={ports}, missing_ports={missing_ports}, invalid_ports={invalid_ports}, \
             workspaces={workspaces}, default_layouts={default_layouts}, \
             missing_layouts={missing_layouts}"
        )));
    }
    Ok(())
}

fn migration_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}

fn migrate_v4_exact_traffic(conn: &Connection, legacy: LegacyCounts) -> DatabaseResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS routers (
             id                INTEGER PRIMARY KEY AUTOINCREMENT,
             internal_uuid     TEXT NOT NULL UNIQUE,
             hardware_identity TEXT,
             fallback_target   TEXT NOT NULL,
             identity_source   TEXT NOT NULL DEFAULT 'fallback'
                 CHECK (identity_source IN ('hardware', 'fallback', 'legacy')),
             first_seen_at_ms  INTEGER NOT NULL,
             last_seen_at_ms   INTEGER NOT NULL
         );
         CREATE UNIQUE INDEX IF NOT EXISTS idx_routers_hardware_identity
             ON routers(hardware_identity) WHERE hardware_identity IS NOT NULL;
         CREATE INDEX IF NOT EXISTS idx_routers_fallback_target
             ON routers(fallback_target, hardware_identity);

         CREATE TABLE IF NOT EXISTS router_interfaces (
             id                INTEGER PRIMARY KEY AUTOINCREMENT,
             router_id         INTEGER NOT NULL,
             interface_key     TEXT NOT NULL,
             name              TEXT NOT NULL,
             kind              TEXT NOT NULL DEFAULT 'unknown',
             hardware_id       TEXT,
             first_seen_at_ms  INTEGER NOT NULL,
             last_seen_at_ms   INTEGER NOT NULL,
             UNIQUE(router_id, interface_key),
             FOREIGN KEY(router_id) REFERENCES routers(id) ON DELETE CASCADE
         );

         CREATE TABLE IF NOT EXISTS traffic_samples (
             id             INTEGER PRIMARY KEY AUTOINCREMENT,
             router_id      INTEGER NOT NULL,
             interface_id   INTEGER NOT NULL,
             started_at_ms  INTEGER NOT NULL,
             ended_at_ms    INTEGER NOT NULL,
             duration_ms    INTEGER NOT NULL CHECK (duration_ms > 0),
             download_bytes INTEGER NOT NULL CHECK (download_bytes >= 0),
             upload_bytes   INTEGER NOT NULL CHECK (upload_bytes >= 0),
             download_bps   REAL NOT NULL CHECK (download_bps >= 0),
             upload_bps     REAL NOT NULL CHECK (upload_bps >= 0),
             quality        TEXT NOT NULL CHECK (quality IN ('exact', 'estimated')),
             source         TEXT NOT NULL,
             created_at_ms  INTEGER NOT NULL,
             UNIQUE(router_id, interface_id, ended_at_ms, source),
             CHECK (ended_at_ms > started_at_ms),
             FOREIGN KEY(router_id) REFERENCES routers(id) ON DELETE CASCADE,
             FOREIGN KEY(interface_id) REFERENCES router_interfaces(id) ON DELETE CASCADE
         );
         CREATE INDEX IF NOT EXISTS idx_traffic_samples_range
             ON traffic_samples(router_id, interface_id, ended_at_ms);

         CREATE TABLE IF NOT EXISTS traffic_rollups (
             id                       INTEGER PRIMARY KEY AUTOINCREMENT,
             router_id                INTEGER NOT NULL,
             interface_id             INTEGER NOT NULL,
             bucket_start_ms          INTEGER NOT NULL,
             bucket_end_ms            INTEGER NOT NULL,
             bucket_size_ms           INTEGER NOT NULL CHECK (bucket_size_ms > 0),
             exact_download_bytes     INTEGER NOT NULL DEFAULT 0 CHECK (exact_download_bytes >= 0),
             exact_upload_bytes       INTEGER NOT NULL DEFAULT 0 CHECK (exact_upload_bytes >= 0),
             estimated_download_bytes INTEGER NOT NULL DEFAULT 0 CHECK (estimated_download_bytes >= 0),
             estimated_upload_bytes   INTEGER NOT NULL DEFAULT 0 CHECK (estimated_upload_bytes >= 0),
             exact_duration_ms        INTEGER NOT NULL DEFAULT 0 CHECK (exact_duration_ms >= 0),
             estimated_duration_ms    INTEGER NOT NULL DEFAULT 0 CHECK (estimated_duration_ms >= 0),
             sample_count             INTEGER NOT NULL CHECK (sample_count > 0),
             download_avg_bps         REAL NOT NULL DEFAULT 0 CHECK (download_avg_bps >= 0),
             upload_avg_bps           REAL NOT NULL DEFAULT 0 CHECK (upload_avg_bps >= 0),
             source                   TEXT NOT NULL,
             created_at_ms            INTEGER NOT NULL,
             UNIQUE(router_id, interface_id, bucket_size_ms, bucket_start_ms, source),
             CHECK (bucket_end_ms > bucket_start_ms),
             FOREIGN KEY(router_id) REFERENCES routers(id) ON DELETE CASCADE,
             FOREIGN KEY(interface_id) REFERENCES router_interfaces(id) ON DELETE CASCADE
         );
         CREATE INDEX IF NOT EXISTS idx_traffic_rollups_range
             ON traffic_rollups(router_id, interface_id, bucket_size_ms, bucket_start_ms);

         CREATE TABLE IF NOT EXISTS counter_checkpoints (
             router_id       INTEGER NOT NULL,
             interface_id    INTEGER NOT NULL,
             rx_counter      TEXT NOT NULL,
             tx_counter      TEXT NOT NULL,
             observed_at_ms  INTEGER NOT NULL,
             reboot_marker   TEXT,
             PRIMARY KEY(router_id, interface_id),
             FOREIGN KEY(router_id) REFERENCES routers(id) ON DELETE CASCADE,
             FOREIGN KEY(interface_id) REFERENCES router_interfaces(id) ON DELETE CASCADE
         );

         CREATE TABLE IF NOT EXISTS traffic_gaps (
             id             INTEGER PRIMARY KEY AUTOINCREMENT,
             router_id      INTEGER NOT NULL,
             interface_id   INTEGER,
             started_at_ms  INTEGER NOT NULL,
             ended_at_ms    INTEGER NOT NULL,
             reason         TEXT NOT NULL,
             details        TEXT,
             created_at_ms  INTEGER NOT NULL,
             UNIQUE(router_id, interface_id, started_at_ms, ended_at_ms, reason),
             CHECK (ended_at_ms > started_at_ms),
             FOREIGN KEY(router_id) REFERENCES routers(id) ON DELETE CASCADE,
             FOREIGN KEY(interface_id) REFERENCES router_interfaces(id) ON DELETE CASCADE
         );
         CREATE INDEX IF NOT EXISTS idx_traffic_gaps_range
             ON traffic_gaps(router_id, interface_id, started_at_ms, ended_at_ms);",
    )?;

    if legacy.traffic_points == 0 && legacy.traffic_1m == 0 {
        return Ok(());
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    let legacy_uuid = "routerview-legacy-unidentified";
    conn.execute(
        "INSERT OR IGNORE INTO routers(
             internal_uuid, hardware_identity, fallback_target, identity_source,
             first_seen_at_ms, last_seen_at_ms
         ) VALUES (?1, NULL, 'legacy://unidentified', 'legacy', ?2, ?2)",
        params![legacy_uuid, now_ms],
    )?;
    let router_id: i64 = conn.query_row(
        "SELECT id FROM routers WHERE internal_uuid = ?1",
        params![legacy_uuid],
        |row| row.get(0),
    )?;

    conn.execute(
        "INSERT OR IGNORE INTO router_interfaces(
             router_id, interface_key, name, kind, first_seen_at_ms, last_seen_at_ms
         )
         SELECT ?1,
                CASE WHEN wan_name = '' THEN '__aggregate__' ELSE 'legacy:' || wan_name END,
                CASE WHEN wan_name = '' THEN 'Aggregate' ELSE wan_name END,
                CASE WHEN wan_name = '' THEN 'aggregate' ELSE 'wan' END,
                ?2, ?2
         FROM (
             SELECT DISTINCT COALESCE(wan_name, '') AS wan_name FROM traffic_points
             UNION
             SELECT DISTINCT COALESCE(wan_name, '') AS wan_name FROM traffic_1m
         )",
        params![router_id, now_ms],
    )?;

    conn.execute(
        "WITH ordered_points AS (
             SELECT points.*,
                    LAG(points.ts) OVER (
                        PARTITION BY COALESCE(points.wan_name, '') ORDER BY points.ts
                    ) AS previous_ts
             FROM traffic_points AS points
         ), measured_points AS (
             SELECT ordered_points.*,
                    MIN(60000, MAX(1, ts - COALESCE(previous_ts, ts - 5000))) AS measured_ms
             FROM ordered_points
         )
         INSERT OR IGNORE INTO traffic_samples(
             router_id, interface_id, started_at_ms, ended_at_ms, duration_ms,
             download_bytes, upload_bytes, download_bps, upload_bps,
             quality, source, created_at_ms
         )
         SELECT ?1, interface.id, points.ts - points.measured_ms, points.ts, points.measured_ms,
                CAST(MAX(0, ROUND(points.download_bps * points.measured_ms / 8000.0)) AS INTEGER),
                CAST(MAX(0, ROUND(points.upload_bps * points.measured_ms / 8000.0)) AS INTEGER),
                MAX(0, points.download_bps), MAX(0, points.upload_bps),
                'estimated', 'legacy-traffic_points', ?2
         FROM measured_points AS points
         JOIN router_interfaces AS interface
           ON interface.router_id = ?1
          AND interface.interface_key = CASE
                WHEN COALESCE(points.wan_name, '') = '' THEN '__aggregate__'
                ELSE 'legacy:' || points.wan_name
              END",
        params![router_id, now_ms],
    )?;

    conn.execute(
        "INSERT OR IGNORE INTO traffic_rollups(
             router_id, interface_id, bucket_start_ms, bucket_end_ms, bucket_size_ms,
             exact_download_bytes, exact_upload_bytes,
             estimated_download_bytes, estimated_upload_bytes,
             exact_duration_ms, estimated_duration_ms, sample_count,
             download_avg_bps, upload_avg_bps, source, created_at_ms
         )
         SELECT ?1, interface.id, minute.bucket, minute.bucket + 60000, 60000,
                0, 0,
                CAST(MAX(0, ROUND(minute.download_avg * 60.0 / 8.0)) AS INTEGER),
                CAST(MAX(0, ROUND(minute.upload_avg * 60.0 / 8.0)) AS INTEGER),
                0, 60000, 1,
                MAX(0, minute.download_avg), MAX(0, minute.upload_avg),
                'legacy-traffic_1m', ?2
         FROM traffic_1m AS minute
         JOIN router_interfaces AS interface
           ON interface.router_id = ?1
          AND interface.interface_key = CASE
                WHEN COALESCE(minute.wan_name, '') = '' THEN '__aggregate__'
                ELSE 'legacy:' || minute.wan_name
              END
         WHERE NOT EXISTS (
             SELECT 1
             FROM traffic_samples AS sample
             WHERE sample.router_id = ?1
               AND sample.interface_id = interface.id
               AND sample.source = 'legacy-traffic_points'
               AND sample.ended_at_ms > minute.bucket
               AND sample.started_at_ms < minute.bucket + 60000
         )",
        params![router_id, now_ms],
    )?;

    let imported_points: u64 = conn.query_row(
        "SELECT COUNT(*) FROM traffic_samples WHERE source = 'legacy-traffic_points'",
        [],
        |row| row.get(0),
    )?;
    let imported_rollups: u64 = conn.query_row(
        "SELECT COUNT(*) FROM traffic_rollups WHERE source = 'legacy-traffic_1m'",
        [],
        |row| row.get(0),
    )?;
    let expected_rollups: u64 = conn.query_row(
        "SELECT COUNT(*)
         FROM traffic_1m AS minute
         JOIN router_interfaces AS interface
           ON interface.router_id = ?1
          AND interface.interface_key = CASE
                WHEN COALESCE(minute.wan_name, '') = '' THEN '__aggregate__'
                ELSE 'legacy:' || minute.wan_name
              END
         WHERE NOT EXISTS (
             SELECT 1
             FROM traffic_samples AS sample
             WHERE sample.router_id = ?1
               AND sample.interface_id = interface.id
               AND sample.source = 'legacy-traffic_points'
               AND sample.ended_at_ms > minute.bucket
               AND sample.started_at_ms < minute.bucket + 60000
         )",
        params![router_id],
        |row| row.get(0),
    )?;
    if imported_points != legacy.traffic_points || imported_rollups != expected_rollups {
        return Err(DatabaseError::Verification(format!(
            "legacy import count mismatch: expected points={}, eligible rollups={expected_rollups}; imported points={imported_points}, rollups={imported_rollups}",
            legacy.traffic_points,
        )));
    }
    Ok(())
}

fn migrate_v5_rollup_cutoff_index(conn: &Connection) -> DatabaseResult<()> {
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_traffic_samples_rollup_cutoff
             ON traffic_samples(started_at_ms, id);",
    )?;
    Ok(())
}

fn migrate_v6_retention_cutoff_indexes(conn: &Connection) -> DatabaseResult<()> {
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_traffic_samples_retention
             ON traffic_samples(ended_at_ms, id);
         CREATE INDEX IF NOT EXISTS idx_traffic_rollups_retention
             ON traffic_rollups(bucket_end_ms, id);
         CREATE INDEX IF NOT EXISTS idx_traffic_gaps_retention
             ON traffic_gaps(ended_at_ms, id);",
    )?;
    Ok(())
}

fn record_migration(
    conn: &Connection,
    version: i64,
    name: &str,
    source_version: i64,
    backup: Option<&BackupArtifact>,
    legacy: LegacyCounts,
) -> DatabaseResult<()> {
    conn.execute(
        "INSERT INTO database_migrations(
             version, name, source_version, backup_path, backup_sha256,
             legacy_points_count, legacy_rollups_count
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(version) DO NOTHING",
        params![
            version,
            name,
            source_version,
            backup.map(|item| item.path.to_string_lossy().into_owned()),
            backup.map(|item| item.sha256.as_str()),
            legacy.traffic_points,
            legacy.traffic_1m,
        ],
    )?;
    Ok(())
}

#[derive(Debug, Clone, Copy)]
enum LegacyTable {
    Points,
    MinuteRollups,
}

impl LegacyTable {
    fn name(self) -> &'static str {
        match self {
            Self::Points => "traffic_points",
            Self::MinuteRollups => "traffic_1m",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Points => "ts",
            Self::MinuteRollups => "bucket",
        }
    }

    fn create_sql(self) -> &'static str {
        match self {
            Self::Points => {
                "CREATE TABLE traffic_points (
                     ts           INTEGER NOT NULL,
                     download_bps REAL NOT NULL,
                     upload_bps   REAL NOT NULL,
                     wan_name     TEXT NOT NULL DEFAULT '',
                     PRIMARY KEY (ts, wan_name)
                 )"
            }
            Self::MinuteRollups => {
                "CREATE TABLE traffic_1m (
                     bucket       INTEGER NOT NULL,
                     download_avg REAL NOT NULL,
                     upload_avg   REAL NOT NULL,
                     wan_name     TEXT NOT NULL DEFAULT '',
                     PRIMARY KEY (bucket, wan_name)
                 )"
            }
        }
    }

    fn rate_columns(self) -> (&'static str, &'static str) {
        match self {
            Self::Points => ("download_bps", "upload_bps"),
            Self::MinuteRollups => ("download_avg", "upload_avg"),
        }
    }
}

fn normalize_legacy_table(conn: &Connection, table: LegacyTable) -> DatabaseResult<()> {
    let name = table.name();
    if !table_exists(conn, name)? {
        conn.execute_batch(table.create_sql())?;
        return Ok(());
    }

    let has_wan_name = conn
        .prepare(&format!(
            "SELECT 1 FROM pragma_table_info('{name}') WHERE name = 'wan_name'"
        ))?
        .exists([])?;
    let wan_in_primary_key = conn
        .prepare(&format!(
            "SELECT 1 FROM pragma_table_info('{name}') WHERE name = 'wan_name' AND pk > 0"
        ))?
        .exists([])?;
    let wan_not_null = conn
        .prepare(&format!(
            "SELECT 1 FROM pragma_table_info('{name}') WHERE name = 'wan_name' AND \"notnull\" = 1"
        ))?
        .exists([])?;
    if has_wan_name && wan_in_primary_key && wan_not_null {
        return Ok(());
    }

    let temporary = format!("__routerview_{name}_v1");
    if table_exists(conn, &temporary)? {
        return Err(DatabaseError::Verification(format!(
            "temporary migration table {temporary} already exists"
        )));
    }
    let before = table_count_if_present(conn, name)?;
    conn.execute_batch(&format!("ALTER TABLE {name} RENAME TO {temporary};"))?;
    conn.execute_batch(table.create_sql())?;

    let key = table.key();
    let (download, upload) = table.rate_columns();
    let wan_expression = if has_wan_name {
        "COALESCE(wan_name, '')"
    } else {
        "''"
    };
    conn.execute_batch(&format!(
        "INSERT INTO {name}({key}, {download}, {upload}, wan_name)
         SELECT {key}, {download}, {upload}, {wan_expression} FROM {temporary};"
    ))?;
    let after = table_count_if_present(conn, name)?;
    if before != after {
        return Err(DatabaseError::Verification(format!(
            "{name} row count changed while normalizing primary key: {before} -> {after}"
        )));
    }
    conn.execute_batch(&format!("DROP TABLE {temporary};"))?;
    Ok(())
}

fn table_exists(conn: &Connection, table: &str) -> DatabaseResult<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1",
            params![table],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn table_count_if_present(conn: &Connection, table: &str) -> DatabaseResult<u64> {
    if !table_exists(conn, table)? {
        return Ok(0);
    }
    let sql = match table {
        "traffic_points" => "SELECT COUNT(*) FROM traffic_points",
        "traffic_1m" => "SELECT COUNT(*) FROM traffic_1m",
        _ => {
            return Err(DatabaseError::Verification(format!(
                "unsupported legacy table {table}"
            )))
        }
    };
    Ok(conn.query_row(sql, [], |row| row.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v7_migration_preserves_sessions_and_pairings_and_backfills_metadata() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE auth_sessions (
                 id TEXT PRIMARY KEY,
                 token_hash BLOB NOT NULL UNIQUE,
                 csrf_hash BLOB NOT NULL,
                 username TEXT NOT NULL,
                 role TEXT NOT NULL CHECK (role IN ('viewer', 'admin')),
                 kind TEXT NOT NULL CHECK (kind IN ('standard', 'fixed')),
                 label TEXT,
                 created_at INTEGER NOT NULL,
                 last_seen_at INTEGER NOT NULL,
                 idle_expires_at INTEGER,
                 absolute_expires_at INTEGER NOT NULL,
                 revoked_at INTEGER
             );
             CREATE TABLE pairing_codes (
                 id TEXT PRIMARY KEY,
                 code_hash BLOB NOT NULL UNIQUE,
                 role TEXT NOT NULL CHECK (role IN ('viewer', 'admin')),
                 label TEXT NOT NULL,
                 created_by_session_id TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 expires_at INTEGER NOT NULL,
                 used_at INTEGER,
                 FOREIGN KEY(created_by_session_id) REFERENCES auth_sessions(id)
             );
             INSERT INTO auth_sessions VALUES
                 ('browser', X'01', X'02', 'local-admin', 'admin', 'standard', NULL,
                  100, 100, 1000, 2000, NULL),
                 ('device', X'03', X'04', 'local-admin', 'viewer', 'fixed', 'wall',
                  101, 101, NULL, 3000, NULL);
             INSERT INTO pairing_codes VALUES
                 ('pairing', X'05', 'viewer', 'tablet', 'browser', 100, 500, NULL);
             PRAGMA user_version = 6;",
        )
        .unwrap();

        migrate_v4_exact_traffic(&conn, LegacyCounts::default()).unwrap();
        apply_migrations(&mut conn, 6, None).unwrap();

        assert_eq!(user_version(&conn).unwrap(), CURRENT_SCHEMA_VERSION);
        let sessions = conn
            .prepare(
                "SELECT id, auth_method, display_name, provider_name, identity_issuer,
                        identity_subject, oidc_policy_fingerprint
                 FROM auth_sessions ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<Vec<u8>>>(6)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            sessions,
            vec![
                (
                    "browser".into(),
                    "password".into(),
                    "local-admin".into(),
                    None,
                    None,
                    None,
                    None,
                ),
                (
                    "device".into(),
                    "pairing".into(),
                    "local-admin".into(),
                    None,
                    None,
                    None,
                    None,
                ),
            ]
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM pairing_codes", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row(
                "SELECT name FROM database_migrations WHERE version = 7",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
            "oidc_session_identity"
        );
    }

    #[test]
    fn v7_backfill_failure_rolls_back_added_columns_and_version() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE database_migrations (
                 version                 INTEGER PRIMARY KEY,
                 name                    TEXT NOT NULL,
                 source_version          INTEGER NOT NULL,
                 applied_at              INTEGER NOT NULL DEFAULT (unixepoch()),
                 backup_path             TEXT,
                 backup_sha256           TEXT,
                 legacy_points_count     INTEGER NOT NULL,
                 legacy_rollups_count    INTEGER NOT NULL
             );
             CREATE TABLE auth_sessions (
                 id TEXT PRIMARY KEY,
                 token_hash BLOB NOT NULL UNIQUE,
                 csrf_hash BLOB NOT NULL,
                 username TEXT NOT NULL,
                 role TEXT NOT NULL CHECK (role IN ('viewer', 'admin')),
                 kind TEXT NOT NULL CHECK (kind IN ('standard', 'fixed')),
                 label TEXT,
                 created_at INTEGER NOT NULL,
                 last_seen_at INTEGER NOT NULL,
                 idle_expires_at INTEGER,
                 absolute_expires_at INTEGER NOT NULL,
                 revoked_at INTEGER
             );
             INSERT INTO auth_sessions VALUES
                 ('browser', X'01', X'02', 'local-admin', 'admin', 'standard', NULL,
                  100, 100, 1000, 2000, NULL);
             CREATE TRIGGER fail_v7_backfill
             BEFORE UPDATE ON auth_sessions
             BEGIN
                 SELECT RAISE(ABORT, 'forced v7 backfill failure');
             END;
             PRAGMA user_version = 6;",
        )
        .unwrap();

        let error = apply_migrations(&mut conn, 6, None).unwrap_err();
        assert!(error.to_string().contains("forced v7 backfill failure"));
        assert_eq!(user_version(&conn).unwrap(), 6);
        for column in [
            "auth_method",
            "display_name",
            "provider_name",
            "identity_issuer",
            "identity_subject",
            "oidc_policy_fingerprint",
        ] {
            assert!(!conn
                .prepare("SELECT 1 FROM pragma_table_info('auth_sessions') WHERE name = ?1")
                .unwrap()
                .exists([column])
                .unwrap());
        }
        assert_eq!(
            conn.query_row(
                "SELECT username, kind FROM auth_sessions WHERE id = 'browser'",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .unwrap(),
            ("local-admin".into(), "standard".into())
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM database_migrations WHERE version = 7",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            0
        );
    }

    #[test]
    fn v8_managed_router_invariants_and_partial_hardware_uniqueness() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        migrate_v4_exact_traffic(&conn, LegacyCounts::default()).unwrap();
        migrate_v8_managed_registry(&conn).unwrap();
        conn.execute(
            "INSERT INTO routers(internal_uuid, hardware_identity, fallback_target,
                identity_source, first_seen_at_ms, last_seen_at_ms)
             VALUES ('history', 'same-mac', 'old-target', 'hardware', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO routers(internal_uuid, hardware_identity, fallback_target,
                identity_source, first_seen_at_ms, last_seen_at_ms)
             VALUES ('managed-a', 'same-mac', 'target-a', 'hardware', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE routers SET management_state='managed' WHERE internal_uuid='managed-a'",
            [],
        )
        .unwrap();
        assert!(conn
            .execute(
                "UPDATE routers SET management_state='managed' WHERE internal_uuid='history'",
                [],
            )
            .is_err());
        conn.execute(
            "UPDATE routers SET management_state='deleted', deleted_at_ms=10
             WHERE internal_uuid='managed-a'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE routers SET management_state='managed', deleted_at_ms=NULL WHERE internal_uuid='history'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO routers(internal_uuid, hardware_identity, fallback_target,
                identity_source, first_seen_at_ms, last_seen_at_ms)
             VALUES ('managed-b', 'other-mac', 'target-b', 'hardware', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE routers SET runtime_generation=4 WHERE internal_uuid='managed-b'",
            [],
        )
        .unwrap();
        assert!(conn
            .execute(
                "UPDATE routers SET runtime_generation=3 WHERE internal_uuid='managed-b'",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "UPDATE routers SET management_state='deleted' WHERE internal_uuid='managed-b'",
                [],
            )
            .is_err());
        conn.execute(
            "UPDATE routers SET management_state='deleted', deleted_at_ms=10 WHERE internal_uuid='managed-b'",
            [],
        ).unwrap();
        assert!(conn.execute(
            "UPDATE routers SET management_state='managed', deleted_at_ms=NULL WHERE internal_uuid='managed-b'",
            [],
        ).is_err());
        assert!(conn
            .execute(
                "UPDATE routers SET runtime_generation=-1 WHERE internal_uuid='managed-b'",
                [],
            )
            .is_err());
        assert_eq!(
            conn.query_row(
                "SELECT runtime_generation FROM routers WHERE internal_uuid='managed-b'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            4
        );
    }

    #[test]
    fn v8_migration_failure_rolls_back_schema_version_and_record() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE routers(id INTEGER PRIMARY KEY, internal_uuid TEXT NOT NULL UNIQUE,
             hardware_identity TEXT, fallback_target TEXT NOT NULL, identity_source TEXT NOT NULL,
             first_seen_at_ms INTEGER NOT NULL, last_seen_at_ms INTEGER NOT NULL);
             PRAGMA user_version=7;",
        )
        .unwrap();
        conn.execute_batch(
            "CREATE INDEX idx_routers_managed_hardware_identity ON routers(fallback_target);",
        )
        .unwrap();
        // The index name collision fails after lifecycle columns are added.
        let tx = conn.transaction().unwrap();
        let result = migrate_v8_managed_registry(&tx);
        assert!(result.is_err());
        tx.rollback().unwrap();
        assert_eq!(user_version(&conn).unwrap(), 7);
        assert!(!conn
            .prepare("SELECT 1 FROM pragma_table_info('routers') WHERE name='management_state'")
            .unwrap()
            .exists([])
            .unwrap());
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM sqlite_schema WHERE name='managed_device_config'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
    }

    #[test]
    fn v8_config_and_import_constraints_are_enforced() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        migrate_v4_exact_traffic(&conn, LegacyCounts::default()).unwrap();
        migrate_v8_managed_registry(&conn).unwrap();
        conn.execute(
            "INSERT INTO routers(internal_uuid, hardware_identity, fallback_target,
             identity_source, first_seen_at_ms, last_seen_at_ms)
             VALUES ('one', NULL, 'target', 'fallback', 1, 1)",
            [],
        )
        .unwrap();
        assert!(conn
            .execute(
                "INSERT INTO managed_device_config(router_id, router_type, host, port, scheme,
             username, accept_invalid_certs, poll_interval_secs)
             SELECT id, 'routeros', 'host', 0, 'https', 'user', 0, 30 FROM routers",
                [],
            )
            .is_err());
        conn.execute(
            "INSERT INTO managed_device_config(router_id, router_type, host, port, scheme,
             username, accept_invalid_certs, poll_interval_secs)
             SELECT id, 'routeros', 'host', 443, 'https', 'user', 0, 30 FROM routers",
            [],
        )
        .unwrap();
        assert!(conn
            .execute(
                "INSERT INTO managed_import_completion(id, router_id, no_device, completed_at_ms)
             VALUES (1, NULL, 0, 10)",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO managed_import_completion(id, router_id, no_device, completed_at_ms)
             VALUES (1, 999, 0, 10)",
                [],
            )
            .is_err());
    }
    #[test]
    fn v7_registry_upgrade_preserves_traffic_ids_ownership_and_totals() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        migrate_v4_exact_traffic(&conn, LegacyCounts::default()).unwrap();
        conn.execute_batch(
            "INSERT INTO routers(id, internal_uuid, hardware_identity, fallback_target,
             identity_source, first_seen_at_ms, last_seen_at_ms)
             VALUES(42, 'opaque-router-uuid', NULL, 'fallback-opaque', 'fallback', 10, 20);
             INSERT INTO router_interfaces(id, router_id, interface_key, name, kind,
             hardware_id, first_seen_at_ms, last_seen_at_ms)
             VALUES(77, 42, 'wan:opaque', 'opaque-wan', 'wan', NULL, 11, 19);
             INSERT INTO traffic_samples(id, router_id, interface_id, started_at_ms, ended_at_ms,
             duration_ms, download_bytes, upload_bytes, download_bps, upload_bps, quality, source,
             created_at_ms)
             VALUES(101, 42, 77, 100, 200, 100, 1234, 567, 987.5, 453.6, 'exact', 'fixture', 201);
             INSERT INTO traffic_rollups(id, router_id, interface_id, bucket_start_ms, bucket_end_ms,
             bucket_size_ms, exact_download_bytes, exact_upload_bytes, estimated_download_bytes,
             estimated_upload_bytes, exact_duration_ms, estimated_duration_ms, sample_count,
             download_avg_bps, upload_avg_bps, source, created_at_ms)
             VALUES(202, 42, 77, 0, 1000, 1000, 1234, 567, 8, 9, 100, 2, 1, 10.5, 20.5, 'fixture-rollup', 201);
             INSERT INTO traffic_gaps(id, router_id, interface_id, started_at_ms, ended_at_ms,
             reason, details, created_at_ms)
             VALUES(303, 42, 77, 200, 300, 'fixture-gap', 'opaque', 301);
             INSERT INTO counter_checkpoints(router_id, interface_id, rx_counter, tx_counter,
             observed_at_ms, reboot_marker)
             VALUES(42, 77, '18446744073709551610', '9007199254740993', 400, 'boot-opaque');
             PRAGMA user_version=7;",
        ).unwrap();
        let snapshot = |c: &Connection| {
            c.query_row(
            "SELECT (SELECT id FROM routers WHERE id=42),
                    (SELECT internal_uuid FROM routers WHERE id=42),
                    (SELECT id FROM router_interfaces WHERE id=77),
                    (SELECT id FROM traffic_samples WHERE id=101),
                    (SELECT download_bytes FROM traffic_samples WHERE id=101),
                    (SELECT id FROM traffic_rollups WHERE id=202),
                    (SELECT exact_download_bytes + exact_upload_bytes FROM traffic_rollups WHERE id=202),
                    (SELECT id FROM traffic_gaps WHERE id=303),
                    (SELECT details FROM traffic_gaps WHERE id=303),
                    (SELECT rx_counter FROM counter_checkpoints WHERE router_id=42 AND interface_id=77)",
            [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?, r.get::<_, i64>(4)?, r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?, r.get::<_, i64>(7)?, r.get::<_, String>(8)?, r.get::<_, String>(9)?))
        ).unwrap()
        };
        let before = snapshot(&conn);
        apply_migrations(&mut conn, 7, None).unwrap();
        assert_eq!(snapshot(&conn), before);
        for table in ["traffic_samples", "traffic_rollups", "traffic_gaps"] {
            let sql =
                format!("SELECT COUNT(*) FROM {table} WHERE router_id=42 AND interface_id=77");
            assert_eq!(conn.query_row(&sql, [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        }
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| r
                .get::<_, i64>(
                0
            ))
            .unwrap(),
            0
        );
    }

    #[test]
    fn v8_migration_record_failure_rolls_back_all_schema_and_version_changes() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        migrate_v4_exact_traffic(&conn, LegacyCounts::default()).unwrap();
        migrate_v5_rollup_cutoff_index(&conn).unwrap();
        migrate_v6_retention_cutoff_indexes(&conn).unwrap();
        conn.execute_batch(
            "CREATE TABLE database_migrations(version INTEGER PRIMARY KEY, name TEXT NOT NULL,
             source_version INTEGER NOT NULL, applied_at INTEGER NOT NULL DEFAULT 0, backup_path TEXT,
             backup_sha256 TEXT, legacy_points_count INTEGER NOT NULL, legacy_rollups_count INTEGER NOT NULL);
             CREATE TRIGGER fail_v8_record BEFORE INSERT ON database_migrations WHEN NEW.version=8
             BEGIN SELECT RAISE(ABORT, 'forced v8 record failure'); END;
             PRAGMA user_version=7;",
        ).unwrap();
        let failed = apply_migrations(&mut conn, 7, None);
        assert!(failed
            .unwrap_err()
            .to_string()
            .contains("forced v8 record failure"));
        assert_eq!(user_version(&conn).unwrap(), 7);
        assert!(!conn
            .prepare("SELECT 1 FROM pragma_table_info('routers') WHERE name='management_state'")
            .unwrap()
            .exists([])
            .unwrap());
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM sqlite_schema WHERE name IN ('managed_device_config','managed_import_completion')", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM database_migrations WHERE version=8",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
    }

    #[test]
    fn ownership_import_failure_rolls_back_v7_upgrade_and_binding() {
        use super::super::managed_registry::{import_once, LegacyImportInput};
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        migrate_v4_exact_traffic(&conn, LegacyCounts::default()).unwrap();
        conn.execute_batch(
            "INSERT INTO routers(id, internal_uuid, fallback_target, identity_source,
             first_seen_at_ms, last_seen_at_ms) VALUES(42, 'opaque-id', 'router.local',
             'fallback', 1, 2); PRAGMA user_version=7;",
        )
        .unwrap();
        let input = LegacyImportInput {
            connection_configured: true,
            has_legacy_intent: true,
            has_mac_overrides: true,
            router_type: "routeros".into(),
            host: "router.local".into(),
            port: 443,
            scheme: "https".into(),
            username: "admin".into(),
            accept_invalid_certs: false,
            poll_interval_secs: 5,
            hardware_identity: None,
            observed_at_ms: 10,
        };
        let result = apply_migrations_with_import(&mut conn, 7, None, |tx| {
            import_once::<()>(tx, &input, |tx, owner, intent, overrides| {
                assert_eq!(owner, Some(42));
                assert!(intent && overrides);
                assert_eq!(
                    tx.query_row("SELECT COUNT(*) FROM managed_device_config", [], |r| r
                        .get::<_, i64>(0))?,
                    1
                );
                Err(DatabaseError::Verification(
                    "ownership import failed".into(),
                ))
            })?;
            Ok(())
        });
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("ownership import failed"));
        assert_eq!(user_version(&conn).unwrap(), 7);
        assert_eq!(
            conn.query_row("SELECT internal_uuid FROM routers WHERE id=42", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
            "opaque-id"
        );
        assert!(!conn
            .prepare("SELECT 1 FROM pragma_table_info('routers') WHERE name='management_state'")
            .unwrap()
            .exists([])
            .unwrap());
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM sqlite_schema WHERE name IN
            ('managed_device_config', 'managed_import_completion', 'database_migrations')",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
    }
}
