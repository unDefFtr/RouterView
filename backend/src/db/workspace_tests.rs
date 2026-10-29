use super::device_config::{ManagedDeviceConnection, ManagedRegistration};
use super::workspaces::{
    WorkspaceError, WorkspaceMetadataUpdate, DEFAULT_WORKSPACE_DEVICES_PAGE, MAX_WORKSPACES,
};
use super::{schema, TrafficDb};
use crate::secrets::{device_password_slot, EncryptedSecret};
use rusqlite::{params, Connection};
use std::path::Path;

fn test_db() -> TrafficDb {
    TrafficDb::open(Path::new(":memory:")).unwrap()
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

fn secret() -> EncryptedSecret {
    EncryptedSecret {
        ciphertext: vec![1, 2, 3],
        nonce: vec![4; 24],
        key_id: "test-key".into(),
    }
}

fn register(
    db: &TrafficDb,
    device_id: &str,
    workspace_id: Option<&str>,
) -> Result<ManagedRegistration, WorkspaceError> {
    db.register_managed_device(
        device_id,
        workspace_id,
        None,
        &connection("192.0.2.1"),
        &secret(),
        10,
    )
}

fn default_workspace_id(db: &TrafficDb) -> String {
    db.default_workspace()
        .unwrap()
        .expect("fresh databases have a default workspace")
        .workspace_id
}

fn membership_workspace(db: &TrafficDb, device_id: &str) -> Option<String> {
    db.workspace_for_device(device_id)
        .unwrap()
        .map(|workspace| workspace.workspace_id)
}

fn membership_count(db: &TrafficDb) -> i64 {
    db.test_connection()
        .query_row("SELECT COUNT(*) FROM workspace_devices", [], |row| {
            row.get(0)
        })
        .unwrap()
}

fn router_count(db: &TrafficDb) -> i64 {
    db.test_connection()
        .query_row("SELECT COUNT(*) FROM routers", [], |row| row.get(0))
        .unwrap()
}

fn insert_raw_router(
    db: &TrafficDb,
    id: i64,
    device_id: &str,
    state: &str,
    deleted_at: Option<i64>,
) {
    db.test_connection()
        .execute(
            "INSERT INTO routers(id, internal_uuid, fallback_target, identity_source,
                 first_seen_at_ms, last_seen_at_ms, management_state, deleted_at_ms,
                 runtime_generation)
             VALUES(?1, ?2, ?3, 'fallback', 1, 1, ?4, ?5, 0)",
            params![id, device_id, format!("192.0.2.{id}"), state, deleted_at],
        )
        .unwrap();
}

#[test]
fn fresh_database_has_one_default_workspace_and_marker() {
    let db = test_db();
    let markers = {
        let conn = db.test_connection();
        assert_eq!(schema::user_version(&conn).unwrap(), 9);
        conn.query_row("SELECT COUNT(*) FROM workspace_defaults", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap()
    };
    let workspaces = db.list_workspaces().unwrap();
    assert_eq!(workspaces.len(), 1);
    assert_eq!(workspaces[0].name, "Default");
    assert_eq!(workspaces[0].revision, 0);
    let default = db.default_workspace().unwrap().unwrap();
    assert_eq!(default.workspace_id, workspaces[0].workspace_id);
    assert_eq!(markers, 1);
    assert_eq!(membership_count(&db), 0);
}

#[test]
fn registration_binds_the_default_workspace_atomically() {
    let db = test_db();
    let default = default_workspace_id(&db);
    let registration = register(&db, "device/A", None).unwrap();
    assert_eq!(registration.runtime_generation, 1);
    assert_eq!(membership_workspace(&db, "device/A"), Some(default.clone()));
    assert_eq!(membership_count(&db), 1);
    assert_eq!(
        db.test_connection()
            .query_row(
                "SELECT onboarding_state FROM managed_device_config WHERE router_id=?1",
                [registration.router_id],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "pending"
    );
    assert_eq!(
        db.workspace_device_count(&default).unwrap(),
        1,
        "pending onboarding is still a member"
    );
}

#[test]
fn explicit_workspace_is_used_and_unknown_ids_do_not_fall_back() {
    let db = test_db();
    let lab = db.create_workspace("Lab", None, 20).unwrap();
    register(&db, "device/A", Some(&lab.workspace_id)).unwrap();
    assert_eq!(
        membership_workspace(&db, "device/A"),
        Some(lab.workspace_id.clone())
    );

    let error = register(&db, "device/B", Some("missing-workspace")).unwrap_err();
    assert!(matches!(
        error,
        WorkspaceError::RegistrationWorkspaceNotFound(_)
    ));
    assert_eq!(router_count(&db), 1);
    assert_eq!(membership_count(&db), 1);
    assert_eq!(
        db.test_connection()
            .query_row("SELECT COUNT(*) FROM managed_device_config", [], |row| row
                .get::<_, i64>(
                0
            ))
            .unwrap(),
        1
    );
    assert_eq!(
        db.test_connection()
            .query_row("SELECT COUNT(*) FROM encrypted_secrets", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        1
    );

    let error = register(&db, "device/C", Some("  ")).unwrap_err();
    assert!(matches!(error, WorkspaceError::Invalid(_)));
    assert_eq!(router_count(&db), 1);
}

#[test]
fn registration_resolution_uses_default_then_sole_workspace_then_fails_closed() {
    let db = test_db();
    let default = default_workspace_id(&db);
    let lab = db.create_workspace("Lab", None, 20).unwrap();

    // With several workspaces, the designated default wins.
    register(&db, "device/A", None).unwrap();
    assert_eq!(membership_workspace(&db, "device/A"), Some(default.clone()));
    db.delete_workspace(&lab.workspace_id, lab.revision)
        .unwrap();

    // Remove the marker explicitly: a sole workspace is unambiguous.
    db.test_connection()
        .execute("DELETE FROM workspace_defaults", [])
        .unwrap();
    register(&db, "device/B", None).unwrap();
    assert_eq!(membership_workspace(&db, "device/B"), Some(default.clone()));

    // A second workspace without a marker is ambiguous.
    db.create_workspace("Lab 2", None, 20).unwrap();
    let error = register(&db, "device/C", None).unwrap_err();
    assert!(matches!(error, WorkspaceError::Ambiguous));
    assert_eq!(router_count(&db), 2);

    // Deleting every workspace leaves no destination.
    db.tombstone_managed_device("device/A", 30).unwrap();
    db.tombstone_managed_device("device/B", 30).unwrap();
    for workspace in db.list_workspaces().unwrap() {
        db.delete_workspace(&workspace.workspace_id, workspace.revision)
            .unwrap();
    }
    assert_eq!(db.workspace_count().unwrap(), 0);
    let error = register(&db, "device/C", None).unwrap_err();
    assert!(matches!(error, WorkspaceError::Required));
    assert_eq!(router_count(&db), 2);
}

#[test]
fn registration_rolls_back_router_config_and_secret_when_membership_fails() {
    let db = test_db();
    db.test_connection()
        .execute_batch(
            "CREATE TRIGGER fail_membership BEFORE INSERT ON workspace_devices
             BEGIN SELECT RAISE(ABORT, 'forced membership failure'); END;",
        )
        .unwrap();
    let error = register(&db, "device/A", None).unwrap_err();
    assert!(matches!(error, WorkspaceError::Database(_)));
    assert_eq!(router_count(&db), 0);
    assert_eq!(membership_count(&db), 0);
    assert_eq!(
        db.test_connection()
            .query_row("SELECT COUNT(*) FROM managed_device_config", [], |row| row
                .get::<_, i64>(
                0
            ))
            .unwrap(),
        0
    );
    assert_eq!(
        db.test_connection()
            .query_row("SELECT COUNT(*) FROM encrypted_secrets", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn tombstone_removes_membership_and_preserves_history_identity() {
    let db = test_db();
    let default = default_workspace_id(&db);
    let registration = register(&db, "device/A", None).unwrap();
    let conn = db.test_connection();
    conn.execute(
        "INSERT INTO router_interfaces(id, router_id, interface_key, name, kind,
             first_seen_at_ms, last_seen_at_ms)
         VALUES(50, ?1, 'wan:ether1', 'ether1', 'wan', 1, 1)",
        [registration.router_id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO traffic_samples(router_id, interface_id, started_at_ms, ended_at_ms,
             duration_ms, download_bytes, upload_bytes, download_bps, upload_bps, quality,
             source, created_at_ms)
         VALUES(?1, 50, 1, 2, 1, 10, 5, 80, 40, 'exact', 'fixture', 2)",
        [registration.router_id],
    )
    .unwrap();
    drop(conn);

    assert!(matches!(
        db.tombstone_managed_device("device/A", 20).unwrap(),
        super::TombstoneOutcome::Tombstoned { .. }
    ));
    assert_eq!(membership_workspace(&db, "device/A"), None);
    assert_eq!(membership_count(&db), 0);
    assert_eq!(db.workspace_device_count(&default).unwrap(), 0);
    let conn = db.test_connection();
    let row: (String, i64, i64) = conn
        .query_row(
            "SELECT r.management_state,
                    (SELECT COUNT(*) FROM traffic_samples WHERE router_id=r.id),
                    (SELECT COUNT(*) FROM router_interfaces WHERE router_id=r.id)
             FROM routers r WHERE r.internal_uuid='device/A'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(row, ("deleted".into(), 1, 1));
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM managed_device_config", [], |row| row
            .get::<_, i64>(
            0
        ))
        .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM encrypted_secrets", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(conn);

    assert!(matches!(
        db.tombstone_managed_device("device/A", 30).unwrap(),
        super::TombstoneOutcome::AlreadyDeleted { .. }
    ));
    assert_eq!(membership_count(&db), 0);
}

#[test]
fn move_preserves_identity_credentials_generation_and_history() {
    let db = test_db();
    let default = default_workspace_id(&db);
    let registration = register(&db, "device/A", None).unwrap();
    let lab = db.create_workspace("Lab", None, 20).unwrap();
    let before: (i64, i64, Option<String>, Vec<u8>) = {
        let conn = db.test_connection();
        (
            conn.query_row(
                "SELECT runtime_generation FROM routers WHERE internal_uuid='device/A'",
                [],
                |row| row.get(0),
            )
            .unwrap(),
            conn.query_row(
                "SELECT revision FROM managed_device_config WHERE router_id=?1",
                [registration.router_id],
                |row| row.get(0),
            )
            .unwrap(),
            conn.query_row(
                "SELECT name FROM workspaces WHERE workspace_id=?1",
                [default.as_str()],
                |row| row.get(0),
            )
            .ok(),
            conn.query_row(
                "SELECT ciphertext FROM encrypted_secrets WHERE name=?1",
                [device_password_slot("device/A")],
                |row| row.get(0),
            )
            .unwrap(),
        )
    };

    let moved = db.move_device(&lab.workspace_id, "device/A", 30).unwrap();
    assert_eq!(moved.workspace_id, lab.workspace_id);
    assert_eq!(
        membership_workspace(&db, "device/A"),
        Some(lab.workspace_id.clone())
    );
    assert_eq!(membership_count(&db), 1);
    let after: (i64, i64, Vec<u8>) = {
        let conn = db.test_connection();
        (
            conn.query_row(
                "SELECT runtime_generation FROM routers WHERE internal_uuid='device/A'",
                [],
                |row| row.get(0),
            )
            .unwrap(),
            conn.query_row(
                "SELECT revision FROM managed_device_config WHERE router_id=?1",
                [registration.router_id],
                |row| row.get(0),
            )
            .unwrap(),
            conn.query_row(
                "SELECT ciphertext FROM encrypted_secrets WHERE name=?1",
                [device_password_slot("device/A")],
                |row| row.get(0),
            )
            .unwrap(),
        )
    };
    assert_eq!(after.0, before.0);
    assert_eq!(after.1, before.1);
    assert_eq!(after.2, before.3);

    // Repeating the same move is idempotent.
    db.move_device(&lab.workspace_id, "device/A", 40).unwrap();
    assert_eq!(membership_count(&db), 1);

    let error = db
        .move_device("missing-workspace", "device/A", 50)
        .unwrap_err();
    assert!(matches!(error, WorkspaceError::NotFound(_)));
    let error = db
        .move_device(&lab.workspace_id, "missing-device", 50)
        .unwrap_err();
    assert!(matches!(error, WorkspaceError::DeviceNotFound(_)));
    insert_raw_router(&db, 1000, "device/history", "history_only", None);
    let error = db
        .move_device(&lab.workspace_id, "device/history", 50)
        .unwrap_err();
    assert!(matches!(error, WorkspaceError::DeviceNotManaged(_)));
    insert_raw_router(&db, 1001, "device/deleted", "deleted", Some(5));
    let error = db
        .move_device(&lab.workspace_id, "device/deleted", 50)
        .unwrap_err();
    assert!(matches!(error, WorkspaceError::DeviceNotManaged(_)));

    insert_raw_router(&db, 1002, "device/unlinked", "managed", None);
    let error = db
        .move_device(&lab.workspace_id, "device/unlinked", 50)
        .unwrap_err();
    assert!(matches!(error, WorkspaceError::Verification(_)));
}

#[test]
fn direct_membership_writes_enforce_managed_state_and_immutability() {
    let db = test_db();
    let internal_workspace: i64 = db
        .test_connection()
        .query_row(
            "SELECT id FROM workspaces WHERE name='Default'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    insert_raw_router(&db, 1000, "device/history", "history_only", None);
    insert_raw_router(&db, 1001, "device/deleted", "deleted", Some(5));
    insert_raw_router(&db, 1002, "device/managed", "managed", None);
    insert_raw_router(&db, 1003, "device/other", "managed", None);
    let conn = db.test_connection();
    assert!(conn
        .execute(
            "INSERT INTO workspace_devices(router_id,workspace_id,added_at_ms)
             VALUES(1000,?1,1)",
            [internal_workspace],
        )
        .is_err());
    assert!(conn
        .execute(
            "INSERT INTO workspace_devices(router_id,workspace_id,added_at_ms)
             VALUES(1001,?1,1)",
            [internal_workspace],
        )
        .is_err());
    conn.execute(
        "INSERT INTO workspace_devices(router_id,workspace_id,added_at_ms)
         VALUES(1002,?1,1)",
        [internal_workspace],
    )
    .unwrap();
    assert!(conn
        .execute(
            "INSERT INTO workspace_devices(router_id,workspace_id,added_at_ms)
             VALUES(1002,?1,2)",
            [internal_workspace],
        )
        .is_err());
    assert!(conn
        .execute(
            "UPDATE workspace_devices SET router_id=1003 WHERE router_id=1002",
            [],
        )
        .is_err());
    assert!(conn
        .execute("DELETE FROM workspace_devices WHERE router_id=1002", [])
        .is_err());
    conn.execute(
        "UPDATE routers SET management_state='deleted', deleted_at_ms=10 WHERE id=1002",
        [],
    )
    .unwrap();
    conn.execute("DELETE FROM workspace_devices WHERE router_id=1002", [])
        .unwrap();
    drop(conn);
    assert_eq!(membership_count(&db), 0);
}

#[test]
fn workspace_crud_uses_trimming_case_insensitive_names_and_cas() {
    let db = test_db();
    let workspace = db.create_workspace("  Lab  ", Some("desc"), 20).unwrap();
    assert_eq!(workspace.name, "Lab");
    assert_eq!(workspace.revision, 0);
    assert_eq!(db.workspace_count().unwrap(), 2);

    assert!(matches!(
        db.create_workspace("lab", None, 20).unwrap_err(),
        WorkspaceError::NameConflict
    ));
    assert!(matches!(
        db.create_workspace("   ", None, 20).unwrap_err(),
        WorkspaceError::Invalid(_)
    ));
    assert!(matches!(
        db.create_workspace(&"x".repeat(65), None, 20).unwrap_err(),
        WorkspaceError::Invalid(_)
    ));
    assert!(matches!(
        db.create_workspace("Long", Some(&"x".repeat(501)), 20)
            .unwrap_err(),
        WorkspaceError::Invalid(_)
    ));

    let updated = db
        .update_workspace(
            &workspace.workspace_id,
            WorkspaceMetadataUpdate {
                name: Some(" Renamed "),
                description: Some(None),
            },
            0,
            30,
        )
        .unwrap();
    assert_eq!(updated.name, "Renamed");
    assert_eq!(updated.description, None);
    assert_eq!(updated.revision, 1);
    assert!(matches!(
        db.update_workspace(
            &workspace.workspace_id,
            WorkspaceMetadataUpdate {
                name: Some("Stale"),
                description: None,
            },
            0,
            40,
        )
        .unwrap_err(),
        WorkspaceError::RevisionConflict
    ));
    assert!(matches!(
        db.update_workspace(
            "missing-workspace",
            WorkspaceMetadataUpdate::default(),
            0,
            40,
        )
        .unwrap_err(),
        WorkspaceError::NotFound(_)
    ));

    assert!(matches!(
        db.delete_workspace(&workspace.workspace_id, 0).unwrap_err(),
        WorkspaceError::RevisionConflict
    ));
    db.delete_workspace(&workspace.workspace_id, 1).unwrap();
    assert!(db.get_workspace(&workspace.workspace_id).unwrap().is_none());
}

#[test]
fn workspace_creation_is_bounded_and_non_empty_deletion_is_rejected() {
    let db = test_db();
    while db.workspace_count().unwrap() < MAX_WORKSPACES as u64 {
        db.create_workspace(
            &format!("Workspace {}", db.workspace_count().unwrap()),
            None,
            20,
        )
        .unwrap();
    }
    assert!(matches!(
        db.create_workspace("Overflow", None, 20).unwrap_err(),
        WorkspaceError::LimitReached { .. }
    ));

    let default = db.default_workspace().unwrap().unwrap();
    register(&db, "device/A", None).unwrap();
    assert!(matches!(
        db.delete_workspace(&default.workspace_id, default.revision)
            .unwrap_err(),
        WorkspaceError::NotEmpty { .. }
    ));
    assert!(db.default_workspace().unwrap().is_some());
}

#[test]
fn workspace_deletion_removes_the_default_marker() {
    let db = test_db();
    let default = db.default_workspace().unwrap().unwrap();
    db.delete_workspace(&default.workspace_id, default.revision)
        .unwrap();
    assert!(db.default_workspace().unwrap().is_none());
    assert_eq!(db.workspace_count().unwrap(), 0);
}

#[test]
fn workspace_device_listing_is_bounded_and_cursor_paged() {
    let db = test_db();
    let default = default_workspace_id(&db);
    for device in ["device/A", "device/B", "device/C"] {
        register(&db, device, None).unwrap();
    }
    let first = db.list_workspace_devices(&default, 2, None).unwrap();
    assert_eq!(first.devices.len(), 2);
    assert!(!first.complete);
    let cursor = first.next_after_router_id.unwrap();
    assert_eq!(first.devices[0].device_id, "device/A");
    let second = db
        .list_workspace_devices(&default, DEFAULT_WORKSPACE_DEVICES_PAGE, Some(cursor))
        .unwrap();
    assert_eq!(second.devices.len(), 1);
    assert!(second.complete);
    assert_eq!(second.next_after_router_id, None);
    assert_eq!(second.devices[0].device_id, "device/C");

    assert!(matches!(
        db.list_workspace_devices("missing-workspace", 2, None)
            .unwrap_err(),
        WorkspaceError::NotFound(_)
    ));
}

fn v8_fixture() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    schema::create_v8_fixture(&conn).unwrap();
    conn
}

fn populate_v8_migration_fixture(conn: &Connection) {
    conn.execute_batch(
        "INSERT INTO routers(id, internal_uuid, hardware_identity, fallback_target,
             identity_source, first_seen_at_ms, last_seen_at_ms, management_state,
             deleted_at_ms, runtime_generation, display_name)
         VALUES
             (10, 'device/managed', 'serial-managed', '192.0.2.10', 'hardware', 1, 2,
              'managed', NULL, 3, 'Edge'),
             (11, 'device/history', NULL, '192.0.2.11', 'fallback', 1, 2,
              'history_only', NULL, 0, NULL),
             (12, 'device/deleted', NULL, '192.0.2.12', 'fallback', 1, 2,
              'deleted', 5, 2, NULL),
             (13, 'device/pending', NULL, '192.0.2.13', 'fallback', 1, 2,
              'managed', NULL, 1, NULL);
         INSERT INTO managed_device_config(router_id, router_type, host, port, scheme,
             username, accept_invalid_certs, poll_interval_secs, onboarding_state, revision)
         VALUES
             (10, 'routeros', '192.0.2.10', 443, 'https', 'admin', 0, 5, 'complete', 7),
             (13, 'routeros', '', 443, 'https', '', 0, 5, 'pending', 0);
         INSERT INTO router_interfaces(id, router_id, interface_key, name, kind,
             first_seen_at_ms, last_seen_at_ms)
         VALUES
             (100, 10, 'wan:ether1', 'ether1', 'wan', 1, 2),
             (101, 11, 'wan:ether1', 'ether1', 'wan', 1, 2);
         INSERT INTO traffic_samples(id, router_id, interface_id, started_at_ms, ended_at_ms,
             duration_ms, download_bytes, upload_bytes, download_bps, upload_bps, quality,
             source, created_at_ms)
         VALUES
             (200, 10, 100, 1, 2, 1, 100, 50, 800, 400, 'exact', 'fixture', 2),
             (201, 11, 101, 1, 2, 1, 10, 5, 80, 40, 'exact', 'fixture', 2);
         INSERT INTO traffic_rollups(id, router_id, interface_id, bucket_start_ms,
             bucket_end_ms, bucket_size_ms, exact_download_bytes, exact_upload_bytes,
             exact_duration_ms, sample_count, download_avg_bps, upload_avg_bps, source,
             created_at_ms)
         VALUES(300, 10, 100, 0, 1000, 1000, 100, 50, 1000, 1, 800, 400, 'fixture', 2);
         INSERT INTO traffic_gaps(id, router_id, interface_id, started_at_ms, ended_at_ms,
             reason, details, created_at_ms)
         VALUES(400, 10, 100, 2, 3, 'fixture', 'preserve', 3);
         INSERT INTO counter_checkpoints(router_id, interface_id, rx_counter, tx_counter,
             observed_at_ms, reboot_marker)
         VALUES(10, 100, '1000', '500', 2, 'boot');",
    )
    .unwrap();
    let slot = device_password_slot("device/managed");
    conn.execute(
        "INSERT INTO encrypted_secrets(name, ciphertext, nonce, key_id)
         VALUES(?1, ?2, ?3, 'fixture-key')",
        params![slot, vec![9_u8, 8, 7], vec![6_u8; 24]],
    )
    .unwrap();
}

#[test]
fn v8_single_managed_device_migrates_to_exactly_one_membership() {
    let mut conn = v8_fixture();
    conn.execute(
        "INSERT INTO routers(id, internal_uuid, fallback_target, identity_source,
             first_seen_at_ms, last_seen_at_ms, management_state, runtime_generation)
         VALUES(20, 'device/single', '192.0.2.20', 'fallback', 1, 1, 'managed', 0)",
        [],
    )
    .unwrap();
    schema::apply_migrations(&mut conn, 8, None).unwrap();
    assert_eq!(schema::user_version(&conn).unwrap(), 9);
    assert_eq!(membership_count_raw(&conn), 1);
    assert_eq!(
        conn.query_row(
            "SELECT r.internal_uuid FROM workspace_devices wd
             JOIN routers r ON r.id = wd.router_id",
            [],
            |row| row.get::<_, String>(0),
        )
        .unwrap(),
        "device/single"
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
fn v8_to_v9_backfills_memberships_and_preserves_identity_history_and_credentials() {
    let mut conn = v8_fixture();
    populate_v8_migration_fixture(&conn);
    schema::apply_migrations(&mut conn, 8, None).unwrap();
    assert_eq!(schema::user_version(&conn).unwrap(), 9);

    let workspace: (String, String) = conn
        .query_row(
            "SELECT w.workspace_id, w.name FROM workspaces w
             JOIN workspace_defaults d ON d.workspace_id = w.id
             WHERE d.id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(workspace.1, "Default");
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM workspaces", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    let members: Vec<(String, String)> = conn
        .prepare(
            "SELECT r.internal_uuid, w.workspace_id FROM workspace_devices wd
             JOIN routers r ON r.id = wd.router_id
             JOIN workspaces w ON w.id = wd.workspace_id
             ORDER BY r.id",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        members,
        vec![
            ("device/managed".into(), workspace.0.clone()),
            ("device/pending".into(), workspace.0.clone()),
        ]
    );
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM workspace_devices wd
             JOIN routers r ON r.id = wd.router_id
             WHERE r.internal_uuid IN ('device/history','device/deleted')",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        0
    );

    let preserved: (i64, String, String, i64, i64, i64, i64, i64) = conn
        .query_row(
            "SELECT r.id, r.internal_uuid, r.display_name, r.runtime_generation,
                    c.revision, (SELECT COUNT(*) FROM traffic_samples WHERE router_id=10),
                    (SELECT COUNT(*) FROM traffic_rollups WHERE router_id=10),
                    (SELECT COUNT(*) FROM traffic_gaps WHERE router_id=10)
             FROM routers r JOIN managed_device_config c ON c.router_id = r.id
             WHERE r.id = 10",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(
        preserved,
        (10, "device/managed".into(), "Edge".into(), 3, 7, 1, 1, 1)
    );
    let related: (i64, i64, String) = conn
        .query_row(
            "SELECT (SELECT COUNT(*) FROM router_interfaces WHERE router_id=10),
                    (SELECT COUNT(*) FROM counter_checkpoints WHERE router_id=10),
                    (SELECT rx_counter FROM counter_checkpoints
                     WHERE router_id=10 AND interface_id=100)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(related, (1, 1, "1000".into()));
    let secret: Vec<u8> = conn
        .query_row(
            "SELECT ciphertext FROM encrypted_secrets WHERE name=?1",
            [device_password_slot("device/managed")],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(secret, vec![9, 8, 7]);
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        0
    );

    // Reopening the migrated file at the current version is a no-op.
    schema::apply_migrations(&mut conn, 9, None).unwrap();
    assert_eq!(schema::user_version(&conn).unwrap(), 9);
    assert_eq!(membership_count_raw(&conn), 2);
}

fn membership_count_raw(conn: &Connection) -> i64 {
    conn.query_row("SELECT COUNT(*) FROM workspace_devices", [], |row| {
        row.get(0)
    })
    .unwrap()
}

#[test]
fn v9_migration_failure_rolls_back_schema_version_and_backfill() {
    let mut conn = v8_fixture();
    populate_v8_migration_fixture(&conn);
    conn.execute_batch(
        "CREATE TRIGGER fail_v9_record BEFORE INSERT ON database_migrations
         WHEN NEW.version = 9
         BEGIN SELECT RAISE(ABORT, 'forced v9 record failure'); END;",
    )
    .unwrap();
    let error = schema::apply_migrations(&mut conn, 8, None).unwrap_err();
    assert!(error.to_string().contains("forced v9 record failure"));
    assert_eq!(schema::user_version(&conn).unwrap(), 8);
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_schema
             WHERE type='table' AND name IN
                 ('workspaces','workspace_defaults','workspace_devices')",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM routers", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        4
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM traffic_samples", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM database_migrations WHERE version=9",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        0
    );
}
