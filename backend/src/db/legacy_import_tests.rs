use super::*;
use crate::config::Config;
use crate::config_store::ServiceConfig;
use crate::secrets::{device_password_slot, EncryptedSecret, SecretCipher};
use rusqlite::types::Value;

fn fixture() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    schema::create_pre_registry_fixture(&conn, 7).unwrap();
    populate_legacy_fixture(&conn, &SecretCipher::from_bytes([7; 32]));
    conn
}

/// Legacy v7 content shared by the in-memory import tests and the on-disk
/// upgrade rehearsal, including the encrypted single-device credential.
fn populate_legacy_fixture(conn: &Connection, cipher: &SecretCipher) {
    conn.execute_batch("INSERT INTO config VALUES('instance_id','fixture-instance'),('config_revision','9'),('theme','dark'),('router_host','ROUTER.LOCAL.'),('router_username','db-user'),('wizard_completed','true');
        INSERT INTO routers(id,internal_uuid,fallback_target,identity_source,first_seen_at_ms,last_seen_at_ms) VALUES(42,'opaque/router:legacy','router.local','fallback',1,2),(43,'other-history','other.local','fallback',1,2);
        INSERT INTO router_interfaces(id,router_id,interface_key,name,kind,first_seen_at_ms,last_seen_at_ms) VALUES(77,42,'wan:opaque','ether1','wan',1,2);
        INSERT INTO traffic_samples(id,router_id,interface_id,started_at_ms,ended_at_ms,duration_ms,download_bytes,upload_bytes,download_bps,upload_bps,quality,source,created_at_ms) VALUES(101,42,77,100,200,100,1234,567,987.5,453.6,'exact','fixture',201);
        INSERT INTO traffic_rollups(id,router_id,interface_id,bucket_start_ms,bucket_end_ms,bucket_size_ms,exact_download_bytes,exact_upload_bytes,estimated_download_bytes,estimated_upload_bytes,exact_duration_ms,estimated_duration_ms,sample_count,download_avg_bps,upload_avg_bps,source,created_at_ms) VALUES(202,42,77,0,1000,1000,1234,567,8,9,100,2,1,10.5,20.5,'fixture',201);
        INSERT INTO traffic_gaps(id,router_id,interface_id,started_at_ms,ended_at_ms,reason,details,created_at_ms) VALUES(303,42,77,200,300,'fixture-gap','opaque',301);
        INSERT INTO counter_checkpoints(router_id,interface_id,rx_counter,tx_counter,observed_at_ms,reboot_marker) VALUES(42,77,'18446744073709551610','9007199254740993',400,'boot');
        INSERT INTO device_overrides VALUES('AA:BB:CC:DD:EE:FF','NAS','server',123);").unwrap();
    let secret = cipher
        .encrypt("fixture-instance", "router_password", b"stored-password")
        .unwrap();
    conn.execute("INSERT INTO encrypted_secrets(name,ciphertext,nonce,key_id) VALUES('router_password',?1,?2,?3)",params![secret.ciphertext,secret.nonce,secret.key_id]).unwrap();
}

/// The same legacy fixture on a real file so backup, restore, and migration
/// can be exercised against the paths production uses.
fn on_disk_legacy_fixture(path: &Path, cipher: &SecretCipher) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    schema::create_pre_registry_fixture(&conn, 7).unwrap();
    populate_legacy_fixture(&conn, cipher);
    conn
}

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "routerview-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wal_path(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}-wal", path.display()))
}

fn assert_no_plaintext_credential(text: &str) {
    assert!(
        !text.contains("stored-password"),
        "error leaked the stored credential: {text}"
    );
}
fn rows(c: &Connection, table: &str) -> Vec<Vec<Value>> {
    let n = c
        .prepare(&format!("SELECT * FROM {table} LIMIT 0"))
        .unwrap()
        .column_count();
    let order = (1..=n)
        .map(|index| index.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let mut stmt = c
        .prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))
        .unwrap();
    stmt.query_map([], |r| {
        (0..n).map(|i| r.get(i)).collect::<Result<Vec<_>, _>>()
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}
/// Migration-preservation comparisons ignore the nullable column v10 adds to
/// `router_interfaces`; every original column must still match exactly.
fn preserved_rows(c: &Connection, table: &str) -> Vec<Vec<Value>> {
    let mut rows = rows(c, table);
    if table == "router_interfaces" {
        for row in &mut rows {
            row.truncate(8);
        }
    }
    rows
}
fn snapshot(c: &Connection) -> Vec<(String, Vec<Vec<Value>>)> {
    let names = c
        .prepare("SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let mut result = vec![("sqlite_schema".into(), rows(c, "sqlite_schema"))];
    for name in names {
        result.push((name.clone(), rows(c, &name)));
    }
    result
}
fn migrate(c: &mut Connection, env: &Config, cipher: &SecretCipher) -> Result<(), DatabaseError> {
    schema::apply_migrations_with_import(c, 7, None, |tx| {
        legacy_import::import_once(tx, env, cipher)
    })
}

#[test]
fn atomic_import_preserves_all_traffic_and_binds_config_secret_mac_once() {
    let mut c = fixture();
    let tables = [
        "router_interfaces",
        "traffic_samples",
        "traffic_rollups",
        "traffic_gaps",
        "counter_checkpoints",
    ];
    let before: Vec<_> = tables.iter().map(|t| preserved_rows(&c, t)).collect();
    let cipher = SecretCipher::from_bytes([7; 32]);
    let mut env = Config::test_defaults();
    env.router_username = "env-user".into();
    env.router_password = "env-password".into();
    migrate(&mut c, &env, &cipher).unwrap();
    assert_eq!(schema::user_version(&c).unwrap(), 10);
    assert_eq!(
        tables
            .iter()
            .map(|t| preserved_rows(&c, t))
            .collect::<Vec<_>>(),
        before
    );
    // The importer binds the managed router before v9 runs, so the backfill
    // gives it exactly one membership and leaves history-only sources out.
    assert_eq!(
        c.query_row(
            "SELECT COUNT(*) FROM workspace_devices wd
             JOIN routers r ON r.id = wd.router_id
             WHERE r.internal_uuid = 'opaque/router:legacy'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        1
    );
    assert_eq!(
        c.query_row(
            "SELECT COUNT(*) FROM workspace_devices wd
             JOIN routers r ON r.id = wd.router_id
             WHERE r.internal_uuid = 'other-history'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        0
    );
    assert_eq!(
        c.query_row("SELECT router_id FROM managed_import_completion", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        42
    );
    assert_eq!(
        c.query_row(
            "SELECT management_state FROM routers WHERE id=43",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "history_only"
    );
    assert_eq!(c.query_row("SELECT username,revision,onboarding_state FROM managed_device_config WHERE router_id=42",[],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?))).unwrap(),("db-user".into(),9,"complete".into()));
    let slot = device_password_slot("opaque/router:legacy");
    let secret = c
        .query_row(
            "SELECT ciphertext,nonce,key_id FROM encrypted_secrets WHERE name=?1",
            [&slot],
            |r| {
                Ok(crate::secrets::EncryptedSecret {
                    ciphertext: r.get(0)?,
                    nonce: r.get(1)?,
                    key_id: r.get(2)?,
                })
            },
        )
        .unwrap();
    assert!(cipher.decrypt("fixture-instance", &slot, &secret).unwrap() == b"stored-password");
    assert_eq!(
        c.query_row(
            "SELECT router_id,mac,updated_at FROM device_overrides",
            [],
            |r| Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?
            ))
        )
        .unwrap(),
        (42, "aa:bb:cc:dd:ee:ff".into(), 123)
    );
    assert_eq!(
        c.query_row(
            "SELECT count(*) FROM encrypted_secrets WHERE name='router_password'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        c.query_row(
            "SELECT value FROM config WHERE key='config_revision'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "9"
    );
    let before = snapshot(&c);
    let tx = c.transaction().unwrap();
    legacy_import::validate_completion(&tx).unwrap();
    let mut changed = env.clone();
    changed.router_host = "changed".into();
    let input = super::managed_registry::LegacyImportInput {
        connection_configured: true,
        has_legacy_intent: true,
        has_mac_overrides: true,
        router_type: "routeros".into(),
        host: changed.router_host,
        port: 443,
        scheme: "https".into(),
        username: "x".into(),
        accept_invalid_certs: false,
        poll_interval_secs: 3,
        hardware_identity: None,
        observed_at_ms: 999,
    };
    super::managed_registry::import_once::<()>(&tx, &input, |_, _, _, _| panic!("replayed import"))
        .unwrap();
    tx.commit().unwrap();
    assert!(snapshot(&c) == before);
}

#[test]
fn every_import_failure_restores_complete_schema_and_data() {
    for failure in [
        "wrong_key",
        "corrupt",
        "aliases",
        "encrypted_alias",
        "mac_collision",
        "late_failure",
        "bad_revision",
    ] {
        let mut c = fixture();
        match failure {
            "corrupt" => {
                c.execute("UPDATE encrypted_secrets SET ciphertext=x'01'", [])
                    .unwrap();
            }
            "aliases" => {
                c.execute("INSERT INTO config VALUES('routeros_host','different')", [])
                    .unwrap();
            }
            "encrypted_alias" => {
                c.execute(
                    "INSERT INTO config VALUES('router_password','conflicting')",
                    [],
                )
                .unwrap();
            }
            "mac_collision" => {
                c.execute(
                    "INSERT INTO device_overrides VALUES('aa:bb:cc:dd:ee:ff','different',NULL,456)",
                    [],
                )
                .unwrap();
            }
            "late_failure" => {
                c.execute_batch("CREATE TRIGGER fail_completion BEFORE INSERT ON database_migrations WHEN NEW.version=8 BEGIN SELECT RAISE(ABORT,'forced late failure'); END;").unwrap();
            }
            "bad_revision" => {
                c.execute(
                    "UPDATE config SET value='invalid' WHERE key='config_revision'",
                    [],
                )
                .unwrap();
            }
            _ => {}
        }
        let before = snapshot(&c);
        let cipher = SecretCipher::from_bytes(if failure == "wrong_key" {
            [8; 32]
        } else {
            [7; 32]
        });
        assert!(
            migrate(&mut c, &Config::test_defaults(), &cipher).is_err(),
            "{failure}"
        );
        assert_eq!(schema::user_version(&c).unwrap(), 7, "{failure}");
        assert!(snapshot(&c) == before, "rollback mismatch: {failure}");
    }
}

#[test]
fn empty_import_and_override_placeholder_are_durable_without_env_inheritance() {
    let cipher = SecretCipher::from_bytes([7; 32]);
    for overrides in [false, true] {
        let mut c = Connection::open_in_memory().unwrap();
        schema::create_pre_registry_fixture(&c, 7).unwrap();
        if overrides {
            c.execute(
                "INSERT INTO device_overrides(mac,custom_name) VALUES('AA','placeholder')",
                [],
            )
            .unwrap();
        }
        migrate(&mut c, &Config::test_defaults(), &cipher).unwrap();
        assert_eq!(
            c.query_row("SELECT count(*) FROM managed_device_config", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            i64::from(overrides)
        );
        let db = TrafficDb {
            conn: Mutex::new(c),
            _lock: None,
            path: PathBuf::from(":memory:"),
            #[cfg(test)]
            hooks: crate::db::TestHooks::default(),
        };
        let mut env = Config::test_defaults();
        env.router_password = "must-not-reload".into();
        env.router_host = "different".into();
        env.legacy_connection_intent = true;
        let config = ServiceConfig::load(&db, &env, &cipher).unwrap();
        // Deployment connection variables never become service configuration.
        assert_eq!(config.server_port, env.server_port);
        assert_eq!(config.probe_interval_secs, env.probe_interval_secs);
    }
}

#[test]
fn ambiguous_targets_create_one_owner_without_copying_old_history() {
    let mut c = fixture();
    c.execute(
        "UPDATE routers SET fallback_target='router.local' WHERE id=43",
        [],
    )
    .unwrap();
    migrate(
        &mut c,
        &Config::test_defaults(),
        &SecretCipher::from_bytes([7; 32]),
    )
    .unwrap();
    let owner: i64 = c
        .query_row("SELECT router_id FROM managed_import_completion", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(![42, 43].contains(&owner));
    assert_eq!(
        c.query_row("SELECT count(*) FROM managed_device_config", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        c.query_row(
            "SELECT router_id FROM traffic_samples WHERE id=101",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        42
    );
    assert_eq!(
        c.query_row("SELECT router_id FROM device_overrides", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        owner
    );
}

#[test]
fn deletion_and_replay_never_restore_credentials_from_environment() {
    let mut c = fixture();
    let cipher = SecretCipher::from_bytes([7; 32]);
    migrate(&mut c, &Config::test_defaults(), &cipher).unwrap();
    c.execute_batch("DELETE FROM encrypted_secrets; DELETE FROM device_overrides WHERE router_id=42; DELETE FROM managed_device_config WHERE router_id=42; UPDATE routers SET management_state='deleted',deleted_at_ms=20,runtime_generation=runtime_generation+1 WHERE id=42;").unwrap();
    let db = TrafficDb {
        conn: Mutex::new(c),
        _lock: None,
        path: PathBuf::from(":memory:"),
        #[cfg(test)]
        hooks: crate::db::TestHooks::default(),
    };
    let mut env = Config::test_defaults();
    env.router_password = "must-not-reload".into();
    env.legacy_connection_intent = true;
    let config = ServiceConfig::load(&db, &env, &cipher).unwrap();
    assert_eq!(config.server_port, env.server_port);
    assert_eq!(
        db.conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM traffic_samples WHERE router_id=42",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
}

/// A valid v8 database that already completed the one-time import: managed
/// registry, migrated MAC ownership, completion row, preserved history, and a
/// scoped credential encrypted with `cipher`.
fn v8_imported_fixture(path: &Path, cipher: &SecretCipher) -> Connection {
    let mut conn = Connection::open(path).unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    schema::create_v8_fixture(&conn).unwrap();
    conn.execute_batch(
        "INSERT INTO database_migrations(version,name,source_version,applied_at,
             legacy_points_count,legacy_rollups_count)
         VALUES (1,'core_schema',0,1,0,0),
                (2,'legacy_traffic_composite_keys',0,2,0,0),
                (3,'security_and_configuration',0,3,0,0),
                (4,'router_scoped_exact_traffic',0,4,0,0),
                (5,'traffic_rollup_cutoff_index',0,5,0,0),
                (6,'traffic_retention_cutoff_indexes',0,6,0,0),
                (7,'oidc_session_identity',0,7,0,0),
                (8,'managed_router_registry',0,8,0,0);
         INSERT INTO config(key,value) VALUES('instance_id','fixture-instance');
         INSERT INTO routers(id,internal_uuid,hardware_identity,fallback_target,
             identity_source,first_seen_at_ms,last_seen_at_ms,management_state,
             deleted_at_ms,runtime_generation,display_name)
         VALUES(42,'device/managed',NULL,'router.local','fallback',1,2,'managed',
             NULL,4,'Edge');
         INSERT INTO managed_device_config(router_id,router_type,host,port,scheme,
             username,accept_invalid_certs,poll_interval_secs,onboarding_state,revision)
         VALUES(42,'routeros','router.local',443,'https','admin',0,5,'complete',9);
         INSERT INTO managed_import_completion(id,router_id,no_device,completed_at_ms)
         VALUES(1,42,0,10);
         INSERT INTO router_interfaces(id,router_id,interface_key,name,kind,
             first_seen_at_ms,last_seen_at_ms)
         VALUES(77,42,'wan:ether1','ether1','wan',1,2);
         INSERT INTO traffic_samples(id,router_id,interface_id,started_at_ms,ended_at_ms,
             duration_ms,download_bytes,upload_bytes,download_bps,upload_bps,quality,
             source,created_at_ms)
         VALUES(101,42,77,1,2,1,100,50,800,400,'exact','fixture',2);",
    )
    .unwrap();
    let tx = conn.transaction().unwrap();
    legacy_import::migrate_overrides(&tx, Some(42)).unwrap();
    tx.commit().unwrap();
    let slot = device_password_slot("device/managed");
    let secret = cipher
        .encrypt("fixture-instance", &slot, b"stored-password")
        .unwrap();
    conn.execute(
        "INSERT INTO encrypted_secrets(name,ciphertext,nonce,key_id) VALUES(?1,?2,?3,?4)",
        params![slot, secret.ciphertext, secret.nonce, secret.key_id],
    )
    .unwrap();
    conn
}

fn stored_secret(conn: &Connection, name: &str) -> (Vec<u8>, Vec<u8>, String) {
    conn.query_row(
        "SELECT ciphertext,nonce,key_id FROM encrypted_secrets WHERE name=?1",
        [name],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .unwrap()
}

/// RV-013: rehearse the documented upgrade, backup, restore, and rollback path
/// against real files, including a WAL source snapshot and a failed upgrade
/// under the wrong master key.
#[test]
fn rv013_legacy_upgrade_backup_restore_and_failed_upgrade_rehearsal() {
    let directory = TestDirectory::new("rv013-rehearsal");
    let source = directory.join("legacy.db");
    let key_path = directory.join("master-key");
    let wrong_key_path = directory.join("wrong-key");
    std::fs::write(&key_path, [7u8; 32]).unwrap();
    std::fs::write(&wrong_key_path, [8u8; 32]).unwrap();
    let cipher = SecretCipher::from_file(&key_path).unwrap();
    let wrong = SecretCipher::from_file(&wrong_key_path).unwrap();

    // 1. A v7 source whose committed frames are still only in the WAL.
    let writer = on_disk_legacy_fixture(&source, &cipher);
    writer
        .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    writer
        .execute("INSERT INTO config VALUES('backup_marker','present')", [])
        .unwrap();
    assert!(
        std::fs::metadata(wal_path(&source)).unwrap().len() > 0,
        "the fixture must keep uncheckpointed WAL frames"
    );

    // 2. The online backup captures committed WAL state without touching it.
    let pre_upgrade = directory.join("pre-upgrade.db");
    let artifact = backup_database(&source, &pre_upgrade).unwrap();
    assert_eq!(artifact.user_version, 7);
    assert_eq!(
        Connection::open(&pre_upgrade)
            .unwrap()
            .query_row(
                "SELECT value FROM config WHERE key='backup_marker'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "present"
    );
    assert_eq!(
        schema::user_version(&Connection::open(&source).unwrap()).unwrap(),
        7
    );
    drop(writer);

    // 3. Restore the snapshot and run the production migration on the copy.
    let preserved = |path: &Path| -> Vec<Vec<Vec<Value>>> {
        let conn = Connection::open(path).unwrap();
        [
            "router_interfaces",
            "traffic_samples",
            "traffic_rollups",
            "traffic_gaps",
            "counter_checkpoints",
        ]
        .iter()
        .map(|table| preserved_rows(&conn, table))
        .collect()
    };
    let upgrade = directory.join("upgrade.db");
    restore_database(
        &upgrade,
        &pre_upgrade,
        Some(directory.0.as_path()),
        Some(&cipher),
    )
    .unwrap();
    let before_migration = preserved(&upgrade);
    let report = migrate_database(
        &upgrade,
        Some(directory.0.as_path()),
        &Config::test_defaults(),
        &cipher,
    )
    .unwrap();
    assert_eq!((report.from_version, report.to_version), (7, 10));
    assert!(
        report
            .backup
            .as_ref()
            .is_some_and(|backup| backup.path.exists()),
        "migration must keep a verified pre-migration backup"
    );
    assert_eq!(preserved(&upgrade), before_migration);

    let conn = Connection::open(&upgrade).unwrap();
    assert_eq!(schema::user_version(&conn).unwrap(), 10);
    assert_eq!(
        conn.query_row("SELECT router_id FROM managed_import_completion", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        42
    );
    let states: Vec<(i64, String)> = conn
        .prepare("SELECT id,management_state FROM routers ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        states,
        vec![
            (42, "managed".to_string()),
            (43, "history_only".to_string())
        ]
    );
    assert_eq!(
        conn.query_row("SELECT router_id,mac FROM device_overrides", [], |r| Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?
        )))
        .unwrap(),
        (42, "aa:bb:cc:dd:ee:ff".to_string())
    );
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM device_overrides WHERE router_id=43",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row(
            "SELECT username,revision FROM managed_device_config WHERE router_id=42",
            [],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        )
        .unwrap(),
        ("db-user".to_string(), 9)
    );
    let slot = device_password_slot("opaque/router:legacy");
    let secrets: Vec<String> = conn
        .prepare("SELECT name FROM encrypted_secrets ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(secrets, vec![slot.clone()]);
    let stored = conn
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
        .unwrap();
    assert!(cipher.decrypt("fixture-instance", &slot, &stored).unwrap() == b"stored-password");
    drop(conn);

    // 4. Re-running the migration is a no-op without a second backup.
    let counts = check_database(&upgrade).unwrap().table_counts;
    let rerun = migrate_database(
        &upgrade,
        Some(directory.0.as_path()),
        &Config::test_defaults(),
        &cipher,
    )
    .unwrap();
    assert_eq!(rerun.from_version, 10);
    assert!(rerun.backup.is_none());
    assert_eq!(check_database(&upgrade).unwrap().table_counts, counts);

    // 5. Startup uses the imported device only and never resurrects history.
    let mut env = Config::test_defaults();
    env.router_host = "198.51.100.7".into();
    env.router_password = "deployment-secret-that-must-be-ignored".into();
    let db = TrafficDb::open_for_bootstrap(&upgrade).unwrap();
    db.instance_id().unwrap();
    ServiceConfig::load(&db, &env, &cipher).unwrap();
    let first = db
        .list_managed_runtime_devices(true, &db.instance_id().unwrap(), &cipher)
        .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].device_id, "opaque/router:legacy");
    assert_eq!(first[0].binding.router_id, 42);
    assert_eq!(first[0].config.username, "db-user");
    assert!(first[0].config.password.as_deref() == Some(&b"stored-password"[..]));
    let second = db
        .list_managed_runtime_devices(true, &db.instance_id().unwrap(), &cipher)
        .unwrap();
    // The import consumed generation 1, so each startup acquires the next one.
    assert_eq!(first[0].binding.runtime_generation, 2);
    assert_eq!(second[0].binding.runtime_generation, 3);
    {
        let conn = db.conn.lock().unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT management_state FROM routers WHERE id=43",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "history_only"
        );
        assert_eq!(
            conn.query_row(
                "SELECT count(*) FROM managed_device_config WHERE router_id=43",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
    }
    drop(db);

    // 6. A wrong master key aborts the upgrade and restores the v7 database.
    let failed = directory.join("failed.db");
    restore_database(
        &failed,
        &pre_upgrade,
        Some(directory.0.as_path()),
        Some(&cipher),
    )
    .unwrap();
    let v7_snapshot = snapshot(&Connection::open(&failed).unwrap());
    let error = migrate_database(
        &failed,
        Some(directory.0.as_path()),
        &Config::test_defaults(),
        &wrong,
    )
    .unwrap_err();
    assert_no_plaintext_credential(&error.to_string());
    assert_eq!(check_database(&failed).unwrap().user_version, 7);
    assert!(snapshot(&Connection::open(&failed).unwrap()) == v7_snapshot);

    // 7. A missing key file is never silently replaced by a fresh key.
    assert!(SecretCipher::from_file(directory.join("missing-key")).is_err());

    // 8. Restoring over the failed database keeps a recovery copy of it.
    let restored = restore_database(
        &failed,
        &pre_upgrade,
        Some(directory.0.as_path()),
        Some(&cipher),
    )
    .unwrap();
    let recovery = restored
        .recovery_backup
        .expect("restore must preserve the replaced database");
    assert!(recovery.path.exists());
    assert!(snapshot(&Connection::open(&recovery.path).unwrap()) == v7_snapshot);
    assert_eq!(check_database(&failed).unwrap().user_version, 7);
    assert!(snapshot(&Connection::open(&failed).unwrap()) == v7_snapshot);
    let db = TrafficDb::open_for_bootstrap(&failed).unwrap();
    assert_eq!(verify_key(&db, &cipher).unwrap().secrets_verified, 1);
    let wrong_error = verify_key(&db, &wrong).unwrap_err();
    assert_no_plaintext_credential(&wrong_error.to_string());
    drop(db);

    // 9. The restored original is still upgradable with the matching key.
    let retried = migrate_database(
        &failed,
        Some(directory.0.as_path()),
        &Config::test_defaults(),
        &cipher,
    )
    .unwrap();
    assert_eq!(retried.to_version, 10);
    assert_eq!(check_database(&failed).unwrap().user_version, 10);

    // 10. No artifact on disk carries the plaintext credential.
    for path in [&pre_upgrade, &upgrade, &failed] {
        let bytes = std::fs::read(path).unwrap();
        assert!(
            !bytes
                .windows(b"stored-password".len())
                .any(|window| window == b"stored-password"),
            "plaintext credential found in {}",
            path.display()
        );
    }
}

#[test]
fn v8_to_v9_with_wrong_master_key_fails_before_any_schema_change() {
    let directory = TestDirectory::new("v8-wrong-master-key");
    let database = directory.join("routerview.db");
    let key_a = SecretCipher::from_bytes([7; 32]);
    let key_b = SecretCipher::from_bytes([8; 32]);
    let slot = device_password_slot("device/managed");
    let conn = v8_imported_fixture(&database, &key_a);
    let before = snapshot(&conn);
    let secret_before = stored_secret(&conn, &slot);
    drop(conn);

    let error = migrate_database(
        &database,
        Some(directory.0.as_path()),
        &Config::test_defaults(),
        &key_b,
    )
    .unwrap_err();
    assert!(
        matches!(&error, DatabaseError::Verification(_)),
        "unexpected error: {error}"
    );
    assert!(error
        .to_string()
        .contains("encrypted secret verification failed"));
    assert_no_plaintext_credential(&error.to_string());

    let report = check_database(&database).unwrap();
    assert_eq!(report.user_version, 8);
    assert_eq!(report.foreign_key_violations, 0);
    let conn = Connection::open(&database).unwrap();
    assert!(snapshot(&conn) == before);
    assert_eq!(stored_secret(&conn, &slot), secret_before);
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_schema
             WHERE name IN ('workspaces','workspace_defaults','workspace_devices')",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM database_migrations", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        8
    );
}

#[test]
fn v8_to_v9_with_matching_key_backfills_workspace_and_preserves_credentials() {
    let directory = TestDirectory::new("v8-matching-master-key");
    let database = directory.join("routerview.db");
    let key_a = SecretCipher::from_bytes([7; 32]);
    let slot = device_password_slot("device/managed");
    let conn = v8_imported_fixture(&database, &key_a);
    let secret_before = stored_secret(&conn, &slot);
    drop(conn);

    let report = migrate_database(
        &database,
        Some(directory.0.as_path()),
        &Config::test_defaults(),
        &key_a,
    )
    .unwrap();
    assert_eq!((report.from_version, report.to_version), (8, 10));
    let backup = report.backup.as_ref().expect("pre-migration backup");
    assert!(backup.path.exists());
    assert_eq!(backup.user_version, 8);

    let conn = Connection::open(&database).unwrap();
    assert_eq!(schema::user_version(&conn).unwrap(), 10);
    assert_eq!(stored_secret(&conn, &slot), secret_before);
    let encrypted = EncryptedSecret {
        ciphertext: secret_before.0.clone(),
        nonce: secret_before.1.clone(),
        key_id: secret_before.2.clone(),
    };
    assert!(
        key_a
            .decrypt("fixture-instance", &slot, &encrypted)
            .unwrap()
            .as_slice()
            == b"stored-password"
    );
    assert_eq!(
        conn.query_row(
            "SELECT w.name FROM workspace_devices wd
             JOIN workspaces w ON w.id = wd.workspace_id
             WHERE wd.router_id = 42",
            [],
            |row| row.get::<_, String>(0),
        )
        .unwrap(),
        "Default"
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM workspace_devices", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        1
    );
    assert_eq!(
        conn.query_row(
            "SELECT source_version FROM database_migrations WHERE version = 9",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        8
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM database_migrations", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        10
    );
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM traffic_samples WHERE router_id = 42",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        1
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        0
    );
}

#[test]
fn current_schema_requires_matching_key_and_is_a_noop() {
    let directory = TestDirectory::new("v9-key-verification");
    let database = directory.join("routerview.db");
    let key_a = SecretCipher::from_bytes([7; 32]);
    let key_b = SecretCipher::from_bytes([8; 32]);
    let conn = v8_imported_fixture(&database, &key_a);
    drop(conn);
    migrate_database(
        &database,
        Some(directory.0.as_path()),
        &Config::test_defaults(),
        &key_a,
    )
    .unwrap();
    let before = snapshot(&Connection::open(&database).unwrap());

    let error = migrate_database(
        &database,
        Some(directory.0.as_path()),
        &Config::test_defaults(),
        &key_b,
    )
    .unwrap_err();
    assert!(
        matches!(&error, DatabaseError::Verification(_)),
        "unexpected error: {error}"
    );
    assert_eq!(check_database(&database).unwrap().user_version, 10);
    assert!(snapshot(&Connection::open(&database).unwrap()) == before);

    let report = migrate_database(
        &database,
        Some(directory.0.as_path()),
        &Config::test_defaults(),
        &key_a,
    )
    .unwrap();
    assert_eq!((report.from_version, report.to_version), (10, 10));
    assert!(report.backup.is_none());
    assert!(snapshot(&Connection::open(&database).unwrap()) == before);
}

#[test]
fn already_imported_database_without_credentials_upgrades_under_any_key() {
    let directory = TestDirectory::new("v8-no-credentials");
    let database = directory.join("routerview.db");
    let mut conn = Connection::open(&database).unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    schema::create_v8_fixture(&conn).unwrap();
    let tx = conn.transaction().unwrap();
    legacy_import::migrate_overrides(&tx, None).unwrap();
    tx.commit().unwrap();
    conn.execute_batch(
        "INSERT INTO config(key,value) VALUES('instance_id','fixture-instance');
         INSERT INTO managed_import_completion(id,router_id,no_device,completed_at_ms)
         VALUES(1,NULL,1,10);",
    )
    .unwrap();
    drop(conn);

    let report = migrate_database(
        &database,
        Some(directory.0.as_path()),
        &Config::test_defaults(),
        &SecretCipher::from_bytes([8; 32]),
    )
    .unwrap();
    assert_eq!((report.from_version, report.to_version), (8, 10));
    let conn = Connection::open(&database).unwrap();
    assert_eq!(schema::user_version(&conn).unwrap(), 10);
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM workspace_devices", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        0
    );
}
