use super::*;
use crate::config::Config;
use crate::config_store::ConfigStore;
use crate::db::device_config::ManagedDeviceConnection;
use crate::secrets::{device_password_slot, EncryptedSecret, SecretCipher};
use std::sync::{Arc, Barrier};

fn devices() -> Arc<TrafficDb> {
    let db = Arc::new(TrafficDb::open(Path::new(":memory:")).unwrap());
    db.instance_id().unwrap();
    db.conn.lock().unwrap().execute_batch("INSERT INTO managed_import_completion(id,router_id,no_device,completed_at_ms) VALUES(1,NULL,1,0);
        INSERT INTO routers(id,internal_uuid,fallback_target,identity_source,first_seen_at_ms,last_seen_at_ms,management_state,runtime_generation) VALUES(1,'device/A','192.0.2.1','fallback',1,1,'managed',0),(2,'device/B','192.0.2.2','fallback',1,1,'managed',0);
        INSERT INTO managed_device_config(router_id,router_type,host,port,scheme,username,accept_invalid_certs,poll_interval_secs) VALUES(1,'routeros','192.0.2.1',443,'https','admin',0,3),(2,'routeros','192.0.2.2',443,'https','admin',0,3);").unwrap();
    db
}

fn empty_import_db() -> TrafficDb {
    let db = TrafficDb::open(Path::new(":memory:")).unwrap();
    db.instance_id().unwrap();
    db.conn
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO managed_import_completion(id,router_id,no_device,completed_at_ms) VALUES(1,NULL,1,0)",
            [],
        )
        .unwrap();
    db
}

fn generation(db: &TrafficDb, id: i64) -> i64 {
    db.conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT runtime_generation FROM routers WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
}

fn password(db: &TrafficDb, id: i64, public: &str) -> Option<Vec<u8>> {
    db.load_managed_device_config(
        id,
        public,
        &db.instance_id().unwrap(),
        &SecretCipher::from_bytes([17; 32]),
    )
    .unwrap()
    .unwrap()
    .password
}

fn connection(host: &str) -> ManagedDeviceConnection {
    ManagedDeviceConnection {
        router_type: "routeros".into(),
        host: host.into(),
        port: 443,
        scheme: "https".into(),
        username: "admin".into(),
        accept_invalid_certs: false,
        poll_interval_secs: 3,
    }
}

fn encrypt(
    cipher: &SecretCipher,
    db: &TrafficDb,
    device_id: &str,
    plain: &[u8],
) -> EncryptedSecret {
    cipher
        .encrypt(
            &db.instance_id().unwrap(),
            &device_password_slot(device_id),
            plain,
        )
        .unwrap()
}

#[test]
fn concurrent_a_b_credentials_and_stale_revisions_cannot_cross_owners() {
    let db = devices();
    let barrier = Arc::new(Barrier::new(2));
    std::thread::scope(|scope| {
        for (id, public, plain) in [
            (1, "device/A", b"password-a"),
            (2, "device/B", b"password-b"),
        ] {
            let db = db.clone();
            let barrier = barrier.clone();
            scope.spawn(move || {
                let cipher = SecretCipher::from_bytes([17; 32]);
                let secret = encrypt(&cipher, &db, public, plain);
                barrier.wait();
                assert_eq!(
                    db.save_managed_device_config(id, public, 0, &[], Some(&secret), false, true)
                        .unwrap()
                        .map(|update| update.revision),
                    Some(1)
                );
            });
        }
    });
    assert!(password(&db, 1, "device/A").unwrap() == b"password-a");
    assert!(password(&db, 2, "device/B").unwrap() == b"password-b");
    let b_before = db.load_secret(&device_password_slot("device/B")).unwrap();
    assert_eq!(
        db.save_managed_device_config(
            1,
            "device/A",
            0,
            &[("host", "stale-host")],
            None,
            true,
            true
        )
        .unwrap(),
        None
    );
    assert_eq!(
        db.load_secret(&device_password_slot("device/B")).unwrap(),
        b_before
    );
    assert!(password(&db, 1, "device/A").unwrap() == b"password-a");
    // The router id and public identity must agree; a crossed pair never writes.
    assert_eq!(
        db.save_managed_device_config(1, "device/B", 1, &[], None, true, true)
            .unwrap(),
        None
    );
    assert_eq!(
        db.load_secret(&device_password_slot("device/B")).unwrap(),
        b_before
    );
    assert_eq!(generation(&db, 1), 1);
    assert_eq!(generation(&db, 2), 1);
}

#[test]
fn interval_display_and_onboarding_keep_generation_but_clear_fences() {
    let db = devices();
    let cipher = SecretCipher::from_bytes([17; 32]);
    let secret = encrypt(&cipher, &db, "device/A", b"password-a");
    assert_eq!(
        db.save_managed_device_config(1, "device/A", 0, &[], Some(&secret), false, true)
            .unwrap()
            .map(|update| update.revision),
        Some(1)
    );
    let before = generation(&db, 1);
    assert_eq!(
        db.save_managed_device_config(
            1,
            "device/A",
            1,
            &[
                ("poll_interval_secs", "10"),
                ("display_name", "Edge router"),
                ("onboarding_state", "complete"),
            ],
            None,
            false,
            false
        )
        .unwrap()
        .map(|update| update.revision),
        Some(2)
    );
    assert_eq!(generation(&db, 1), before);
    let config = db
        .load_managed_device_config(
            1,
            "device/A",
            &db.instance_id().unwrap(),
            &SecretCipher::from_bytes([17; 32]),
        )
        .unwrap()
        .unwrap();
    assert_eq!(config.poll_interval_secs, 10);
    assert_eq!(config.display_name.as_deref(), Some("Edge router"));
    assert_eq!(config.onboarding_state, "complete");

    assert_eq!(
        db.save_managed_device_config(1, "device/A", 2, &[], None, true, true)
            .unwrap()
            .map(|update| update.revision),
        Some(3)
    );
    assert_eq!(generation(&db, 1), before + 1);
    assert!(password(&db, 1, "device/A").is_none());

    // Clearing the display name writes NULL, never an empty string.
    assert_eq!(
        db.save_managed_device_config(
            1,
            "device/A",
            3,
            &[("display_name", "  ")],
            None,
            false,
            false
        )
        .unwrap()
        .map(|update| update.revision),
        Some(4)
    );
    let row = db.find_managed_device("device/A").unwrap().unwrap();
    assert!(row.display_name.is_none());

    db.conn.lock().unwrap().execute_batch("DELETE FROM managed_device_config WHERE router_id=2; UPDATE routers SET management_state='deleted',deleted_at_ms=10,runtime_generation=runtime_generation+1 WHERE id=2;").unwrap();
    let mut env = Config::test_defaults();
    env.router_password = "must-not-reload".into();
    env.legacy_connection_intent = true;
    let loaded = ConfigStore::load(&db, &env, &cipher).unwrap();
    assert_eq!(
        loaded.revision, 0,
        "device revisions are not service revision"
    );
    assert!(password(&db, 1, "device/A").is_none());
}

#[test]
fn generation_overflow_rolls_back_config_revision_and_secret_together() {
    let db = devices();
    db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE routers SET runtime_generation=?1 WHERE id=1",
            [i64::MAX],
        )
        .unwrap();
    let cipher = SecretCipher::from_bytes([17; 32]);
    let secret = encrypt(&cipher, &db, "device/A", b"password-a");
    let error = db
        .save_managed_device_config(
            1,
            "device/A",
            0,
            &[("host", "changed")],
            Some(&secret),
            false,
            true,
        )
        .expect_err("generation overflow must fail before writing");
    assert!(matches!(error, rusqlite::Error::InvalidQuery));
    let config = db
        .load_managed_device_config(
            1,
            "device/A",
            &db.instance_id().unwrap(),
            &SecretCipher::from_bytes([17; 32]),
        )
        .unwrap()
        .unwrap();
    assert_eq!(config.revision, 0);
    assert_eq!(config.host, "192.0.2.1");
    assert!(config.password.is_none());
}

#[test]
fn registration_allocates_identity_config_and_secret_atomically() {
    let db = empty_import_db();
    let cipher = SecretCipher::from_bytes([17; 32]);
    let secret = encrypt(&cipher, &db, "device/A", b"password-a");
    let registration = db
        .register_managed_device(
            "device/A",
            Some("  Edge  "),
            &connection("192.0.2.1"),
            &secret,
            10,
        )
        .unwrap();
    assert_eq!(registration.device_id, "device/A");
    assert_eq!(registration.revision, 0);
    assert_eq!(registration.runtime_generation, 1);
    assert!(registration.router_id > 0);

    let config = db
        .load_managed_device_config(
            registration.router_id,
            "device/A",
            &db.instance_id().unwrap(),
            &cipher,
        )
        .unwrap()
        .unwrap();
    assert_eq!(config.host, "192.0.2.1");
    assert_eq!(config.revision, 0);
    assert_eq!(config.onboarding_state, "pending");
    assert_eq!(config.display_name.as_deref(), Some("Edge"));
    assert_eq!(config.password.as_deref(), Some(&b"password-a"[..]));

    let row = db.find_managed_device("device/A").unwrap().unwrap();
    assert_eq!(row.management_state, "managed");
    assert_eq!(row.config_revision, Some(0));
    assert!(row.password_set);
    assert_eq!(db.list_managed_devices().unwrap().len(), 1);
    assert_eq!(db.legacy_device_id().unwrap().as_deref(), Some("device/A"));
}

#[test]
fn second_registration_keeps_the_designation_and_scoped_secrets() {
    let db = empty_import_db();
    let cipher = SecretCipher::from_bytes([17; 32]);
    let first = encrypt(&cipher, &db, "device/A", b"password-a");
    let second = encrypt(&cipher, &db, "device/B", b"password-b");
    db.register_managed_device("device/A", None, &connection("192.0.2.1"), &first, 10)
        .unwrap();
    db.register_managed_device("device/B", None, &connection("192.0.2.2"), &second, 20)
        .unwrap();

    assert_eq!(db.legacy_device_id().unwrap().as_deref(), Some("device/A"));
    let rows = db.list_managed_devices().unwrap();
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].device_id, rows[1].device_id);
    assert!(password(&db, rows[0].router_id, "device/A").unwrap() == b"password-a");
    assert!(password(&db, rows[1].router_id, "device/B").unwrap() == b"password-b");
    // A scoped slot is bound to its device identity.
    assert_eq!(
        db.load_managed_device_config(
            rows[0].router_id,
            "device/B",
            &db.instance_id().unwrap(),
            &cipher
        )
        .unwrap(),
        None
    );

    // Duplicate public identities are refused by the unique router constraint.
    assert!(db
        .register_managed_device("device/A", None, &connection("192.0.2.3"), &first, 30)
        .is_err());
    assert_eq!(db.list_managed_devices().unwrap().len(), 2);
}

#[test]
fn legacy_designation_backfills_exactly_one_existing_device() {
    let db = empty_import_db();
    db.conn.lock().unwrap().execute_batch(
        "INSERT INTO routers(id,internal_uuid,fallback_target,identity_source,first_seen_at_ms,last_seen_at_ms,management_state,runtime_generation) VALUES(1,'device/A','192.0.2.1','fallback',1,1,'managed',0);
         INSERT INTO managed_device_config(router_id,router_type,host,port,scheme,username,accept_invalid_certs,poll_interval_secs) VALUES(1,'routeros','192.0.2.1',443,'https','admin',0,3);",
    ).unwrap();
    db.ensure_legacy_device_designation().unwrap();
    assert_eq!(db.legacy_device_id().unwrap().as_deref(), Some("device/A"));
    // Idempotent, sticky, and never reassigned.
    db.ensure_legacy_device_designation().unwrap();
    assert_eq!(db.legacy_device_id().unwrap().as_deref(), Some("device/A"));

    let multi = empty_import_db();
    multi.conn.lock().unwrap().execute_batch(
        "INSERT INTO routers(id,internal_uuid,fallback_target,identity_source,first_seen_at_ms,last_seen_at_ms,management_state,runtime_generation) VALUES(1,'device/A','192.0.2.1','fallback',1,1,'managed',0),(2,'device/B','192.0.2.2','fallback',1,1,'managed',0);
         INSERT INTO managed_device_config(router_id,router_type,host,port,scheme,username,accept_invalid_certs,poll_interval_secs) VALUES(1,'routeros','192.0.2.1',443,'https','admin',0,3),(2,'routeros','192.0.2.2',443,'https','admin',0,3);",
    ).unwrap();
    multi.ensure_legacy_device_designation().unwrap();
    assert_eq!(multi.legacy_device_id().unwrap(), None);
}

#[test]
fn imported_owner_is_the_legacy_device_without_a_config_key() {
    let db = TrafficDb::open(Path::new(":memory:")).unwrap();
    db.conn.lock().unwrap().execute_batch(
        "INSERT INTO routers(id,internal_uuid,fallback_target,identity_source,first_seen_at_ms,last_seen_at_ms,management_state,runtime_generation) VALUES(1,'device/imported','192.0.2.1','fallback',1,1,'managed',2);
         INSERT INTO managed_device_config(router_id,router_type,host,port,scheme,username,accept_invalid_certs,poll_interval_secs) VALUES(1,'routeros','192.0.2.1',443,'https','admin',0,3);
         INSERT INTO managed_import_completion(id,router_id,no_device,completed_at_ms) VALUES(1,1,0,1);",
    ).unwrap();
    db.ensure_legacy_device_designation().unwrap();
    assert_eq!(
        db.legacy_device_id().unwrap().as_deref(),
        Some("device/imported")
    );
}

#[test]
fn service_config_revision_is_independent_of_device_revisions() {
    let db = devices();
    assert_eq!(
        db.save_service_config(
            &[
                ("theme".into(), "dark".into()),
                ("probe_interval_secs".into(), "120".into()),
            ],
            0
        )
        .unwrap(),
        Some(1)
    );
    assert_eq!(
        db.save_service_config(&[("theme".into(), "light".into())], 0)
            .unwrap(),
        None
    );
    assert_eq!(
        db.save_service_config(&[("router_host".into(), "x".into())], 1)
            .unwrap_err()
            .to_string(),
        rusqlite::Error::InvalidQuery.to_string(),
        "device keys are rejected by the service writer"
    );
    let cipher = SecretCipher::from_bytes([17; 32]);
    let secret = encrypt(&cipher, &db, "device/A", b"password-a");
    assert_eq!(
        db.save_managed_device_config(1, "device/A", 0, &[], Some(&secret), false, true)
            .unwrap()
            .map(|update| update.revision),
        Some(1)
    );
    let stored = db.get_all_config().unwrap();
    assert_eq!(stored.get("config_revision").map(String::as_str), Some("1"));
    assert_eq!(stored.get("theme").map(String::as_str), Some("dark"));
}

#[test]
fn runtime_listing_decrypts_only_scoped_slots() {
    let db = empty_import_db();
    let cipher = SecretCipher::from_bytes([17; 32]);
    let device_a = encrypt(&cipher, &db, "device/A", b"password-a");
    let device_b = encrypt(&cipher, &db, "device/B", b"password-b");
    db.register_managed_device("device/A", None, &connection("192.0.2.1"), &device_a, 10)
        .unwrap();
    // A managed router without a configuration row is skipped.
    db.conn.lock().unwrap().execute(
        "INSERT INTO routers(internal_uuid,fallback_target,identity_source,first_seen_at_ms,last_seen_at_ms,management_state,runtime_generation) VALUES('device/no-config','192.0.2.9','fallback',1,1,'managed',0)",
        [],
    ).unwrap();
    db.register_managed_device("device/B", None, &connection("192.0.2.2"), &device_b, 20)
        .unwrap();

    let runtime = db
        .list_managed_runtime_devices(false, &db.instance_id().unwrap(), &cipher)
        .unwrap();
    assert_eq!(runtime.len(), 2);
    assert_eq!(runtime[0].device_id, "device/A");
    assert_eq!(runtime[0].binding.runtime_generation, 1);
    assert_eq!(
        runtime[0].config.password.as_deref(),
        Some(&b"password-a"[..])
    );
    assert_eq!(
        runtime[1].config.password.as_deref(),
        Some(&b"password-b"[..])
    );

    let acquired = db
        .list_managed_runtime_devices(true, &db.instance_id().unwrap(), &cipher)
        .unwrap();
    assert_eq!(acquired[0].binding.runtime_generation, 2);
    assert_eq!(acquired[1].binding.runtime_generation, 2);

    // A corrupt scoped secret stays fatal instead of silently dropping.
    db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE encrypted_secrets SET ciphertext = x'00' WHERE name = ?1",
            [device_password_slot("device/B")],
        )
        .unwrap();
    assert!(db
        .list_managed_runtime_devices(false, &db.instance_id().unwrap(), &cipher)
        .is_err());
}

#[test]
fn tombstone_clears_the_designation_after_the_owner_is_retired() {
    let db = empty_import_db();
    let cipher = SecretCipher::from_bytes([17; 32]);
    let secret = encrypt(&cipher, &db, "device/A", b"password-a");
    db.register_managed_device("device/A", None, &connection("192.0.2.1"), &secret, 10)
        .unwrap();
    assert_eq!(
        db.tombstone_managed_device("device/A", 20).unwrap(),
        TombstoneOutcome::Tombstoned {
            router_id: 1,
            runtime_generation: 2,
        }
    );
    assert_eq!(
        db.tombstone_managed_device("device/A", 30).unwrap(),
        TombstoneOutcome::AlreadyDeleted {
            router_id: 1,
            runtime_generation: 2,
        }
    );
    assert_eq!(db.legacy_device_id().unwrap(), None);
    let row = db.find_managed_device("device/A").unwrap().unwrap();
    assert_eq!(row.management_state, "deleted");
    assert_eq!(row.onboarding_state, None);
    assert!(!row.password_set);
}

#[test]
fn registration_rejects_invalid_connection_metadata() {
    let db = empty_import_db();
    let cipher = SecretCipher::from_bytes([17; 32]);
    let secret = encrypt(&cipher, &db, "device/A", b"password-a");
    for mutate in [
        |c: &mut ManagedDeviceConnection| c.host = "  ".into(),
        |c: &mut ManagedDeviceConnection| c.port = 0,
        |c: &mut ManagedDeviceConnection| c.scheme = "ftp".into(),
        |c: &mut ManagedDeviceConnection| c.username = String::new(),
        |c: &mut ManagedDeviceConnection| c.poll_interval_secs = 0,
        |c: &mut ManagedDeviceConnection| c.router_type = "other".into(),
    ] {
        let mut value = connection("192.0.2.1");
        mutate(&mut value);
        assert!(db
            .register_managed_device("device/A", None, &value, &secret, 10)
            .is_err());
    }
    assert_eq!(
        db.conn
            .lock()
            .unwrap()
            .query_row("SELECT count(*) FROM routers", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert!(db
        .register_managed_device(
            "device/A",
            Some(&"x".repeat(81)),
            &connection("192.0.2.1"),
            &secret,
            10
        )
        .is_err());
}

struct TempDirectory(PathBuf);

impl TempDirectory {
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

impl Drop for TempDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// RV-013: a restarted multi-device installation keeps both devices, their
/// scoped credentials, and the original empty-import completion row even when
/// the deployment still carries legacy connection variables.
#[test]
fn restart_of_a_two_device_database_does_not_reimport_legacy_state() {
    let directory = TempDirectory::new("two-device-restart");
    let path = directory.join("routerview.db");
    let cipher = SecretCipher::from_bytes([17; 32]);

    let completion = {
        let db = TrafficDb::open(&path).unwrap();
        let first = encrypt(&cipher, &db, "device/A", b"password-a");
        let second = encrypt(&cipher, &db, "device/B", b"password-b");
        db.register_managed_device("device/A", None, &connection("192.0.2.1"), &first, 10)
            .unwrap();
        db.register_managed_device("device/B", None, &connection("192.0.2.2"), &second, 20)
            .unwrap();
        assert_eq!(db.legacy_device_id().unwrap().as_deref(), Some("device/A"));
        let completion = db
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT router_id,no_device,completed_at_ms
                 FROM managed_import_completion WHERE id=1",
                [],
                |r| {
                    Ok((
                        r.get::<_, Option<i64>>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(completion.0, None, "an empty import stays empty");
        completion
    };

    let db = TrafficDb::open_for_bootstrap(&path).unwrap();
    let mut env = Config::test_defaults();
    env.legacy_connection_intent = true;
    env.router_host = "198.51.100.9".into();
    env.router_password = "must-not-reload".into();
    ConfigStore::load(&db, &env, &cipher).unwrap();

    assert_eq!(db.legacy_device_id().unwrap().as_deref(), Some("device/A"));
    let runtime = db
        .list_managed_runtime_devices(true, &db.instance_id().unwrap(), &cipher)
        .unwrap();
    let identities: Vec<(&str, &str)> = runtime
        .iter()
        .map(|device| (device.device_id.as_str(), device.config.host.as_str()))
        .collect();
    assert_eq!(
        identities,
        vec![("device/A", "192.0.2.1"), ("device/B", "192.0.2.2")]
    );
    assert!(runtime[0].config.password.as_deref() == Some(&b"password-a"[..]));
    assert!(runtime[1].config.password.as_deref() == Some(&b"password-b"[..]));

    let after = db
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT router_id,no_device,completed_at_ms
             FROM managed_import_completion WHERE id=1",
            [],
            |r| {
                Ok((
                    r.get::<_, Option<i64>>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(after, completion);

    let devices = db.list_managed_devices().unwrap();
    assert_eq!(devices.len(), 2);
    assert!(devices
        .iter()
        .all(|device| device.management_state == "managed"));
}
