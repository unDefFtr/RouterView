use super::*;
use crate::config::Config;
use crate::config_store::ConfigStore;
use crate::secrets::{device_password_slot, SecretCipher};
use std::sync::{Arc, Barrier};

fn devices() -> Arc<TrafficDb> {
    let db = Arc::new(TrafficDb::open(Path::new(":memory:")).unwrap());
    db.instance_id().unwrap();
    db.conn.lock().unwrap().execute_batch("INSERT INTO managed_import_completion(id,router_id,no_device,completed_at_ms) VALUES(1,NULL,1,0);
        INSERT INTO routers(id,internal_uuid,fallback_target,identity_source,first_seen_at_ms,last_seen_at_ms,management_state,runtime_generation) VALUES(1,'device/A','192.0.2.1','fallback',1,1,'managed',0),(2,'device/B','192.0.2.2','fallback',1,1,'managed',0);
        INSERT INTO managed_device_config(router_id,router_type,host,port,scheme,username,accept_invalid_certs,poll_interval_secs) VALUES(1,'routeros','192.0.2.1',443,'https','admin',0,3),(2,'routeros','192.0.2.2',443,'https','admin',0,3);").unwrap();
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
                let secret = cipher
                    .encrypt(
                        &db.instance_id().unwrap(),
                        &device_password_slot(public),
                        plain,
                    )
                    .unwrap();
                barrier.wait();
                assert_eq!(
                    db.save_managed_device_config(
                        Some(id),
                        public,
                        0,
                        &[],
                        &[],
                        Some(&secret),
                        false,
                        true
                    )
                    .unwrap(),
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
            Some(1),
            "device/A",
            0,
            &[("host", "stale-host")],
            &[("theme".into(), "light".into())],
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
    assert_eq!(generation(&db, 1), 1);
    assert_eq!(generation(&db, 2), 1);
    assert!(!db.get_all_config().unwrap().contains_key("theme"));
    assert_eq!(
        db.save_managed_device_config(Some(1), "device/B", 1, &[], &[], None, true, true)
            .unwrap(),
        None
    );
    assert_eq!(
        db.load_secret(&device_password_slot("device/B")).unwrap(),
        b_before
    );
}

#[test]
fn interval_keeps_generation_clear_fences_and_restart_never_reloads_env_password() {
    let db = devices();
    let cipher = SecretCipher::from_bytes([17; 32]);
    let secret = cipher
        .encrypt(
            &db.instance_id().unwrap(),
            &device_password_slot("device/A"),
            b"password-a",
        )
        .unwrap();
    assert_eq!(
        db.save_managed_device_config(Some(1), "device/A", 0, &[], &[], Some(&secret), false, true)
            .unwrap(),
        Some(1)
    );
    let before = generation(&db, 1);
    assert_eq!(
        db.save_managed_device_config(
            Some(1),
            "device/A",
            1,
            &[("poll_interval_secs", "10")],
            &[],
            None,
            false,
            false
        )
        .unwrap(),
        Some(2)
    );
    assert_eq!(generation(&db, 1), before);
    assert_eq!(
        db.save_managed_device_config(Some(1), "device/A", 2, &[], &[], None, true, true)
            .unwrap(),
        Some(3)
    );
    assert_eq!(generation(&db, 1), before + 1);
    assert!(password(&db, 1, "device/A").is_none());
    db.conn.lock().unwrap().execute_batch("DELETE FROM managed_device_config WHERE router_id=2; UPDATE routers SET management_state='deleted',deleted_at_ms=10,runtime_generation=runtime_generation+1 WHERE id=2;").unwrap();
    let mut env = Config::test_defaults();
    env.router_password = "must-not-reload".into();
    env.legacy_connection_intent = true;
    let loaded = ConfigStore::load(&db, &env, &cipher).unwrap();
    assert!(loaded.router_password.is_empty());
    assert_eq!(loaded.revision, 3);
    assert_eq!(loaded.poll_interval_secs, 10);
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
    let secret = cipher
        .encrypt(
            &db.instance_id().unwrap(),
            &device_password_slot("device/A"),
            b"password-a",
        )
        .unwrap();
    let error = db
        .save_managed_device_config(
            Some(1),
            "device/A",
            0,
            &[("host", "changed")],
            &[("theme".into(), "dark".into())],
            Some(&secret),
            false,
            true,
        )
        .expect_err("generation overflow must fail before writing");
    assert!(matches!(error, rusqlite::Error::InvalidQuery));
    let config = db
        .load_managed_device_config(1, "device/A", &db.instance_id().unwrap(), &cipher)
        .unwrap()
        .unwrap();
    assert_eq!(config.revision, 0);
    assert_eq!(config.host, "192.0.2.1");
    assert!(config.password.is_none());
    assert!(!db.get_all_config().unwrap().contains_key("theme"));
}

#[test]
fn failed_first_configuration_never_allocates_an_owner_or_changes_import_result() {
    let db = TrafficDb::open(Path::new(":memory:")).unwrap();
    db.conn.lock().unwrap().execute("INSERT INTO managed_import_completion(id,router_id,no_device,completed_at_ms) VALUES(1,NULL,1,0)",[]).unwrap();
    assert!(db
        .save_managed_device_config(
            None,
            "new-device",
            0,
            &[("unsupported", "value")],
            &[],
            None,
            false,
            true
        )
        .is_err());
    let conn = db.conn.lock().unwrap();
    assert_eq!(
        conn.query_row("SELECT count(*) FROM routers", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row("SELECT count(*) FROM managed_device_config", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row(
            "SELECT router_id,no_device FROM managed_import_completion",
            [],
            |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, bool>(1)?))
        )
        .unwrap(),
        (None, true)
    );
}
